//! `mintswarm-server tool close-issue` against a stateful fake GitHub: a delivered close mints the
//! keeper's token in process, reads the issue, the record comment and the pull request, posts the
//! keyed note and closes the issue as completed with one PATCH; a superseded close closes as not
//! planned; a bad record URL, a repository the setup does not name and both closing flags at once
//! exit 2 with nothing sent; a refusal exits 1 with no write; an issue already closed exits 0
//! with nothing written; and no secret leaks on any path.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_server::records::RecordArgs;
use mintswarm_server::tool::close_issue::{self, FAILED, REFUSED, Request};
use serde_json::{Value, json};
use support::{Home, KEEPER_SLUG, assert_no_leak, binary, pem_body, private_key, windows};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const REPO: &str = "octo/widgets";
const ISSUE: u64 = 570;
const PR: u64 = 1688;
const BY: u64 = 1293;
const RECORD_ID: u64 = 7712;
const MERGE_COMMIT: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const PREFIX: &str = "mintswarm-server tool close-issue: ";
const DATE: &str = "Mon, 14 Dec 2026 12:00:00 GMT";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn record_url() -> String {
    format!("https://github.com/{REPO}/issues/{ISSUE}#issuecomment-{RECORD_ID}")
}

fn setup_text(repo: &str) -> String {
    format!(
        "project: widgets\n\
         repositories:\n  - {{ repo_key: widgets, repo: {repo}, work_branch: main }}\n\
         trackers:\n  - {{ tracker_key: issues, repo: {repo}, mapping: default }}\n\
         locations:\n  definitions: {{ repo: {repo}, ref: main, path: \".mintswarm\" }}\n  \
         settings: {{ repo: {repo}, ref: main, path: \".mintswarm\" }}\n\
         memories: {{ backend: github-branch, repo: {repo}, branch: mem }}\n\
         decision_tracker: issues\n"
    )
}

fn issue_json(number: u64, state: &str) -> Value {
    json!({
        "id": number * 1000, "number": number, "title": format!("Issue {number}"), "body": "",
        "state": state, "state_reason": if state == "open" { Value::Null } else { "completed".into() },
        "html_url": format!("https://github.com/{REPO}/issues/{number}"),
        "repository_url": format!("https://api.github.com/repos/{REPO}"),
        "user": {"login": "maintainer", "id": 5, "type": "User"},
        "labels": [], "type": {"id": 1, "name": "Task"},
        "created_at": "2026-12-10T09:00:00Z", "updated_at": "2026-12-10T09:00:00Z",
    })
}

fn comment_json(id: u64, issue: u64, login: &str, body: &str) -> Value {
    json!({
        "id": id, "html_url": format!("https://github.com/{REPO}/issues/{issue}#issuecomment-{id}"),
        "user": {"login": login, "id": 6, "type": if login.ends_with("[bot]") { "Bot" } else { "User" }},
        "body": body, "created_at": "2026-12-14T10:00:00Z", "updated_at": "2026-12-14T10:00:00Z",
    })
}

fn pull_json(merged: bool) -> Value {
    json!({
        "number": PR, "html_url": format!("https://github.com/{REPO}/pull/{PR}"),
        "title": "feat(core): the work", "state": if merged { "closed" } else { "open" },
        "draft": false, "body": "It lands.\n",
        "user": {"login": "mintswarm-dev-bee[bot]", "type": "Bot"},
        "created_at": "2026-12-01T09:00:00Z",
        "base": {"ref": "main"},
        "head": {"ref": format!("mintswarm/{PR}-work"), "sha": "a".repeat(40), "repo": {"full_name": REPO}},
        "labels": [],
        "mergeable": Value::Null, "mergeable_state": "unknown", "merged": merged,
        "merge_commit_sha": MERGE_COMMIT, "changed_files": 2,
        "merged_at": if merged { "2026-12-02T10:00:00Z".into() } else { Value::Null },
        "merged_by": if merged { json!({"login": keeper_login(), "type": "Bot"}) } else { Value::Null },
    })
}

/// A request the fake received.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: String,
    body: String,
}

/// The fake GitHub's state: issues by number, each issue's comments, the pull request, the
/// permissions of each token asked for, and every request.
#[derive(Default)]
struct State {
    issues: BTreeMap<u64, Value>,
    comments: BTreeMap<u64, Vec<Value>>,
    pull: Option<Value>,
    next_comment: u64,
    minted: Vec<Value>,
    seen: Vec<Seen>,
}

type Reply = (u16, String);

impl State {
    fn handle(&mut self, method: &str, full: &str, body: &str) -> Reply {
        let path = full.split_once('?').map_or(full, |(path, _)| path);
        let not_found = (404, r#"{"message": "Not Found"}"#.to_owned());
        let repo = format!("/repos/{REPO}");
        if method == "GET" && path == format!("{repo}/installation") {
            return (200, r#"{"id": 4242}"#.to_owned());
        }
        if method == "POST" && path == "/app/installations/4242/access_tokens" {
            let asked: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let permissions = asked.get("permissions").cloned().unwrap_or(json!({}));
            self.minted.push(permissions.clone());
            return (
                201,
                json!({"token": KEEPER_TOKEN, "expires_at": "2099-01-01T00:00:00Z",
                       "permissions": permissions})
                .to_string(),
            );
        }
        let Some(rest) = path.strip_prefix(&repo) else {
            return not_found;
        };
        if let Some(id) = rest.strip_prefix("/issues/comments/") {
            let id: u64 = id.parse().unwrap();
            return self
                .comments
                .values()
                .flatten()
                .find(|comment| comment["id"] == id)
                .map_or(not_found.clone(), |comment| (200, comment.to_string()));
        }
        if method == "GET" && rest == format!("/pulls/{PR}") {
            return self
                .pull
                .as_ref()
                .map_or(not_found.clone(), |pull| (200, pull.to_string()));
        }
        let Some(rest) = rest.strip_prefix("/issues/") else {
            return not_found;
        };
        let (number, leaf) = rest.split_once('/').unwrap_or((rest, ""));
        let Ok(number) = number.parse::<u64>() else {
            return not_found;
        };
        if !self.issues.contains_key(&number) {
            return not_found;
        }
        match (method, leaf) {
            ("GET", "") => (200, self.issues[&number].to_string()),
            ("PATCH", "") => {
                let sent: Value = serde_json::from_str(body).unwrap();
                let issue = self.issues.get_mut(&number).unwrap();
                issue["state"] = sent["state"].clone();
                issue["state_reason"] = sent["state_reason"].clone();
                (200, issue.to_string())
            }
            ("GET", "comments") => (
                200,
                json!(self.comments.get(&number).cloned().unwrap_or_default()).to_string(),
            ),
            ("POST", "comments") => {
                let sent: Value = serde_json::from_str(body).unwrap();
                self.next_comment += 1;
                let comment = comment_json(
                    self.next_comment,
                    number,
                    &keeper_login(),
                    sent["body"].as_str().unwrap(),
                );
                self.comments
                    .entry(number)
                    .or_default()
                    .push(comment.clone());
                (201, comment.to_string())
            }
            _ => not_found,
        }
    }
}

/// A fake GitHub on a local port, one connection a request, answering from [`State`].
struct FakeGitHub {
    base: String,
    state: Arc<Mutex<State>>,
}

impl FakeGitHub {
    async fn start(state: State) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(state));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let Some((method, path, headers, body)) = read_request(&mut stream).await else {
                    continue;
                };
                let (status, reply) = {
                    let mut state = shared.lock().unwrap();
                    state.seen.push(Seen {
                        method: method.clone(),
                        path: path.clone(),
                        authorization: headers
                            .iter()
                            .find(|(name, _)| name == "authorization")
                            .map(|(_, value)| value.clone())
                            .unwrap_or_default(),
                        body: body.clone(),
                    });
                    state.handle(&method, &path, &body)
                };
                let response = format!(
                    "HTTP/1.1 {status} Fake\r\nDate: {DATE}\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        Self { base, state }
    }

    fn seen(&self) -> Vec<Seen> {
        self.state.lock().unwrap().seen.clone()
    }

    fn minted(&self) -> Vec<Value> {
        self.state.lock().unwrap().minted.clone()
    }

    /// The requests other than a GET and the token mint's.
    fn writes(&self) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|seen| seen.method != "GET" && !seen.path.starts_with("/app/"))
            .collect()
    }
}

type Head = (String, String, Vec<(String, String)>, String);

async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Head> {
    let mut data = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            return None;
        }
        data.extend_from_slice(&buffer[..read]);
    };
    let head = String::from_utf8(data[..head_end].to_vec()).ok()?;
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let method = start.next()?.to_owned();
    let path = start.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut buffer).await.ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read]);
    }
    Some((
        method,
        path,
        headers,
        String::from_utf8_lossy(&body).into_owned(),
    ))
}

/// The fake with [`ISSUE`] in `state`, [`BY`] open, the keeper's steer record on [`ISSUE`]
/// and [`PR`], merged into `main` when `merged`.
fn world(state: &str, merged: bool) -> State {
    let mut world = State {
        next_comment: 100,
        ..State::default()
    };
    world.issues.insert(ISSUE, issue_json(ISSUE, state));
    world.issues.insert(BY, issue_json(BY, "open"));
    world.comments.insert(
        ISSUE,
        vec![comment_json(
            RECORD_ID,
            ISSUE,
            &keeper_login(),
            "<!-- mintswarm: steer -->\nQuestions and answers from the maintainer.\n",
        )],
    );
    world.pull = Some(pull_json(merged));
    world
}

struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
}

fn delivered() -> Request {
    Request {
        issue: ISSUE,
        repo: REPO.to_owned(),
        setup: std::path::PathBuf::new(),
        record_url: record_url(),
        delivered_by: Some(PR),
        superseded_by: None,
        records: RecordArgs::default(),
    }
}

/// Runs `request` with the setup file naming `setup_repo`.
async fn run(home: &Home, github: &FakeGitHub, mut request: Request, setup_repo: &str) -> Outcome {
    let setup = home.path().join("project-setup.yaml");
    std::fs::write(&setup, setup_text(setup_repo)).unwrap();
    request.records = RecordArgs {
        config: None,
        project_setup: Some(setup.clone()),
    };
    request.setup = setup;
    let source = MintSource {
        api_base: github.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = close_issue::run(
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
    };
    let pem = String::from_utf8_lossy(private_key()).into_owned();
    let mut needles = vec![KEEPER_TOKEN.to_owned(), pem.clone()];
    needles.extend(windows(&pem_body(private_key())));
    for (what, text) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
        assert_no_leak(what, text, &needles);
    }
    outcome
}

/// A home with the keeper's config only, and the fake on `state`.
async fn ready(state: State) -> (Home, FakeGitHub) {
    let home = Home::new();
    home.put_keeper();
    std::fs::remove_file(home.config("bee-app.json")).unwrap();
    (home, FakeGitHub::start(state).await)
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
async fn a_delivered_close_posts_the_note_and_patches_the_issue_closed_as_completed() {
    let (home, github) = ready(world("open", true)).await;
    let outcome = run(&home, &github, delivered(), REPO).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(
        outcome.stdout,
        format!(
            "closed: #{ISSUE} as completed\ncomment: https://github.com/{REPO}/issues/{ISSUE}#issuecomment-101\n"
        )
    );
    let seen = github.seen();
    let reads: Vec<String> = seen
        .iter()
        .filter(|s| s.method == "GET")
        .map(|s| s.path.split('?').next().unwrap().to_owned())
        .collect();
    for read in [
        format!("/repos/{REPO}/issues/{ISSUE}"),
        format!("/repos/{REPO}/issues/comments/{RECORD_ID}"),
        format!("/repos/{REPO}/pulls/{PR}"),
    ] {
        assert!(reads.contains(&read), "{read} not in {reads:?}");
    }
    let writes = github.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert_eq!(writes[0].method, "POST");
    assert_eq!(
        writes[0].path,
        format!("/repos/{REPO}/issues/{ISSUE}/comments")
    );
    let note: Value = serde_json::from_str(&writes[0].body).unwrap();
    let note = note["body"].as_str().unwrap();
    assert!(
        note.starts_with("<!-- mintswarm: note -->\n<!-- mintswarm: issue closed -->\n"),
        "{note}"
    );
    assert!(note.contains(&record_url()), "{note}");
    assert!(note.contains(MERGE_COMMIT), "{note}");
    assert_eq!(writes[1].method, "PATCH");
    assert_eq!(writes[1].path, format!("/repos/{REPO}/issues/{ISSUE}"));
    let patch: Value = serde_json::from_str(&writes[1].body).unwrap();
    assert_eq!(
        patch,
        json!({"state": "closed", "state_reason": "completed"})
    );
    for write in &writes {
        assert!(write.authorization.contains(KEEPER_TOKEN), "{}", write.path);
    }
    let minted = github.minted();
    for set in [
        json!({"issues": "read", "metadata": "read"}),
        json!({"checks": "read", "issues": "write", "pull_requests": "write",
               "statuses": "read", "metadata": "read"}),
        json!({"issues": "read", "pull_requests": "read", "contents": "read", "checks": "read",
               "statuses": "read", "metadata": "read"}),
    ] {
        assert!(minted.contains(&set), "{set} not in {minted:?}");
    }
}

#[tokio::test]
async fn a_superseded_close_patches_the_issue_closed_as_not_planned() {
    let (home, github) = ready(world("open", true)).await;
    let request = Request {
        delivered_by: None,
        superseded_by: Some(BY),
        ..delivered()
    };
    let outcome = run(&home, &github, request, REPO).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(
        outcome
            .stdout
            .starts_with(&format!("closed: #{ISSUE} as not_planned\ncomment: ")),
        "{}",
        outcome.stdout
    );
    let writes = github.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    let patch: Value = serde_json::from_str(&writes[1].body).unwrap();
    assert_eq!(
        patch,
        json!({"state": "closed", "state_reason": "not_planned"})
    );
}

#[tokio::test]
async fn an_issue_already_closed_exits_0_with_nothing_written() {
    let (home, github) = ready(world("closed", true)).await;
    let outcome = run(&home, &github, delivered(), REPO).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("already closed: #{ISSUE} (completed)\n")
    );
    assert!(github.writes().is_empty(), "{:?}", github.writes());
}

#[tokio::test]
async fn a_refusal_exits_1_with_no_write() {
    let (home, github) = ready(world("open", false)).await;
    let outcome = run(&home, &github, delivered(), REPO).await;
    assert_failed(&outcome, FAILED);
    assert!(
        outcome.stderr.starts_with(&format!("{PREFIX}refused: ")),
        "{}",
        outcome.stderr
    );
    assert!(github.writes().is_empty(), "{:?}", github.writes());
}

#[tokio::test]
async fn bad_arguments_and_setups_exit_2_with_nothing_sent() {
    let cases = [
        (
            "a record URL of another repository",
            Request {
                record_url: format!(
                    "https://github.com/octo/gadgets/issues/{ISSUE}#issuecomment-{RECORD_ID}"
                ),
                ..delivered()
            },
            REPO,
        ),
        (
            "a record URL without a comment",
            Request {
                record_url: format!("https://github.com/{REPO}/issues/{ISSUE}"),
                ..delivered()
            },
            REPO,
        ),
        (
            "a repository the setup does not name",
            delivered(),
            "octo/gadgets",
        ),
        (
            "both closing flags",
            Request {
                superseded_by: Some(BY),
                ..delivered()
            },
            REPO,
        ),
        (
            "neither closing flag",
            Request {
                delivered_by: None,
                ..delivered()
            },
            REPO,
        ),
        (
            "a bad repository",
            Request {
                repo: "widgets".to_owned(),
                ..delivered()
            },
            REPO,
        ),
    ];
    for (name, request, setup_repo) in cases {
        let (home, github) = ready(world("open", true)).await;
        let outcome = run(&home, &github, request, setup_repo).await;
        assert_failed(&outcome, REFUSED);
        assert!(github.seen().is_empty(), "{name}: {:?}", github.seen());
    }
}

#[test]
fn the_binary_refuses_both_closing_flags_with_exit_2() {
    let output = binary(
        &[
            "tool",
            "close-issue",
            "570",
            "--repo",
            REPO,
            "--setup",
            "setup.yaml",
            "--record-url",
            &record_url(),
            "--delivered-by",
            "1688",
            "--superseded-by",
            "1293",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}
