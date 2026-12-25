//! The changes bundle reader over bundles `git` builds as `changes_bundle_sha256` builds them:
//! its header, whether `.github/workflows/` differs, merges, thin trees read from an object
//! source, and every fault an error, never an answer of no difference.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeSet;
use std::fs;
use std::future::{Future, ready};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Command;
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use mintswarm_domain::bundle::{
    BundleError, ChangesBundle, Limit, ObjectId, ObjectSource, PathPrefix,
};
use mintswarm_domain::hosting::RepoReadError;
use sha1::{Digest as _, Sha1};
use tempfile::TempDir;

/// A work repository and a bare `origin` holding what the scenario says is on the host.
struct Repo {
    dir: TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir(repo.path("home")).unwrap();
        fs::write(repo.path("gitconfig"), "").unwrap();
        repo.run(&repo.path(""), &["init", "-q", "-b", "master", "work"]);
        repo.run(&repo.path(""), &["init", "-q", "--bare", "origin"]);
        repo
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn run_bytes(&self, at: &Path, args: &[&str]) -> Vec<u8> {
        let output = Command::new("git")
            .current_dir(at)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.path("gitconfig"))
            .env("HOME", self.path("home"))
            .env("GIT_AUTHOR_DATE", "2026-12-24T10:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-12-24T10:00:00Z")
            .args(["-c", "user.name=bee", "-c", "user.email=bee@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    fn run(&self, at: &Path, args: &[&str]) -> String {
        String::from_utf8(self.run_bytes(at, args))
            .unwrap()
            .trim_end()
            .to_owned()
    }

    /// Runs git in the work repository.
    fn git(&self, args: &[&str]) -> String {
        self.run(&self.path("work"), args)
    }

    fn id(&self, rev: &str) -> ObjectId {
        ObjectId::from_hex(&self.git(&["rev-parse", rev])).unwrap()
    }

    /// Writes each file, removes each `None`, and commits everything as `message`.
    fn commit(&self, files: &[(&str, Option<&str>)], message: &str) -> String {
        for (name, text) in files {
            let path = self.path("work").join(name);
            match text {
                Some(text) => {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(&path, text).unwrap();
                }
                None => fs::remove_file(&path).unwrap(),
            }
        }
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Puts `commit` on the host, as `refs/heads/<name>` of `origin`.
    fn host(&self, commit: &str, name: &str) {
        let origin = self.path("origin");
        let refspec = format!("{commit}:refs/heads/{name}");
        self.git(&["push", "-q", origin.to_str().unwrap(), &refspec]);
    }

    /// The bundle of `commit` less `base`, made as `changes_bundle_sha256` makes it.
    fn bundle(&self, base: &str, commit: &str) -> Vec<u8> {
        self.bundle_of(&[&format!("^{base}")], commit)
    }

    fn bundle_of(&self, less: &[&str], commit: &str) -> Vec<u8> {
        let file = self.path("changes.bundle");
        self.git(&["update-ref", "--no-deref", "refs/heads/job", commit]);
        let mut args = vec![
            "-c",
            "pack.threads=1",
            "bundle",
            "create",
            "--quiet",
            file.to_str().unwrap(),
            "refs/heads/job",
        ];
        args.extend(less);
        self.git(&args);
        self.git(&["update-ref", "-d", "refs/heads/job"]);
        fs::read(file).unwrap()
    }

    /// An object source over `origin` alone.
    fn source(&self) -> Origin<'_> {
        Origin {
            repo: self,
            calls: Mutex::new(Vec::new()),
        }
    }
}

/// The object source the host gives: `origin`'s commits and trees, every call logged.
struct Origin<'a> {
    repo: &'a Repo,
    calls: Mutex<Vec<String>>,
}

impl Origin<'_> {
    /// The type of `id` in `origin`, or `None` when it holds no such object.
    fn kind(&self, id: &ObjectId) -> Option<String> {
        let output = Command::new("git")
            .current_dir(self.repo.path("origin"))
            .args(["cat-file", "-t", &id.to_string()])
            .output()
            .unwrap();
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).unwrap().trim().to_owned())
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl ObjectSource for Origin<'_> {
    fn commit_tree(
        &self,
        commit: &ObjectId,
    ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send {
        self.calls
            .lock()
            .unwrap()
            .push(format!("commit_tree({commit})"));
        let tree = (self.kind(commit).as_deref() == Some("commit")).then(|| {
            let origin = self.repo.path("origin");
            let text = self
                .repo
                .run(&origin, &["rev-parse", &format!("{commit}^{{tree}}")]);
            ObjectId::from_hex(&text).unwrap()
        });
        ready(Ok(tree))
    }

    fn tree(
        &self,
        tree: &ObjectId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        self.calls.lock().unwrap().push(format!("tree({tree})"));
        let body = (self.kind(tree).as_deref() == Some("tree")).then(|| {
            let origin = self.repo.path("origin");
            self.repo
                .run_bytes(&origin, &["cat-file", "tree", &tree.to_string()])
        });
        ready(Ok(body))
    }
}

/// A source that knows nothing.
struct Nothing;

impl ObjectSource for Nothing {
    fn commit_tree(
        &self,
        _: &ObjectId,
    ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send {
        ready(Ok(None))
    }

    fn tree(
        &self,
        _: &ObjectId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        ready(Ok(None))
    }
}

/// A source that gives `origin`'s commits and the wrong bytes for every tree.
struct WrongTrees<'a>(Origin<'a>);

impl ObjectSource for WrongTrees<'_> {
    fn commit_tree(
        &self,
        commit: &ObjectId,
    ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send {
        self.0.commit_tree(commit)
    }

    fn tree(
        &self,
        _: &ObjectId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let mut body = b"100644 a\0".to_vec();
        body.extend([0; 20]);
        ready(Ok(Some(body)))
    }
}

/// A source whose reads all fail.
struct Failing;

impl ObjectSource for Failing {
    fn commit_tree(
        &self,
        _: &ObjectId,
    ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send {
        ready(Err(RepoReadError::Inaccessible))
    }

    fn tree(
        &self,
        _: &ObjectId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        ready(Err(RepoReadError::Inaccessible))
    }
}

fn poll_once<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    match pin!(future).poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the source's futures are ready"),
    }
}

fn workflows() -> PathPrefix {
    PathPrefix::parse(".github/workflows/").unwrap()
}

/// Whether `.github/workflows/` differs between the bundle's commit and `other`.
fn differs(
    bundle: &mut ChangesBundle,
    other: ObjectId,
    source: &impl ObjectSource,
) -> Result<bool, BundleError> {
    poll_once(bundle.prefix_differs(&other, &workflows(), source))
}

/// `count` numbered lines.
fn lines(count: usize, tag: &str) -> String {
    (0..count)
        .map(|n| format!("line {n} of a long file {tag}\n"))
        .collect()
}

/// The base every workflows case starts from, on the host.
fn workflows_base(repo: &Repo) -> String {
    let ci = lines(3000, "ci");
    let big = lines(3000, "big");
    let base = repo.commit(
        &[
            (".github/workflows/ci.yml", Some(&ci)),
            (".github/dependabot.yml", Some("version: 2\n")),
            ("ci/x.yml", Some("x: 1\n")),
            ("src/main.rs", Some("fn main() {}\n")),
            ("big.txt", Some(&big)),
        ],
        "base",
    );
    repo.host(&base, "master");
    base
}

/// Whether `.github/workflows/` differs between the base and a commit on it that `change`
/// makes; `premise` names a base blob the bundle must leave out as a thin base.
fn workflows_case(change: impl FnOnce(&Repo), premise: Option<&str>) -> bool {
    let repo = Repo::new();
    let base = workflows_base(&repo);
    change(&repo);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let mut bundle = ChangesBundle::read(&repo.bundle(&base, &head)).unwrap();
    if let Some(path) = premise {
        let blob = repo.id(&format!("{base}:{path}"));
        assert!(bundle.thin_bases().contains(&blob), "{path} is a thin base");
    }
    let source = repo.source();
    differs(&mut bundle, repo.id(&base), &source).unwrap()
}

fn edit(files: &'static [(&'static str, Option<&'static str>)]) -> impl FnOnce(&Repo) {
    move |repo| {
        repo.commit(files, "edit");
    }
}

fn git_step(args: &'static [&'static str]) -> impl FnOnce(&Repo) {
    move |repo| {
        repo.git(args);
        repo.git(&["commit", "-q", "-m", "step"]);
    }
}

#[test]
fn a_bundle_gives_its_prerequisites_ref_and_commit() {
    let repo = Repo::new();
    let base = workflows_base(&repo);
    let head = repo.commit(&[("src/main.rs", Some("fn main() { run() }\n"))], "head");
    let bytes = repo.bundle(&base, &head);
    let bundle = ChangesBundle::read(&bytes).unwrap();
    assert_eq!(bundle.prerequisites(), [repo.id(&base)]);
    fs::write(repo.path("check.bundle"), &bytes).unwrap();
    let heads = repo.git(&[
        "bundle",
        "list-heads",
        repo.path("check.bundle").to_str().unwrap(),
    ]);
    assert_eq!(heads, format!("{head} refs/heads/job"));
    assert_eq!(bundle.ref_name(), "refs/heads/job");
    assert_eq!(bundle.commit(), repo.id(&head));
}

#[test]
fn a_merge_bundle_lists_every_prerequisite() {
    let repo = Repo::new();
    let base = workflows_base(&repo);
    let work = repo.commit(&[("docs/readme.md", Some("read me\n"))], "work");
    repo.git(&["checkout", "-q", "-b", "jobline", &base]);
    let old_head = repo.commit(&[("src/main.rs", Some("fn main() { a() }\n"))], "job");
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", &work]);
    let merge = repo.git(&["rev-parse", "HEAD"]);
    let bundle = ChangesBundle::read(&repo.bundle(&old_head, &merge)).unwrap();
    let boundary: BTreeSet<ObjectId> = repo
        .git(&["rev-list", "--boundary", &merge, &format!("^{old_head}")])
        .lines()
        .filter_map(|line| line.strip_prefix('-'))
        .map(|id| ObjectId::from_hex(id).unwrap())
        .collect();
    assert_eq!(boundary.len(), 2, "the old head and the base");
    let prerequisites: BTreeSet<ObjectId> = bundle.prerequisites().iter().copied().collect();
    assert_eq!(prerequisites, boundary);
    assert_eq!(bundle.commit(), repo.id(&merge));
}

#[test]
fn adding_a_workflow_differs() {
    let new = edit(&[(".github/workflows/new.yml", Some("on: push\n"))]);
    assert!(workflows_case(new, None));
}

#[test]
fn changing_a_long_workflow_differs() {
    let change = |repo: &Repo| {
        let mut ci = lines(3000, "ci");
        ci.push_str("one more line\n");
        repo.commit(&[(".github/workflows/ci.yml", Some(&ci))], "edit");
    };
    assert!(workflows_case(change, Some(".github/workflows/ci.yml")));
}

#[test]
fn deleting_a_workflow_differs() {
    assert!(workflows_case(
        edit(&[(".github/workflows/ci.yml", None)]),
        None
    ));
}

#[test]
fn renaming_a_workflow_out_differs() {
    let rename = git_step(&["mv", ".github/workflows/ci.yml", "ci/ci.yml"]);
    assert!(workflows_case(rename, None));
}

#[test]
fn renaming_a_file_into_workflows_differs() {
    let rename = git_step(&["mv", "ci/x.yml", ".github/workflows/x.yml"]);
    assert!(workflows_case(rename, None));
}

#[test]
fn a_workflow_mode_change_differs() {
    let chmod = |repo: &Repo| {
        let path = repo.path("work").join(".github/workflows/ci.yml");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        repo.git(&["update-index", "--chmod=+x", ".github/workflows/ci.yml"]);
        repo.git(&["commit", "-q", "-m", "chmod"]);
    };
    assert!(workflows_case(chmod, None));
}

#[test]
fn changing_other_paths_does_not_differ() {
    let source = edit(&[("src/main.rs", Some("fn main() { b() }\n"))]);
    assert!(!workflows_case(source, None));
    let dependabot = edit(&[(".github/dependabot.yml", Some("version: 3\n"))]);
    assert!(!workflows_case(dependabot, None));
}

#[test]
fn a_thin_blob_outside_the_prefix_is_never_read() {
    let repo = Repo::new();
    let base = workflows_base(&repo);
    let mut big = lines(3000, "big");
    big.push_str("one more line\n");
    let head = repo.commit(&[("big.txt", Some(&big))], "edit");
    let mut bundle = ChangesBundle::read(&repo.bundle(&base, &head)).unwrap();
    let blob = repo.id(&format!("{base}:big.txt"));
    assert!(
        bundle.thin_bases().contains(&blob),
        "big.txt is a thin base"
    );
    let source = repo.source();
    assert_eq!(differs(&mut bundle, repo.id(&base), &source), Ok(false));
    assert!(
        !source.calls().contains(&format!("tree({blob})")),
        "{:?}",
        source.calls()
    );
}

/// A base `B` on the host, the work branch `master` that changes `work_file` in `W`, also on the
/// host, the job branch's old head `J` that changes `src/main.rs`, and `M`, which merges `W` into
/// the job branch.
fn merge_fixture(work_file: &str) -> (Repo, [String; 4]) {
    let repo = Repo::new();
    let base = workflows_base(&repo);
    let work = repo.commit(&[(work_file, Some("changed on master\n"))], "work");
    repo.host(&work, "master");
    repo.git(&["checkout", "-q", "-b", "jobline", &base]);
    let old_head = repo.commit(&[("src/main.rs", Some("fn main() { a() }\n"))], "job");
    repo.git(&["merge", "-q", "--no-ff", "-m", "merge", &work]);
    let merge = repo.git(&["rev-parse", "HEAD"]);
    (repo, [base, work, old_head, merge])
}

#[test]
fn a_merge_counts_only_its_own_tree() {
    let (repo, [base, work, old_head, merge]) = merge_fixture(".github/workflows/ci.yml");
    let mut bundle = ChangesBundle::read(&repo.bundle(&base, &merge)).unwrap();
    let source = repo.source();
    assert_eq!(differs(&mut bundle, repo.id(&old_head), &source), Ok(true));
    assert_eq!(differs(&mut bundle, repo.id(&work), &source), Ok(false));
    // Both commits are read from the bundle, though their trees may be thin.
    let calls = source.calls();
    assert!(
        !calls.iter().any(|call| call.starts_with("commit_tree")),
        "{calls:?}"
    );
    assert_eq!(differs(&mut bundle, repo.id(&base), &source), Ok(true));
    let base_read = format!("commit_tree({})", repo.id(&base));
    assert!(
        source.calls().contains(&base_read),
        "the base is read from the source"
    );
}

#[test]
fn a_merge_without_workflows_changes_gives_no() {
    let (repo, [base, work, old_head, merge]) = merge_fixture("docs/readme.md");
    let mut bundle = ChangesBundle::read(&repo.bundle(&base, &merge)).unwrap();
    let source = repo.source();
    assert_eq!(differs(&mut bundle, repo.id(&old_head), &source), Ok(false));
    assert_eq!(differs(&mut bundle, repo.id(&work), &source), Ok(false));
}

/// A base on the host with 80 root files and a workflow, and the bundle of a commit on it that
/// edits one root file and, when `workflow`, the workflow too.
fn thin_root(workflow: bool) -> (Repo, String, Vec<u8>) {
    let repo = Repo::new();
    let names: Vec<String> = (0..80).map(|n| format!("file{n:02}.txt")).collect();
    let mut files: Vec<(&str, Option<&str>)> = names
        .iter()
        .map(|name| (name.as_str(), Some("root file\n")))
        .collect();
    files.push((".github/workflows/ci.yml", Some("on: push\n")));
    let base = repo.commit(&files, "base");
    repo.host(&base, "master");
    let mut edits = vec![("file40.txt", Some("edited\n"))];
    if workflow {
        edits.push((".github/workflows/ci.yml", Some("on: pull_request\n")));
    }
    let head = repo.commit(&edits, "edit");
    let bytes = repo.bundle(&base, &head);
    (repo, base, bytes)
}

#[test]
fn a_thin_root_tree_is_read_from_the_source() {
    let (repo, base, bytes) = thin_root(false);
    let mut bundle = ChangesBundle::read(&bytes).unwrap();
    let base_tree = repo.id(&format!("{base}^{{tree}}"));
    assert!(bundle.thin_bases().contains(&base_tree), "the root is thin");
    let source = repo.source();
    assert_eq!(differs(&mut bundle, repo.id(&base), &source), Ok(false));
    assert_eq!(
        source.calls(),
        [
            format!("commit_tree({})", repo.id(&base)),
            format!("tree({base_tree})"),
        ]
    );

    let (repo, base, bytes) = thin_root(true);
    let mut bundle = ChangesBundle::read(&bytes).unwrap();
    let base_tree = repo.id(&format!("{base}^{{tree}}"));
    assert!(bundle.thin_bases().contains(&base_tree), "the root is thin");
    let source = repo.source();
    assert_eq!(differs(&mut bundle, repo.id(&base), &source), Ok(true));
    let base_side: BTreeSet<String> = [
        format!("commit_tree({})", repo.id(&base)),
        format!("tree({base_tree})"),
        format!("tree({})", repo.id(&format!("{base}:.github"))),
    ]
    .into();
    let calls = source.calls();
    let unique: BTreeSet<String> = calls.iter().cloned().collect();
    assert_eq!(unique.len(), calls.len(), "one read per level: {calls:?}");
    assert!(
        unique.is_subset(&base_side),
        "base-side reads only: {calls:?}"
    );
}

/// The bundle's pack, with its trailer, and the header before it.
fn split(bytes: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let blank = bytes.windows(2).position(|w| w == b"\n\n").unwrap() + 2;
    (bytes[..blank].to_vec(), bytes[blank..].to_vec())
}

/// `header` and `pack`, whose trailer is recomputed over its bytes.
fn rejoin(header: &[u8], pack: &[u8]) -> Vec<u8> {
    let body = &pack[..pack.len() - 20];
    let mut out = header.to_vec();
    out.extend(body);
    out.extend(Sha1::digest(body).iter());
    out
}

fn read_error(bytes: &[u8]) -> BundleError {
    ChangesBundle::read(bytes).unwrap_err()
}

#[test]
fn faults_are_errors() {
    let repo = Repo::new();
    let base = workflows_base(&repo);
    let head = repo.commit(&[(".github/workflows/ci.yml", None)], "edit");
    let bytes = repo.bundle(&base, &head);
    let (header, pack) = split(&bytes);
    let text = String::from_utf8(header.clone()).unwrap();

    // The header.
    assert_eq!(
        read_error(&bytes[..header.len() / 2]),
        BundleError::Truncated
    );
    assert_eq!(read_error(&header), BundleError::Truncated);
    let ref_line = format!("{head} refs/heads/job\n");
    let malformed = [
        text.replace("# v2 git bundle\n", "# v2 git bundle\ngarbage\n"),
        text.replace(&ref_line, &ref_line.replacen(&head[..1], "z", 1)),
        text.replace(&ref_line, ""),
        text.replace(&ref_line, &format!("{ref_line}{head} refs/heads/other\n")),
        text.replace(&ref_line, &format!("{head} refs/tags/job\n")),
    ];
    for header in malformed {
        let mut bad = header.into_bytes();
        bad.extend(&pack);
        assert_eq!(read_error(&bad), BundleError::Malformed);
    }
    for signature in [
        "# v3 git bundle\n@object-format=sha1\n",
        "# v9 git bundle\n",
    ] {
        let mut bad = text.replace("# v2 git bundle\n", signature).into_bytes();
        bad.extend(&pack);
        assert_eq!(read_error(&bad), BundleError::UnsupportedVersion);
    }

    // The pack.
    let cut = |len: usize| [header.as_slice(), &pack[..len]].concat();
    assert_eq!(read_error(&cut(31)), BundleError::Truncated);
    assert_eq!(read_error(&cut(pack.len() / 2)), BundleError::Checksum);
    assert_eq!(read_error(&cut(pack.len() - 5)), BundleError::Checksum);
    let mut flipped = bytes.clone();
    flipped[header.len() + pack.len() / 2] ^= 0x40;
    assert_eq!(read_error(&flipped), BundleError::Checksum);
    let mut version = pack.clone();
    version[7] = 3;
    assert_eq!(
        read_error(&rejoin(&header, &version)),
        BundleError::UnsupportedVersion
    );
    let mut count = pack.clone();
    let entries = u32::from_be_bytes(count[8..12].try_into().unwrap());
    count[8..12].copy_from_slice(&(entries + 1).to_be_bytes());
    assert_eq!(read_error(&rejoin(&header, &count)), BundleError::Truncated);

    // The source.
    let (repo, base, bytes) = thin_root(true);
    let other = repo.id(&base);
    let mut bundle = ChangesBundle::read(&bytes).unwrap();
    let base_tree = repo.id(&format!("{base}^{{tree}}"));
    assert_eq!(
        differs(&mut bundle, other, &Nothing),
        Err(BundleError::MissingObject(other))
    );
    let mut bundle = ChangesBundle::read(&bytes).unwrap();
    assert_eq!(
        differs(&mut bundle, other, &WrongTrees(repo.source())),
        Err(BundleError::BadSourceObject(base_tree))
    );
    let mut bundle = ChangesBundle::read(&bytes).unwrap();
    assert_eq!(
        differs(&mut bundle, other, &Failing),
        Err(BundleError::Source(RepoReadError::Inaccessible))
    );
}

/// An entry's type and size header.
fn entry_header(kind: u8, size: usize) -> Vec<u8> {
    let mut size = size as u64;
    let mut byte = (kind << 4) | (size as u8 & 0x0f);
    size >>= 4;
    let mut out = Vec::new();
    while size != 0 {
        out.push(byte | 0x80);
        byte = size as u8 & 0x7f;
        size >>= 7;
    }
    out.push(byte);
    out
}

#[test]
fn an_oversized_delta_is_too_large_when_read() {
    // A bundle with no prerequisite, so its pack indexes on its own and gives the root tree's
    // entry offset.
    let repo = Repo::new();
    let head = repo.commit(&[(".github/workflows/ci.yml", Some("on: push\n"))], "root");
    let bytes = repo.bundle_of(&[], &head);
    let (header, pack) = split(&bytes);
    let pack_file = repo.path("check.pack");
    fs::write(&pack_file, &pack).unwrap();
    repo.git(&["index-pack", pack_file.to_str().unwrap()]);
    let index = repo.path("check.idx");
    let tree = repo.git(&["rev-parse", &format!("{head}^{{tree}}")]);
    let listing = repo.git(&["verify-pack", "-v", index.to_str().unwrap()]);
    let tree_offset: usize = listing
        .lines()
        .find(|line| line.starts_with(&tree))
        .and_then(|line| line.split_whitespace().nth(4))
        .unwrap()
        .parse()
        .unwrap();

    // An OFS delta on the root tree declaring a 200 MiB result.
    let mut delta = vec![1];
    let mut size = 200u64 << 20;
    while size >= 0x80 {
        delta.push((size as u8 & 0x7f) | 0x80);
        size >>= 7;
    }
    delta.push(size as u8);
    delta.extend([0x90, 1]);
    let mut body = pack[..pack.len() - 20].to_vec();
    let offset = body.len();
    body.extend(entry_header(6, delta.len()));
    let mut back = (offset - tree_offset) as u64;
    let mut encoded = vec![(back & 0x7f) as u8];
    back >>= 7;
    while back != 0 {
        back -= 1;
        encoded.push(0x80 | (back & 0x7f) as u8);
        back >>= 7;
    }
    encoded.reverse();
    body.extend(encoded);
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&delta).unwrap();
    body.extend(encoder.finish().unwrap());
    let entries = u32::from_be_bytes(body[8..12].try_into().unwrap());
    body[8..12].copy_from_slice(&(entries + 1).to_be_bytes());
    body.extend([0; 20]);
    assert_eq!(
        read_error(&rejoin(&header, &body)),
        BundleError::TooLarge(Limit::Object)
    );
}
