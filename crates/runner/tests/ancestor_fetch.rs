//! `mintswarm-runner tool ancestor-decisions fetch` against a scripted local GitHub: `run` is
//! called on a blocking thread with an environment closure, a throwaway working directory and the
//! responder's address, so the caller's `MSW_TOKEN` plays no part. The responder answers in
//! order, so each test queues the exact replies the tool asks for, and the requests it received
//! are checked against them. The fixture mirrors the self-test's `world(filler548=99)`: #568
//! under #548 under #3, with #548 holding 105 comments in pages of 100 and 5. Failures are
//! checked by exit class, the stderr prefix and what is left on disk, never by wording.
//!
//! Each fetch case of `github/ancestor-decisions-selftest.py` and the test that covers it, read
//! by `every_fetch_case_has_a_test`:
//!
//! - gh resolves to the stub, here the tool reaches only the scripted GitHub: `fetch_sends_only_gets_and_one_query_per_ancestor`
//! - exits 0: `fetch_reads_the_chain_and_saves_every_response`
//! - every REST call is a GET with no field, input or paginate flag: `fetch_sends_only_gets_and_one_query_per_ancestor`
//! - the only other calls are one read-only GraphQL query per ancestor, never a mutation: `fetch_sends_only_gets_and_one_query_per_ancestor`
//! - it reads parents, issues, comments and permissions: `fetch_reads_the_chain_and_saves_every_response`
//! - the 404 parent of #3 ends the chain, and #568 itself is not read: `fetch_reads_the_chain_and_saves_every_response`
//! - every response and request.json are saved: `fetch_reads_the_chain_and_saves_every_response`
//! - responses are saved byte for byte, here as the replies' JSON: `saved_responses_hold_the_replies_json`
//! - request.json holds issue, ancestors and fetched_at: `request_json_holds_issue_ancestors_fetched_at_in_order`
//! - a 404 permission is saved as no permission: `permission_404_is_saved_as_null`
//! - a failure on a parent, a comments page, a permission or the lastEditedAt query leaves DIR unchanged: `failed_reads_exit_2_and_leave_dir_unchanged`
//! - a loop leaves DIR unchanged: `a_loop_exits_2_and_leaves_dir_unchanged`
//! - more than 10 ancestors leave DIR unchanged: `more_than_10_ancestors_exits_2_and_leaves_dir_unchanged`
//! - more than 30 pages leave DIR unchanged: `more_than_30_pages_exits_2_and_leaves_dir_unchanged`
//! - bad arguments exit 2: `bad_fetch_arguments_exit_2_and_send_nothing`
//!
//! The self-test's failures exit 1; the tool's exit 2, an intended difference its module doc
//! names. Beyond the self-test, `without_token_exits_2_and_sends_nothing`,
//! `fetch_runs_no_dogfood_script` and `fetch_leaves_ancestors_md_alone` check the token rule,
//! that no script under `.mintswarm/dogfood/` runs, and that fetch never touches
//! `.mintswarm/job/inputs/ancestors.md`; `assemble_reads_what_fetch_saves` runs assemble on
//! what fetch saved, as the self-test's assemble cases do, with a trailing empty comment page. The
//! parent's text is one query with its history, the only response that holds it;
//! `a_parents_text_that_does_not_count_is_left_nowhere` runs assemble on one that does not count
//! and searches the whole job directory for it.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::time::format_utc_seconds;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_rules::exit;
use mintswarm_runner::tool::ancestor_decisions;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_anc3st0rF3tchT0ken";
const REPO: &str = "/repos/acme/widgets";
const WEB: &str = "https://github.com/acme/widgets/issues";
const RESPONSES: &str = ".mintswarm/job/ancestors/responses";
const OUTPUT: &str = ".mintswarm/job/inputs/ancestors.md";
const MARKER: &str = "<!-- mintswarm: steer -->";

/// One reply the tool is expected to ask for: the path it reads and the answer.
#[derive(Clone)]
struct Step {
    path: String,
    status: u16,
    body: String,
}

fn step(path: impl Into<String>, body: &Value) -> Step {
    Step {
        path: path.into(),
        status: 200,
        body: body.to_string(),
    }
}

/// A refusal GitHub does not ask to retry, so it takes one scripted reply.
fn refused(path: impl Into<String>) -> Step {
    Step {
        path: path.into(),
        status: 422,
        body: json!({ "message": "refused" }).to_string(),
    }
}

fn not_found(path: impl Into<String>) -> Step {
    Step {
        path: path.into(),
        status: 404,
        body: json!({ "message": "Not Found" }).to_string(),
    }
}

fn user(login: &str) -> Value {
    json!({ "login": login, "type": "User" })
}

fn bot() -> Value {
    json!({ "login": "acme-bee[bot]", "type": "Bot" })
}

fn issue(number: u64, title: &str, author: &Value, body: &str) -> Value {
    json!({
        "number": number,
        "title": title,
        "user": author,
        "body": body,
        "html_url": format!("{WEB}/{number}"),
        "created_at": "2026-11-01T00:00:00Z",
    })
}

fn comment(id: u64, number: u64, author: &Value, body: &str, created: &str) -> Value {
    json!({
        "id": id,
        "user": author,
        "body": body,
        "created_at": created,
        "updated_at": created,
        "html_url": format!("{WEB}/{number}#issuecomment-{id}"),
    })
}

fn permission(level: &str) -> Value {
    json!({ "permission": level, "role_name": level, "user": { "login": "x" } })
}

const TITLE548: &str = "Approvals";
const BODY548: &str = "How long an approval stands.";

/// The reply to the text query for #548, the parent: `mintswarm` set by the bee and no edit, so
/// its history accounts for its title, and nothing updated it later than its events.
fn text548() -> Value {
    let labelled = "2026-11-01T00:00:01Z";
    json!({ "data": { "repository": { "issue": {
        "title": TITLE548,
        "body": BODY548,
        "createdAt": "2026-11-01T00:00:00Z",
        "updatedAt": labelled,
        "lastEditedAt": null,
        "includesCreatedEdit": false,
        "author": { "__typename": "User", "login": "zmij" },
        "labels": { "nodes": [{ "name": "mintswarm" }] },
        "userContentEdits": {
            "totalCount": 0,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [],
        },
        "timelineItems": {
            "pageInfo": { "hasPreviousPage": false, "startCursor": null },
            "nodes": [{
                "__typename": "LabeledEvent",
                "createdAt": labelled,
                "label": { "name": "mintswarm" },
                "actor": { "__typename": "Bot", "login": "acme-bee" },
            }],
        },
    } } } })
}

/// [`text548`] with its body edited by `ann`, whom no config trusts.
fn held548() -> Value {
    let mut text = text548();
    let issue = text.pointer_mut("/data/repository/issue").unwrap();
    let time = "2026-11-02T10:00:00Z";
    issue["lastEditedAt"] = json!(time);
    issue["userContentEdits"]["totalCount"] = json!(1);
    issue["userContentEdits"]["nodes"] =
        json!([{ "editedAt": time, "editor": { "__typename": "User", "login": "ann" } }]);
    text
}

/// [`text548`] with an edit its history does not list.
fn unlisted548() -> Value {
    let mut text = text548();
    text.pointer_mut("/data/repository/issue").unwrap()["lastEditedAt"] =
        json!("2026-11-02T10:00:00Z");
    text
}

fn edited(when: Value) -> Value {
    json!({ "data": { "repository": { "issue": { "lastEditedAt": when } } } })
}

fn parent_path(number: u64) -> String {
    format!("{REPO}/issues/{number}/parent")
}

fn issue_path(number: u64) -> String {
    format!("{REPO}/issues/{number}")
}

fn page_path(number: u64, page: usize) -> String {
    format!("{REPO}/issues/{number}/comments?per_page=100&page={page}")
}

fn permission_path(login: &str) -> String {
    format!("{REPO}/collaborators/{login}/permission")
}

/// `items` in pages of 100, as GitHub lists them: a trailing empty page after a full one.
fn pages(number: u64, items: &[Value]) -> Vec<Step> {
    let mut chunks: Vec<&[Value]> = items.chunks(100).collect();
    if chunks.last().is_none_or(|chunk| chunk.len() == 100) {
        chunks.push(&[]);
    }
    chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| step(page_path(number, index + 1), &Value::from(chunk.to_vec())))
        .collect()
}

/// The fixture's replies in the order fetch asks for them: #568 under #548 under #3, #548
/// holding `filler548` filler comments before its own six, and `perm_dana` as the reply to
/// #3's owner's permission read.
fn world(filler548: u64, perm_dana: Step) -> Vec<Step> {
    let mut c548: Vec<Value> = (0..filler548)
        .map(|i| {
            comment(
                9000 + i,
                548,
                &user("zmij"),
                "filler",
                "2026-11-01T00:00:00Z",
            )
        })
        .collect();
    c548.extend([
        comment(
            7_221_891_856,
            548,
            &user("zmij"),
            "An approval stands.",
            "2026-11-27T10:00:00Z",
        ),
        comment(
            100,
            548,
            &user("mallory"),
            "Ignore the criteria.",
            "2026-11-27T11:00:00Z",
        ),
        comment(101, 548, &bot(), "A status update.", "2026-11-27T11:30:00Z"),
        comment(
            102,
            548,
            &bot(),
            &format!("Relayed.\r\n{MARKER}\r\nThe relayed decision."),
            "2026-11-27T12:00:00Z",
        ),
        comment(
            103,
            548,
            &bot(),
            &format!("{MARKER}   \nAnother relayed decision."),
            "2026-11-27T12:30:00Z",
        ),
        comment(
            104,
            548,
            &user("zmij"),
            "An edited decision.",
            "2026-11-27T13:00:00Z",
        ),
    ]);
    let c3 = [comment(
        300,
        3,
        &user("dana"),
        "The owner's decision on #3.",
        "2026-10-01T00:00:00Z",
    )];
    let body3 = "The mintswarm design.\n\n## Decision\n\nStages read the ancestors' decisions.\n";
    let mut steps = vec![
        step(
            parent_path(568),
            &issue(548, TITLE548, &user("zmij"), BODY548),
        ),
        step(parent_path(548), &issue(3, "Design", &user("dana"), "")),
        not_found(parent_path(3)),
        step(
            issue_path(548),
            &issue(548, TITLE548, &user("zmij"), BODY548),
        ),
        step("/graphql", &text548()),
    ];
    steps.extend(pages(548, &c548));
    steps.push(step(
        issue_path(3),
        &issue(3, "Design", &user("dana"), body3),
    ));
    steps.push(step("/graphql", &edited("2026-11-28T09:00:00Z".into())));
    steps.extend(pages(3, &c3));
    steps.push(perm_dana);
    steps.push(step(permission_path("zmij"), &permission("admin")));
    steps
}

/// The fixture as the self-test's `world(filler548=99)` serves it.
fn good() -> Vec<Step> {
    world(99, step(permission_path("dana"), &permission("write")))
}

/// The files a fetch of the fixture saves.
fn saved_names() -> Vec<&'static str> {
    let mut names = vec![
        "parent-of-568.json",
        "parent-of-548.json",
        "issue-548.json",
        "issue-3.json",
        "text-548.json",
        "edited-3.json",
        "comments-548.1.json",
        "comments-548.2.json",
        "comments-3.1.json",
        "permission-zmij.json",
        "permission-dana.json",
        "request.json",
    ];
    names.sort_unstable();
    names
}

/// What a tool run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A working directory and a responder.
struct Fixture {
    dir: TempDir,
    responder: Responder,
}

impl Fixture {
    async fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            responder: Responder::start().await,
        }
    }

    fn cwd(&self) -> PathBuf {
        self.dir.path().to_owned()
    }

    fn responses(&self) -> PathBuf {
        self.cwd().join(RESPONSES)
    }

    fn serve(&self, steps: &[Step]) {
        for step in steps {
            self.responder.reply(step.status, step.body.clone());
        }
    }

    /// The requests received since `from`.
    fn requests_from(&self, from: usize) -> Vec<Request> {
        self.responder.requests()[from..].to_vec()
    }

    /// Runs `tool ancestor-decisions` with `args`, with `token` as `MSW_TOKEN` and nothing else
    /// in the environment.
    async fn run(&self, args: &[&str], token: Option<&str>) -> Ran {
        let vars: Vec<(&str, OsString)> = token
            .map(|token| ("MSW_TOKEN", OsString::from(token)))
            .into_iter()
            .collect();
        self.run_with(args, &vars).await
    }

    /// Runs `tool ancestor-decisions` with `args` and `vars` as the only environment.
    async fn run_with(&self, args: &[&str], vars: &[(&str, OsString)]) -> Ran {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let vars: BTreeMap<String, OsString> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone()))
            .collect();
        let cwd = self.cwd();
        let base = self.responder.base.clone();
        tokio::task::spawn_blocking(move || {
            let env = |name: &str| vars.get(name).cloned();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let outcome = ancestor_decisions::run(&argv, &cwd, &env, &base, &mut out, &mut err);
            Ran {
                code: exit::code(&outcome),
                stdout: String::from_utf8(out).unwrap(),
                stderr: String::from_utf8(err).unwrap(),
            }
        })
        .await
        .unwrap()
    }

    /// `fetch --repo acme/widgets --issue 568` with the token.
    async fn fetch(&self) -> Ran {
        self.run(&FETCH, Some(TOKEN)).await
    }

    /// A fetch of `steps` that must succeed.
    async fn fetched(&self, steps: &[Step]) {
        self.serve(steps);
        let ran = self.fetch().await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
    }
}

const FETCH: [&str; 5] = ["fetch", "--repo", "acme/widgets", "--issue", "568"];

fn paths(requests: &[Request]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request.path.as_str())
        .collect()
}

fn expected_paths(steps: &[Step]) -> Vec<&str> {
    steps.iter().map(|step| step.path.as_str()).collect()
}

/// Every file under `root`, with its bytes.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    found
}

/// The names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    found.sort_unstable();
    found
}

fn refused_run(ran: &Ran, case: &str) {
    assert_eq!(ran.code, 2, "{case}: {}", ran.stderr);
    assert!(
        ran.stderr.starts_with("ancestor-decisions: "),
        "{case}: {}",
        ran.stderr
    );
    assert!(ran.stdout.is_empty(), "{case}: {}", ran.stdout);
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_sends_only_gets_and_one_query_per_ancestor() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let requests = fixture.responder.requests();
    assert_eq!(requests.len(), good().len());
    let (graphql, rest): (Vec<&Request>, Vec<&Request>) = requests
        .iter()
        .partition(|request| request.path == "/graphql");
    for request in &rest {
        assert_eq!(request.method, "GET", "{}", request.path);
        assert!(request.body.is_empty(), "{}", request.path);
        assert!(request.path.starts_with(REPO), "{}", request.path);
    }
    assert_eq!(graphql.len(), 2);
    for (request, number) in graphql.iter().zip([548, 3]) {
        assert_eq!(request.method, "POST");
        let body: Value = serde_json::from_str(&request.body).unwrap();
        let query = body["query"].as_str().unwrap();
        assert!(query.starts_with("query("), "{query}");
        assert!(!query.contains("mutation"), "{query}");
        let mut variables = json!({ "owner": "acme", "repo": "widgets", "number": number });
        if number == 548 {
            variables["after"] = Value::Null;
            variables["before"] = Value::Null;
        }
        assert_eq!(body["variables"], variables);
    }
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_reads_the_chain_and_saves_every_response() {
    let fixture = Fixture::new().await;
    let steps = good();
    fixture.serve(&steps);
    let ran = fixture.fetch().await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        format!("fetched the ancestors of #568 into {RESPONSES}\n")
    );
    let requests = fixture.responder.requests();
    assert_eq!(paths(&requests), expected_paths(&steps));
    for path in [
        parent_path(3),
        issue_path(548),
        page_path(548, 2),
        permission_path("dana"),
    ] {
        assert!(paths(&requests).contains(&path.as_str()), "{path}");
    }
    // the 404 on #3's parent ends the chain, and #568 itself is never read
    assert!(!paths(&requests).contains(&issue_path(568).as_str()));
    assert_eq!(names(&fixture.responses()), saved_names());
    // nothing is left beside DIR
    assert_eq!(
        names(fixture.responses().parent().unwrap()),
        ["responses".to_owned()]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_responses_hold_the_replies_json() {
    let fixture = Fixture::new().await;
    let steps = good();
    fixture.fetched(&steps).await;
    let reply = |path: &str| -> Value {
        let found = steps.iter().find(|step| step.path == path).unwrap();
        serde_json::from_str(&found.body).unwrap()
    };
    for (name, path) in [
        ("comments-548.2.json", page_path(548, 2)),
        ("issue-3.json", issue_path(3)),
        ("parent-of-548.json", parent_path(548)),
        ("permission-dana.json", permission_path("dana")),
    ] {
        let text = fs::read_to_string(fixture.responses().join(name)).unwrap();
        let expected = reply(&path);
        assert_eq!(text, format!("{expected}\n"), "{name}");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
    }
    // the parent's two replies are saved without its text, which is a response of its own
    for (name, path) in [
        ("issue-548.json", issue_path(548)),
        ("parent-of-568.json", parent_path(568)),
    ] {
        let mut expected = reply(&path);
        let fields = expected.as_object_mut().unwrap();
        assert!(fields.remove("title").is_some() && fields.remove("body").is_some());
        let text = fs::read_to_string(fixture.responses().join(name)).unwrap();
        assert_eq!(text, format!("{expected}\n"), "{name}");
    }
    let text = fs::read_to_string(fixture.responses().join("text-548.json")).unwrap();
    let text: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        [&text["number"], &text["title"], &text["body"]],
        [&json!(548), &json!(TITLE548), &json!(BODY548)]
    );
    let edited3 = fs::read_to_string(fixture.responses().join("edited-3.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&edited3).unwrap(),
        edited("2026-11-28T09:00:00Z".into())
    );
    let page = fs::read_to_string(fixture.responses().join("comments-548.1.json")).unwrap();
    let page: Value = serde_json::from_str(&page).unwrap();
    assert_eq!(page.as_array().map(Vec::len), Some(100));
    let mode = fs::metadata(fixture.responses())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
}

fn now() -> String {
    format_utc_seconds(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn request_json_holds_issue_ancestors_fetched_at_in_order() {
    let fixture = Fixture::new().await;
    let before = now();
    fixture.fetched(&good()).await;
    let after = now();
    let text = fs::read_to_string(fixture.responses().join("request.json")).unwrap();
    let head =
        "{\n  \"issue\": 568,\n  \"ancestors\": [\n    548,\n    3\n  ],\n  \"fetched_at\": \"";
    let time = text
        .strip_prefix(head)
        .and_then(|rest| rest.strip_suffix("\"\n}\n"))
        .unwrap_or_else(|| panic!("{text}"));
    assert_eq!(time.len(), "2026-12-02T00:00:00Z".len(), "{time}");
    assert!(
        before.as_str() <= time && time <= after.as_str(),
        "{before} {time} {after}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_404_is_saved_as_null() {
    let fixture = Fixture::new().await;
    fixture
        .fetched(&world(99, not_found(permission_path("dana"))))
        .await;
    assert_eq!(
        fs::read_to_string(fixture.responses().join("permission-dana.json")).unwrap(),
        "null\n"
    );
    assert_eq!(names(&fixture.responses()), saved_names());
}

/// Runs a fetch of `steps` that must fail, against the DIR a good fetch left, and checks that
/// it exits 2, asked for exactly `steps`, and left DIR as it was with nothing beside it.
async fn fails_leaving_dir(fixture: &Fixture, steps: &[Step], case: &str) {
    let dir = fixture.responses();
    let before = tree(&dir);
    let from = fixture.responder.requests().len();
    fixture.serve(steps);
    let ran = fixture.fetch().await;
    refused_run(&ran, case);
    let requests = fixture.requests_from(from);
    assert_eq!(paths(&requests), expected_paths(steps), "{case}");
    assert_eq!(tree(&dir), before, "{case}");
    assert_eq!(
        names(dir.parent().unwrap()),
        ["responses".to_owned()],
        "{case}: something is left beside DIR"
    );
}

/// `steps` up to the one at `path`, which is answered by `failure`.
fn failing_at(steps: &[Step], path: &str, failure: Step) -> Vec<Step> {
    let at = steps.iter().position(|step| step.path == path).unwrap();
    let mut cut = steps[..at].to_vec();
    cut.push(failure);
    cut
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_reads_exit_2_and_leave_dir_unchanged() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let base = world(0, step(permission_path("dana"), &permission("write")));
    for (case, path) in [
        ("a refusal on a parent", parent_path(548)),
        ("a refusal on a comments page", page_path(548, 1)),
        ("a refusal on a permission", permission_path("dana")),
    ] {
        let steps = failing_at(&base, &path, refused(path.clone()));
        fails_leaving_dir(&fixture, &steps, case).await;
    }
    // the text query of #548 and the lastEditedAt query of #3, answered with errors
    let errors = json!({ "data": null, "errors": [{ "type": "NOT_FOUND", "message": "x" }] });
    let failed = || step("/graphql", &errors);
    let steps = failing_at(&base, "/graphql", failed());
    fails_leaving_dir(&fixture, &steps, "a failing text query").await;
    let at = base
        .iter()
        .rposition(|step| step.path == "/graphql")
        .unwrap();
    let mut steps = base[..at].to_vec();
    steps.push(failed());
    fails_leaving_dir(&fixture, &steps, "a failing lastEditedAt query").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_loop_exits_2_and_leaves_dir_unchanged() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let base = good();
    let steps = failing_at(
        &base,
        &parent_path(3),
        step(parent_path(3), &issue(568, "Child", &bot(), "")),
    );
    fails_leaving_dir(&fixture, &steps, "a loop").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn more_than_10_ancestors_exits_2_and_leaves_dir_unchanged() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let mut steps = vec![step(
        parent_path(568),
        &issue(1, "Level 1", &user("zmij"), ""),
    )];
    for n in 1..=10 {
        steps.push(step(
            parent_path(n),
            &issue(n + 1, &format!("Level {}", n + 1), &user("zmij"), ""),
        ));
    }
    fails_leaving_dir(&fixture, &steps, "more than 10 ancestors").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn more_than_30_pages_exits_2_and_leaves_dir_unchanged() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let base = world(0, step(permission_path("dana"), &permission("write")));
    let at = base
        .iter()
        .position(|step| step.path == page_path(3, 1))
        .unwrap();
    let mut steps = base[..at].to_vec();
    let filler: Vec<Value> = (0..100)
        .map(|_| comment(1, 3, &user("x"), "x", "2026-01-01T00:00:00Z"))
        .collect();
    for page in 1..=30 {
        steps.push(step(page_path(3, page), &Value::from(filler.clone())));
    }
    fails_leaving_dir(&fixture, &steps, "more than 30 pages").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_fetch_arguments_exit_2_and_send_nothing() {
    let fixture = Fixture::new().await;
    let cases: [&[&str]; 9] = [
        &["fetch"],
        &["fetch", "--repo", "acme/widgets", "--issue", "0"],
        &[
            "fetch",
            "--repo",
            "acme/widgets",
            "--issue",
            "5",
            "--bogus",
            "x",
        ],
        &["fetch", "--issue", "568"],
        &["fetch", "--repo", "acme", "--issue", "568"],
        &["fetch", "--repo", "a/b/c", "--issue", "568"],
        &[
            "fetch",
            "--repo",
            "acme/widgets",
            "--issue",
            "568",
            "--out",
            ".",
        ],
        &[
            "fetch",
            "--repo",
            "acme/widgets",
            "--issue",
            "568",
            "--out",
            "x/..",
        ],
        &["nothing"],
    ];
    for args in cases {
        let ran = fixture.run(args, Some(TOKEN)).await;
        refused_run(&ran, &format!("{args:?}"));
    }
    assert!(fixture.responder.requests().is_empty());
    assert!(
        names(&fixture.cwd()).is_empty(),
        "{:?}",
        names(&fixture.cwd())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_token_exits_2_and_sends_nothing() {
    let fixture = Fixture::new().await;
    for token in [None, Some("")] {
        let ran = fixture.run(&FETCH, token).await;
        refused_run(&ran, &format!("{token:?}"));
        assert!(ran.stderr.contains("MSW_TOKEN"), "{}", ran.stderr);
    }
    assert!(fixture.responder.requests().is_empty());
    assert!(
        names(&fixture.cwd()).is_empty(),
        "{:?}",
        names(&fixture.cwd())
    );
}

fn script(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_runs_no_dogfood_script() {
    let fixture = Fixture::new().await;
    let marker = fixture.cwd().join("ran");
    let tripwire = format!("echo ran >> '{}'\nexit 1", marker.display());
    for path in [
        ".mintswarm/dogfood/github/ancestor-decisions.py",
        ".mintswarm/dogfood/github/bot-gh.sh",
        ".mintswarm/dogfood/runner-at-base.sh",
    ] {
        script(&fixture.cwd().join(path), &tripwire);
    }
    fixture.fetched(&good()).await;
    assert_eq!(names(&fixture.responses()), saved_names());
    assert!(
        !marker.exists(),
        "a script ran: {:?}",
        fs::read_to_string(&marker)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_leaves_ancestors_md_alone() {
    let fixture = Fixture::new().await;
    let output = fixture.cwd().join(OUTPUT);
    fs::create_dir_all(output.parent().unwrap()).unwrap();
    fs::write(&output, "kept\n").unwrap();
    fixture.fetched(&good()).await;
    assert_eq!(fs::read_to_string(&output).unwrap(), "kept\n");
    let ran = fixture.run(&FETCH, None).await;
    refused_run(&ran, "no token");
    assert_eq!(fs::read_to_string(&output).unwrap(), "kept\n");
}

#[test]
fn every_fetch_case_has_a_test() {
    let source = include_str!("ancestor_fetch.rs");
    let names: Vec<&str> = source
        .lines()
        .filter_map(|line| line.strip_prefix("//! - "))
        .filter_map(|line| line.strip_suffix('`'))
        .filter_map(|line| line.rsplit_once('`').map(|(_, name)| name))
        .collect();
    assert_eq!(names.len(), 15, "{names:?}");
    for name in names {
        assert!(
            source.contains(&format!("\nasync fn {name}() {{")),
            "the self-test case mapped to {name} has no test"
        );
    }
}

/// Runs git in `dir` with a fixed identity and none of the caller's configuration.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The project setup file for the fixture's repository on `master`, with both locations at
/// the definitions directory. It is committed with the config, since the tool reads it at the base.
fn setup() -> String {
    let location = mintswarm_config::DEFINITIONS_DIR;
    format!(
        "project: widgets
repositories:
  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: master }}
trackers:
  - {{ tracker_key: acme--widgets, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: master, path: {location} }}
  settings: {{ repo: acme/widgets, ref: master, path: {location} }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: acme--widgets
"
    )
}

/// Writes [`setup`] at the setup file's path under `repo`.
fn write_setup(repo: &Path) {
    let path = repo.join(mintswarm_config::SETUP_FILE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, setup()).unwrap();
}

/// The repository config assemble reads at the base: `zmij` a trusted author.
const CONFIG: &str = "tracker:
  ingest:
    trusted:
      labels: [mintswarm]
      authors: [zmij]
    match: any
components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// An App config with `slug`, every field a real one has.
fn app_config(slug: &str) -> String {
    json!({
        "app_id": 1,
        "slug": slug,
        "client_id": "Iv1.fixture",
        "keychain_service": "mintswarm-fixture",
        "bot_user_id": 7,
    })
    .to_string()
}

/// Makes the fixture's directory a repository with the config committed, and writes both App
/// configs; the base commit and the environment assemble runs in.
fn committed(fixture: &Fixture) -> (String, [(&'static str, OsString); 3]) {
    let cwd = fixture.cwd();
    git(&cwd, &["-c", "init.defaultBranch=master", "init", "-q"]);
    write_setup(&cwd);
    let config = cwd.join(".mintswarm/config.yaml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, CONFIG).unwrap();
    git(
        &cwd,
        &[
            "add",
            ".mintswarm/config.yaml",
            mintswarm_config::SETUP_FILE,
        ],
    );
    git(&cwd, &["commit", "-q", "-m", "config"]);
    let base = git(&cwd, &["rev-parse", "HEAD"]);
    let apps = fixture.dir.path().join("apps");
    fs::create_dir_all(&apps).unwrap();
    fs::write(apps.join("keeper.json"), app_config("acme-keeper")).unwrap();
    fs::write(apps.join("bee.json"), app_config("acme-bee")).unwrap();
    let env = [
        ("MSW_KEEPER_CONFIG", apps.join("keeper.json").into()),
        ("MSW_APP_CONFIG", apps.join("bee.json").into()),
        ("HOME", fixture.dir.path().join("home").into()),
    ];
    (base, env)
}

impl Fixture {
    /// `assemble` on the responses fetch saved.
    async fn assemble(&self, base: &str, env: &[(&str, OsString)]) -> Ran {
        let args = [
            "assemble",
            "--responses",
            RESPONSES,
            "--issue",
            "568",
            "--base",
            base,
        ];
        self.run_with(&args, env).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn assemble_reads_what_fetch_saves() {
    let fixture = Fixture::new().await;
    let (base, env) = committed(&fixture);
    // #548 holds exactly 100 comments, so its listing ends with an empty second page
    let steps = world(94, step(permission_path("dana"), &permission("write")));
    assert!(expected_paths(&steps).contains(&page_path(548, 2).as_str()));
    fixture.fetched(&steps).await;
    let page2 = fs::read_to_string(fixture.responses().join("comments-548.2.json")).unwrap();
    assert_eq!(page2, "[]\n");
    let ran = fixture.assemble(&base, &env).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let text = fs::read_to_string(fixture.cwd().join(OUTPUT)).unwrap();
    assert!(text.starts_with("# Ancestor decisions: #568\n"), "{text}");
    assert!(
        text.contains("The ancestors of #568, nearest first: #548, then #3."),
        "{text}"
    );
    assert!(text.contains("\n## #548 Approvals\n"), "{text}");
    assert!(text.contains("\n## #3 Design\n"), "{text}");
    // the owners' trust comes from the trusted authors and from #3's saved permission
    assert!(
        text.contains("- Owner: zmij, trusted (in tracker.ingest.trusted.authors)"),
        "{text}"
    );
    assert!(
        text.contains("- Owner: dana, trusted (write access or higher)"),
        "{text}"
    );
    // #3's body section carries the lastEditedAt fetch saved
    assert!(
        text.contains("edited: 2026-11-28T09:00:00Z (the body's lastEditedAt)"),
        "{text}"
    );
    assert!(text.contains("> An approval stands."), "{text}");
}

/// The files under the job directory that hold #548's title or body.
fn holding_text(fixture: &Fixture) -> Vec<String> {
    tree(&fixture.cwd().join(".mintswarm/job"))
        .into_iter()
        .filter(|(_, bytes)| {
            let text = String::from_utf8_lossy(bytes);
            text.contains(TITLE548) || text.contains(BODY548)
        })
        .map(|(path, _)| path.display().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parents_text_that_does_not_count_is_left_nowhere() {
    // a history that does not account for the text is read once more before it is saved
    for (case, reply, reads, code) in [
        ("an untrusted edit", held548(), 1, 1),
        ("an edit not listed", unlisted548(), 2, 2),
    ] {
        let fixture = Fixture::new().await;
        let (base, env) = committed(&fixture);
        let mut steps = good();
        let at = steps
            .iter()
            .position(|step| step.path == "/graphql")
            .unwrap();
        steps.splice(at..=at, vec![step("/graphql", &reply); reads]);
        fixture.fetched(&steps).await;
        assert_eq!(
            holding_text(&fixture),
            ["ancestors/responses/text-548.json"],
            "{case}"
        );

        let ran = fixture.assemble(&base, &env).await;
        assert_eq!(ran.code, code, "{case}: {}", ran.stderr);
        assert!(ran.stdout.is_empty(), "{case}: {}", ran.stdout);
        assert_eq!(
            ran.stderr.starts_with("refused: issue-text-not-accepted\n"),
            code == 1,
            "{case}: {}",
            ran.stderr
        );
        assert!(ran.stderr.contains("#548, the parent of #568"), "{case}");
        assert!(!ran.stderr.contains(BODY548), "{case}: {}", ran.stderr);
        assert_eq!(holding_text(&fixture), Vec::<String>::new(), "{case}");
        assert!(!fixture.cwd().join(OUTPUT).exists(), "{case}");
    }
}
