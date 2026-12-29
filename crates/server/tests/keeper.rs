//! The keeper client against a scripted GitHub: `mintswarm-server comment` posts one comment with
//! a keeper installation token it mints itself, opened by the marker when asked, ignores an
//! inherited `MSW_TOKEN`, refuses every unusable keeper config before any request, posts once
//! after an ambiguous attempt, reports a comment by another author as posted, and leaks no
//! secret on any path; `comment --key` edits the keeper's keyed comment, posts one when there is
//! none and writes nothing on an equal body, `--external` refuses a foreign marker before any
//! request, and a record holding another marker posts as before without it; plain, `--key` and
//! `--external` comments alike refuse, with no request, a repository their records name as a
//! source, a run with neither `--config` nor `--project-setup`, and a `--config` whose store
//! nobody listens on, and the binary refuses both options at once; a plain and a `--key` comment
//! with a source tracker in the records send the body's source references neutralised, and a
//! failed parent read sends nothing; and the base-ref reader returns a file's text at the commit
//! it is given, never the worktree's, and lists the files under a directory at one.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::LocationReader;
use mintswarm_core::keeper_client::{KeeperError, KeeperLocations};
use mintswarm_core::mint::MintSource;
use mintswarm_core::tracker::handles::keeper_client_from_config;
use mintswarm_core::tracker::sources::RecordSources;
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::Location;
use mintswarm_domain::source_ref::{RepoLocator, SourceRefs, SourceRepo, Surface, neutralise};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{RetryPolicy, STEER_MARKER};
use mintswarm_server::comment::{self, FAILED, Marker, REFUSED};
use mintswarm_server::records::RecordArgs;
use support::{
    BEE_APP_ID, BEE_CLIENT, BEE_SLUG, Home, KEEPER_APP_ID, KEEPER_CLIENT, KEEPER_SLUG, NO_DATABASE,
    Named, assert_no_leak, binary, pem_body, private_key, put_plane_config, put_project_setup,
    put_project_setup_with, script_mint, windows,
};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const BEE_TOKEN: &str = "ghs_BeeInheritedT0ken0123456789abcdef";
const REPO: &str = "octo/widgets";
const COMMENTS_PATH: &str = "/repos/octo/widgets/issues/7/comments";
const PREFIX: &str = "mintswarm-server comment: ";
const TEXT: &str = "The maintainer asked for the smaller footprint.\n";
/// The source tracker of [`Records::WithSource`].
const SOURCE: &str = "upstream/widgets";
/// A body naming [`SOURCE`] by reference and by URL.
const SOURCED: &str = "See upstream/widgets#3 and https://github.com/upstream/widgets/issues/4.\n";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn bee_login() -> String {
    format!("{BEE_SLUG}[bot]")
}

fn url(id: u64) -> String {
    format!("https://github.com/octo/widgets/issues/7#issuecomment-{id}")
}

/// Now, as GitHub would stamp a comment created during the test.
fn now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_secs();
    format_utc_seconds(secs)
}

/// GitHub's JSON for comment `id` by `login` with `body`, created now.
fn comment_json(id: u64, login: &str, body: &str) -> serde_json::Value {
    let created_at = now();
    serde_json::json!({
        "id": id,
        "node_id": format!("IC_kwDOOcto{id}"),
        "html_url": url(id),
        "user": { "login": login, "id": 359_856_779, "type": "Bot" },
        "body": body,
        "created_at": created_at,
        "updated_at": created_at,
    })
}

/// One run of `comment`: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

/// What a case asks for and the environment it runs in.
struct Case {
    repo: &'static str,
    body: String,
    marker: Option<Marker>,
    key: Option<String>,
    external: bool,
    vars: Vec<(&'static str, OsString)>,
    attempts: u32,
    records: Records,
}

/// Where a case's records come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Records {
    /// A project setup naming the repository as its tracking tracker.
    Tracking,
    /// A project setup naming the repository as a source tracker.
    Source,
    /// A project setup naming the repository as its tracking tracker and code repository, with
    /// the source tracker [`SOURCE`].
    WithSource,
    /// Neither record option.
    Neither,
    /// A plane config whose store nobody listens on.
    Unreachable,
}

impl Default for Case {
    fn default() -> Self {
        Self {
            repo: REPO,
            body: TEXT.to_owned(),
            marker: None,
            key: None,
            external: false,
            vars: Vec::new(),
            attempts: 1,
            records: Records::Tracking,
        }
    }
}

fn source(home: &Home, server: &Responder, attempts: u32) -> MintSource {
    MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    }
}

/// Runs `comment::run` for `case` in `home` against `server`, on issue 7.
async fn run(home: &Home, server: &Responder, case: &Case) -> Outcome {
    let body_file = home.path().join("body.md");
    std::fs::write(&body_file, &case.body).expect("cannot write the body file");
    let named = |named| RecordArgs {
        config: None,
        project_setup: Some(put_project_setup(home.path(), case.repo, named)),
    };
    let records = match case.records {
        Records::Tracking => named(Named::Tracking),
        Records::Source => named(Named::Source),
        Records::WithSource => RecordArgs {
            config: None,
            project_setup: Some(put_project_setup_with(
                &home.path().join("with-source"),
                case.repo,
                &[case.repo],
                &[SOURCE],
            )),
        },
        Records::Neither => RecordArgs::default(),
        Records::Unreachable => RecordArgs {
            config: Some(put_plane_config(home.path(), case.repo, NO_DATABASE)),
            project_setup: None,
        },
    };
    let request = comment::Request {
        repo: case.repo.to_owned(),
        issue: 7,
        body_file,
        marker: case.marker,
        key: case.key.clone(),
        external: case.external,
        records,
    };
    let vars: HashMap<&str, OsString> = case.vars.iter().cloned().collect();
    let lookup = |name: &str| vars.get(name).cloned();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = comment::run(
        &request,
        &source(home, server, case.attempts),
        lookup,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    Outcome {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
        requests: server.requests(),
    }
}

/// The comment creates GitHub saw.
fn creates(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == COMMENTS_PATH)
        .collect()
}

/// The access-token requests GitHub saw.
fn mints(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "POST" && request.path.ends_with("/access_tokens"))
        .collect()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("the request body is JSON")
}

/// Asserts a failure: `code`, nothing on stdout, and one `mintswarm-server comment: ` line on
/// stderr.
fn assert_failed(outcome: &Outcome, code: u8, what: &str) {
    assert_eq!(outcome.code, code, "{what}: stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "", "{what}");
    assert!(
        outcome.stderr.starts_with(PREFIX)
            && outcome.stderr.ends_with('\n')
            && outcome.stderr.matches('\n').count() == 1,
        "{what}: stderr {:?}",
        outcome.stderr
    );
}

/// Writes a keeper App config `name` whose key-store service name is valid whatever `slug` is.
fn put_keeper_config(home: &Home, name: &str, app_id: u64, slug: &str, client_id: &str) -> PathBuf {
    let path = home.config(name);
    let config = serde_json::json!({
        "app_id": app_id,
        "slug": slug,
        "client_id": client_id,
        "keychain_service": "mintswarm-keeper",
        "key_store": "file",
    });
    std::fs::write(&path, config.to_string()).expect("cannot write the App config");
    path
}

#[tokio::test]
async fn comment_posts_one_comment_with_a_keeper_token() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(201, comment_json(9301, &keeper_login(), TEXT).to_string());
    let outcome = run(&home, &server, &Case::default()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", url(9301)));
    assert_eq!(outcome.stderr, "");
    let requests = &outcome.requests;
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/repos/octo/widgets/installation");
    assert_eq!(requests[1].path, "/app/installations/4242/access_tokens");
    assert_eq!(
        json(&requests[1].body),
        serde_json::json!({
            "repositories": ["widgets"],
            "permissions": {"issues": "write", "pull_requests": "write", "metadata": "read"},
        })
    );
    assert_eq!(requests[2].method, "POST");
    assert_eq!(requests[2].path, COMMENTS_PATH);
    assert_eq!(
        requests[2].header("authorization"),
        Some(format!("Bearer {KEEPER_TOKEN}").as_str())
    );
    assert_eq!(json(&requests[2].body), serde_json::json!({ "body": TEXT }));
}

#[tokio::test]
async fn the_marker_opens_the_body() {
    let marked = format!("{STEER_MARKER}\n{TEXT}");
    for body in [TEXT.to_owned(), marked.clone()] {
        let home = Home::new();
        home.put_keeper();
        let server = Responder::start().await;
        script_mint(&server, KEEPER_TOKEN);
        server.reply(
            201,
            comment_json(9302, &keeper_login(), &marked).to_string(),
        );
        let case = Case {
            body: body.clone(),
            marker: Some(Marker::Steer),
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_eq!(outcome.code, 0, "{body:?}: stderr {:?}", outcome.stderr);
        let posted = creates(&outcome.requests);
        assert_eq!(posted.len(), 1, "{body:?}");
        assert_eq!(
            json(&posted[0].body),
            serde_json::json!({ "body": marked }),
            "{body:?}"
        );
    }
}

#[tokio::test]
async fn an_inherited_bee_token_is_ignored() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(201, comment_json(9303, &keeper_login(), TEXT).to_string());
    let case = Case {
        vars: vec![("MSW_TOKEN", OsString::from(BEE_TOKEN))],
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(mints(&outcome.requests).len(), 1);
    let posted = creates(&outcome.requests);
    assert_eq!(posted.len(), 1);
    assert_eq!(
        posted[0].header("authorization"),
        Some(format!("Bearer {KEEPER_TOKEN}").as_str())
    );
    for request in &outcome.requests {
        for (_, value) in &request.headers {
            assert!(!value.contains(BEE_TOKEN), "{request:?}");
        }
        assert!(!request.body.contains(BEE_TOKEN), "{request:?}");
    }
}

#[tokio::test]
async fn a_refused_keeper_config_sends_nothing() {
    let home = Home::new();
    let bee = home.config("bee-app.json");
    let config = |name, app_id, slug, client| {
        put_keeper_config(&home, name, app_id, slug, client).into_os_string()
    };
    let cases = [
        (bee.clone().into_os_string(), "is the bee's config"),
        (
            home.config("absent.json").into_os_string(),
            "cannot use the keeper App config",
        ),
        (
            config("empty.json", KEEPER_APP_ID, "", KEEPER_CLIENT),
            "has no usable slug",
        ),
        (
            config("bad.json", KEEPER_APP_ID, "bad slug!", KEEPER_CLIENT),
            "has no usable slug",
        ),
        (
            config("slug.json", KEEPER_APP_ID, BEE_SLUG, KEEPER_CLIENT),
            "has the bee's slug",
        ),
        (
            config("slug-and-id.json", BEE_APP_ID, BEE_SLUG, KEEPER_CLIENT),
            "has the bee's slug",
        ),
        (
            config("app-id.json", BEE_APP_ID, KEEPER_SLUG, KEEPER_CLIENT),
            "has the bee's app id",
        ),
        (
            config("client-id.json", KEEPER_APP_ID, KEEPER_SLUG, BEE_CLIENT),
            "has the bee's client id",
        ),
    ];
    for (path, wording) in cases {
        let server = Responder::start().await;
        let case = Case {
            vars: vec![("MSW_KEEPER_CONFIG", path)],
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_failed(&outcome, REFUSED, wording);
        assert!(
            outcome.stderr.contains(wording),
            "{wording}: {:?}",
            outcome.stderr
        );
        assert!(
            outcome.requests.is_empty(),
            "{wording}: GitHub was contacted"
        );
    }
}

#[tokio::test]
async fn a_malformed_repo_sends_nothing() {
    let home = Home::new();
    home.put_keeper();
    for repo in ["octo", "octo/widgets/extra", "/widgets"] {
        let server = Responder::start().await;
        let case = Case {
            repo,
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_failed(&outcome, REFUSED, repo);
        assert!(outcome.requests.is_empty(), "{repo}");
    }
}

#[test]
fn the_binary_refuses_the_keeper_the_bees_config() {
    let home = Home::new();
    let home_var = home.path().as_os_str().to_owned();
    let bee = home.config("bee-app.json").into_os_string();
    let body = home.path().join("body.md");
    std::fs::write(&body, TEXT).expect("cannot write the body file");
    let body = body.to_str().expect("a UTF-8 path").to_owned();
    let setup = put_project_setup(home.path(), REPO, Named::Tracking);
    let setup = setup.to_str().expect("a UTF-8 path").to_owned();
    let output = binary(
        &[
            "comment",
            "--repo",
            REPO,
            "--issue",
            "7",
            "--body-file",
            &body,
            "--marker",
            "steer",
            "--project-setup",
            &setup,
        ],
        &[("HOME", &home_var), ("MSW_KEEPER_CONFIG", &bee)],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr:?}");
    assert!(output.stdout.is_empty());
    assert!(
        stderr.starts_with(PREFIX) && stderr.matches('\n').count() == 1,
        "{stderr:?}"
    );
    assert!(stderr.contains("is the bee's config"), "{stderr:?}");
    assert_no_leak("binary", &stderr, &windows(&pem_body(private_key())));
}

#[tokio::test]
async fn a_comment_by_another_author_fails() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(201, comment_json(9304, &bee_login(), TEXT).to_string());
    let outcome = run(&home, &server, &Case::default()).await;
    assert_failed(&outcome, FAILED, "another author");
    assert_eq!(creates(&outcome.requests).len(), 1);
    let line = &outcome.stderr;
    assert!(line.contains("posted"), "{line:?}");
    assert!(line.contains(&url(9304)), "{line:?}");
    assert!(line.contains(&bee_login()), "{line:?}");
    assert!(line.contains(&keeper_login()), "{line:?}");
    assert!(line.contains("slug does not match"), "{line:?}");
}

#[tokio::test]
async fn a_keyed_record_and_a_plain_steer_are_each_posted_once() {
    let record = format!(
        "<!-- mintswarm: plan approved -->\n{STEER_MARKER}\n<!-- mintswarm: answer 8800 -->\n\n\
         **Plan approved** by `zmij`.\n"
    );
    let steer = format!("{STEER_MARKER}\n{TEXT}");
    for (id, body) in [(9305, record), (9306, steer)] {
        let home = Home::new();
        home.put_keeper();
        let server = Responder::start().await;
        script_mint(&server, KEEPER_TOKEN);
        server.drop_connection();
        server.reply(
            200,
            serde_json::json!([comment_json(id, &keeper_login(), &body)]).to_string(),
        );
        let case = Case {
            body: body.clone(),
            attempts: 2,
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_eq!(outcome.code, 0, "{body:?}: stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, format!("{}\n", url(id)), "{body:?}");
        assert_eq!(creates(&outcome.requests).len(), 1, "{body:?}");
        let probe = outcome.requests.last().expect("a probe");
        assert_eq!(probe.method, "GET", "{body:?}");
        assert!(
            probe.path.starts_with(&format!("{COMMENTS_PATH}?since=")),
            "{body:?}: {}",
            probe.path
        );
    }
}

/// How GitHub answers the create in a leak-test row.
enum Create {
    /// The config is refused; GitHub is never reached.
    Unreached,
    /// The create answers this status, with a comment by this login on success.
    Answer(u16, String),
}

#[tokio::test]
async fn no_secret_appears_in_the_output_on_any_path() {
    let rows = [
        ("success", Create::Answer(201, keeper_login()), 0),
        ("the bee's slug", Create::Unreached, REFUSED),
        (
            "a refused create",
            Create::Answer(403, String::new()),
            FAILED,
        ),
        ("another author", Create::Answer(201, bee_login()), FAILED),
    ];
    let mut outputs = Vec::new();
    let mut bearers = Vec::new();
    for (what, create, code) in rows {
        let home = Home::new();
        home.put_keeper();
        let mut vars = vec![("MSW_TOKEN", OsString::from(BEE_TOKEN))];
        let server = Responder::start().await;
        match &create {
            Create::Unreached => {
                let path =
                    put_keeper_config(&home, "slug.json", KEEPER_APP_ID, BEE_SLUG, KEEPER_CLIENT);
                vars.push(("MSW_KEEPER_CONFIG", path.into_os_string()));
            }
            Create::Answer(201, login) => {
                script_mint(&server, KEEPER_TOKEN);
                server.reply(201, comment_json(9307, login, TEXT).to_string());
            }
            Create::Answer(status, _) => {
                script_mint(&server, KEEPER_TOKEN);
                server.reply(
                    *status,
                    r#"{"message": "Resource not accessible by integration"}"#,
                );
            }
        }
        let case = Case {
            vars,
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        if code == 0 {
            assert_eq!(outcome.code, 0, "{what}: stderr {:?}", outcome.stderr);
        } else {
            assert_failed(&outcome, code, what);
        }
        assert_eq!(
            outcome.requests.is_empty(),
            matches!(create, Create::Unreached),
            "{what}"
        );
        for request in &outcome.requests {
            let bearer = request
                .header("authorization")
                .and_then(|value| value.strip_prefix("Bearer "))
                .expect("a request without a bearer credential");
            bearers.push(bearer.to_owned());
        }
        outputs.push((what, outcome.stdout, outcome.stderr));
    }

    let mut needles = windows(&pem_body(private_key()));
    needles.push(KEEPER_TOKEN.to_owned());
    needles.push(BEE_TOKEN.to_owned());
    assert!(!bearers.is_empty(), "no credential was recorded");
    for bearer in &bearers {
        needles.push(bearer.clone());
        needles.extend(bearer.split('.').map(str::to_owned));
    }
    for (what, stdout, stderr) in &outputs {
        assert_no_leak(what, stdout, &needles);
        assert_no_leak(what, stderr, &needles);
    }
}

/// A contents answer holding `content`, base64 as GitHub sends it, of `size` bytes.
fn contents(content: &str, size: usize) -> String {
    serde_json::json!({
        "type": "file",
        "encoding": "base64",
        "size": size,
        "name": "Cargo.toml",
        "path": "Cargo.toml",
        "content": content,
    })
    .to_string()
}

#[tokio::test]
async fn the_reader_returns_the_file_at_the_given_commit() {
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const C: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const D: &str = "dddddddddddddddddddddddddddddddddddddddd";
    let text_a = "[package]\nname = \"at-commit-a\"\n";
    let text_b = "[package]\nname = \"at-commit-b\"\n";
    // The file the reader must never read: the crate's own manifest, in the working directory.
    let local = std::fs::read_to_string("Cargo.toml").expect("the working directory's Cargo.toml");
    assert_ne!(local, text_a);
    assert_ne!(local, text_b);

    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    let not_found = r#"{"message": "Not Found"}"#;
    server.reply(
        200,
        contents("W3BhY2thZ2VdCm5hbWUgPSAiYXQtY29tbWl0LWEiCg==", 31),
    );
    server.reply(
        200,
        contents("W3BhY2thZ2VdCm5hbWUgPSAiYXQtY29tbWl0LWIiCg==", 31),
    );
    server.reply(404, not_found);
    server.reply(200, format!(r#"{{"sha": "{C}"}}"#));
    server.reply(404, not_found);
    server.reply(404, not_found);

    let keeper = keeper_client_from_config(
        "octo",
        "widgets",
        &source(&home, &server, 1),
        |_: &str| None::<OsString>,
        home.key_env(),
        &RecordSources::default(),
    )
    .await
    .expect("the keeper client");
    let path = RepoPath(b"Cargo.toml".to_vec());
    let [a, b, c, d] = [A, B, C, D].map(|rev| RevId(rev.to_owned()));
    let read = |rev| keeper.read_file_at(rev, &path);
    assert_eq!(read(&a).await.expect("read at A").as_deref(), Some(text_a));
    assert_eq!(read(&b).await.expect("read at B").as_deref(), Some(text_b));
    assert_eq!(read(&c).await.expect("read at C"), None);
    assert!(std::path::Path::new("Cargo.toml").exists());
    let error = read(&d).await.expect_err("an unknown commit");
    assert!(
        matches!(&error, KeeperError::UnknownCommit { rev } if rev.0 == D),
        "{error:?}"
    );

    let requests = server.requests();
    let minted = mints(&requests);
    assert_eq!(minted.len(), 1, "one read token for every read");
    assert_eq!(
        json(&minted[0].body),
        serde_json::json!({
            "repositories": ["widgets"],
            "permissions": {"contents": "read", "metadata": "read"},
        })
    );
    let reads: Vec<&str> = requests[2..]
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    let contents = |rev: &str| format!("/repos/octo/widgets/contents/Cargo.toml?ref={rev}");
    let commit = |rev: &str| format!("/repos/octo/widgets/commits/{rev}");
    assert_eq!(
        reads,
        [
            contents(A),
            contents(B),
            contents(C),
            commit(C),
            contents(D),
            commit(D)
        ]
    );
    for request in &requests[2..] {
        assert_eq!(request.method, "GET");
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {KEEPER_TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn a_steer_quoting_a_record_marker_is_not_taken_for_the_record() {
    let record_marker = "<!-- mintswarm: plan approved -->";
    let record = format!("{record_marker}\n{STEER_MARKER}\n**Plan approved** by `zmij`.\n");
    // The steer quotes the record's marker line in a fenced block, so it is keyed by that line.
    let steer = format!(
        "{STEER_MARKER}\nThe maintainer pointed at the record:\n\n```\n{record_marker}\n```\n"
    );
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.drop_connection();
    // The probe finds only the real record the keeper posted just before, with the same line.
    server.reply(
        200,
        serde_json::json!([comment_json(9310, &keeper_login(), &record)]).to_string(),
    );
    server.reply(201, comment_json(9311, &keeper_login(), &steer).to_string());
    let case = Case {
        body: steer.clone(),
        attempts: 2,
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", url(9311)));
    let posted = creates(&outcome.requests);
    assert_eq!(
        posted.len(),
        2,
        "the steer is sent again, not matched to the record"
    );
    for create in posted {
        assert_eq!(json(&create.body), serde_json::json!({ "body": steer }));
    }
}

/// The `cla` key's marker line.
const CLA_MARKER: &str = "<!-- mintswarm: cla -->";
const ISSUE_PATH: &str = "/repos/octo/widgets/issues/7";

/// GitHub's JSON for pull request 7 read as an issue.
fn pull_as_issue() -> String {
    serde_json::json!({
        "id": 3_000_007, "number": 7, "title": "feat(widgets): add the gear", "body": "The gear.",
        "state": "open", "html_url": "https://github.com/octo/widgets/pull/7",
        "user": {"login": "ada", "id": 2001, "type": "User"},
        "labels": [],
        "created_at": "2026-12-01T09:00:00Z", "updated_at": "2026-12-01T10:00:00Z",
    })
    .to_string()
}

/// Scripts the mint and the read of issue 7 with `comments`.
fn script_keyed_read(server: &Responder, comments: &[serde_json::Value]) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, pull_as_issue());
    server.reply(200, serde_json::Value::Array(comments.to_vec()).to_string());
}

/// The comment edits GitHub saw.
fn edits(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "PATCH")
        .collect()
}

fn cla_case() -> Case {
    Case {
        key: Some("cla".to_owned()),
        ..Case::default()
    }
}

#[tokio::test]
async fn a_keyed_comment_edits_the_keepers_comment_carrying_the_key() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let old = format!("{CLA_MARKER}\nPlease sign the CLA.\n");
    let body = format!("{CLA_MARKER}\n{TEXT}");
    script_keyed_read(
        &server,
        &[
            comment_json(9320, "ada", &old),
            comment_json(9321, &keeper_login(), &old),
        ],
    );
    server.reply(200, comment_json(9321, &keeper_login(), &body).to_string());
    let outcome = run(&home, &server, &cla_case()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", url(9321)));
    assert!(creates(&outcome.requests).is_empty());
    let edited = edits(&outcome.requests);
    assert_eq!(edited.len(), 1);
    assert_eq!(edited[0].path, "/repos/octo/widgets/issues/comments/9321");
    assert_eq!(json(&edited[0].body), serde_json::json!({ "body": body }));
    assert_eq!(
        outcome.requests[2].path, ISSUE_PATH,
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn a_keyed_comment_is_posted_when_the_keeper_has_none() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let body = format!("{CLA_MARKER}\n{TEXT}");
    script_keyed_read(&server, &[comment_json(9322, "ada", "Hello.")]);
    server.reply(201, comment_json(9323, &keeper_login(), &body).to_string());
    let outcome = run(&home, &server, &cla_case()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", url(9323)));
    assert!(edits(&outcome.requests).is_empty());
    let posted = creates(&outcome.requests);
    assert_eq!(posted.len(), 1);
    assert_eq!(json(&posted[0].body), serde_json::json!({ "body": body }));
}

#[tokio::test]
async fn a_keyed_comment_with_an_equal_body_writes_nothing() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let stored = format!("{CLA_MARKER}\r\n{TEXT}  \n");
    script_keyed_read(&server, &[comment_json(9324, &keeper_login(), &stored)]);
    let outcome = run(&home, &server, &cla_case()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", url(9324)));
    assert!(creates(&outcome.requests).is_empty());
    assert!(edits(&outcome.requests).is_empty());
}

#[tokio::test]
async fn an_external_comment_with_a_foreign_marker_is_refused_before_github() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let body = format!("Please sign.\n<!-- mintswarm: plan approved -->\n{TEXT}");
    for key in [None, Some("cla".to_owned())] {
        let case = Case {
            body: body.clone(),
            key: key.clone(),
            external: true,
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_failed(&outcome, REFUSED, &format!("{key:?}"));
        assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
    }
}

#[tokio::test]
async fn without_external_a_record_holding_another_marker_posts_as_before() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    let body =
        format!("<!-- mintswarm: plan approved -->\n<!-- mintswarm: design approved -->\n{TEXT}");
    server.reply(201, comment_json(9325, &keeper_login(), &body).to_string());
    let case = Case {
        body: body.clone(),
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{}\n", url(9325)));
    let posted = creates(&outcome.requests);
    assert_eq!(posted.len(), 1);
    assert_eq!(json(&posted[0].body), serde_json::json!({ "body": body }));
}

/// A trees answer holding `entries`, each a path, a mode, a type and a sha.
fn tree(entries: &[(&str, &str, &str, &str)]) -> String {
    let entries: Vec<serde_json::Value> = entries
        .iter()
        .map(|(path, mode, kind, sha)| {
            serde_json::json!({ "path": path, "mode": mode, "type": kind, "sha": sha })
        })
        .collect();
    serde_json::json!({ "tree": entries, "truncated": false }).to_string()
}

#[tokio::test]
async fn the_keeper_lists_the_files_under_a_directory_at_a_commit() {
    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const UNKNOWN: &str = "dddddddddddddddddddddddddddddddddddddddd";
    const TREE: &str = "1111111111111111111111111111111111111111";
    const BLOB: &str = "2222222222222222222222222222222222222222";
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    let root = tree(&[
        ("permissions", "040000", "tree", TREE),
        ("permissions-old", "040000", "tree", BLOB),
    ]);
    server.reply(200, root.clone());
    server.reply(
        200,
        tree(&[
            ("implement", "040000", "tree", BLOB),
            ("implement/shell/b.yaml", "100644", "blob", BLOB),
            ("a.yaml", "100644", "blob", BLOB),
            ("link.yaml", "120000", "blob", BLOB),
            ("vendored", "160000", "commit", BLOB),
        ]),
    );
    // A missing directory, then a commit GitHub does not show.
    server.reply(200, root);
    server.reply(404, r#"{"message": "Not Found"}"#);
    server.reply(404, r#"{"message": "Not Found"}"#);

    let keeper = keeper_client_from_config(
        "octo",
        "widgets",
        &source(&home, &server, 1),
        |_: &str| None::<OsString>,
        home.key_env(),
        &RecordSources::default(),
    )
    .await
    .expect("the keeper client");
    let location = |repository: &str| Location {
        host: Host::Github,
        repository: repository.to_owned(),
        git_ref: BranchName("main".to_owned()),
        path: String::new(),
        installation_id: None,
    };
    let path = |text: &str| RepoPath(text.as_bytes().to_vec());
    let rev = |text: &str| RevId(text.to_owned());
    let locations = KeeperLocations::new(&keeper);
    let list = async |repository: &str, commit: &str, dir: &str| {
        locations
            .list(&location(repository), &rev(commit), &path(dir))
            .await
    };

    // Refused before any request.
    assert_eq!(
        list("octo/gadgets", COMMIT, "permissions").await,
        Err(RepoReadError::OutOfRepository)
    );
    assert_eq!(
        list(REPO, "main", "permissions").await,
        Err(RepoReadError::InvalidRev)
    );
    assert_eq!(
        list(REPO, COMMIT, "permissions/").await,
        Err(RepoReadError::InvalidPath)
    );
    assert!(server.requests().is_empty());

    let entry = |text: &str, kind| Entry {
        path: path(text),
        kind,
    };
    assert_eq!(
        list("Octo/Widgets", COMMIT, "permissions").await,
        Ok(Listing {
            found: Some(entry("permissions", EntryKind::Directory)),
            files: vec![
                path("permissions/a.yaml"),
                path("permissions/implement/shell/b.yaml")
            ],
            others: vec![
                entry("permissions/link.yaml", EntryKind::Link),
                entry("permissions/vendored", EntryKind::Submodule)
            ],
        })
    );
    assert_eq!(list(REPO, COMMIT, "absent").await, Ok(Listing::default()));
    assert_eq!(
        list(REPO, UNKNOWN, "permissions").await,
        Err(RepoReadError::Unexpected)
    );
    let error = locations.into_error().expect("the keeper error is kept");
    assert!(
        matches!(&error, KeeperError::UnknownCommit { rev } if rev.0 == UNKNOWN),
        "{error:?}"
    );

    let requests = server.requests();
    let minted = mints(&requests);
    assert_eq!(minted.len(), 1, "one read token for every listing");
    assert_eq!(
        json(&minted[0].body)["permissions"],
        serde_json::json!({"contents": "read", "metadata": "read"})
    );
    let reads: Vec<&str> = requests[2..]
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(
        reads,
        [
            format!("/repos/octo/widgets/git/trees/{COMMIT}"),
            format!("/repos/octo/widgets/git/trees/{TREE}?recursive=1"),
            format!("/repos/octo/widgets/git/trees/{COMMIT}"),
            format!("/repos/octo/widgets/git/trees/{UNKNOWN}"),
            format!("/repos/octo/widgets/commits/{UNKNOWN}"),
        ]
    );
}

#[tokio::test]
async fn every_comment_refuses_a_source_and_a_missing_or_unreachable_record() {
    let home = Home::new();
    home.put_keeper();
    for records in [Records::Source, Records::Neither, Records::Unreachable] {
        for (form, key, external) in [
            ("plain", None, false),
            ("--key", Some("cla".to_owned()), false),
            ("--external", None, true),
        ] {
            let server = Responder::start().await;
            script_mint(&server, KEEPER_TOKEN);
            server.reply(201, comment_json(1, &keeper_login(), TEXT).to_string());
            let case = Case {
                key,
                external,
                records,
                ..Case::default()
            };
            let outcome = run(&home, &server, &case).await;
            let what = format!("{records:?} {form}");
            assert_failed(&outcome, REFUSED, &what);
            assert!(
                outcome.requests.is_empty(),
                "{what}: {:?}",
                outcome.requests
            );
        }
    }
}

#[test]
fn the_binary_refuses_both_record_options_at_once() {
    let home = Home::new();
    let home_var = home.path().as_os_str().to_owned();
    let body = home.path().join("body.md");
    std::fs::write(&body, TEXT).expect("cannot write the body file");
    let body = body.to_str().expect("a UTF-8 path").to_owned();
    let setup = put_project_setup(home.path(), REPO, Named::Tracking);
    let setup = setup.to_str().expect("a UTF-8 path").to_owned();
    for command in ["comment", "assign", "release"] {
        let mut args = vec![command, "--repo", REPO];
        match command {
            "comment" => args.extend(["--issue", "7", "--body-file", &body]),
            _ => args.extend(["7", "needs_input"]),
        }
        args.extend(["--project-setup", &setup, "--config", &setup]);
        let output = binary(&args, &[("HOME", &home_var)]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{command}: {stderr:?}");
        assert!(output.stdout.is_empty(), "{command}");
        // Refused by the command line, before the command's own refusal line.
        assert!(
            !stderr.starts_with(&format!("mintswarm-server {command}: ")),
            "{command}: {stderr:?}"
        );
    }
}

/// `text` as `neutralise` writes it on a comment of [`REPO`] with the source [`SOURCE`].
fn neutralised(text: &str) -> String {
    let locator = |text| RepoLocator::parse(text).expect("a locator");
    let sources = SourceRefs::new(vec![SourceRepo {
        locator: locator(SOURCE),
        forks: Vec::new(),
    }]);
    neutralise(text, Surface::CommentText, &locator(REPO), &sources).into_string()
}

/// Scripts the sources' resolution: a metadata token for [`REPO`], then its read, no fork.
fn script_parent_read(server: &Responder) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(
        200,
        serde_json::json!({"full_name": REPO, "fork": false}).to_string(),
    );
}

#[tokio::test]
async fn a_comment_with_a_source_tracker_sends_its_source_references_neutralised() {
    let home = Home::new();
    home.put_keeper();
    for (form, key) in [("plain", None), ("--key", Some("cla".to_owned()))] {
        let server = Responder::start().await;
        script_parent_read(&server);
        let file = match &key {
            None => SOURCED.to_owned(),
            Some(_) => format!("{CLA_MARKER}\n{SOURCED}"),
        };
        if key.is_some() {
            script_keyed_read(&server, &[comment_json(9322, "ada", "Hello.")]);
        } else {
            script_mint(&server, KEEPER_TOKEN);
        }
        server.reply(
            201,
            comment_json(9330, &keeper_login(), "posted").to_string(),
        );
        let case = Case {
            body: SOURCED.to_owned(),
            key,
            records: Records::WithSource,
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_eq!(outcome.code, 0, "{form}: stderr {:?}", outcome.stderr);
        assert_eq!(
            outcome.requests[2].path, "/repos/octo/widgets",
            "{form}: {:?}",
            outcome.requests
        );
        let posted = creates(&outcome.requests);
        assert_eq!(posted.len(), 1, "{form}: {:?}", outcome.requests);
        let sent = json(&posted[0].body)["body"]
            .as_str()
            .expect("a body")
            .to_owned();
        assert_ne!(sent, file, "{form}: the source references went out");
        assert_eq!(sent, neutralised(&file), "{form}");
    }
}

#[tokio::test]
async fn a_failed_parent_read_sends_nothing() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(404, r#"{"message": "Not Found"}"#);
    let case = Case {
        body: SOURCED.to_owned(),
        records: Records::WithSource,
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_failed(&outcome, FAILED, "a failed parent read");
    assert!(
        creates(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
    assert_eq!(outcome.requests.len(), 3, "{:?}", outcome.requests);
}
