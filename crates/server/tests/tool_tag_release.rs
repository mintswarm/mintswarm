//! `mintswarm-server tool tag-release` against a scripted GitHub: the tag is made as the keeper,
//! with the tokens it mints in process, after the record, the issue, the tag's absence, the
//! commit's ancestry on the work branch and its workspace version are read; the tag object and
//! its ref are posted with their bodies and the keyed note is posted, a head identical to the
//! commit included. An existing tag, a commit off the work branch and a mismatched version exit 1
//! with no POST, and so do a comparison GitHub answers 404 for, settled by the commit read as a
//! commit off the work branch or one GitHub does not show; bad arguments, a repository
//! the setup does not name and a keeper whose key is missing exit 2 with nothing sent; and no
//! secret leaks on any path.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request as Sent, Responder};
use mintswarm_server::records::RecordArgs;
use mintswarm_server::tool::tag_release::{self, FAILED, REFUSED, Request};
use serde_json::{Value, json};
use support::{
    Home, KEEPER_CLIENT, KEEPER_SLUG, Named, assert_no_leak, binary, pem_body, private_key,
    put_project_setup, script_mint, tracking_records, windows,
};

const REPO: &str = "acme/widgets";
const ISSUE: u64 = 2660;
const RECORD_ID: u64 = 9123;
const TAG: &str = "v0.1.0-rc.3";
const COMMIT: &str = "8f4a67b2aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HEAD: &str = "21efa767bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TAG_OBJECT: &str = "cccccccccccccccccccccccccccccccccccccccc";
const ISSUES_TOKEN: &str = "ghs_IssuesT0kenForTheKeeper012345678";
const READ_TOKEN: &str = "ghs_ReadT0kenForTheKeeper0123456789";
const TAG_TOKEN: &str = "ghs_TagT0kenForTheKeeper01234567890";
const NOTE_TOKEN: &str = "ghs_NoteT0kenForTheKeeper0123456789";
const PREFIX: &str = "mintswarm-server tool tag-release: ";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn record_url() -> String {
    format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{RECORD_ID}")
}

fn request() -> Request {
    Request {
        tag: TAG.to_owned(),
        commit: COMMIT.to_owned(),
        issue: ISSUE,
        repo: REPO.to_owned(),
        setup: PathBuf::new(),
        record_url: record_url(),
        records: RecordArgs::default(),
    }
}

/// One run: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Sent>,
}

impl Outcome {
    fn posts(&self) -> Vec<&Sent> {
        self.requests
            .iter()
            .filter(|sent| sent.method == "POST" && !sent.path.starts_with("/app/"))
            .collect()
    }

    /// The permissions each minted token asked for.
    fn mints(&self) -> Vec<Value> {
        self.requests
            .iter()
            .filter(|sent| sent.path.ends_with("/access_tokens"))
            .map(|sent| serde_json::from_str::<Value>(&sent.body).unwrap()["permissions"].clone())
            .collect()
    }
}

/// Runs `request` with the records naming [`REPO`] and, unless the request names one, their
/// setup file as `--setup`.
async fn run(home: &Home, server: &Responder, request: Request) -> Outcome {
    let records = tracking_records(home.path(), REPO);
    let setup = if request.setup.as_os_str().is_empty() {
        records.project_setup.clone().unwrap()
    } else {
        request.setup.clone()
    };
    let request = Request {
        records,
        setup,
        ..request
    };
    let source = MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = tag_release::run(
        &request,
        &source,
        |_: &str| None::<OsString>,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    let outcome = Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
        requests: server.requests(),
    };
    let pem = String::from_utf8_lossy(private_key()).into_owned();
    let mut needles = vec![
        ISSUES_TOKEN.to_owned(),
        READ_TOKEN.to_owned(),
        TAG_TOKEN.to_owned(),
        NOTE_TOKEN.to_owned(),
        pem,
    ];
    needles.extend(windows(&pem_body(private_key())));
    for (what, text) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
        assert_no_leak(what, text, &needles);
    }
    outcome
}

/// A home with the keeper's config and the bee's.
async fn ready() -> (Home, Responder) {
    let home = Home::new();
    home.put_keeper();
    (home, Responder::start().await)
}

fn comment_json(id: u64, body: &str) -> Value {
    json!({
        "id": id, "html_url": format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{id}"),
        "user": {"login": keeper_login(), "id": 6, "type": "Bot"},
        "body": body, "created_at": "2027-01-01T10:00:00Z", "updated_at": "2027-01-01T10:00:00Z",
    })
}

fn issue_json() -> String {
    json!({
        "id": 1, "number": ISSUE, "title": "Release v0.1.0-rc.3", "body": "", "state": "closed",
        "html_url": format!("https://github.com/{REPO}/issues/{ISSUE}"),
        "user": {"login": "maintainer", "id": 5, "type": "User"}, "labels": [],
        "created_at": "2026-12-30T09:00:00Z", "updated_at": "2027-01-01T09:00:00Z",
    })
    .to_string()
}

fn tag_ref(kind: &str, sha: &str) -> String {
    json!({
        "ref": format!("refs/tags/{TAG}"),
        "object": {"type": kind, "sha": sha},
    })
    .to_string()
}

fn compare(status: &str) -> String {
    json!({"status": status, "total_commits": 1, "merge_base_commit": {"sha": COMMIT}}).to_string()
}

/// A contents reply holding a root manifest of the workspace version `version`.
fn manifest(version: &str) -> String {
    let text =
        format!("[workspace]\nmembers = []\n\n[workspace.package]\nversion = \"{version}\"\n");
    json!({
        "type": "file", "encoding": "base64", "size": text.len(), "name": "Cargo.toml",
        "path": "Cargo.toml", "content": base64(text.as_bytes()),
    })
    .to_string()
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Scripts the reads up to the tag ref's, which answers `tag`.
fn script_to_the_tag(server: &Responder, tag: (u16, String)) {
    script_mint(server, ISSUES_TOKEN);
    server.reply(
        200,
        comment_json(
            RECORD_ID,
            "<!-- mintswarm: steer -->\nThe maintainer asks for v0.1.0-rc.3.\n",
        )
        .to_string(),
    );
    server.reply(200, issue_json());
    script_mint(server, READ_TOKEN);
    server.reply(tag.0, tag.1);
}

/// Scripts every read, the branch comparing as `status` and the manifest at `version`.
fn script_reads(server: &Responder, status: &str, version: &str) {
    script_to_the_head(server);
    server.reply(200, compare(status));
    server.reply(200, manifest(version));
}

/// Scripts the reads up to the work branch's head.
fn script_to_the_head(server: &Responder) {
    script_to_the_tag(server, (404, NOT_FOUND.to_owned()));
    server.reply(
        200,
        json!({"name": "main", "commit": {"sha": HEAD}}).to_string(),
    );
}

const NOT_FOUND: &str = r#"{"message": "Not Found"}"#;

/// Scripts the tag object, its ref and the note.
fn script_writes(server: &Responder) {
    script_mint(server, TAG_TOKEN);
    server.reply(
        201,
        json!({"sha": TAG_OBJECT, "tag": TAG, "message": TAG,
               "object": {"type": "commit", "sha": COMMIT}})
        .to_string(),
    );
    server.reply(201, tag_ref("tag", TAG_OBJECT));
    script_mint(server, NOTE_TOKEN);
    server.reply_from(201, |requests| {
        let sent: Value = serde_json::from_str(&requests.last().unwrap().body).unwrap();
        comment_json(501, sent["body"].as_str().unwrap()).to_string()
    });
}

fn assert_failed(outcome: &Outcome, code: u8) {
    assert_eq!(outcome.code, code, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.starts_with(PREFIX) && outcome.stderr.matches('\n').count() == 1,
        "stderr {:?}",
        outcome.stderr
    );
}

#[tokio::test]
async fn the_tag_is_made_as_the_keeper_and_the_note_posted() {
    let (home, server) = ready().await;
    script_reads(&server, "ahead", "0.1.0-rc.3");
    script_writes(&server);
    let outcome = run(&home, &server, request()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(
        outcome.stdout,
        format!(
            "tagged: {TAG} on {COMMIT}\ntag: {TAG_OBJECT}\n\
             comment: https://github.com/{REPO}/issues/{ISSUE}#issuecomment-501\n"
        )
    );
    let reads: Vec<String> = outcome
        .requests
        .iter()
        .filter(|sent| sent.method == "GET" && !sent.path.ends_with("/installation"))
        .map(|sent| sent.path.clone())
        .collect();
    assert_eq!(
        reads,
        [
            format!("/repos/{REPO}/issues/comments/{RECORD_ID}"),
            format!("/repos/{REPO}/issues/{ISSUE}"),
            format!("/repos/{REPO}/git/ref/tags/{TAG}"),
            format!("/repos/{REPO}/branches/main"),
            format!("/repos/{REPO}/compare/{COMMIT}...{HEAD}?per_page=1"),
            format!("/repos/{REPO}/contents/Cargo.toml?ref={COMMIT}"),
        ]
    );
    let posts = outcome.posts();
    assert_eq!(posts.len(), 3, "{posts:?}");
    assert_eq!(posts[0].path, format!("/repos/{REPO}/git/tags"));
    assert_eq!(
        serde_json::from_str::<Value>(&posts[0].body).unwrap(),
        json!({"tag": TAG, "message": TAG, "object": COMMIT, "type": "commit"})
    );
    assert_eq!(posts[1].path, format!("/repos/{REPO}/git/refs"));
    assert_eq!(
        serde_json::from_str::<Value>(&posts[1].body).unwrap(),
        json!({"ref": format!("refs/tags/{TAG}"), "sha": TAG_OBJECT})
    );
    for post in &posts[..2] {
        assert_eq!(
            post.header("authorization"),
            Some(format!("Bearer {TAG_TOKEN}").as_str()),
            "{}",
            post.path
        );
    }
    assert_eq!(
        posts[2].path,
        format!("/repos/{REPO}/issues/{ISSUE}/comments")
    );
    let note: Value = serde_json::from_str(&posts[2].body).unwrap();
    let note = note["body"].as_str().unwrap();
    assert!(
        note.starts_with("<!-- mintswarm: note -->\n<!-- mintswarm: release tagged -->\n"),
        "{note}"
    );
    for cited in [record_url(), TAG_OBJECT.to_owned(), COMMIT.to_owned()] {
        assert!(note.contains(&cited), "{cited} not in {note}");
    }
    let bearers = [ISSUES_TOKEN, READ_TOKEN, TAG_TOKEN, NOTE_TOKEN];
    for sent in &outcome.requests {
        if sent.path.starts_with("/app/") || sent.path.ends_with("/installation") {
            continue;
        }
        let authorization = sent.header("authorization").unwrap_or_default();
        assert!(
            bearers.iter().any(|token| authorization.contains(token)),
            "{} {authorization}",
            sent.path
        );
    }
    let mints = outcome.mints();
    for set in [
        json!({"issues": "read", "metadata": "read"}),
        json!({"contents": "read", "metadata": "read"}),
        json!({"contents": "write", "metadata": "read"}),
    ] {
        assert!(mints.contains(&set), "{set} not in {mints:?}");
    }
}

#[tokio::test]
async fn an_existing_tag_exits_1_with_no_post() {
    let (home, server) = ready().await;
    script_to_the_tag(&server, (200, tag_ref("commit", HEAD)));
    let outcome = run(&home, &server, request()).await;
    assert_failed(&outcome, FAILED);
    assert_eq!(
        outcome.stderr,
        format!("{PREFIX}refused: the tag {TAG} already exists, on {HEAD}\n")
    );
    assert!(outcome.posts().is_empty(), "{:?}", outcome.posts());
}

#[tokio::test]
async fn a_commit_off_the_work_branch_or_a_mismatched_version_exits_1_with_no_post() {
    for (status, version, refused) in [
        (
            "diverged",
            "0.1.0-rc.3",
            format!("{COMMIT} is not a commit of the work branch main"),
        ),
        (
            "ahead",
            "0.1.0-rc.2",
            format!("the tag {TAG} does not name the workspace version 0.1.0-rc.2 of {COMMIT}"),
        ),
    ] {
        let (home, server) = ready().await;
        script_reads(&server, status, version);
        let outcome = run(&home, &server, request()).await;
        assert_failed(&outcome, FAILED);
        assert_eq!(outcome.stderr, format!("{PREFIX}refused: {refused}\n"));
        assert!(outcome.posts().is_empty(), "{:?}", outcome.posts());
    }
}

#[tokio::test]
async fn an_identical_head_is_tagged() {
    let (home, server) = ready().await;
    script_reads(&server, "identical", "0.1.0-rc.3");
    script_writes(&server);
    let outcome = run(&home, &server, request()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .starts_with(&format!("tagged: {TAG} on {COMMIT}\ntag: {TAG_OBJECT}\n")),
        "{}",
        outcome.stdout
    );
    assert_eq!(outcome.posts().len(), 3, "{:?}", outcome.posts());
}

#[tokio::test]
async fn a_comparison_github_does_not_answer_is_settled_by_the_commit_read() {
    for (commit_status, commit_body, refused) in [
        (
            200,
            json!({"sha": COMMIT, "commit": {"tree": {"sha": HEAD}}, "parents": []}).to_string(),
            format!("{COMMIT} is not a commit of the work branch main"),
        ),
        (
            404,
            NOT_FOUND.to_owned(),
            format!("GitHub does not show the commit {COMMIT}"),
        ),
    ] {
        let (home, server) = ready().await;
        script_to_the_head(&server);
        server.reply(404, NOT_FOUND);
        server.reply(commit_status, commit_body);
        let outcome = run(&home, &server, request()).await;
        assert_failed(&outcome, FAILED);
        assert_eq!(outcome.stderr, format!("{PREFIX}refused: {refused}\n"));
        let reads: Vec<&str> = outcome
            .requests
            .iter()
            .filter(|sent| sent.method == "GET")
            .map(|sent| sent.path.as_str())
            .collect();
        assert_eq!(
            reads.last(),
            Some(&format!("/repos/{REPO}/commits/{COMMIT}").as_str()),
            "{reads:?}"
        );
        assert!(outcome.posts().is_empty(), "{:?}", outcome.posts());
    }
}

#[tokio::test]
async fn bad_arguments_exit_2_with_nothing_sent() {
    let cases = [
        Request {
            tag: "0.1.0-rc.3".to_owned(),
            ..request()
        },
        Request {
            tag: "v0.1.0+b1".to_owned(),
            ..request()
        },
        Request {
            commit: "8f4a67b2".to_owned(),
            ..request()
        },
        Request {
            issue: 0,
            ..request()
        },
        Request {
            record_url: format!("https://github.com/octo/gadgets/issues/{ISSUE}#issuecomment-1"),
            ..request()
        },
        Request {
            repo: "widgets".to_owned(),
            ..request()
        },
    ];
    for case in cases {
        let (home, server) = ready().await;
        let what = format!("{case:?}");
        let outcome = run(&home, &server, case).await;
        assert_failed(&outcome, REFUSED);
        assert!(
            outcome.requests.is_empty(),
            "{what}: {:?}",
            outcome.requests
        );
    }
}

#[tokio::test]
async fn a_repository_the_setup_does_not_name_exits_2_with_nothing_sent() {
    let (home, server) = ready().await;
    let other = home.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let setup = put_project_setup(&other, "octo/gadgets", Named::Tracking);
    let outcome = run(
        &home,
        &server,
        Request {
            setup: setup.clone(),
            ..request()
        },
    )
    .await;
    assert_failed(&outcome, REFUSED);
    assert_eq!(
        outcome.stderr,
        format!(
            "{PREFIX}the project setup {} names no repository {REPO}\n",
            setup.display()
        )
    );
    assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
}

#[tokio::test]
async fn a_keeper_whose_key_is_missing_exits_2_with_nothing_sent() {
    let (home, server) = ready().await;
    home.remove_key(KEEPER_SLUG, KEEPER_CLIENT);
    let outcome = run(&home, &server, request()).await;
    assert_failed(&outcome, REFUSED);
    assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
}

#[test]
fn the_binary_refuses_a_missing_commit_with_exit_2() {
    let output = binary(
        &[
            "tool",
            "tag-release",
            TAG,
            "--issue",
            "2660",
            "--repo",
            REPO,
            "--setup",
            "setup.yaml",
            "--record-url",
            &record_url(),
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}
