//! `mintswarm-server tool settle-threads` against a scripted GitHub: a thread an address round
//! answered `fixed` and one a later passing review round accepted are resolved with a reply naming
//! the round, exit 0; another open thread, a person's or a dispute no passing round accepted, is
//! named and exits 3, the settled ones resolved all the same; so is a settled thread a person
//! commented in. A thread write GitHub refuses exits 1, after the lines of what was done before it.
//! A pull request that is closed or another issue's exits 1 with nothing read after it; and a bad argument or config exits 2 with nothing sent. The tokens are those `tool land`
//! mints for the same step, and no token or key reaches the output.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::ffi::OsString;
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request as Sent, Responder};
use mintswarm_server::records::RecordArgs;
use mintswarm_server::tool::settle_threads::{self, FAILED, OPEN, REFUSED, Request};
use serde_json::{Value, json};
use support::{
    BEE_SLUG, Home, KEEPER_SLUG, assert_no_leak, binary, pem_body, private_key, script_mint,
    tracking_records, windows,
};

const REPO: &str = "acme/widgets";
const PR: u64 = 7;
const ISSUE: u64 = 5;
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const READ_TOKEN: &str = "ghs_ReadT0kenForTheKeeper0123456789";
const ISSUES_TOKEN: &str = "ghs_IssuesT0kenForTheKeeper012345678";
const THREAD_TOKEN: &str = "ghs_ThreadT0kenForTheKeeper012345678";
const PREFIX: &str = "mintswarm-server tool settle-threads: ";
/// The address artefact's number, round 1's.
const ADDRESS: u64 = 3;
/// The review artefact's number, round 2's.
const REVIEW: u64 = 4;

fn request(address: &[u64], review: &[u64]) -> Request {
    Request {
        pr: PR,
        repo: REPO.to_owned(),
        issue: ISSUE,
        address: address.to_vec(),
        review: review.to_vec(),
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
    /// The variables of each GraphQL mutation sent.
    fn mutations(&self) -> Vec<Value> {
        self.requests
            .iter()
            .filter(|sent| sent.path == "/graphql" && sent.body.contains("mutation"))
            .map(|sent| serde_json::from_str::<Value>(&sent.body).unwrap()["variables"].clone())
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

async fn run(home: &Home, server: &Responder, request: &Request) -> Outcome {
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
    // Every run resolves the repository against records naming it as the tracking tracker.
    let request = &Request {
        records: tracking_records(home.path(), REPO),
        ..request.clone()
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = settle_threads::run(
        request,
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
    let mut needles = vec![
        READ_TOKEN.to_owned(),
        ISSUES_TOKEN.to_owned(),
        THREAD_TOKEN.to_owned(),
        String::from_utf8_lossy(private_key()).into_owned(),
    ];
    needles.extend(windows(&pem_body(private_key())));
    for (what, text) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
        assert_no_leak(what, text, &needles);
    }
    outcome
}

/// The pull request as GitHub answers a read: a draft, as it usually is before approval is asked.
fn pull() -> String {
    json!({
        "number": PR, "html_url": format!("https://github.com/{REPO}/pull/{PR}"),
        "title": "feat(core): settle seven", "state": "open", "draft": true, "body": "",
        "user": {"login": format!("{BEE_SLUG}[bot]"), "type": "Bot"},
        "created_at": "2026-12-01T09:00:00Z",
        "base": {"ref": "develop"},
        "head": {"ref": format!("mintswarm/{ISSUE}-settle"), "sha": SHA, "repo": {"full_name": REPO}},
        "labels": [], "mergeable": true, "mergeable_state": "draft", "merged": false,
        "merge_commit_sha": null, "changed_files": 2, "merged_at": null, "merged_by": null,
    })
    .to_string()
}

/// A thread whose first comment is `body` by `author`.
fn thread(id: &str, author: &str, body: &str) -> Value {
    json!({"id": id, "isResolved": false, "comments": {"nodes": [
        {"body": body, "author": {"login": author}},
    ]}})
}

/// `thread`, resolved.
fn resolved(mut thread: Value) -> Value {
    thread["isResolved"] = json!(true);
    thread
}

fn threads(nodes: &[Value]) -> String {
    json!({"data": {"repository": {"pullRequest": {"reviewThreads": {
        "nodes": nodes, "pageInfo": {"hasNextPage": false, "endCursor": null},
    }}}}})
    .to_string()
}

/// The bee's thread on `finding` of round 1.
fn bee_thread(id: &str, finding: &str) -> Value {
    let body = format!("**{finding} · major** (round 1): It breaks.");
    thread(id, BEE_SLUG, &body)
}

fn artifact(text: &str) -> String {
    json!({"artifact": {"name": "round", "body": text}}).to_string()
}

/// Address round 1, which fixed F1 and disputed F2.
fn address_round() -> String {
    artifact(
        "---\nstatus: complete\nartefact: address\nquestions: []\nreason: ''\nresponses:\n  \
         - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }\n  \
         - { finding: F2, response: disputed, detail: It holds. }\n---\n# Address round 1: x\n",
    )
}

/// Review round 2, with the findings `findings` as YAML.
fn review_round(findings: &str) -> String {
    artifact(&format!(
        "---\nstatus: complete\nartefact: review\nquestions: []\nreason: ''\n\
         findings: {findings}\n---\n# Review round 2: x\n"
    ))
}

/// Scripts the reads before the first thread write: the pull request, the artefacts and the
/// threads.
fn script_reads(server: &Responder, artefacts: &[String], nodes: &[Value]) {
    script_mint(server, READ_TOKEN);
    server.reply(200, pull());
    if !artefacts.is_empty() {
        script_mint(server, ISSUES_TOKEN);
    }
    for artefact in artefacts {
        server.reply(200, artefact.clone());
    }
    server.reply(200, threads(nodes));
}

/// Scripts one thread's reply and resolution, after the thread token's mint when `mint`.
fn script_write(server: &Responder, mint: bool) {
    if mint {
        script_mint(server, THREAD_TOKEN);
    }
    server.reply(
        200,
        r#"{"data": {"node": {"isResolved": false, "comments": {"nodes": [{"body": "x"}]}}}}"#,
    );
    server.reply(
        200,
        r#"{"data": {"resolveReviewThread": {"thread": {"isResolved": true}}}}"#,
    );
}

#[tokio::test]
async fn a_fixed_thread_and_an_accepted_dispute_are_resolved_and_exit_0() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let (fixed, disputed) = (bee_thread("T1", "F1"), bee_thread("T2", "F2"));
    script_reads(
        &server,
        &[address_round(), review_round("[]")],
        &[fixed.clone(), disputed.clone()],
    );
    script_write(&server, true);
    script_write(&server, false);
    server.reply(200, threads(&[resolved(fixed), resolved(disputed)]));
    let outcome = run(&home, &server, &request(&[ADDRESS], &[REVIEW])).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.stdout, "resolved: T1 (F1)\nresolved: T2 (F2)\n");
    assert_eq!(
        outcome.mutations(),
        [
            json!({"thread": "T1", "body": format!("Fixed in {SHA} (address round 1).")}),
            json!({"thread": "T2", "body": format!(
                "Dispute accepted: review round 2 ([review](https://github.com/{REPO}/issues/\
                 {ISSUE}/artifacts/{REVIEW})) passed without raising it again."
            )}),
        ]
    );
    // The tokens `tool land` mints for the same reads and writes, and no other.
    assert_eq!(
        outcome.mints(),
        [
            json!({"issues": "read", "pull_requests": "read", "contents": "read",
                   "checks": "read", "statuses": "read", "metadata": "read"}),
            json!({"issues": "read", "metadata": "read"}),
            json!({"pull_requests": "write", "contents": "write", "metadata": "read"}),
        ]
    );
}

#[tokio::test]
async fn a_persons_thread_is_named_and_exits_3_with_the_settled_one_resolved() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let (fixed, person) = (
        bee_thread("T1", "F1"),
        thread("T2", "someone", "Why is this here?"),
    );
    script_reads(
        &server,
        &[address_round(), review_round("[]")],
        &[fixed.clone(), person.clone()],
    );
    script_write(&server, true);
    // The second read does not show the resolution yet: the thread this run resolved still counts.
    server.reply(200, threads(&[fixed, person]));
    let outcome = run(&home, &server, &request(&[ADDRESS], &[REVIEW])).await;
    assert_eq!(outcome.code, OPEN, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "resolved: T1 (F1)\n");
    assert_eq!(
        outcome.stderr,
        format!("{PREFIX}open: T2 (no finding, by someone)\n")
    );
    assert_eq!(outcome.mutations().len(), 1);
}

#[tokio::test]
async fn a_dispute_no_passing_round_accepted_stays_open_and_exits_3() {
    let home = Home::new();
    home.put_keeper();
    let findings =
        "[{ id: F3, severity: nit, location: a.rs, claim: c, evidence: e, suggested_fix: f }]";
    for (artefacts, review) in [
        (vec![address_round()], &[][..]),
        (vec![address_round(), review_round(findings)], &[REVIEW][..]),
    ] {
        let server = Responder::start().await;
        let disputed = bee_thread("T2", "F2");
        script_reads(&server, &artefacts, std::slice::from_ref(&disputed));
        server.reply(200, threads(&[disputed]));
        let outcome = run(&home, &server, &request(&[ADDRESS], review)).await;
        assert_eq!(outcome.code, OPEN, "stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, "");
        assert_eq!(
            outcome.stderr,
            format!("{PREFIX}open: T2 (F2, by {BEE_SLUG})\n")
        );
        assert!(outcome.mutations().is_empty());
    }
}

#[tokio::test]
async fn a_settled_thread_a_person_commented_in_stays_open_and_exits_3() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let comment = |login: &str| json!({"body": "x", "author": {"login": login}});
    let with = |mut thread: Value, later: &[&str]| {
        let nodes = thread["comments"]["nodes"].as_array_mut().unwrap();
        nodes.extend(later.iter().copied().map(comment));
        thread
    };
    // Both are fixed or accepted; our own Apps commented in T1, and then a person in T2.
    let ours = with(bee_thread("T1", "F1"), &[BEE_SLUG, KEEPER_SLUG]);
    let objected = with(bee_thread("T2", "F2"), &[BEE_SLUG, "someone", BEE_SLUG]);
    // A person's own thread is not marked, whoever answered in it.
    let person = with(thread("T3", "someone", "Why?"), &[BEE_SLUG, "someone"]);
    script_reads(
        &server,
        &[address_round(), review_round("[]")],
        &[ours.clone(), objected.clone(), person.clone()],
    );
    script_write(&server, true);
    server.reply(200, threads(&[resolved(ours), objected, person]));
    let outcome = run(&home, &server, &request(&[ADDRESS], &[REVIEW])).await;
    assert_eq!(outcome.code, OPEN, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "resolved: T1 (F1)\n");
    assert_eq!(
        outcome.stderr,
        format!(
            "{PREFIX}open: T2 (F2, by {BEE_SLUG}, held by a later comment)\n\
             {PREFIX}open: T3 (no finding, by someone)\n"
        )
    );
    assert_eq!(outcome.mutations().len(), 1);
}

#[tokio::test]
async fn a_closed_or_another_issues_pull_request_exits_1_before_any_other_read() {
    let home = Home::new();
    home.put_keeper();
    for (what, path, value) in [
        ("closed", "/state", "closed"),
        ("another issue's", "/head/ref", "mintswarm/99-another"),
        ("no job branch", "/head/ref", "feat/5-settle"),
        ("a fork's", "/head/repo/full_name", "someone/widgets"),
    ] {
        let server = Responder::start().await;
        let mut pull: Value = serde_json::from_str(&pull()).unwrap();
        *pull.pointer_mut(path).unwrap() = json!(value);
        script_mint(&server, READ_TOKEN);
        server.reply(200, pull.to_string());
        let outcome = run(&home, &server, &request(&[ADDRESS], &[REVIEW])).await;
        assert_eq!(outcome.code, FAILED, "{what}: {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, "", "{what}");
        assert!(
            outcome.stderr.starts_with(&format!("{PREFIX}refused: ")),
            "{what}: {:?}",
            outcome.stderr
        );
        // The mint's two requests and the pull request, and nothing after it.
        assert_eq!(outcome.requests.len(), 3, "{what}");
    }
}

#[tokio::test]
async fn no_open_thread_exits_0_and_an_unreadable_artefact_is_one_line() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, READ_TOKEN);
    server.reply(200, pull());
    script_mint(&server, ISSUES_TOKEN);
    server.reply(404, r#"{"message": "Not Found"}"#);
    server.reply(200, threads(&[]));
    server.reply(200, threads(&[]));
    let outcome = run(&home, &server, &request(&[ADDRESS], &[])).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert_eq!(outcome.stderr.lines().count(), 1, "{:?}", outcome.stderr);
    assert!(outcome.stderr.starts_with(PREFIX), "{:?}", outcome.stderr);
}

#[tokio::test]
async fn a_thread_write_github_refuses_exits_1_after_the_lines_of_what_was_done() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_reads(
        &server,
        &[review_round("[]"), address_round(), review_round("[]")],
        &[bee_thread("T1", "F1"), bee_thread("T2", "F2")],
    );
    script_write(&server, true);
    server.reply(
        200,
        r#"{"data": {"node": {"isResolved": false, "comments": {"nodes": [{"body": "x"}]}}}}"#,
    );
    server.reply(
        200,
        r#"{"data": null, "errors": [{"type": "FORBIDDEN", "message": "Resource not accessible by integration"}]}"#,
    );
    // The first address number gives a review round, which is skipped.
    let outcome = run(&home, &server, &request(&[2, ADDRESS], &[REVIEW])).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    // T1 was resolved and the artefact skipped before T2 was refused, and both are still named.
    assert_eq!(outcome.stdout, "resolved: T1 (F1)\n");
    let lines: Vec<_> = outcome.stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("artefact 2 "), "{lines:?}");
    assert!(lines.iter().all(|line| line.starts_with(PREFIX)));
    assert_eq!(outcome.mutations().len(), 2);
}

#[tokio::test]
async fn a_failing_second_thread_read_exits_1_after_the_resolved_lines() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_reads(&server, &[address_round()], &[bee_thread("T1", "F1")]);
    script_write(&server, true);
    server.reply(
        200,
        r#"{"data": null, "errors": [{"type": "FORBIDDEN", "message": "Resource not accessible by integration"}]}"#,
    );
    let outcome = run(&home, &server, &request(&[ADDRESS], &[])).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "resolved: T1 (F1)\n");
    assert_eq!(outcome.stderr.lines().count(), 1, "{:?}", outcome.stderr);
    assert!(outcome.stderr.starts_with(PREFIX), "{:?}", outcome.stderr);
    assert_eq!(outcome.mutations().len(), 1);
}

#[tokio::test]
async fn a_bad_argument_or_config_exits_2_with_nothing_sent() {
    let home = Home::new();
    home.put_keeper();
    let no_keeper = Home::new();
    let no_bee = Home::new();
    no_bee.put_keeper();
    std::fs::remove_file(no_bee.config("bee-app.json")).unwrap();
    let good = request(&[ADDRESS], &[REVIEW]);
    for (what, home, request) in [
        (
            "a malformed repository",
            &home,
            Request {
                repo: "widgets".to_owned(),
                ..good.clone()
            },
        ),
        (
            "PR 0",
            &home,
            Request {
                pr: 0,
                ..good.clone()
            },
        ),
        (
            "issue 0",
            &home,
            Request {
                issue: 0,
                ..good.clone()
            },
        ),
        ("no keeper config", &no_keeper, good.clone()),
        ("no bee config", &no_bee, good.clone()),
    ] {
        let server = Responder::start().await;
        let outcome = run(home, &server, &request).await;
        assert_eq!(outcome.code, REFUSED, "{what}: {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, "", "{what}");
        assert_eq!(outcome.stderr.lines().count(), 1, "{what}");
        assert!(outcome.stderr.starts_with(PREFIX), "{what}");
        assert!(outcome.requests.is_empty(), "{what}");
    }
}

#[test]
fn the_built_binary_names_its_exit_codes_and_refuses_a_missing_config() {
    let help = binary(&["tool", "settle-threads", "--help"], &[]);
    assert!(help.status.success(), "{help:?}");
    let text = String::from_utf8(help.stdout).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for code in [
        "Exit 0 when no thread is open",
        "3 when another thread is open",
        "1 for a refused PR",
        "2 for a bad argument",
    ] {
        assert!(text.contains(code), "{code:?} in {text}");
    }
    let home = Home::new();
    let args = [
        "tool",
        "settle-threads",
        "7",
        "--repo",
        REPO,
        "--issue",
        "5",
    ];
    let refused = binary(&args, &[("HOME", &home.path().as_os_str().to_owned())]);
    assert_eq!(refused.status.code(), Some(i32::from(REFUSED)));
    assert!(refused.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&refused.stderr).contains(KEEPER_SLUG));
    // PR 0 is refused by the argument parser.
    let zero = binary(
        &[
            "tool",
            "settle-threads",
            "0",
            "--repo",
            REPO,
            "--issue",
            "5",
        ],
        &[],
    );
    assert_eq!(zero.status.code(), Some(2));
}
