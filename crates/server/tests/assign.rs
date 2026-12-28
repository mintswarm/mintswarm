//! `mintswarm-server assign` and `release` against a scripted GitHub: `assign` posts the issue's
//! owner, found up the parent chain for a bot-filed issue, for every owner reason; skips an owner
//! already assigned; refuses `pr` and `merge` before any request; assigns an unowned issue's root
//! code owners from CODEOWNERS at `--base`, refuses a `--base` that is not a full commit id, and
//! fails on an unowned issue with no `--base`, a `--base` GitHub does not show, or no root code
//! owners, and on a login GitHub drops. `release` removes the assignments the keeper or the bee made and
//! keeps those a person made, whatever the reason. Every request goes with the keeper's minted
//! token, an inherited `MSW_TOKEN` is ignored, a keeper config that is the bee's is refused, and
//! no secret leaks. Both refuse, with no request, a repository their records name as a source,
//! a run with neither `--config` nor `--project-setup`, and a `--config` whose store nobody
//! listens on.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_domain::tracker::AssignmentReason;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::assign::{self, Action, FAILED, REFUSED};
use mintswarm_server::records::RecordArgs;
use support::{
    BEE_SLUG, Home, KEEPER_SLUG, NO_DATABASE, Named, assert_no_leak, pem_body, private_key,
    put_plane_config, put_project_setup, script_mint, windows,
};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const BEE_TOKEN: &str = "ghs_BeeInheritedT0ken0123456789abcdef";
const REPO: &str = "octo/widgets";
const ISSUE_PATH: &str = "/repos/octo/widgets/issues/7";
const ASSIGNEES_PATH: &str = "/repos/octo/widgets/issues/7/assignees";
const OWNER: &str = "alice";
const ANCESTOR: &str = "carol";
const HELPER: &str = "bob";

/// The reasons `assign` takes, which wait on the issue's owner.
const OWNER_REASONS: [AssignmentReason; 6] = [
    AssignmentReason::NeedsInput,
    AssignmentReason::ExternalSteps,
    AssignmentReason::Escalation,
    AssignmentReason::Plan,
    AssignmentReason::Design,
    AssignmentReason::Decomposition,
];

/// Every reason `release` takes.
const ALL_REASONS: [AssignmentReason; 8] = [
    AssignmentReason::Plan,
    AssignmentReason::Design,
    AssignmentReason::Decomposition,
    AssignmentReason::NeedsInput,
    AssignmentReason::ExternalSteps,
    AssignmentReason::Escalation,
    AssignmentReason::Pr,
    AssignmentReason::Merge,
];

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn bee_login() -> String {
    format!("{BEE_SLUG}[bot]")
}

/// A GitHub user object for `login`, a bot when it ends in `[bot]`.
fn user(login: &str) -> serde_json::Value {
    let kind = if login.ends_with("[bot]") {
        "Bot"
    } else {
        "User"
    };
    serde_json::json!({ "login": login, "type": kind })
}

/// GitHub's JSON for issue `number`, filed by `author`, assigned to `assignees`.
fn issue_json(number: u64, author: &str, assignees: &[&str]) -> String {
    serde_json::json!({
        "number": number,
        "title": format!("Issue {number}"),
        "body": "",
        "state": "open",
        "labels": [],
        "user": user(author),
        "assignees": assignees.iter().map(|login| user(login)).collect::<Vec<_>>(),
        "html_url": format!("https://github.com/octo/widgets/issues/{number}"),
        "created_at": "2026-12-01T10:00:00Z",
    })
    .to_string()
}

/// GitHub's `assigned` event for `assignee`, made by `actor` through the App `app`, if any.
fn assigned(id: u64, assignee: &str, actor: &str, app: Option<&str>) -> serde_json::Value {
    let mut event = serde_json::json!({
        "id": id,
        "event": "assigned",
        "assignee": user(assignee),
        "actor": user(actor),
        "assigner": user(actor),
        "created_at": format!("2026-12-01T10:0{id}:00Z"),
    });
    if let Some(slug) = app {
        event["performed_via_github_app"] = serde_json::json!({ "slug": slug });
    }
    event
}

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

/// Runs `action` with `reason` on issue 7 in `home` against `server`, with `vars` as the
/// environment.
async fn run(
    home: &Home,
    server: &Responder,
    action: Action,
    reason: AssignmentReason,
    vars: &[(&str, OsString)],
) -> Outcome {
    run_at(home, server, action, reason, vars, None).await
}

/// [`run`] with `base` as `--base`, and a project setup naming [`REPO`] as tracking.
async fn run_at(
    home: &Home,
    server: &Responder,
    action: Action,
    reason: AssignmentReason,
    vars: &[(&str, OsString)],
    base: Option<&str>,
) -> Outcome {
    let records = RecordArgs {
        config: None,
        project_setup: Some(put_project_setup(home.path(), REPO, Named::Tracking)),
    };
    run_with(home, server, action, reason, vars, base, records).await
}

/// [`run_at`] with `records` as the record options.
async fn run_with(
    home: &Home,
    server: &Responder,
    action: Action,
    reason: AssignmentReason,
    vars: &[(&str, OsString)],
    base: Option<&str>,
    records: RecordArgs,
) -> Outcome {
    let request = assign::Request {
        repo: REPO.to_owned(),
        issue: 7,
        reason,
        base: base.map(str::to_owned),
        records,
    };
    let vars: HashMap<&str, OsString> = vars.iter().cloned().collect();
    let lookup = |name: &str| vars.get(name).cloned();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = assign::run(
        action,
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

/// A home with the bee's and the keeper's App configs.
fn home() -> Home {
    let home = Home::new();
    home.put_keeper();
    home
}

/// Scripts the mint and the issue read of issue 7 filed by `author`.
fn script_issue(server: &Responder, author: &str) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, issue_json(7, author, &[]));
    server.reply(200, "[]");
}

/// Scripts the parent chain of a bot-filed issue 7: the bee filed its parent 5, and carol
/// filed 5's parent 3.
fn script_chain(server: &Responder) {
    server.reply(200, issue_json(5, &bee_login(), &[]));
    server.reply(200, issue_json(3, ANCESTOR, &[]));
}

/// Scripts the assignee read of issue 7, with no assignee, and an answer assigning `owner`.
fn script_assign(server: &Responder, owner: &str) {
    server.reply(200, issue_json(7, OWNER, &[]));
    server.reply(201, issue_json(7, OWNER, &[owner]));
}

/// The requests that are not the mint's.
fn calls(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| {
            !request.path.ends_with("/installation") && !request.path.ends_with("/access_tokens")
        })
        .collect()
}

/// The assignee additions GitHub saw.
fn posts(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == ASSIGNEES_PATH)
        .collect()
}

/// The assignee removals GitHub saw.
fn deletes(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| request.method == "DELETE" && request.path == ASSIGNEES_PATH)
        .collect()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("the request body is JSON")
}

fn assignees(logins: &[&str]) -> serde_json::Value {
    serde_json::json!({ "assignees": logins })
}

/// Asserts a failure: `code`, nothing on stdout, and one line on stderr from `action`.
fn assert_failed(outcome: &Outcome, action: Action, code: u8, what: &str) {
    let prefix = match action {
        Action::Assign => "mintswarm-server assign: ",
        Action::Release => "mintswarm-server release: ",
    };
    assert_eq!(outcome.code, code, "{what}: stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "", "{what}");
    assert!(
        outcome.stderr.starts_with(prefix)
            && outcome.stderr.ends_with('\n')
            && outcome.stderr.matches('\n').count() == 1,
        "{what}: stderr {:?}",
        outcome.stderr
    );
}

#[tokio::test]
async fn needs_input_assigns_the_author_of_a_person_filed_issue() {
    let home = home();
    let server = Responder::start().await;
    script_issue(&server, OWNER);
    script_assign(&server, OWNER);
    let outcome = run(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::NeedsInput,
        &[],
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{OWNER}\n"));
    assert_eq!(outcome.stderr, "");
    let posted = posts(&outcome.requests);
    assert_eq!(posted.len(), 1, "{:?}", outcome.requests);
    assert_eq!(json(&posted[0].body), assignees(&[OWNER]));
    assert!(
        !outcome
            .requests
            .iter()
            .any(|request| request.path.ends_with("/parent")),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn a_bot_filed_issue_assigns_the_nearest_person_filed_ancestor() {
    let home = home();
    let server = Responder::start().await;
    script_issue(&server, &keeper_login());
    script_chain(&server);
    script_assign(&server, ANCESTOR);
    let outcome = run(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::NeedsInput,
        &[],
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{ANCESTOR}\n"));
    let parents: Vec<&str> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/parent"))
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(
        parents,
        [
            "/repos/octo/widgets/issues/7/parent",
            "/repos/octo/widgets/issues/5/parent"
        ]
    );
    let posted = posts(&outcome.requests);
    assert_eq!(posted.len(), 1);
    assert_eq!(json(&posted[0].body), assignees(&[ANCESTOR]));
}

#[tokio::test]
async fn every_owner_reason_assigns_the_same_owner_as_needs_input() {
    for reason in OWNER_REASONS {
        let home = home();
        let server = Responder::start().await;
        script_issue(&server, OWNER);
        script_assign(&server, OWNER);
        let outcome = run(&home, &server, Action::Assign, reason, &[]).await;
        assert_eq!(outcome.code, 0, "{reason:?}: stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, format!("{OWNER}\n"), "{reason:?}");
        let posted = posts(&outcome.requests);
        assert_eq!(posted.len(), 1, "{reason:?}");
        assert_eq!(json(&posted[0].body), assignees(&[OWNER]), "{reason:?}");

        let home = self::home();
        let server = Responder::start().await;
        script_issue(&server, &keeper_login());
        script_chain(&server);
        script_assign(&server, ANCESTOR);
        let outcome = run(&home, &server, Action::Assign, reason, &[]).await;
        assert_eq!(outcome.code, 0, "{reason:?}: stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stdout, format!("{ANCESTOR}\n"), "{reason:?}");
        let posted = posts(&outcome.requests);
        assert_eq!(posted.len(), 1, "{reason:?}");
        assert_eq!(json(&posted[0].body), assignees(&[ANCESTOR]), "{reason:?}");
    }
}

#[tokio::test]
async fn an_owner_already_assigned_gets_no_post() {
    let home = home();
    let server = Responder::start().await;
    script_issue(&server, OWNER);
    server.reply(200, issue_json(7, OWNER, &["Alice"]));
    let outcome = run(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::NeedsInput,
        &[],
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{OWNER}\n"));
    assert!(
        posts(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn release_removes_the_planes_assignee_and_keeps_a_persons_for_every_reason() {
    for (app, actor) in [(KEEPER_SLUG, keeper_login()), (BEE_SLUG, bee_login())] {
        for reason in ALL_REASONS {
            let home = home();
            let server = Responder::start().await;
            script_mint(&server, KEEPER_TOKEN);
            server.reply(200, issue_json(7, OWNER, &[OWNER, HELPER]));
            server.reply(
                200,
                serde_json::json!([
                    assigned(1, OWNER, &actor, Some(app)),
                    assigned(2, HELPER, HELPER, None),
                ])
                .to_string(),
            );
            server.reply(200, issue_json(7, OWNER, &[HELPER]));
            let outcome = run(&home, &server, Action::Release, reason, &[]).await;
            assert_eq!(
                outcome.code, 0,
                "{app} {reason:?}: stderr {:?}",
                outcome.stderr
            );
            assert_eq!(outcome.stdout, "", "{app} {reason:?}");
            assert_eq!(outcome.stderr, "", "{app} {reason:?}");
            let removed = deletes(&outcome.requests);
            assert_eq!(removed.len(), 1, "{app} {reason:?}");
            assert_eq!(
                json(&removed[0].body),
                assignees(&[OWNER]),
                "{app} {reason:?}"
            );
        }
    }
}

#[tokio::test]
async fn release_with_nothing_of_the_planes_sends_no_delete() {
    let home = home();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, issue_json(7, OWNER, &[HELPER]));
    server.reply(
        200,
        serde_json::json!([assigned(1, HELPER, HELPER, None)]).to_string(),
    );
    let outcome = run(
        &home,
        &server,
        Action::Release,
        AssignmentReason::NeedsInput,
        &[],
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(
        deletes(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn assign_pr_or_merge_is_refused_naming_358_with_no_request() {
    for reason in [AssignmentReason::Pr, AssignmentReason::Merge] {
        let home = home();
        let server = Responder::start().await;
        let outcome = run(&home, &server, Action::Assign, reason, &[]).await;
        assert_failed(&outcome, Action::Assign, REFUSED, &format!("{reason:?}"));
        assert!(outcome.stderr.contains("#358"), "{:?}", outcome.stderr);
        assert!(
            outcome.requests.is_empty(),
            "{reason:?}: {:?}",
            outcome.requests
        );
    }
}

#[tokio::test]
async fn no_person_filed_ancestor_fails_and_posts_nothing() {
    let home = home();
    let server = Responder::start().await;
    script_issue(&server, &keeper_login());
    server.reply(404, r#"{"message": "Not Found"}"#);
    let outcome = run(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::NeedsInput,
        &[],
    )
    .await;
    assert_failed(&outcome, Action::Assign, FAILED, "no owner");
    assert!(outcome.stderr.contains("#7"), "{:?}", outcome.stderr);
    assert!(outcome.stderr.contains("--base"), "{:?}", outcome.stderr);
    assert!(
        posts(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn a_login_github_drops_fails() {
    let home = home();
    let server = Responder::start().await;
    script_issue(&server, OWNER);
    server.reply(200, issue_json(7, OWNER, &[]));
    server.reply(201, issue_json(7, OWNER, &[]));
    let outcome = run(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::NeedsInput,
        &[],
    )
    .await;
    assert_failed(&outcome, Action::Assign, FAILED, "dropped login");
    assert_eq!(posts(&outcome.requests).len(), 1);
}

#[tokio::test]
async fn every_request_goes_with_the_keeper_token_and_an_inherited_one_is_ignored() {
    let vars = [("MSW_TOKEN", OsString::from(BEE_TOKEN))];
    let mut outcomes = Vec::new();

    let home = home();
    let server = Responder::start().await;
    script_issue(&server, &keeper_login());
    script_chain(&server);
    script_assign(&server, ANCESTOR);
    outcomes.push(
        run(
            &home,
            &server,
            Action::Assign,
            AssignmentReason::NeedsInput,
            &vars,
        )
        .await,
    );

    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, issue_json(7, OWNER, &[OWNER]));
    server.reply(
        200,
        serde_json::json!([assigned(1, OWNER, &keeper_login(), Some(KEEPER_SLUG))]).to_string(),
    );
    server.reply(200, issue_json(7, OWNER, &[]));
    outcomes.push(
        run(
            &home,
            &server,
            Action::Release,
            AssignmentReason::ExternalSteps,
            &vars,
        )
        .await,
    );

    for outcome in &outcomes {
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        let mints: Vec<&Request> = outcome
            .requests
            .iter()
            .filter(|request| request.path.ends_with("/access_tokens"))
            .collect();
        assert_eq!(mints.len(), 1, "{:?}", outcome.requests);
        assert_eq!(
            json(&mints[0].body),
            serde_json::json!({
                "repositories": ["widgets"],
                "permissions": {"issues": "write", "pull_requests": "write", "metadata": "read"},
            })
        );
        let calls = calls(&outcome.requests);
        assert!(!calls.is_empty());
        for request in calls {
            assert_eq!(
                request.header("authorization"),
                Some(format!("Bearer {KEEPER_TOKEN}").as_str()),
                "{request:?}"
            );
        }
        for request in &outcome.requests {
            for (_, value) in &request.headers {
                assert!(!value.contains(BEE_TOKEN), "{request:?}");
            }
            assert!(!request.body.contains(BEE_TOKEN), "{request:?}");
        }
    }
    let issue_reads = outcomes[0]
        .requests
        .iter()
        .filter(|request| request.path == ISSUE_PATH)
        .count();
    assert_eq!(issue_reads, 2, "the issue and its assignees");
}

#[tokio::test]
async fn a_keeper_config_that_is_the_bees_sends_nothing() {
    let home = home();
    let bee = home.config("bee-app.json").into_os_string();
    for action in [Action::Assign, Action::Release] {
        let server = Responder::start().await;
        let outcome = run(
            &home,
            &server,
            action,
            AssignmentReason::NeedsInput,
            &[("MSW_KEEPER_CONFIG", bee.clone())],
        )
        .await;
        assert_failed(&outcome, action, REFUSED, "bee config");
        assert!(outcome.requests.is_empty(), "{:?}", outcome.requests);
    }
}

#[tokio::test]
async fn no_secret_reaches_the_output() {
    let vars = [("MSW_TOKEN", OsString::from(BEE_TOKEN))];
    let mut outputs = Vec::new();
    let mut bearers = Vec::new();
    let mut record = |what: &'static str, outcome: Outcome| {
        for request in &outcome.requests {
            if let Some(bearer) = request
                .header("authorization")
                .and_then(|value| value.strip_prefix("Bearer "))
            {
                bearers.push(bearer.to_owned());
            }
        }
        outputs.push((what, outcome.stdout, outcome.stderr));
    };

    let home = home();
    let server = Responder::start().await;
    script_issue(&server, OWNER);
    script_assign(&server, OWNER);
    record(
        "assign",
        run(
            &home,
            &server,
            Action::Assign,
            AssignmentReason::NeedsInput,
            &vars,
        )
        .await,
    );

    let server = Responder::start().await;
    script_issue(&server, &keeper_login());
    server.reply(404, r#"{"message": "Not Found"}"#);
    record(
        "no owner",
        run(
            &home,
            &server,
            Action::Assign,
            AssignmentReason::NeedsInput,
            &vars,
        )
        .await,
    );

    let server = Responder::start().await;
    script_issue(&server, OWNER);
    server.reply(200, issue_json(7, OWNER, &[]));
    server.reply(201, issue_json(7, OWNER, &[]));
    record(
        "dropped",
        run(
            &home,
            &server,
            Action::Assign,
            AssignmentReason::NeedsInput,
            &vars,
        )
        .await,
    );

    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(500, r#"{"message": "Server Error"}"#);
    record(
        "release failure",
        run(
            &home,
            &server,
            Action::Release,
            AssignmentReason::Plan,
            &vars,
        )
        .await,
    );

    let server = Responder::start().await;
    record(
        "pr",
        run(&home, &server, Action::Assign, AssignmentReason::Pr, &vars).await,
    );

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

const BASE: &str = "0123456789abcdef0123456789abcdef01234567";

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

/// Scripts an unowned issue 7, the bee's with no parent, and the read mint and CODEOWNERS
/// read at [`BASE`] holding `codeowners`.
fn script_unowned(server: &Responder, codeowners: &str) {
    script_issue(server, &bee_login());
    server.reply(404, r#"{"message": "Not Found"}"#);
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, contents(".github/CODEOWNERS", codeowners));
}

#[tokio::test]
async fn an_unowned_issue_with_base_assigns_its_root_code_owners() {
    let home = home();
    let server = Responder::start().await;
    script_unowned(&server, "* @alice @octo/core @bob\n/docs/ @carol\n");
    server.reply(200, issue_json(7, &bee_login(), &[]));
    server.reply(201, issue_json(7, &bee_login(), &[OWNER, HELPER]));
    let outcome = run_at(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::Plan,
        &[],
        Some(BASE),
    )
    .await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{OWNER}\n{HELPER}\n"));
    assert_eq!(outcome.stderr, "");
    let read = outcome
        .requests
        .iter()
        .find(|request| request.path.contains("CODEOWNERS"))
        .expect("a CODEOWNERS read");
    assert!(read.path.contains(BASE), "{read:?}");
    let posted = posts(&outcome.requests);
    assert_eq!(posted.len(), 1, "{:?}", outcome.requests);
    assert_eq!(json(&posted[0].body), assignees(&[OWNER, HELPER]));
}

#[tokio::test]
async fn an_unowned_issue_with_no_root_code_owners_at_base_fails_and_posts_nothing() {
    let home = home();
    let server = Responder::start().await;
    script_unowned(&server, "* @octo/core\n/docs/ @carol\n");
    let outcome = run_at(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::Plan,
        &[],
        Some(BASE),
    )
    .await;
    assert_failed(&outcome, Action::Assign, FAILED, "no root code owners");
    assert!(outcome.stderr.contains("#7"), "{:?}", outcome.stderr);
    assert!(
        outcome.stderr.contains("no one was assigned"),
        "{:?}",
        outcome.stderr
    );
    assert!(
        posts(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn a_base_that_is_not_a_full_commit_id_is_refused_with_no_request() {
    for base in ["master", "0123456", ""] {
        let home = home();
        let server = Responder::start().await;
        let outcome = run_at(
            &home,
            &server,
            Action::Assign,
            AssignmentReason::Plan,
            &[],
            Some(base),
        )
        .await;
        assert_failed(&outcome, Action::Assign, REFUSED, base);
        assert!(outcome.stderr.contains("--base"), "{:?}", outcome.stderr);
        assert!(
            outcome.requests.is_empty(),
            "{base}: {:?}",
            outcome.requests
        );
    }
}

const NOT_FOUND: &str = r#"{"message": "Not Found"}"#;

/// Scripts an unowned issue 7, the bee's with no parent, and the read mint, up to the first
/// CODEOWNERS read.
fn script_unowned_reads(server: &Responder) {
    script_issue(server, &bee_login());
    server.reply(404, NOT_FOUND);
    script_mint(server, KEEPER_TOKEN);
}

#[tokio::test]
async fn an_unowned_issue_at_a_base_github_does_not_show_fails_naming_it() {
    let home = home();
    let server = Responder::start().await;
    script_unowned_reads(&server);
    // The first CODEOWNERS path is missing, and so is the commit.
    server.reply(404, NOT_FOUND);
    server.reply(404, NOT_FOUND);
    let outcome = run_at(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::Plan,
        &[],
        Some(BASE),
    )
    .await;
    assert_failed(&outcome, Action::Assign, FAILED, "unknown base");
    assert!(outcome.stderr.contains(BASE), "{:?}", outcome.stderr);
    assert!(
        !outcome.stderr.contains("root code owners"),
        "{:?}",
        outcome.stderr
    );
    assert!(
        posts(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
    let commit = format!("/repos/octo/widgets/commits/{BASE}");
    assert!(
        outcome
            .requests
            .iter()
            .any(|request| request.path == commit),
        "{:?}",
        outcome.requests
    );
}

#[tokio::test]
async fn an_unowned_issue_at_a_known_base_without_codeowners_keeps_its_line() {
    let home = home();
    let server = Responder::start().await;
    script_unowned_reads(&server);
    // Each CODEOWNERS path is missing at a commit GitHub shows.
    for _ in 0..3 {
        server.reply(404, NOT_FOUND);
        server.reply(200, format!(r#"{{"sha": "{BASE}"}}"#));
    }
    let outcome = run_at(
        &home,
        &server,
        Action::Assign,
        AssignmentReason::Plan,
        &[],
        Some(BASE),
    )
    .await;
    assert_failed(&outcome, Action::Assign, FAILED, "no CODEOWNERS");
    assert!(
        outcome
            .stderr
            .contains("CODEOWNERS at --base names no root code owners"),
        "{:?}",
        outcome.stderr
    );
    let reads: Vec<&str> = outcome
        .requests
        .iter()
        .filter(|request| request.path.contains("/contents/"))
        .map(|request| request.path.as_str())
        .collect();
    assert_eq!(reads.len(), 3, "{reads:?}");
    assert!(reads.iter().all(|path| path.contains(BASE)), "{reads:?}");
    assert!(
        posts(&outcome.requests).is_empty(),
        "{:?}",
        outcome.requests
    );
}

/// The record options that refuse [`REPO`] before any request, each with what it is.
fn refusing_records(home: &Home) -> Vec<(&'static str, RecordArgs, &'static str)> {
    let dir = home.path().join("source");
    std::fs::create_dir_all(&dir).expect("the directory is created");
    vec![
        (
            "a source record",
            RecordArgs {
                config: None,
                project_setup: Some(put_project_setup(&dir, REPO, Named::Source)),
            },
            "`upstream` is a source tracker",
        ),
        (
            "no record option",
            RecordArgs::default(),
            "give --config or --project-setup",
        ),
        (
            "a store nobody listens on",
            RecordArgs {
                config: Some(put_plane_config(home.path(), REPO, NO_DATABASE)),
                project_setup: None,
            },
            "the stored trackers could not be read",
        ),
    ]
}

#[tokio::test]
async fn assign_and_release_refuse_a_source_and_a_missing_or_unreachable_record() {
    let home = home();
    for action in [Action::Assign, Action::Release] {
        for (what, records, says) in refusing_records(&home) {
            let server = Responder::start().await;
            script_issue(&server, OWNER);
            script_assign(&server, OWNER);
            let outcome = run_with(
                &home,
                &server,
                action,
                AssignmentReason::NeedsInput,
                &[],
                None,
                records,
            )
            .await;
            assert_failed(&outcome, action, REFUSED, what);
            assert!(
                outcome.stderr.contains(says),
                "{what}: {:?}",
                outcome.stderr
            );
            assert!(
                outcome.requests.is_empty(),
                "{what}: {:?}",
                outcome.requests
            );
        }
    }
}
