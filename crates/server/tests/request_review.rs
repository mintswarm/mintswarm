//! `mintswarm-server request-review` against a scripted GitHub: it requests exactly the covering
//! set of the code owners of the pull request's changed paths, under CODEOWNERS at `--base`, in
//! one POST with the keeper's minted token, and prints it; it requests again on a second run
//! without reading reviews; it leaves out the author and owners without write access, choosing
//! another owner of the group when there is one, and exits 3 when a group has none; it leaves a
//! team-only group to GitHub; it fails with nobody to ask, a `--base` GitHub does not show, a
//! login GitHub's answer leaves out, or a refused request; and it refuses a malformed `--repo`
//! or `--base`, and a keeper config that is the bee's, before any request. An inherited
//! `MSW_TOKEN` is ignored and no secret reaches the output.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::request_review::{self, FAILED, PARTIAL, REFUSED};
use support::{
    BEE_SLUG, Home, assert_no_leak, pem_body, private_key, script_mint, tracking_records, windows,
};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const BEE_TOKEN: &str = "ghs_BeeInheritedT0ken0123456789abcdef";
const REPO: &str = "octo/widgets";
const PR: u64 = 7;
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const REVIEWERS_PATH: &str = "/repos/octo/widgets/pulls/7/requested_reviewers";
const NOT_FOUND: &str = r#"{"message": "Not Found"}"#;
const PREFIX: &str = "mintswarm-server request-review: ";

/// One run: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

fn source(home: &Home, server: &Responder) -> MintSource {
    MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    }
}

/// Runs `request-review` on pull request 7 of `repo` at `base` in `home` against `server`, with
/// `vars` as the environment.
async fn run_with(
    home: &Home,
    server: &Responder,
    repo: &str,
    base: &str,
    vars: &[(&str, OsString)],
) -> Outcome {
    let request = request_review::Request {
        repo: repo.to_owned(),
        pr: PR,
        base: base.to_owned(),
        records: tracking_records(home.path(), repo),
    };
    let vars: HashMap<&str, OsString> = vars.iter().cloned().collect();
    let lookup = |name: &str| vars.get(name).cloned();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = request_review::run(
        &request,
        &source(home, server),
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

async fn run(home: &Home, server: &Responder) -> Outcome {
    run_with(home, server, REPO, BASE, &[]).await
}

/// A home with the bee's and the keeper's App configs.
fn home() -> Home {
    let home = Home::new();
    home.put_keeper();
    home
}

/// Pull request 7 as GitHub answers a read, opened by `author`.
fn pull(author: &str) -> String {
    let kind = if author.ends_with("[bot]") {
        "Bot"
    } else {
        "User"
    };
    serde_json::json!({
        "number": PR, "html_url": format!("https://github.com/{REPO}/pull/{PR}"),
        "title": "feat(core): seven", "state": "open", "draft": false, "body": "",
        "user": {"login": author, "type": kind},
        "created_at": "2026-12-01T09:00:00Z",
        "base": {"ref": "master"},
        "head": {"ref": "mintswarm/7-seven", "sha": "a".repeat(40), "repo": {"full_name": REPO}},
        "labels": [], "mergeable": true, "mergeable_state": "clean", "merged": false,
        "merge_commit_sha": null, "changed_files": 3,
    })
    .to_string()
}

/// A contents reply holding `text` at `path`.
fn contents(path: &str, text: &str) -> String {
    serde_json::json!({
        "type": "file",
        "encoding": "base64",
        "size": text.len(),
        "name": path.rsplit('/').next().unwrap(),
        "path": path,
        "content": base64(text.as_bytes()),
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

/// The changed files reply for `paths`.
fn files(paths: &[&str]) -> String {
    serde_json::Value::Array(
        paths
            .iter()
            .map(|path| serde_json::json!({"filename": path, "status": "modified"}))
            .collect(),
    )
    .to_string()
}

/// A permission reply for `role`.
fn role(role: &str) -> String {
    serde_json::json!({"permission": "write", "role_name": role}).to_string()
}

/// GitHub's answer to a review request naming `logins`.
fn requested(logins: &[&str]) -> String {
    serde_json::json!({
        "number": PR,
        "requested_reviewers": logins
            .iter()
            .map(|login| serde_json::json!({"login": login, "type": "User"}))
            .collect::<Vec<_>>(),
        "requested_teams": [],
    })
    .to_string()
}

/// Scripts the reads up to the choice: the pull request opened by `author`, CODEOWNERS at the
/// base holding `codeowners`, `paths` changed, and the role reads of `roles`, in the order the
/// groups first name them.
fn script_reads(
    server: &Responder,
    author: &str,
    codeowners: &str,
    paths: &[&str],
    roles: &[&str],
) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, pull(author));
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, contents(".github/CODEOWNERS", codeowners));
    server.reply(200, files(paths));
    for name in roles {
        server.reply(200, role(name));
    }
}

/// Scripts the review request's mint and GitHub's answer naming `logins`.
fn script_request(server: &Responder, logins: &[&str]) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(201, requested(logins));
}

/// The review requests GitHub saw.
fn posts(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == REVIEWERS_PATH)
        .collect()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("the request body is JSON")
}

fn reviewers(logins: &[&str]) -> serde_json::Value {
    serde_json::json!({ "reviewers": logins })
}

/// The stderr lines that are notes.
fn notes(stderr: &str) -> Vec<&str> {
    stderr
        .lines()
        .filter(|line| line.starts_with(&format!("{PREFIX}note: ")))
        .collect()
}

/// Asserts a failure: `code`, nothing on stdout, no review request, and a last stderr line
/// from the subcommand.
fn assert_failed(outcome: &Outcome, code: u8, what: &str) {
    assert_eq!(outcome.code, code, "{what}: stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "", "{what}");
    let last = outcome.stderr.lines().last().unwrap_or_default();
    assert!(
        last.starts_with(PREFIX) && !last.contains("note: "),
        "{what}: stderr {:?}",
        outcome.stderr
    );
    assert!(
        posts(&outcome.requests).is_empty(),
        "{what}: {:?}",
        outcome.requests
    );
}

/// This repository's own CODEOWNERS differs from every file the tests script.
const CODEOWNERS: &str = "/a/ @alice @bob\n/b/ @bob\n/c/ @carol\n";

#[tokio::test]
async fn exactly_the_covering_set_is_requested_with_the_keeper_token() {
    let home = home();
    let server = Responder::start().await;
    script_reads(
        &server,
        &format!("{BEE_SLUG}[bot]"),
        CODEOWNERS,
        &["a/x.rs", "b/y.rs", "c/z.rs"],
        &["write", "write", "write"],
    );
    script_request(&server, &["bob", "carol"]);
    let vars = [("MSW_TOKEN", OsString::from(BEE_TOKEN))];
    let outcome = run_with(&home, &server, REPO, BASE, &vars).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "bob\ncarol\n");
    assert_eq!(outcome.stderr, "");
    let posted = posts(&outcome.requests);
    assert_eq!(posted.len(), 1, "{:?}", outcome.requests);
    assert_eq!(json(&posted[0].body), reviewers(&["bob", "carol"]));

    // Every call goes with the keeper's minted token, never the inherited one.
    let mints: Vec<serde_json::Value> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| json(&request.body)["permissions"].clone())
        .collect();
    assert_eq!(
        mints.last(),
        Some(&serde_json::json!({"pull_requests": "write", "metadata": "read"}))
    );
    for request in &outcome.requests {
        if !request.path.ends_with("/installation") && !request.path.ends_with("/access_tokens") {
            assert_eq!(
                request.header("authorization"),
                Some(format!("Bearer {KEEPER_TOKEN}").as_str()),
                "{request:?}"
            );
        }
        for (_, value) in &request.headers {
            assert!(!value.contains(BEE_TOKEN), "{request:?}");
        }
    }

    // CODEOWNERS is read at the base, and the config is not read at all.
    let reads: Vec<&Request> = outcome
        .requests
        .iter()
        .filter(|request| request.path.contains("/contents/"))
        .collect();
    assert_eq!(reads.len(), 1, "{reads:?}");
    assert!(reads[0].path.contains("CODEOWNERS"), "{reads:?}");
    assert!(reads[0].path.contains(&format!("ref={BASE}")), "{reads:?}");
    assert!(
        outcome
            .requests
            .iter()
            .all(|request| !request.path.contains("config.yaml")),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn a_second_run_requests_again_and_reads_no_reviews() {
    let home = home();
    let server = Responder::start().await;
    for _ in 0..2 {
        script_reads(
            &server,
            "dave",
            CODEOWNERS,
            &["a/x.rs", "b/y.rs", "c/z.rs"],
            &["write", "write", "write"],
        );
        script_request(&server, &["bob", "carol"]);
    }
    let first = run(&home, &server).await;
    let second = run(&home, &server).await;
    for outcome in [&first, &second] {
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, "bob\ncarol\n");
    }
    let posted = posts(&second.requests);
    assert_eq!(posted.len(), 2, "{:?}", second.requests);
    assert_eq!(posted[0].body, posted[1].body);
    assert!(
        second
            .requests
            .iter()
            .all(|request| !request.path.contains("/reviews")),
        "{:?}",
        second.requests
    );
}

#[tokio::test]
async fn a_group_only_the_author_owns_requests_the_rest_and_exits_3() {
    let home = home();
    let server = Responder::start().await;
    script_reads(
        &server,
        "alice",
        "/a/ @alice\n/b/ @bob\n",
        &["a/x.rs", "b/y.rs"],
        &["write"],
    );
    script_request(&server, &["bob"]);
    let outcome = run(&home, &server).await;
    assert_eq!(outcome.code, PARTIAL, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "bob\n");
    let posted = posts(&outcome.requests);
    assert_eq!(posted.len(), 1);
    assert_eq!(json(&posted[0].body), reviewers(&["bob"]));
    let notes = notes(&outcome.stderr);
    assert!(
        notes
            .iter()
            .any(|note| note.contains("alice is left out") && note.contains("opened the pull")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.contains("CODEOWNERS line 1 (/a/)")
                && note.contains("alice opened the pull request")),
        "{notes:?}"
    );
    let last = outcome.stderr.lines().last().unwrap();
    assert!(
        last.starts_with(PREFIX) && last.contains("review requested in part"),
        "{last:?}"
    );
}

#[tokio::test]
async fn a_group_whose_owner_cannot_write_requests_the_rest_and_exits_3() {
    let home = home();
    let server = Responder::start().await;
    script_reads(
        &server,
        "dave",
        "/a/ @reader\n/b/ @bob\n",
        &["a/x.rs", "b/y.rs"],
        &["read", "write"],
    );
    script_request(&server, &["bob"]);
    let outcome = run(&home, &server).await;
    assert_eq!(outcome.code, PARTIAL, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "bob\n");
    assert_eq!(json(&posts(&outcome.requests)[0].body), reviewers(&["bob"]));
    let notes = notes(&outcome.stderr);
    assert!(
        notes
            .iter()
            .any(|note| note.contains("CODEOWNERS line 1 (/a/)")
                && note.contains("reader has no write access")),
        "{notes:?}"
    );
}

#[tokio::test]
async fn a_team_only_group_beside_an_owned_one_is_left_to_github() {
    let home = home();
    let server = Responder::start().await;
    script_reads(
        &server,
        "dave",
        "/a/ @octo/core\n/b/ @bob\n",
        &["a/x.rs", "b/y.rs"],
        &["write"],
    );
    script_request(&server, &["bob"]);
    let outcome = run(&home, &server).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "bob\n");
    let notes = notes(&outcome.stderr);
    assert_eq!(notes.len(), 1, "{:?}", outcome.stderr);
    assert!(
        notes[0].contains("CODEOWNERS line 1 (/a/)") && notes[0].contains("left to GitHub"),
        "{notes:?}"
    );
}

#[tokio::test]
async fn the_author_or_an_owner_without_write_access_is_replaced_by_another_owner() {
    for (author, roles) in [("alice", vec!["write"]), ("dave", vec!["read", "write"])] {
        let home = home();
        let server = Responder::start().await;
        script_reads(&server, author, "/a/ @alice @bob\n", &["a/x.rs"], &roles);
        script_request(&server, &["bob"]);
        let outcome = run(&home, &server).await;
        assert_eq!(outcome.code, 0, "{author}: stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, "bob\n", "{author}");
        assert_eq!(json(&posts(&outcome.requests)[0].body), reviewers(&["bob"]));
        let notes = notes(&outcome.stderr);
        assert_eq!(notes.len(), 1, "{author}: {notes:?}");
        assert!(notes[0].contains("alice is left out"), "{notes:?}");
    }
}

#[tokio::test]
async fn nobody_left_to_ask_fails_and_sends_nothing() {
    let home = home();
    let server = Responder::start().await;
    script_reads(&server, "dave", "/a/ @reader\n", &["a/x.rs"], &["read"]);
    let outcome = run(&home, &server).await;
    assert_failed(&outcome, FAILED, "nobody left");
    assert!(
        outcome.stderr.contains("no review was requested"),
        "{:?}",
        outcome.stderr
    );
}

#[tokio::test]
async fn a_base_github_does_not_show_fails_naming_it() {
    let home = home();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, pull("dave"));
    script_mint(&server, KEEPER_TOKEN);
    server.reply(404, NOT_FOUND);
    server.reply(404, NOT_FOUND);
    let outcome = run(&home, &server).await;
    assert_failed(&outcome, FAILED, "unknown base");
    assert!(outcome.stderr.contains(BASE), "{:?}", outcome.stderr);
}

#[tokio::test]
async fn a_login_the_answer_leaves_out_fails_naming_it() {
    let home = home();
    let server = Responder::start().await;
    script_reads(
        &server,
        "dave",
        CODEOWNERS,
        &["a/x.rs", "b/y.rs", "c/z.rs"],
        &["write", "write", "write"],
    );
    script_request(&server, &["bob"]);
    let outcome = run(&home, &server).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(outcome.stderr.contains("carol"), "{:?}", outcome.stderr);
    assert_eq!(posts(&outcome.requests).len(), 1);
}

#[tokio::test]
async fn a_refused_request_fails() {
    let home = home();
    let server = Responder::start().await;
    script_reads(&server, "dave", "/a/ @bob\n", &["a/x.rs"], &["write"]);
    script_mint(&server, KEEPER_TOKEN);
    server.reply(
        422,
        r#"{"message": "Reviews may only be requested from collaborators."}"#,
    );
    let outcome = run(&home, &server).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.starts_with(PREFIX) && outcome.stderr.lines().count() == 1,
        "{:?}",
        outcome.stderr
    );
}

#[tokio::test]
async fn a_malformed_repo_or_base_is_refused_with_no_request() {
    for (repo, base) in [
        ("widgets", BASE),
        ("octo/widgets/x", BASE),
        (REPO, "master"),
        (REPO, "0123456"),
        (REPO, ""),
    ] {
        let home = home();
        let server = Responder::start().await;
        let outcome = run_with(&home, &server, repo, base, &[]).await;
        assert_failed(&outcome, REFUSED, &format!("{repo} {base}"));
        assert_eq!(outcome.stderr.lines().count(), 1, "{:?}", outcome.stderr);
        assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
    }
}

#[tokio::test]
async fn a_keeper_config_that_is_the_bees_sends_nothing() {
    let home = home();
    let bee = home.config("bee-app.json").into_os_string();
    let server = Responder::start().await;
    let outcome = run_with(&home, &server, REPO, BASE, &[("MSW_KEEPER_CONFIG", bee)]).await;
    assert_failed(&outcome, REFUSED, "the bee's config");
    assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
}

#[tokio::test]
async fn no_secret_reaches_the_output() {
    let home = home();
    let vars = [("MSW_TOKEN", OsString::from(BEE_TOKEN))];
    let mut outputs = Vec::new();
    let mut bearers = Vec::new();

    let server = Responder::start().await;
    script_reads(
        &server,
        "alice",
        "/a/ @alice\n/b/ @bob\n",
        &["a/x.rs", "b/y.rs"],
        &["write"],
    );
    script_request(&server, &["bob"]);
    let outcome = run_with(&home, &server, REPO, BASE, &vars).await;
    assert_eq!(outcome.code, PARTIAL);
    outputs.push(("partial", outcome.stdout, outcome.stderr));
    bearers.extend(outcome.requests.iter().filter_map(|request| {
        request
            .header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .map(str::to_owned)
    }));

    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(500, r#"{"message": "Server Error"}"#);
    let outcome = run_with(&home, &server, REPO, BASE, &vars).await;
    assert_eq!(outcome.code, FAILED);
    outputs.push(("failure", outcome.stdout, outcome.stderr));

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
