//! The credential handler with the authenticated push check, `BundleBinding`: a fenced push to a
//! code repository or a location is bound to the changes bundle its attempt put, and gets `workflows: write`
//! only when `.github/workflows/` differs from the bundle's prerequisites or, under a lease, from
//! the branch's old head. The bundles are made by `git bundle create`, as the runner makes them,
//! and the hosted repository is the fake GitHub or a scripted one. No bee or keeper token reaches
//! a log line, a span or a refusal's detail.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use mintswarm_core::blob::{BlobStore, MemoryBlobs, PutError};
use mintswarm_core::runner_service::{
    BeeTokens, BundleBinding, BundleRecords, MemoryBundleRecords, answer,
};
use mintswarm_core::testing::project::{parts, repo_key};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, ProjectId};
use mintswarm_domain::project::{AppRole, Installation, ProjectRecord};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::fake_github::{FakeApp, FakeGitHub, FakeInstallation};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{
    Clock, GitHubRepoReads, RetryPolicy, SecretBytes, TokenClient, plane_installation_permissions,
};
use mintswarm_proto::runner::v1::{
    Credential, CredentialDenialReason, CredentialFence, CredentialRequest, CredentialTarget,
    FetchBinding, LocationRole, LocationTarget, MemoryStoreTarget, OpenPullRequestBinding,
    PushBinding, credential_request, credential_response, credential_target,
};
use mintswarm_rules::binding::digest;
use tempfile::TempDir;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

const PROJECT: &str = "widgets";
const CODE: &str = "acme/widgets";
const STORE: &str = "acme/memories";
const DEFINITIONS: &str = "acme/definitions";
const BEE: i64 = 4242;
const KEEPER: i64 = 4343;
const BEE_APP: u64 = 1;
const KEEPER_APP: u64 = 2;
const ATTEMPT: &str = "attempt-1";
const BRANCH: &str = "mintswarm/2331-workflows-grant";
const EXPIRES_AT: &str = "2099-01-15T09:00:00Z";
/// A commit id the hosted repository does not hold.
const UNKNOWN: &str = "fedcba9876543210fedcba9876543210fedcba98";

// ---------------------------------------------------------------------------------------------
// A capturing subscriber.

/// Every span and event, at every level: one line each, and each span's fields by its name.
#[derive(Clone, Default)]
struct Capture {
    lines: Arc<Mutex<Vec<String>>>,
    spans: Arc<Mutex<Vec<SpanFields>>>,
}

/// A span's name and the names of the fields it recorded.
type SpanFields = (String, Vec<String>);

impl Capture {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// The field names each span named `name` recorded, one list per span.
    fn span_fields(&self, name: &str) -> Vec<Vec<String>> {
        self.spans
            .lock()
            .unwrap()
            .iter()
            .filter(|(span, _)| span == name)
            .map(|(_, fields)| fields.clone())
            .collect()
    }
}

#[derive(Default)]
struct Line {
    text: String,
    names: Vec<String>,
}

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.text.push_str(&format!(" {}={value:?}", field.name()));
        self.names.push(field.name().to_owned());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.text.push_str(&format!(" {}={value}", field.name()));
        self.names.push(field.name().to_owned());
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut line = Line::default();
        span.record(&mut line);
        let name = span.metadata().name().to_owned();
        self.lines
            .lock()
            .unwrap()
            .push(format!("span {name}{}", line.text));
        let mut spans = self.spans.lock().unwrap();
        spans.push((name, line.names));
        Id::from_u64(spans.len() as u64)
    }

    fn record(&self, id: &Id, values: &Record<'_>) {
        let mut line = Line::default();
        values.record(&mut line);
        self.lines
            .lock()
            .unwrap()
            .push(format!("record{}", line.text));
        let index = usize::try_from(id.into_u64()).unwrap() - 1;
        if let Some((_, fields)) = self.spans.lock().unwrap().get_mut(index) {
            fields.extend(line.names);
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = Line::default();
        event.record(&mut line);
        self.lines.lock().unwrap().push(format!(
            "event {} {}{}",
            event.metadata().level(),
            event.metadata().target(),
            line.text
        ));
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// The capturing subscriber, installed as the global default before any test here logs.
fn capture() -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE.get_or_init(|| {
        let capture = Capture::default();
        tracing::subscriber::set_global_default(capture.clone())
            .expect("no other subscriber is installed in this test binary");
        capture
    })
}

// ---------------------------------------------------------------------------------------------
// The record, the Apps and the stores.

/// A throwaway 2048-bit RSA key pair in PEM, private then public, generated with `openssl` once
/// per test binary; the bee and the keeper sign with it.
fn key_pair() -> &'static (Vec<u8>, Vec<u8>) {
    static KEYS: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    KEYS.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("credential-binding")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let private = dir.join("private.pem");
        let public = dir.join("public.pem");
        let openssl = |args: &[&str]| {
            let status = Command::new("openssl")
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("openssl is needed on PATH to generate the test key");
            assert!(status.success(), "openssl {args:?}");
        };
        openssl(&["genrsa", "-out", private.to_str().unwrap(), "2048"]);
        openssl(&[
            "rsa",
            "-in",
            private.to_str().unwrap(),
            "-pubout",
            "-out",
            public.to_str().unwrap(),
        ]);
        let keys = (
            std::fs::read(&private).unwrap(),
            std::fs::read(&public).unwrap(),
        );
        let _ = std::fs::remove_dir_all(&dir);
        keys
    })
}

fn installation(id: i64, role: AppRole) -> Installation {
    Installation {
        host: Host::Github,
        id: InstallationId(id),
        account: Login("acme".to_owned()),
        role,
    }
}

/// The project: its code repository `acme/widgets`, its memory store `acme/memories` and its
/// definitions location on `acme/definitions`, all on the bee's installation, beside the
/// keeper's.
fn project() -> ProjectRecord {
    let mut parts = parts(PROJECT, &[(CODE, "main")], CODE);
    parts.installations = vec![
        installation(BEE, AppRole::Bee),
        installation(KEEPER, AppRole::Keeper),
    ];
    parts.repositories[0].installation_id = Some(InstallationId(BEE));
    parts.memories.repository = STORE.to_owned();
    parts.memories.installation_id = Some(InstallationId(BEE));
    parts.definitions.repository = DEFINITIONS.to_owned();
    parts.definitions.installation_id = Some(InstallationId(BEE));
    ProjectRecord::new(parts).unwrap()
}

fn project_id() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn one_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

fn app_client(base: &str, app_id: u64) -> TokenClient {
    TokenClient::with_app_key(
        base.to_owned(),
        app_id,
        SecretBytes::new(key_pair().0.clone()),
        Clock::system(),
        mintswarm_github::Sources::from_records([]),
    )
    .unwrap()
    .with_retry(one_attempt())
}

/// The bee's tokens, minted on the GitHub at `base`.
fn bee(base: &str) -> BeeTokens {
    BeeTokens::Ready(Box::new(app_client(base, BEE_APP)))
}

/// The keeper's token client on the GitHub at `base`, limited as the plane limits it.
fn keeper(base: &str) -> Arc<TokenClient> {
    Arc::new(app_client(base, KEEPER_APP).with_limit(plane_installation_permissions()))
}

/// Bundle records shared with the test, so it can count the lookups.
#[derive(Clone, Default)]
struct Records(Arc<MemoryBundleRecords>);

impl Records {
    fn put(&self, sha256: &str) {
        self.0.insert(&project_id(), sha256, ATTEMPT);
    }
}

impl BundleRecords for Records {
    type Error = Infallible;

    async fn put_by(
        &self,
        project: &ProjectId,
        sha256: &str,
        attempt: &str,
    ) -> Result<bool, Self::Error> {
        self.0.put_by(project, sha256, attempt).await
    }
}

/// Blobs in memory shared with the test, counting every read.
#[derive(Clone, Default)]
struct Blobs {
    blobs: Arc<MemoryBlobs>,
    reads: Arc<AtomicUsize>,
}

impl Blobs {
    async fn keep(&self, bytes: &[u8]) -> String {
        let sha256 = digest(bytes);
        self.blobs.put(&sha256, bytes).await.unwrap();
        sha256
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }
}

impl BlobStore for Blobs {
    type Error = Infallible;

    async fn put(&self, sha256: &str, bytes: &[u8]) -> Result<(), PutError<Self::Error>> {
        self.blobs.put(sha256, bytes).await
    }

    async fn get(&self, sha256: &str) -> Result<Option<Vec<u8>>, Self::Error> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.blobs.get(sha256).await
    }

    async fn contains(&self, sha256: &str) -> Result<bool, Self::Error> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.blobs.contains(sha256).await
    }
}

/// The push check over `records` and `blobs`, reading the hosted repository at `base` with
/// tokens `keeper` mints.
fn binding(keeper: Arc<TokenClient>, base: &str, records: &Records, blobs: &Blobs) -> Check {
    BundleBinding::new(keeper, base, records.clone(), blobs.clone()).with_retry(one_attempt())
}

type Check = BundleBinding<Records, Blobs>;

// ---------------------------------------------------------------------------------------------
// Requests and answers.

fn fence(attempt: &str) -> CredentialFence {
    CredentialFence {
        job_id: "job-1".to_owned(),
        attempt_id: attempt.to_owned(),
        lease_epoch: 3,
    }
}

fn code() -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::RepoKey(repo_key(CODE))),
    }
}

fn memory_store() -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::MemoryStore(MemoryStoreTarget {})),
    }
}

/// A location target whose role is the raw wire value `role`.
fn location(role: i32) -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::Location(LocationTarget { role })),
    }
}

/// The project's definitions location.
fn definitions() -> CredentialTarget {
    location(LocationRole::Definitions.into())
}

fn push(commit: &str, old_head: Option<&str>, sha256: &str) -> credential_request::Binding {
    credential_request::Binding::Push(PushBinding {
        branch: BRANCH.to_owned(),
        commit: commit.to_owned(),
        expected_remote_head: old_head.map(str::to_owned),
        changes_bundle_sha256: sha256.to_owned(),
        memory_change: None,
    })
}

fn request(
    target: CredentialTarget,
    fence: Option<CredentialFence>,
    binding: credential_request::Binding,
) -> CredentialRequest {
    CredentialRequest {
        request_id: "r1".to_owned(),
        target: Some(target),
        fence,
        binding: Some(binding),
    }
}

/// A fenced push of `commit` to the code repository.
fn fenced_push(commit: &str, old_head: Option<&str>, sha256: &str) -> CredentialRequest {
    fenced_push_to(code(), commit, old_head, sha256)
}

/// A fenced push of `commit` to `target`.
fn fenced_push_to(
    target: CredentialTarget,
    commit: &str,
    old_head: Option<&str>,
    sha256: &str,
) -> CredentialRequest {
    request(target, Some(fence(ATTEMPT)), push(commit, old_head, sha256))
}

fn granted(result: Option<credential_response::Result>) -> Credential {
    match result.expect("a result") {
        credential_response::Result::Credential(credential) => credential,
        credential_response::Result::Denied(denied) => panic!("refused: {denied:?}"),
    }
}

/// The reason and the detail of a refusal.
fn refused(result: Option<credential_response::Result>) -> (CredentialDenialReason, String) {
    match result.expect("a result") {
        credential_response::Result::Denied(denied) => (
            CredentialDenialReason::try_from(denied.reason).unwrap(),
            denied.detail,
        ),
        credential_response::Result::Credential(_) => panic!("granted, not refused"),
    }
}

fn permissions(pairs: &[&str]) -> Vec<String> {
    pairs.iter().map(|pair| (*pair).to_owned()).collect()
}

// ---------------------------------------------------------------------------------------------
// Git fixtures.

/// A work repository on `main`, with a fixed author and committer.
struct Git {
    dir: TempDir,
}

impl Git {
    fn new() -> Self {
        let git = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        git.run(&["init", "-q", "-b", "main", "."]);
        git
    }

    fn run(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(self.dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@localhost")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@localhost")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Writes each `(path, text)` and commits them, answering the commit.
    fn commit(&self, files: &[(&str, &str)], message: &str) -> String {
        for (path, text) in files {
            let path = self.dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        self.run(&["add", "-A"]);
        self.run(&["commit", "-q", "-m", message]);
        self.run(&["rev-parse", "HEAD"])
    }

    /// The bundle of `refs/heads/<branch>` at `commit`, less `base` when given, as the runner's
    /// `changes_bundle_sha256` writes it.
    fn bundle(&self, branch: &str, commit: &str, base: Option<&str>) -> Vec<u8> {
        let refname = format!("refs/heads/{branch}");
        self.run(&["update-ref", "--no-deref", &refname, commit]);
        let file = self.dir.path().join("changes.bundle");
        let file = file.to_str().unwrap();
        let exclude = base.map(|base| format!("^{base}"));
        let mut args = vec!["-c", "pack.threads=1", "bundle", "create", "--quiet", file];
        args.push(&refname);
        if let Some(exclude) = &exclude {
            args.push(exclude);
        }
        self.run(&args);
        std::fs::read(file).unwrap()
    }

    /// Pushes `commit` to `refs/heads/<branch>` of the bare repository `to`.
    fn push_to(&self, to: &Path, commit: &str, branch: &str) {
        let spec = format!("{commit}:refs/heads/{branch}");
        self.run(&["push", "-q", "-f", to.to_str().unwrap(), &spec]);
    }
}

/// The fake GitHub serving one repository, with the bee's and the keeper's Apps installed.
struct Fake {
    github: FakeGitHub,
    _dir: TempDir,
}

impl Fake {
    /// The fake serving the code repository `acme/widgets`.
    fn start() -> Self {
        Self::start_on(CODE)
    }

    /// The fake serving `repository`.
    fn start_on(repository: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let grant = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
                .collect()
        };
        let app = |app_id: u64, slug: &str, id: i64, permissions| FakeApp {
            app_id,
            client_id: format!("Iv23li{slug}"),
            slug: slug.to_owned(),
            public_key_pem: Some(key_pair().1.clone()),
            installation: Some(FakeInstallation {
                id: u64::try_from(id).unwrap(),
                permissions,
            }),
        };
        let github = FakeGitHub::builder(dir.path(), repository)
            .app(app(
                BEE_APP,
                "mintswarm-dev-bee",
                BEE,
                grant(&[
                    ("contents", "write"),
                    ("workflows", "write"),
                    ("pull_requests", "write"),
                    ("metadata", "read"),
                ]),
            ))
            .app(app(
                KEEPER_APP,
                "mintswarm-dev-keeper",
                KEEPER,
                grant(&[
                    ("contents", "write"),
                    ("issues", "write"),
                    ("pull_requests", "write"),
                    ("metadata", "read"),
                ]),
            ))
            .start()
            .unwrap();
        Self { github, _dir: dir }
    }

    fn base(&self) -> String {
        self.github.api_base()
    }
}

/// A base on the fake GitHub's `main` with a workflow, and a job commit on it writing `files`.
struct Change {
    fake: Fake,
    git: Git,
    base: String,
    commit: String,
}

fn change(files: &[(&str, &str)]) -> Change {
    change_on(CODE, files)
}

/// [`change`] on a fake GitHub serving `repository`.
fn change_on(repository: &str, files: &[(&str, &str)]) -> Change {
    let fake = Fake::start_on(repository);
    let git = Git::new();
    let base = git.commit(
        &[
            ("README.md", "one\n"),
            (".github/workflows/ci.yml", "on: push\n"),
        ],
        "base",
    );
    git.push_to(&fake.github.git_dir(), &base, "main");
    git.run(&["checkout", "-q", "-b", "job"]);
    let commit = git.commit(files, "change");
    Change {
        fake,
        git,
        base,
        commit,
    }
}

/// A job branch at its old head on the fake GitHub, rebased onto a work branch whose new commit
/// writes `upstream`: the new commit, the old head and the new base, all three on the fake.
struct Rebase {
    fake: Fake,
    git: Git,
    old_head: String,
    new_base: String,
    commit: String,
}

fn rebase(upstream: &[(&str, &str)]) -> Rebase {
    let fake = Fake::start();
    let git = Git::new();
    git.commit(
        &[
            ("README.md", "one\n"),
            (".github/workflows/ci.yml", "on: push\n"),
        ],
        "base",
    );
    git.run(&["checkout", "-q", "-b", "job"]);
    let old_head = git.commit(&[("feature.txt", "feature\n")], "feature");
    git.push_to(&fake.github.git_dir(), &old_head, BRANCH);
    git.run(&["checkout", "-q", "main"]);
    let new_base = git.commit(upstream, "upstream");
    git.push_to(&fake.github.git_dir(), &new_base, "main");
    git.run(&["checkout", "-q", "job"]);
    git.run(&["rebase", "-q", "main"]);
    let commit = git.run(&["rev-parse", "HEAD"]);
    assert_ne!(commit, old_head);
    Rebase {
        fake,
        git,
        old_head,
        new_base,
        commit,
    }
}

// ---------------------------------------------------------------------------------------------
// The bound push.

/// A case of an unbound push: its name, how the records are filled for the bundle's sha256,
/// whether the blobs keep the bundle, the bundle, and the commit the push names.
type Unbound<'a> = (&'a str, fn(&Records, &str), bool, &'a [u8], &'a str);

#[tokio::test]
async fn a_fenced_push_without_its_bound_bundle_is_refused_not_bound() {
    capture();
    let change = change(&[("README.md", "two\n")]);
    let base = change.fake.base();
    let bytes = change
        .git
        .bundle(BRANCH, &change.commit, Some(&change.base));
    let other_branch = change
        .git
        .bundle("mintswarm/other", &change.commit, Some(&change.base));
    let tokens = bee(&base);

    // Each case: the records, the blobs, and the commit the push names.
    let cases: [Unbound<'_>; 6] = [
        ("no record", |_, _| {}, true, &bytes, &change.commit),
        (
            "another project's record",
            |records, sha| {
                records
                    .0
                    .insert(&ProjectId("other".to_owned()), sha, ATTEMPT);
            },
            true,
            &bytes,
            &change.commit,
        ),
        (
            "another attempt's record",
            |records, sha| records.0.insert(&project_id(), sha, "attempt-2"),
            true,
            &bytes,
            &change.commit,
        ),
        (
            "a record without bytes",
            |records, sha| records.put(sha),
            false,
            &bytes,
            &change.commit,
        ),
        (
            "a bundle of another branch",
            |records, sha| records.put(sha),
            true,
            &other_branch,
            &change.commit,
        ),
        (
            "a bundle of another commit",
            |records, sha| records.put(sha),
            true,
            &bytes,
            &change.base,
        ),
    ];
    for (case, record, keep, bundle, commit) in cases {
        let records = Records::default();
        let blobs = Blobs::default();
        let sha256 = digest(bundle);
        record(&records, &sha256);
        if keep {
            blobs.keep(bundle).await;
        }
        let check = binding(keeper(&base), &base, &records, &blobs);
        let response = answer(
            &project(),
            &fenced_push(commit, None, &sha256),
            &tokens,
            &check,
        )
        .await;
        let (reason, _) = refused(response.result);
        assert_eq!(reason, CredentialDenialReason::NotBound, "{case}");
    }
    assert_eq!(change.fake.github.minted(), 0, "neither App minted a token");
}

#[tokio::test]
async fn a_malformed_bundle_is_refused_not_bound() {
    capture();
    let fake = Fake::start();
    let base = fake.base();
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs.keep(b"# v2 git bundle\nnot a bundle at all").await;
    records.put(&sha256);
    let check = binding(keeper(&base), &base, &records, &blobs);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let response = answer(
        &project(),
        &fenced_push(commit, None, &sha256),
        &bee(&base),
        &check,
    )
    .await;
    assert_eq!(refused(response.result).0, CredentialDenialReason::NotBound);
    assert_eq!(fake.github.minted(), 0);
}

#[tokio::test]
async fn a_bundle_changing_workflows_from_its_base_gets_workflows_write() {
    capture();
    let change = change(&[(".github/workflows/ci.yml", "on: pull_request\n")]);
    let base = change.fake.base();
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs
        .keep(
            &change
                .git
                .bundle(BRANCH, &change.commit, Some(&change.base)),
        )
        .await;
    records.put(&sha256);
    let check = binding(keeper(&base), &base, &records, &blobs);
    let response = answer(
        &project(),
        &fenced_push(&change.commit, None, &sha256),
        &bee(&base),
        &check,
    )
    .await;
    let credential = granted(response.result);
    assert_eq!(
        credential.permissions,
        permissions(&["contents: write", "workflows: write"])
    );
    // The keeper's read token and the bee's push token.
    assert_eq!(change.fake.github.minted(), 2);
}

#[tokio::test]
async fn a_bundle_leaving_workflows_as_its_base_gets_contents_write_only() {
    capture();
    let change = change(&[("README.md", "two\n"), ("docs/guide.md", "guide\n")]);
    let base = change.fake.base();
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs
        .keep(
            &change
                .git
                .bundle(BRANCH, &change.commit, Some(&change.base)),
        )
        .await;
    records.put(&sha256);
    let check = binding(keeper(&base), &base, &records, &blobs);
    let response = answer(
        &project(),
        &fenced_push(&change.commit, None, &sha256),
        &bee(&base),
        &check,
    )
    .await;
    let credential = granted(response.result);
    assert_eq!(credential.permissions, permissions(&["contents: write"]));
}

/// The answer to a fenced push of the rebased commit, leased at the old head.
async fn leased(rebase: &Rebase) -> Credential {
    let base = rebase.fake.base();
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs
        .keep(
            &rebase
                .git
                .bundle(BRANCH, &rebase.commit, Some(&rebase.new_base)),
        )
        .await;
    records.put(&sha256);
    let check = binding(keeper(&base), &base, &records, &blobs);
    let response = answer(
        &project(),
        &fenced_push(&rebase.commit, Some(&rebase.old_head), &sha256),
        &bee(&base),
        &check,
    )
    .await;
    granted(response.result)
}

#[tokio::test]
async fn a_rebase_onto_a_workflow_change_gets_workflows_write_with_a_lease() {
    capture();
    let rebase = rebase(&[(".github/workflows/ci.yml", "on: pull_request\n")]);
    assert_eq!(
        leased(&rebase).await.permissions,
        permissions(&["contents: write", "workflows: write"])
    );
}

#[tokio::test]
async fn a_lease_whose_old_head_has_the_same_workflows_gets_contents_write_only() {
    capture();
    let rebase = rebase(&[("docs/guide.md", "guide\n")]);
    assert_eq!(
        leased(&rebase).await.permissions,
        permissions(&["contents: write"])
    );
}

#[tokio::test]
async fn an_unreadable_old_head_is_refused_not_bound() {
    capture();
    let change = change(&[("README.md", "two\n")]);
    let base = change.fake.base();
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs
        .keep(
            &change
                .git
                .bundle(BRANCH, &change.commit, Some(&change.base)),
        )
        .await;
    records.put(&sha256);
    let check = binding(keeper(&base), &base, &records, &blobs);
    let response = answer(
        &project(),
        &fenced_push(&change.commit, Some(UNKNOWN), &sha256),
        &bee(&base),
        &check,
    )
    .await;
    assert_eq!(refused(response.result).0, CredentialDenialReason::NotBound);
    assert_eq!(change.fake.github.minted(), 1, "only the keeper minted");
}

// ---------------------------------------------------------------------------------------------
// The keeper's token, on a scripted GitHub.

const BEE_SECRET: &str = "ghs_B33Secret0123456789abcdefNeverLogged";
const KEEPER_SECRET: &str = "ghs_K33perSecret0123456789abcdefNeverLogged";

/// Scripts an access_tokens reply for `token` on `repository`, granting `granted`.
fn script_token(github: &Responder, token: &str, repository: &str, granted: &str) {
    github.reply(
        201,
        format!(
            r#"{{"token": "{token}", "expires_at": "{EXPIRES_AT}",
                "repositories": [{{"full_name": "{repository}"}}],
                "permissions": {granted}}}"#
        ),
    );
}

/// Scripts the keeper's installation lookup and its read token's mint.
fn script_keeper(github: &Responder) {
    script_keeper_on(github, CODE);
}

/// [`script_keeper`] for `repository`.
fn script_keeper_on(github: &Responder, repository: &str) {
    github.reply(200, format!(r#"{{"id": {KEEPER}}}"#));
    script_token(
        github,
        KEEPER_SECRET,
        repository,
        r#"{"contents": "read", "metadata": "read"}"#,
    );
}

/// A fenced push of a whole-history bundle, which has no prerequisites, leased at [`UNKNOWN`]:
/// the old head is the only object read. Its records and blobs hold the bundle, and the tree of
/// its commit comes last.
async fn leased_without_prerequisites() -> (CredentialRequest, Records, Blobs, String) {
    leased_without_prerequisites_to(code()).await
}

/// [`leased_without_prerequisites`], pushed to `target`.
async fn leased_without_prerequisites_to(
    target: CredentialTarget,
) -> (CredentialRequest, Records, Blobs, String) {
    let git = Git::new();
    let commit = git.commit(&[("README.md", "one\n")], "first");
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs.keep(&git.bundle(BRANCH, &commit, None)).await;
    records.put(&sha256);
    let tree = git.run(&["rev-parse", "HEAD^{tree}"]);
    let request = fenced_push_to(target, &commit, Some(UNKNOWN), &sha256);
    (request, records, blobs, tree)
}

/// The `git/commits` reply for the old head [`UNKNOWN`] on `tree`.
fn old_head_reply(tree: &str) -> String {
    serde_json::json!({ "sha": UNKNOWN, "tree": { "sha": tree }, "parents": [] }).to_string()
}

#[tokio::test]
async fn the_old_head_is_read_with_a_keeper_token_for_the_target_only() {
    capture();
    assert_eq!(
        GitHubRepoReads::permissions().outside(&plane_installation_permissions()),
        None
    );
    let (request, records, blobs, tree) = leased_without_prerequisites().await;
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    script_keeper(&keeper_github);
    keeper_github.reply(200, old_head_reply(&tree));
    script_token(&bee_github, BEE_SECRET, CODE, r#"{"contents": "write"}"#);
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let response = answer(&project(), &request, &bee(&bee_github.base), &check).await;
    let credential = granted(response.result);
    assert_eq!(credential.permissions, permissions(&["contents: write"]));

    let asked = keeper_github.requests();
    let sent: Vec<String> = asked
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        sent,
        [
            "GET /repos/acme/widgets/installation".to_owned(),
            format!("POST /app/installations/{KEEPER}/access_tokens"),
            format!("GET /repos/acme/widgets/git/commits/{UNKNOWN}"),
        ]
    );
    let body: serde_json::Value = serde_json::from_str(&asked[1].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "repositories": ["widgets"],
            "permissions": {"contents": "read", "metadata": "read"},
        })
    );
    assert_eq!(
        asked[2].header("authorization"),
        Some(format!("Bearer {KEEPER_SECRET}").as_str())
    );
    let minted = bee_github.requests();
    assert_eq!(minted.len(), 1);
    let body: serde_json::Value = serde_json::from_str(&minted[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repositories": ["widgets"], "permissions": {"contents": "write"}})
    );
}

#[tokio::test]
async fn no_bee_or_keeper_token_reaches_a_log_a_span_or_a_denial() {
    let capture = capture();
    let mut details = Vec::new();

    // A granted bound push.
    let (request, records, blobs, tree) = leased_without_prerequisites().await;
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    script_keeper(&keeper_github);
    keeper_github.reply(200, old_head_reply(&tree));
    script_token(&bee_github, BEE_SECRET, CODE, r#"{"contents": "write"}"#);
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let response = answer(&project(), &request, &bee(&bee_github.base), &check).await;
    assert_eq!(
        granted(response.result).token.unwrap().value,
        BEE_SECRET,
        "the bee's token is the credential, and only there"
    );

    // An old head the scripted GitHub does not hold.
    let (request, records, blobs, _) = leased_without_prerequisites().await;
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    script_keeper(&keeper_github);
    keeper_github.reply(404, r#"{"message": "Not Found"}"#);
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let response = answer(&project(), &request, &bee(&bee_github.base), &check).await;
    let (reason, detail) = refused(response.result);
    assert_eq!(reason, CredentialDenialReason::NotBound);
    details.push(detail);
    assert!(bee_github.requests().is_empty());

    // A keeper mint GitHub refuses.
    let (request, records, blobs, _) = leased_without_prerequisites().await;
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    keeper_github.reply(200, format!(r#"{{"id": {KEEPER}}}"#));
    keeper_github.reply(422, r#"{"message": "Validation Failed"}"#);
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let response = answer(&project(), &request, &bee(&bee_github.base), &check).await;
    let (reason, detail) = refused(response.result);
    assert_eq!(reason, CredentialDenialReason::NotBound);
    details.push(detail);
    assert!(bee_github.requests().is_empty());

    for text in capture.lines().iter().chain(&details) {
        for secret in [BEE_SECRET, KEEPER_SECRET] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(!text.contains("NeverLogged"), "{text}");
    }
}

// ---------------------------------------------------------------------------------------------
// A push to a location.

/// How a case fills the records for a bundle's sha256.
type Fill = fn(&Records, &str);

#[tokio::test]
async fn a_fenced_push_to_a_location_without_its_bound_bundle_is_refused_not_bound() {
    capture();
    let change = change_on(DEFINITIONS, &[("README.md", "two\n")]);
    let base = change.fake.base();
    let bytes = change
        .git
        .bundle(BRANCH, &change.commit, Some(&change.base));
    let tokens = bee(&base);
    let cases: [(&str, Fill); 2] = [
        ("no record", |_, _| {}),
        ("another attempt's record", |records, sha| {
            records.0.insert(&project_id(), sha, "attempt-2");
        }),
    ];
    for (case, record) in cases {
        let records = Records::default();
        let blobs = Blobs::default();
        let sha256 = blobs.keep(&bytes).await;
        record(&records, &sha256);
        let check = binding(keeper(&base), &base, &records, &blobs);
        let response = answer(
            &project(),
            &fenced_push_to(definitions(), &change.commit, None, &sha256),
            &tokens,
            &check,
        )
        .await;
        let (reason, _) = refused(response.result);
        assert_eq!(reason, CredentialDenialReason::NotBound, "{case}");
    }
    assert_eq!(change.fake.github.minted(), 0, "neither App minted a token");
}

/// The answer to a fenced push to the definitions location, on a fake GitHub serving it, of a
/// job commit writing `files` over a base with a workflow; and the fake.
async fn location_push(files: &[(&str, &str)]) -> (Credential, Change) {
    let change = change_on(DEFINITIONS, files);
    let base = change.fake.base();
    let records = Records::default();
    let blobs = Blobs::default();
    let sha256 = blobs
        .keep(
            &change
                .git
                .bundle(BRANCH, &change.commit, Some(&change.base)),
        )
        .await;
    records.put(&sha256);
    let check = binding(keeper(&base), &base, &records, &blobs);
    let response = answer(
        &project(),
        &fenced_push_to(definitions(), &change.commit, None, &sha256),
        &bee(&base),
        &check,
    )
    .await;
    (granted(response.result), change)
}

#[tokio::test]
async fn a_location_push_changing_workflows_gets_workflows_write() {
    capture();
    let (credential, change) =
        location_push(&[(".github/workflows/ci.yml", "on: pull_request\n")]).await;
    assert_eq!(
        credential.permissions,
        permissions(&["contents: write", "workflows: write"])
    );
    // The keeper's read token and the bee's push token.
    assert_eq!(change.fake.github.minted(), 2);
}

#[tokio::test]
async fn a_location_push_leaving_workflows_gets_contents_write_only() {
    capture();
    let (credential, _change) =
        location_push(&[("README.md", "two\n"), ("docs/guide.md", "guide\n")]).await;
    assert_eq!(credential.permissions, permissions(&["contents: write"]));
}

#[tokio::test]
async fn the_old_head_of_a_location_is_read_with_a_keeper_token_for_the_location_only() {
    capture();
    let (request, records, blobs, tree) = leased_without_prerequisites_to(definitions()).await;
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    script_keeper_on(&keeper_github, DEFINITIONS);
    keeper_github.reply(200, old_head_reply(&tree));
    script_token(
        &bee_github,
        BEE_SECRET,
        DEFINITIONS,
        r#"{"contents": "write"}"#,
    );
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let response = answer(&project(), &request, &bee(&bee_github.base), &check).await;
    let credential = granted(response.result);
    assert_eq!(credential.permissions, permissions(&["contents: write"]));

    let asked = keeper_github.requests();
    let sent: Vec<String> = asked
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        sent,
        [
            "GET /repos/acme/definitions/installation".to_owned(),
            format!("POST /app/installations/{KEEPER}/access_tokens"),
            format!("GET /repos/acme/definitions/git/commits/{UNKNOWN}"),
        ]
    );
    let body: serde_json::Value = serde_json::from_str(&asked[1].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "repositories": ["definitions"],
            "permissions": {"contents": "read", "metadata": "read"},
        })
    );
    let minted = bee_github.requests();
    assert_eq!(minted.len(), 1);
    assert_eq!(
        minted[0].path,
        format!("/app/installations/{BEE}/access_tokens")
    );
    let body: serde_json::Value = serde_json::from_str(&minted[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repositories": ["definitions"], "permissions": {"contents": "write"}})
    );
}

#[tokio::test]
async fn a_location_naming_no_role_is_refused_unknown_target() {
    capture();
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    let records = Records::default();
    let blobs = Blobs::default();
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let tokens = bee(&bee_github.base);
    for role in [0, 9] {
        let response = answer(
            &project(),
            &request(
                location(role),
                Some(fence(ATTEMPT)),
                credential_request::Binding::Fetch(FetchBinding {}),
            ),
            &tokens,
            &check,
        )
        .await;
        let (reason, _) = refused(response.result);
        assert_eq!(reason, CredentialDenialReason::UnknownTarget, "{role}");
    }
    assert!(keeper_github.requests().is_empty());
    assert!(bee_github.requests().is_empty());
}

// ---------------------------------------------------------------------------------------------
// The requests the push check never sees.

#[tokio::test]
async fn an_unfenced_or_memory_store_push_reads_no_bundle_and_never_gets_workflows() {
    capture();
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    let records = Records::default();
    let blobs = Blobs::default();
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let tokens = bee(&bee_github.base);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let cases = [
        ("unfenced", code(), None, CODE, "widgets"),
        (
            "memory store",
            memory_store(),
            Some(fence(ATTEMPT)),
            STORE,
            "memories",
        ),
    ];
    for (index, (case, target, fence, repository, name)) in cases.into_iter().enumerate() {
        let token = format!("ghs_Push{index}Value0123456789abcdef");
        script_token(&bee_github, &token, repository, r#"{"contents": "write"}"#);
        let binding = push(commit, Some(UNKNOWN), &"ab".repeat(32));
        let response = answer(
            &project(),
            &request(target, fence, binding),
            &tokens,
            &check,
        )
        .await;
        let credential = granted(response.result);
        assert_eq!(
            credential.permissions,
            permissions(&["contents: write"]),
            "{case}"
        );
        let asked = bee_github.requests();
        let body: serde_json::Value = serde_json::from_str(&asked[index].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"repositories": [name], "permissions": {"contents": "write"}}),
            "{case}"
        );
    }
    assert_eq!(records.0.lookups(), 0);
    assert_eq!(blobs.reads(), 0);
    assert!(keeper_github.requests().is_empty());
}

#[tokio::test]
async fn fenced_fetch_and_open_pull_request_are_minted_as_before_and_the_span_holds_three_fields() {
    let capture = capture();
    let keeper_github = Responder::start().await;
    let bee_github = Responder::start().await;
    let records = Records::default();
    let blobs = Blobs::default();
    let check = binding(
        keeper(&keeper_github.base),
        &keeper_github.base,
        &records,
        &blobs,
    );
    let tokens = bee(&bee_github.base);
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let cases = [
        (
            "fetch",
            credential_request::Binding::Fetch(FetchBinding {}),
            ("contents", "read"),
        ),
        (
            "open pull request",
            credential_request::Binding::OpenPullRequest(OpenPullRequestBinding {
                head_branch: BRANCH.to_owned(),
                base_branch: "main".to_owned(),
                head_commit: commit.to_owned(),
            }),
            ("pull_requests", "write"),
        ),
    ];
    for (index, (case, binding, (permission, level))) in cases.into_iter().enumerate() {
        let token = format!("ghs_Other{index}Value0123456789abcdef");
        let granted_set = format!(r#"{{"{permission}": "{level}"}}"#);
        script_token(&bee_github, &token, CODE, &granted_set);
        let response = answer(
            &project(),
            &request(code(), Some(fence(ATTEMPT)), binding),
            &tokens,
            &check,
        )
        .await;
        let credential = granted(response.result);
        assert_eq!(
            credential.permissions,
            permissions(&[&format!("{permission}: {level}")]),
            "{case}"
        );
        let asked = bee_github.requests();
        let body: serde_json::Value = serde_json::from_str(&asked[index].body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"repositories": ["widgets"], "permissions": {permission: level}}),
            "{case}"
        );
    }
    assert_eq!(records.0.lookups(), 0);
    assert_eq!(blobs.reads(), 0);
    assert!(keeper_github.requests().is_empty());

    // A bound push whose whole-history bundle has no prerequisites and no lease: nothing to
    // compare with, so the keeper mints nothing and GitHub is read for nothing. The keeper's
    // GitHub has no reply scripted, so a mint would fail and refuse the push.
    let git = Git::new();
    let pushed = git.commit(&[("README.md", "one\n")], "first");
    let sha256 = blobs.keep(&git.bundle(BRANCH, &pushed, None)).await;
    records.put(&sha256);
    script_token(&bee_github, BEE_SECRET, CODE, r#"{"contents": "write"}"#);
    let response = answer(
        &project(),
        &fenced_push(&pushed, None, &sha256),
        &tokens,
        &check,
    )
    .await;
    assert_eq!(
        granted(response.result).permissions,
        permissions(&["contents: write"])
    );
    assert_eq!(records.0.lookups(), 1);
    assert!(keeper_github.requests().is_empty());

    // Other tests' credential spans may still be open, their outcome not yet recorded.
    let spans = capture.span_fields("credential");
    for fields in &spans {
        let mut fields = fields.clone();
        fields.sort();
        assert!(
            fields == ["intention", "outcome", "target"] || fields == ["intention", "target"],
            "{fields:?}"
        );
    }
    let complete = spans.iter().filter(|fields| fields.len() == 3).count();
    assert!(complete >= 3, "{spans:?}");
}
