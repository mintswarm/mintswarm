//! `mintswarm-runner tool landing-facts fetch` against a scripted local GitHub: `run` is called on
//! a blocking thread with an environment closure, a throwaway working directory and the
//! responder's address, so the caller's `MSW_TOKEN` plays no part. The responder answers in
//! order, so each test queues the exact replies the tool asks for, and the requests it received
//! are checked against them. The fixture is PR 52 for issue 47, with a full first page of issue
//! comments and a second of 5. Failures are checked by exit class, the stderr prefix and what is
//! left on disk, never by wording.
//!
//! Each fetch case of `landing/facts-selftest.py` and the test that covers it, read by
//! `every_fetch_case_has_a_test`:
//!
//! - gh resolves to the stub, here the tool reaches only the scripted GitHub: `fetch_sends_only_gets_with_the_query_in_the_path`
//! - bot-gh.sh is present, here no script is needed: `fetch_runs_no_dogfood_script`
//! - exits 0: `saved_pages_are_byte_identical_to_the_replies`
//! - one call per page: `fetch_sends_only_gets_with_the_query_in_the_path`
//! - every call is a GET of a path with no field, input or paginate flag: `fetch_sends_only_gets_with_the_query_in_the_path`
//! - the token and the repository reach GitHub, here MSW_TOKEN as the bearer and --repo in the path: `fetch_sends_only_gets_with_the_query_in_the_path`
//! - the issue comments come in two pages: `listings_stop_at_the_first_short_page`
//! - every page and request.json are saved: `saved_pages_are_byte_identical_to_the_replies`
//! - pages are saved byte for byte: `saved_pages_are_byte_identical_to_the_replies`
//! - request.json records pr, issue, head and fetched_at: `request_json_holds_pr_issue_head_fetched_at_in_order`
//! - the 100-item first page is read in full: `listings_stop_at_the_first_short_page`
//! - a second fetch replaces the first and leaves nothing beside it: `a_second_fetch_replaces_the_first`
//! - a failing call exits 1 and leaves no directory: `failed_reads_exit_1_and_leave_dir_unchanged`
//! - a page that is not JSON exits 1 and leaves no directory: `failed_reads_exit_1_and_leave_dir_unchanged`
//! - more than 30 pages exits 1 and leaves no directory: `more_than_30_pages_exits_1_and_asks_no_31st`
//! - no page after the 30th is requested: `more_than_30_pages_exits_1_and_asks_no_31st`
//! - bad arguments exit 2 without calling GitHub: `bad_fetch_arguments_exit_2_and_send_nothing`
//!
//! Beyond the self-test, `without_token_exits_2_and_sends_nothing` checks the token rule,
//! `fetch_works_without_dogfood_outside_git` and `fetch_module_spawns_no_process` that no process
//! or checkout is needed, `each_person_is_asked_for_once` and
//! `a_permission_that_cannot_be_read_is_left_out` the authors' permissions, and `fetch_leaves_facts_json_alone` that fetch never touches the facts
//! file.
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
use mintswarm_runner::tool::landing_facts;
use serde_json::Value;
use tempfile::TempDir;

const TOKEN: &str = "ghs_l4nd1ngF3tchT0ken";
const REPO: &str = "/repos/acme/widgets";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const RESPONSES: &str = ".mintswarm/job/landing/responses";
const FACTS: &str = ".mintswarm/job/inputs/landing/facts.json";
const FETCH: [&str; 9] = [
    "fetch",
    "--repo",
    "acme/widgets",
    "--pr",
    "52",
    "--issue",
    "47",
    "--head",
    HEAD,
];

/// One reply the tool is expected to ask for: the path it reads, the answer and the name it is
/// saved under.
#[derive(Clone)]
struct Step {
    path: String,
    status: u16,
    body: String,
    saved: Option<String>,
}

fn page(path: &str, page: u32) -> String {
    let separator = if path.contains('?') { '&' } else { '?' };
    format!("{REPO}/{path}{separator}per_page=100&page={page}")
}

/// A listing page of `name` at `path` answered with `body`.
fn listed(name: &str, path: &str, number: u32, body: impl Into<String>) -> Step {
    Step {
        path: page(path, number),
        status: 200,
        body: body.into(),
        saved: Some(format!("{name}.{number}.json")),
    }
}

/// `step` answered with `status` and `body` instead, and saved under no name.
fn failing(step: &Step, status: u16, body: &str) -> Step {
    Step {
        path: step.path.clone(),
        status,
        body: body.to_owned(),
        saved: None,
    }
}

/// `count` issue comments, laid out as a non-compact page.
fn comments(count: usize) -> String {
    let items: Vec<String> = (0..count)
        .map(|i| format!("{{ \"id\" : {i},\"body\":\"c\" }}"))
        .collect();
    format!("[\n  {}\n]", items.join(" ,\n  "))
}

/// The fixture's replies in the order fetch asks for them, with irregular spacing and key order
/// so that only a byte-for-byte save keeps them.
fn good() -> Vec<Step> {
    vec![
        Step {
            path: format!("{REPO}/pulls/52"),
            status: 200,
            body: "{ \"number\":52,  \"state\" : \"open\" ,\"head\":{\"sha\":\"x\"}}\n".to_owned(),
            saved: Some("pull.1.json".to_owned()),
        },
        listed(
            "check-runs",
            &format!("commits/{HEAD}/check-runs?filter=latest"),
            1,
            "{\"total_count\": 1, \"check_runs\" :[ {\"name\":\"build\"} ]}",
        ),
        listed(
            "status",
            &format!("commits/{HEAD}/status"),
            1,
            "{ \"statuses\": [], \"state\":\"success\" }",
        ),
        listed("pr-comments", "issues/52/comments", 1, "[ ]"),
        listed(
            "reviews",
            "pulls/52/reviews",
            1,
            "[{\"id\":1,  \"state\":\"APPROVED\"}]",
        ),
        listed("review-comments", "pulls/52/comments", 1, "[]\n"),
        listed("issue-comments", "issues/47/comments", 1, comments(100)),
        listed("issue-comments", "issues/47/comments", 2, comments(5)),
    ]
}

fn saved_names(steps: &[Step]) -> Vec<String> {
    let mut names: Vec<String> = steps.iter().filter_map(|step| step.saved.clone()).collect();
    names.push("permissions.json".to_owned());
    names.push("request.json".to_owned());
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

    /// Runs `tool landing-facts` with `args`, with `token` as `MSW_TOKEN` and nothing else in the
    /// environment.
    async fn run(&self, args: &[&str], token: Option<&str>) -> Ran {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let vars: BTreeMap<String, OsString> = token
            .map(|token| ("MSW_TOKEN".to_owned(), OsString::from(token)))
            .into_iter()
            .collect();
        let cwd = self.cwd();
        let base = self.responder.base.clone();
        tokio::task::spawn_blocking(move || {
            let env = |name: &str| vars.get(name).cloned();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let outcome = landing_facts::run(&argv, &cwd, &env, &base, &mut out, &mut err);
            Ran {
                code: exit::code(&outcome),
                stdout: String::from_utf8(out).unwrap(),
                stderr: String::from_utf8(err).unwrap(),
            }
        })
        .await
        .unwrap()
    }

    async fn fetch(&self) -> Ran {
        self.run(&FETCH, Some(TOKEN)).await
    }

    /// A fetch of `steps` that must succeed.
    async fn fetched(&self, steps: &[Step]) -> Ran {
        self.serve(steps);
        let ran = self.fetch().await;
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        ran
    }
}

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

/// A run that stopped with exit `code` and one `landing-facts: ` line on stderr.
fn stopped(ran: &Ran, code: u8, case: &str) {
    assert_eq!(ran.code, code, "{case}: {}", ran.stderr);
    assert!(
        ran.stderr.starts_with("landing-facts: ") && ran.stderr.lines().count() == 1,
        "{case}: {}",
        ran.stderr
    );
    assert!(ran.stdout.is_empty(), "{case}: {}", ran.stdout);
}

/// Asserts that only DIR is beside DIR: no `*.tmp-*` or `*.old-*` entry is left.
fn nothing_beside(dir: &Path, case: &str) {
    let beside = names(dir.parent().unwrap());
    assert_eq!(beside, ["responses".to_owned()], "{case}: left beside DIR");
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_sends_only_gets_with_the_query_in_the_path() {
    let fixture = Fixture::new().await;
    let steps = good();
    fixture.fetched(&steps).await;
    let requests = fixture.responder.requests();
    assert_eq!(paths(&requests), expected_paths(&steps));
    for request in &requests {
        assert_eq!(request.method, "GET", "{}", request.path);
        assert!(request.body.is_empty(), "{}", request.path);
        assert!(request.path.starts_with(REPO), "{}", request.path);
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    // every listing request carries its page query in the path
    for request in &requests[1..] {
        assert!(
            request.path.contains("per_page=100&page="),
            "{}",
            request.path
        );
    }
    assert_eq!(
        requests[1].path,
        format!("{REPO}/commits/{HEAD}/check-runs?filter=latest&per_page=100&page=1")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn listings_stop_at_the_first_short_page() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let requests = fixture.responder.requests();
    let issue_comments: Vec<&str> = paths(&requests)
        .into_iter()
        .filter(|path| path.contains("/issues/47/comments"))
        .collect();
    assert_eq!(
        issue_comments,
        [page("issues/47/comments", 1), page("issues/47/comments", 2)]
    );
    // every other listing stops after its short first page
    assert!(
        !paths(&requests)
            .iter()
            .any(|path| path.ends_with("page=2") && !path.contains("/issues/47/comments"))
    );
    let first: Value = serde_json::from_str(
        &fs::read_to_string(fixture.responses().join("issue-comments.1.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(first.as_array().map(Vec::len), Some(100));
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_pages_are_byte_identical_to_the_replies() {
    let fixture = Fixture::new().await;
    let steps = good();
    let ran = fixture.fetched(&steps).await;
    assert_eq!(ran.stdout, format!("fetched 8 pages into {RESPONSES}\n"));
    assert_eq!(names(&fixture.responses()), saved_names(&steps));
    for step in &steps {
        let name = step.saved.as_deref().unwrap();
        assert_eq!(
            fs::read(fixture.responses().join(name)).unwrap(),
            step.body.as_bytes(),
            "{name}"
        );
    }
    let mode = fs::metadata(fixture.responses())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o755);
    nothing_beside(&fixture.responses(), "a fetch");
}

/// The answer on `login`'s permission, saved under no name of its own.
fn permission(login: &str, status: u16, body: &str) -> Step {
    Step {
        path: format!("{REPO}/collaborators/{login}/permission"),
        status,
        body: body.to_owned(),
        saved: None,
    }
}

/// [`good`] with items by people and bots in each comment and review listing.
fn by_people() -> Vec<Step> {
    let mut steps = good();
    let item =
        |login: &str, kind: &str| format!(r#"{{"user":{{"login":"{login}","type":"{kind}"}}}}"#);
    let items = [
        vec![item("Zoe", "User"), item("acme-bee[bot]", "Bot")],
        vec![item("bob", "User"), item("zoe", "User")],
        vec![r#"{"user":null}"#.to_owned(), item("machine[bot]", "User")],
        vec![
            item("alice", "User"),
            item("BOB", "User"),
            item("helper", "Bot"),
        ],
    ];
    steps.truncate(7);
    for (step, items) in steps[3..].iter_mut().zip(items) {
        step.body = format!("[{}]", items.join(","));
    }
    steps
}

/// The saved roles, parsed.
fn saved_roles(fixture: &Fixture) -> Value {
    let bytes = fs::read(fixture.responses().join("permissions.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn each_person_is_asked_for_once() {
    let fixture = Fixture::new().await;
    let mut steps = by_people();
    steps.extend([
        permission(
            "alice",
            200,
            r#"{"role_name":"triage","permission":"read"}"#,
        ),
        permission("bob", 404, "{}"),
        permission("Zoe", 200, r#"{"role_name":"custom","permission":"write"}"#),
    ]);
    let ran = fixture.fetched(&steps).await;
    assert_eq!(ran.stderr, "");
    assert_eq!(paths(&fixture.responder.requests()), expected_paths(&steps));
    assert_eq!(
        saved_roles(&fixture),
        serde_json::json!({"alice": "triage", "bob": "no_access", "zoe": "write"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_permission_that_cannot_be_read_is_left_out() {
    let fixture = Fixture::new().await;
    let mut steps = by_people();
    steps.extend([
        permission("alice", 422, "{}"),
        permission("bob", 200, r#"{"permission":"odd"}"#),
        permission("Zoe", 200, r#"{"role_name":"admin"}"#),
    ]);
    let ran = fixture.fetched(&steps).await;
    assert_eq!(saved_roles(&fixture), serde_json::json!({"zoe": "admin"}));
    let warned: Vec<&str> = ran.stderr.lines().collect();
    assert_eq!(warned.len(), 2, "{}", ran.stderr);
    for (line, login) in warned.iter().zip(["alice", "bob"]) {
        assert!(
            line.starts_with("landing-facts: ") && line.contains(login),
            "{line}"
        );
    }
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
async fn request_json_holds_pr_issue_head_fetched_at_in_order() {
    let fixture = Fixture::new().await;
    let before = now();
    fixture.fetched(&good()).await;
    let after = now();
    let text = fs::read_to_string(fixture.responses().join("request.json")).unwrap();
    let head = format!(
        "{{\n  \"pr\": 52,\n  \"issue\": 47,\n  \"head\": \"{HEAD}\",\n  \"fetched_at\": \""
    );
    let time = text
        .strip_prefix(&head)
        .and_then(|rest| rest.strip_suffix("\"\n}\n"))
        .unwrap_or_else(|| panic!("{text}"));
    let shape = time.len() == 20
        && time.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
    assert!(shape, "{time}");
    assert!(
        before.as_str() <= time && time <= after.as_str(),
        "{before} {time} {after}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_fetch_replaces_the_first() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let mut second = good();
    second[4] = listed("reviews", "pulls/52/reviews", 1, "[]");
    fixture.fetched(&second).await;
    assert_eq!(
        fs::read(fixture.responses().join("reviews.1.json")).unwrap(),
        b"[]"
    );
    assert_eq!(names(&fixture.responses()), saved_names(&second));
    nothing_beside(&fixture.responses(), "a second fetch");
}

/// Runs a fetch of `steps` that must fail with exit `code`, against the DIR a good fetch left,
/// and checks that it asked for exactly `steps` and left DIR as it was with nothing beside it.
async fn fails_leaving_dir(fixture: &Fixture, steps: &[Step], code: u8, case: &str) {
    let dir = fixture.responses();
    let before = tree(&dir);
    let from = fixture.responder.requests().len();
    fixture.serve(steps);
    let ran = fixture.fetch().await;
    stopped(&ran, code, case);
    assert_eq!(
        paths(&fixture.requests_from(from)),
        expected_paths(steps),
        "{case}"
    );
    assert_eq!(tree(&dir), before, "{case}");
    nothing_beside(&dir, case);
}

/// The good steps up to `at`, which is answered by `failure`.
fn failing_at(at: usize, failure: impl Fn(&Step) -> Step) -> Vec<Step> {
    let steps = good();
    let mut cut = steps[..at].to_vec();
    cut.push(failure(&steps[at]));
    cut
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_reads_exit_1_and_leave_dir_unchanged() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let cases: [(&str, Vec<Step>); 5] = [
        (
            "a 404 on the pull request",
            failing_at(0, |step| failing(step, 404, "{\"message\":\"Not Found\"}")),
        ),
        (
            "a pull request that is no object",
            failing_at(0, |step| failing(step, 200, "[]")),
        ),
        (
            "a 422 on the reviews",
            failing_at(4, |step| failing(step, 422, "{\"message\":\"refused\"}")),
        ),
        (
            "a status page that is not JSON",
            failing_at(2, |step| failing(step, 200, "not json\n")),
        ),
        (
            "check runs of the wrong shape",
            failing_at(1, |step| failing(step, 200, "[{\"name\":\"build\"}]")),
        ),
    ];
    for (case, steps) in cases {
        fails_leaving_dir(&fixture, &steps, 1, case).await;
    }
    // a failure into a fresh DIR leaves no directory at all
    let fresh = fixture.cwd().join("fresh");
    fixture.serve(&failing_at(3, |step| failing(step, 422, "{}")));
    let mut args = FETCH.to_vec();
    args.extend(["--out", "fresh"]);
    let ran = fixture.run(&args, Some(TOKEN)).await;
    stopped(&ran, 1, "a fresh DIR");
    assert!(!fresh.exists());
    assert!(
        !names(&fixture.cwd())
            .iter()
            .any(|name| name.starts_with("fresh")),
        "{:?}",
        names(&fixture.cwd())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn more_than_30_pages_exits_1_and_asks_no_31st() {
    let fixture = Fixture::new().await;
    fixture.fetched(&good()).await;
    let mut steps = good()[..7].to_vec();
    steps.pop();
    for number in 1..=30 {
        steps.push(listed(
            "issue-comments",
            "issues/47/comments",
            number,
            comments(100),
        ));
    }
    let from = fixture.responder.requests().len();
    fails_leaving_dir(&fixture, &steps, 1, "more than 30 pages").await;
    assert!(
        !paths(&fixture.requests_from(from))
            .iter()
            .any(|path| path.ends_with("page=31"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_fetch_arguments_exit_2_and_send_nothing() {
    let fixture = Fixture::new().await;
    // DIR exists, and no refusal may touch it
    let sentinel = fixture.responses().join("sentinel.json");
    fs::create_dir_all(fixture.responses()).unwrap();
    fs::write(&sentinel, "kept\n").unwrap();
    let with = |flag: &str, value: &str| -> Vec<String> {
        let mut args: Vec<String> = FETCH.iter().map(|arg| (*arg).to_owned()).collect();
        match args.iter().position(|arg| arg == flag) {
            Some(at) => args[at + 1] = value.to_owned(),
            None => args.extend([flag.to_owned(), value.to_owned()]),
        }
        args
    };
    let cases: Vec<Vec<String>> = vec![
        vec!["fetch".to_owned()],
        with("--head", "HEAD"),
        with("--head", &HEAD.to_uppercase()),
        with("--pr", "0"),
        with("--pr", "07"),
        with("--issue", "-1"),
        with("--issue", "99999999999999999999"),
        with("--extra", "1"),
        with("--repo", "acme"),
        with("--repo", "a/b/c"),
        with("--out", "."),
        with("--out", "x/.."),
        FETCH[..7].iter().map(|arg| (*arg).to_owned()).collect(),
    ];
    for args in cases {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let ran = fixture.run(&args, Some(TOKEN)).await;
        stopped(&ran, 2, &format!("{args:?}"));
    }
    assert!(fixture.responder.requests().is_empty());
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "kept\n");
    assert_eq!(names(&fixture.responses()), ["sentinel.json".to_owned()]);
    nothing_beside(&fixture.responses(), "bad arguments");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_token_exits_2_and_sends_nothing() {
    let fixture = Fixture::new().await;
    for token in [None, Some("")] {
        let ran = fixture.run(&FETCH, token).await;
        stopped(&ran, 2, &format!("{token:?}"));
        assert!(ran.stderr.contains("MSW_TOKEN"), "{}", ran.stderr);
    }
    assert!(fixture.responder.requests().is_empty());
    assert!(
        names(&fixture.cwd()).is_empty(),
        "{:?}",
        names(&fixture.cwd())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_works_without_dogfood_outside_git() {
    let fixture = Fixture::new().await;
    assert!(!fixture.cwd().join(".git").exists());
    assert!(!fixture.cwd().join(".mintswarm/dogfood").exists());
    fixture.fetched(&good()).await;
    assert_eq!(names(&fixture.responses()), saved_names(&good()));
    assert!(!fixture.cwd().join(".mintswarm/dogfood").exists());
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
        ".mintswarm/dogfood/github/bot-gh.sh",
        ".mintswarm/dogfood/landing/collect-facts.py",
        ".mintswarm/dogfood/runner-at-base.sh",
    ] {
        script(&fixture.cwd().join(path), &tripwire);
    }
    fixture.fetched(&good()).await;
    assert_eq!(names(&fixture.responses()), saved_names(&good()));
    assert!(
        !marker.exists(),
        "a script ran: {:?}",
        fs::read_to_string(&marker)
    );
}

#[test]
fn fetch_module_spawns_no_process() {
    let source = include_str!("../src/tool/landing_facts/fetch.rs");
    for needle in ["std::process", "Command", "GitStore", "Checkout", "exec::"] {
        assert!(!source.contains(needle), "fetch.rs names {needle}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_leaves_facts_json_alone() {
    let fixture = Fixture::new().await;
    let facts = fixture.cwd().join(FACTS);
    fs::create_dir_all(facts.parent().unwrap()).unwrap();
    fs::write(&facts, "{\"kept\": true}\n").unwrap();
    fixture.fetched(&good()).await;
    assert_eq!(fs::read_to_string(&facts).unwrap(), "{\"kept\": true}\n");
    fixture.serve(&failing_at(0, |step| failing(step, 404, "{}")));
    let ran = fixture.fetch().await;
    stopped(&ran, 1, "a failed fetch");
    assert_eq!(fs::read_to_string(&facts).unwrap(), "{\"kept\": true}\n");
    let ran = fixture.run(&FETCH, None).await;
    stopped(&ran, 2, "no token");
    assert_eq!(fs::read_to_string(&facts).unwrap(), "{\"kept\": true}\n");
}

#[test]
fn every_fetch_case_has_a_test() {
    let source = include_str!("landing_fetch.rs");
    let names: Vec<&str> = source
        .lines()
        .filter_map(|line| line.strip_prefix("//! - "))
        .filter_map(|line| line.strip_suffix('`'))
        .filter_map(|line| line.rsplit_once('`').map(|(_, name)| name))
        .collect();
    assert_eq!(names.len(), 17, "{names:?}");
    for name in names {
        let defined = source.contains(&format!("\nasync fn {name}() {{"))
            || source.contains(&format!("\nfn {name}() {{"));
        assert!(defined, "the self-test case mapped to {name} has no test");
    }
}
