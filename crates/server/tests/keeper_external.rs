//! The keeper's external pull request subcommands against a scripted GitHub: `review post` posts
//! one `REQUEST_CHANGES` review with a line comment per line text whose finding is in the diff
//! when a finding is at or above `pipeline.clear` read at the base, and one `COMMENT` review
//! otherwise, dismissing only the keeper's own earlier `CHANGES_REQUESTED` reviews first; it
//! refuses a report or line text with a foreign marker before any request. `pr reopen` exits 3
//! when GitHub refuses, `pr close` closes, and `workflow-runs approve` approves only the runs
//! waiting on the given head.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::future::{Future, ready};
use std::sync::Mutex;
use std::time::Duration;

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_config::{LocationReader, Pins, load_project_config, load_project_setup};
use mintswarm_core::mint::MintSource;
use mintswarm_domain::data_kinds::WorkflowRunsData;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{AppRole, Location};
use mintswarm_domain::vcs::{Entry, EntryKind, Listing, RepoPath};
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::{pr, review, workflow_runs};
use serde_json::{Value, json};
use support::{Home, KEEPER_SLUG, script_mint, tracking_records};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const REPO: &str = "acme/widgets";
const HEAD: &str = "3333333333333333333333333333333333333333";
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const REVIEWS_PATH: &str = "/repos/acme/widgets/pulls/7/reviews";
const NOT_FOUND: &str = r#"{"message": "Not Found"}"#;
const PATCH: &str = "@@ -1,2 +1,4 @@\n fn gear() {\n+    turn();\n+    stop();\n }";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn source(server: &Responder, home: &Home) -> MintSource {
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

/// The project setup file naming [`REPO`] as the one repository and tracker, with both
/// locations in its `.mintswarm`.
fn setup_text() -> String {
    format!(
        "project: widgets\n\
         repositories:\n  - {{ repo_key: widgets, repo: {REPO}, work_branch: main }}\n\
         trackers:\n  - {{ tracker_key: issues, repo: {REPO}, mapping: default }}\n\
         locations:\n  definitions: {{ repo: {REPO}, ref: main, path: \".mintswarm\" }}\n  \
         settings: {{ repo: {REPO}, ref: main, path: \".mintswarm\" }}\n\
         memories: {{ backend: github-branch, repo: {REPO}, branch: mem }}\n\
         decision_tracker: issues\n"
    )
}

/// The base commit's `config.yaml`, with `pipeline.clear: minor`.
fn base_config() -> String {
    let config = REPO_CONFIG.replacen("clear: nit", "clear: minor", 1);
    assert!(config.contains("clear: minor"));
    config
}

/// What a load asked for: a file read, with what it gave, or a path listed.
enum Asked {
    Read(String, Option<String>),
    Listed(String),
}

/// Serves its config, [`base_config`] unless given another, as `.mintswarm/config.yaml` and
/// nothing else, recording what each read gave and each path listed, in order. It answers alike
/// for every location and commit, so a path it lists nothing at is absent everywhere.
struct Recorder {
    asked: Mutex<Vec<Asked>>,
    config: String,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::serving(base_config())
    }
}

impl Recorder {
    /// The recorder serving `config`.
    fn serving(config: String) -> Self {
        Self {
            asked: Mutex::default(),
            config,
        }
    }
}

impl LocationReader for Recorder {
    fn read(
        &self,
        _location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let path = String::from_utf8(path.0.clone()).unwrap();
        let text = (path == ".mintswarm/config.yaml").then(|| self.config.clone());
        let read = Asked::Read(path, text.clone());
        self.asked.lock().unwrap().push(read);
        ready(Ok(text.map(String::into_bytes)))
    }

    fn list(
        &self,
        _location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send {
        let config = Entry {
            path: RepoPath(b".mintswarm/config.yaml".to_vec()),
            kind: EntryKind::File,
        };
        let listed = Asked::Listed(String::from_utf8(path.0.clone()).unwrap());
        self.asked.lock().unwrap().push(listed);
        ready(Ok(Listing::of_entries(path, [config])))
    }
}

#[tokio::test]
async fn the_recorder_lists_its_one_file() {
    let record = load_project_setup(&setup_text())
        .unwrap()
        .into_record()
        .unwrap();
    let recorder = Recorder::default();
    let path = |text: &str| RepoPath(text.as_bytes().to_vec());
    let base = RevId(BASE.to_owned());
    for (dir, files) in [(".mintswarm", 1), ("", 1), (".mint", 0)] {
        let listed = recorder
            .list(record.definitions(), &base, &path(dir))
            .await
            .unwrap();
        let expected = vec![path(".mintswarm/config.yaml"); files];
        assert_eq!(listed.files, expected, "{dir}");
    }
    let asked = recorder.asked.into_inner().unwrap();
    assert!(asked.iter().all(|asked| matches!(asked, Asked::Listed(_))));
}

/// The slug-to-role pairs `review post` loads the project config with: the keeper config's slug,
/// with no bee config beside it.
fn keeper_pairs() -> Vec<(String, AppRole)> {
    vec![(KEEPER_SLUG.to_owned(), AppRole::Keeper)]
}

/// Scripts the read mint and the project config load at [`BASE`] as the keeper reads it: each
/// file the loader reads, found, or missing at a commit GitHub knows, and the trees that show no
/// ceiling.
async fn script_config(server: &Responder) {
    let record = load_project_setup(&setup_text())
        .unwrap()
        .into_record()
        .unwrap();
    let recorder = Recorder::default();
    let pins = Pins {
        definitions: RevId(BASE.to_owned()),
        settings: RevId(BASE.to_owned()),
    };
    let config = load_project_config(&recorder, &record, &pins, Some(&keeper_pairs()))
        .await
        .unwrap();
    let view = config
        .view(&record.repositories()[0].repo_key)
        .expect("a view");
    assert_eq!(
        view.config().review_clear(),
        mintswarm_config::ReviewClear::Minor
    );
    script_reads(server, recorder);
}

/// Scripts the read mint and the replies to what `recorder` was asked, in order.
fn script_reads(server: &Responder, recorder: Recorder) {
    script_mint(server, KEEPER_TOKEN);
    for asked in recorder.asked.into_inner().unwrap() {
        match asked {
            Asked::Read(path, Some(text)) => server.reply(200, contents(&path, &text)),
            Asked::Read(_, None) => {
                server.reply(404, NOT_FOUND);
                server.reply(200, format!(r#"{{"sha": "{BASE}"}}"#));
            }
            // The commit's tree, then the location's, which has no such file.
            Asked::Listed(path) => {
                assert_eq!(path, ".mintswarm/ceiling.yaml");
                server.reply(200, tree(".mintswarm", "040000", "tree"));
                server.reply(200, tree("config.yaml", "100644", "blob"));
            }
        }
    }
}

/// A tree reply with one entry, whose sha is [`BASE`].
fn tree(path: &str, mode: &str, kind: &str) -> String {
    let entry = json!({ "path": path, "mode": mode, "type": kind, "sha": BASE });
    json!({ "sha": BASE, "tree": [entry], "truncated": false }).to_string()
}

/// A contents reply holding `text`.
fn contents(path: &str, text: &str) -> String {
    json!({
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

/// Pull request 7, its base branch `master`.
fn pull() -> String {
    json!({
        "number": 7, "html_url": "https://github.com/acme/widgets/pull/7",
        "title": "feat(widgets): add the gear", "state": "open",
        "head": { "ref": "gear", "sha": HEAD, "repo": { "full_name": "ada/widgets" } },
        "base": { "ref": "master" },
        "labels": [], "merged": false, "changed_files": 2,
    })
    .to_string()
}

/// The comparison of `master` with [`HEAD`]: `src/gear.rs` with [`PATCH`], and a file without
/// a patch.
fn diff() -> String {
    json!({
        "status": "ahead",
        "files": [
            { "filename": "src/gear.rs", "status": "modified", "patch": PATCH },
            { "filename": "assets/gear.png", "status": "added" },
        ],
    })
    .to_string()
}

/// A review as GitHub lists or returns it.
fn review_json(id: u64, login: &str, state: &str, body: &str) -> Value {
    json!({
        "id": id,
        "user": { "login": login, "type": "Bot" },
        "body": body,
        "state": state,
        "submitted_at": "2026-12-07T10:00:00Z",
        "commit_id": HEAD,
        "html_url": format!("https://github.com/acme/widgets/pull/7#pullrequestreview-{id}"),
    })
}

/// A review document holding `findings`, each `(id, severity, location)`.
fn review_document(findings: &[(&str, &str, &str)]) -> String {
    let mut text =
        "---\nstatus: complete\nartefact: review\nquestions: []\nreason: \"\"\n".to_owned();
    if findings.is_empty() {
        text.push_str("findings: []\n");
    } else {
        text.push_str("findings:\n");
        for (id, severity, location) in findings {
            text.push_str(&format!(
                "  - {{id: {id}, severity: {severity}, location: \"{location}\", claim: c, \
                 evidence: e, suggested_fix: s}}\n"
            ));
        }
    }
    text.push_str("---\n# Review\n");
    text
}

/// One run: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

impl Outcome {
    /// The writes GitHub saw, without the token mints.
    fn writes(&self) -> Vec<&Request> {
        self.requests
            .iter()
            .filter(|request| request.method != "GET" && !request.path.ends_with("/access_tokens"))
            .collect()
    }
}

/// Runs `review post` on PR 7 with `findings`, `report` and `lines` (index and body).
async fn post_review(
    home: &Home,
    server: &Responder,
    findings: &[(&str, &str, &str)],
    report: &str,
    lines: &[(u32, &str)],
) -> Outcome {
    let dir = home.path();
    let setup = dir.join("setup.yaml");
    std::fs::write(&setup, setup_text()).unwrap();
    let review_file = dir.join("review.md");
    std::fs::write(&review_file, review_document(findings)).unwrap();
    let body_file = dir.join("report.md");
    std::fs::write(&body_file, report).unwrap();
    let lines_file = dir.join("lines.json");
    let texts: Vec<_> = lines
        .iter()
        .map(|(index, body)| json!({ "index": index, "body": body }))
        .collect();
    std::fs::write(&lines_file, json!({ "texts": texts }).to_string()).unwrap();
    let request = review::Request {
        repo: REPO.to_owned(),
        pr: 7,
        head: HEAD.to_owned(),
        base: BASE.to_owned(),
        setup,
        review: review_file,
        body_file,
        lines: Some(lines_file),
        records: tracking_records(home.path(), REPO),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = review::run(
        &request,
        &source(server, home),
        |_| None,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
        requests: server.requests(),
    }
}

/// The review submissions among `requests`, as their JSON bodies.
fn submissions(requests: &[&Request]) -> Vec<Value> {
    requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == REVIEWS_PATH)
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect()
}

#[tokio::test]
async fn a_finding_at_or_above_clear_requests_changes_with_line_comments_in_the_diff() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_config(&server).await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, pull());
    server.reply(200, diff());
    server.reply(
        200,
        review_json(90, &keeper_login(), "CHANGES_REQUESTED", "The report.").to_string(),
    );
    let outcome = post_review(
        &home,
        &server,
        &[
            ("f1", "major", "src/gear.rs:2"),
            ("f2", "nit", "src/gear.rs:3"),
            ("f3", "nit", "src/gear.rs:40"),
        ],
        "The report.",
        &[(0, "Turn it."), (1, "Stop it."), (2, "Out of the diff.")],
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        "event: request_changes\n\
         review: https://github.com/acme/widgets/pull/7#pullrequestreview-90\n"
    );
    let writes = outcome.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(
        outcome
            .requests
            .iter()
            .any(|request| request.path == format!("/repos/acme/widgets/compare/master...{HEAD}"))
    );
    assert_eq!(
        submissions(&writes),
        [json!({
            "commit_id": HEAD,
            "body": "The report.",
            "event": "REQUEST_CHANGES",
            "comments": [
                { "path": "src/gear.rs", "line": 2, "side": "RIGHT", "body": "Turn it." },
                { "path": "src/gear.rs", "line": 3, "side": "RIGHT", "body": "Stop it." },
            ],
        })]
    );
    assert!(
        !outcome
            .requests
            .iter()
            .any(|request| request.path.contains("/reviews?")),
        "a REQUEST_CHANGES review reads no reviews to dismiss"
    );
}

#[tokio::test]
async fn findings_below_clear_comment_and_dismiss_only_the_keepers_change_requests() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_config(&server).await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, pull());
    server.reply(200, diff());
    server.reply(
        200,
        json!([
            review_json(11, &keeper_login(), "CHANGES_REQUESTED", "Earlier."),
            review_json(12, &keeper_login(), "COMMENTED", "Earlier still."),
            review_json(13, "maintainer", "CHANGES_REQUESTED", "Mine."),
        ])
        .to_string(),
    );
    server.reply(
        200,
        review_json(11, &keeper_login(), "DISMISSED", "Earlier.").to_string(),
    );
    server.reply(
        200,
        review_json(91, &keeper_login(), "COMMENTED", "The report.").to_string(),
    );
    let outcome = post_review(
        &home,
        &server,
        &[("f1", "nit", "src/gear.rs:2")],
        "The report.",
        &[(0, "Polish it.")],
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(
        outcome.stdout.starts_with("event: comment\n"),
        "{}",
        outcome.stdout
    );
    let writes = outcome.writes();
    let shown: Vec<_> = writes
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect();
    assert_eq!(
        shown,
        [
            format!("PUT {REVIEWS_PATH}/11/dismissals"),
            format!("POST {REVIEWS_PATH}"),
        ]
    );
    let sent = submissions(&writes);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["event"], "COMMENT");
    assert_eq!(sent[0]["commit_id"], HEAD);
    assert_eq!(sent[0]["comments"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn no_findings_post_one_comment_review() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_config(&server).await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, pull());
    server.reply(200, diff());
    server.reply(200, "[]");
    server.reply(
        200,
        review_json(92, &keeper_login(), "COMMENTED", "All clear.").to_string(),
    );
    let outcome = post_review(&home, &server, &[], "All clear.", &[]).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let writes = outcome.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert_eq!(
        submissions(&writes),
        [json!({ "commit_id": HEAD, "body": "All clear.", "event": "COMMENT" })]
    );
}

#[tokio::test]
async fn a_base_config_naming_an_unpaired_slug_is_refused_with_nothing_posted() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let config = base_config().replacen(
        &format!("apps: [{KEEPER_SLUG}]"),
        "apps: [another-keeper]",
        1,
    );
    assert!(config.contains("another-keeper"));
    // The reads of the config load are scripted from a load without pairs, which leaves the
    // slug unmapped; the keeper's load, with the keeper config's pair, refuses it.
    let record = load_project_setup(&setup_text())
        .unwrap()
        .into_record()
        .unwrap();
    let recorder = Recorder::serving(config);
    let pins = Pins {
        definitions: RevId(BASE.to_owned()),
        settings: RevId(BASE.to_owned()),
    };
    load_project_config(&recorder, &record, &pins, None)
        .await
        .unwrap();
    script_reads(&server, recorder);
    let finding = [("f1", "major", "src/gear.rs:2")];
    let outcome = post_review(&home, &server, &finding, "The report.", &[(0, "Fine.")]).await;
    assert_eq!(outcome.code, review::REFUSED, "stderr {:?}", outcome.stderr);
    assert!(outcome.writes().is_empty(), "{:?}", outcome.writes());
}

#[tokio::test]
async fn a_foreign_marker_in_the_report_or_a_line_text_is_refused_before_any_request() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let marker = "<!-- mintswarm: steer -->";
    let finding = [("f1", "major", "src/gear.rs:2")];
    for (report, line) in [
        (format!("The report.\n{marker}\n"), "Fine."),
        ("The report.\n".to_owned(), marker),
    ] {
        let outcome = post_review(&home, &server, &finding, &report, &[(0, line)]).await;
        assert_eq!(outcome.code, review::REFUSED, "stderr {:?}", outcome.stderr);
        assert!(
            outcome.stderr.starts_with("mintswarm-server review post: ")
                && outcome.stderr.matches('\n').count() == 1,
            "{:?}",
            outcome.stderr
        );
        assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
    }
}

/// Runs `pr close` or `pr reopen` on PR 7: its exit code and stderr.
async fn run_state(home: &Home, server: &Responder, action: pr::Action) -> (u8, String) {
    let request = pr::Request {
        repo: REPO.to_owned(),
        pr: 7,
        records: tracking_records(home.path(), REPO),
    };
    let mut stderr = Vec::new();
    let code = pr::run_state(
        action,
        &request,
        &source(server, home),
        |_| None,
        home.key_env(),
        &mut stderr,
    )
    .await;
    (code, String::from_utf8(stderr).unwrap())
}

#[tokio::test]
async fn a_refused_reopen_exits_3_and_close_and_reopen_set_the_state() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(422, r#"{"message": "Validation Failed"}"#);
    let (code, stderr) = run_state(&home, &server, pr::Action::Reopen).await;
    assert_eq!(code, pr::REOPEN_REFUSED, "stderr {stderr:?}");
    assert!(
        stderr.starts_with("mintswarm-server pr reopen: ") && stderr.matches('\n').count() == 1,
        "{stderr:?}"
    );

    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, pull());
    let (code, stderr) = run_state(&home, &server, pr::Action::Reopen).await;
    assert_eq!(code, 0, "stderr {stderr:?}");

    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, pull());
    let (code, stderr) = run_state(&home, &server, pr::Action::Close).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    let requests = server.requests();
    let patch = requests
        .iter()
        .find(|request| request.method == "PATCH")
        .expect("a PATCH");
    assert_eq!(patch.path, "/repos/acme/widgets/pulls/7");
    let sent: Value = serde_json::from_str(&patch.body).unwrap();
    assert_eq!(sent, json!({ "state": "closed" }));
}

/// Runs `workflow-runs approve` on PR 7 with `head`: its exit code, stdout and stderr.
async fn approve(home: &Home, server: &Responder, head: &str) -> (u8, String, String) {
    let request = workflow_runs::Request {
        repo: REPO.to_owned(),
        pr: 7,
        head: head.to_owned(),
        records: tracking_records(home.path(), REPO),
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = workflow_runs::run(
        &request,
        &source(server, home),
        |_| None,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    (
        code,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

#[tokio::test]
async fn only_runs_waiting_on_the_head_are_approved() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    let url = "https://github.com/acme/widgets/actions/runs/901";
    server.reply(
        200,
        json!({ "total_count": 2, "workflow_runs": [
            { "id": 901, "name": "gates", "html_url": url,
              "status": "action_required", "conclusion": null },
            { "id": 902, "name": "lint", "html_url": "https://github.com/acme/widgets/actions/runs/902",
              "status": "completed", "conclusion": "success" },
        ]})
        .to_string(),
    );
    server.reply(201, "{}");
    let (code, stdout, stderr) = approve(&home, &server, HEAD).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    let printed: WorkflowRunsData = serde_json::from_str(&stdout).unwrap();
    assert_eq!(printed.approved.len(), 1);
    assert_eq!(printed.approved[0].id.get(), 901);
    assert_eq!(printed.approved[0].name, "gates");
    assert_eq!(printed.approved[0].url, url);
    let requests = server.requests();
    let posts: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && !request.path.ends_with("/access_tokens"))
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(posts, ["/repos/acme/widgets/actions/runs/901/approve"]);
    assert!(
        requests
            .iter()
            .any(|request| request.path.contains(&format!("head_sha={HEAD}")))
    );
    assert!(
        !requests
            .iter()
            .any(|request| request.path.contains("/pulls"))
    );
}

#[tokio::test]
async fn no_waiting_run_prints_an_empty_list_and_a_bad_head_is_refused() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(
        200,
        json!({ "total_count": 0, "workflow_runs": [] }).to_string(),
    );
    let (code, stdout, stderr) = approve(&home, &server, HEAD).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    assert_eq!(stdout, "{\"approved\":[]}\n");
    assert!(
        !server
            .requests()
            .iter()
            .any(|request| request.path.ends_with("/approve"))
    );

    let server = Responder::start().await;
    let (code, stdout, stderr) = approve(&home, &server, "HEAD").await;
    assert_eq!(code, workflow_runs::REFUSED, "stderr {stderr:?}");
    assert!(stdout.is_empty());
    assert!(server.requests().is_empty());
}
