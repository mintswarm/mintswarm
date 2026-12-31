//! The dogfood's keeper command lines against a scripted GitHub: every `comment`, `assign` and
//! `release` line `.mintswarm/dogfood/github/README.md` gives, with `--project-setup` naming a
//! full copy of `.mintswarm/dogfood/project-setup.yaml` in the test's own world, still posts the
//! comment, assigns the owner and releases the plane's assignments on `mintswarm/mintswarm`:
//!
//! - step 5, `comment --repo <repo> --project-setup … --issue <number> --body-file <file>
//!   [--marker steer]`, with and without the marker;
//! - step 6, `release --repo <repo> --project-setup … <number> pr`;
//! - steps 7 and 8, `assign --repo <repo> --project-setup … --base <commit> <issue> needs_input`
//!   and `external_steps`, and their `release` lines;
//! - step 11, `release … <issue> decomposition` and `assign … <issue> needs_input`;
//! - the CLA round, `comment … --issue <PR> --body-file D/evidence.md --external` and
//!   `comment … --issue <PR> --body-file D/state.md --key cla --external`.
//!
//! Each runs in process with the request the line gives; the binary takes the same options.
//!
//! The bee's `token` line of `msw_mint` in `.claude/skills/msw-new-job/common.sh` and of the
//! README, with `--project-setup` naming the same copy, still mints each permission set the
//! dogfood asks for: `new-job.sh`'s issues read, `landing-pre.sh`'s read set, the ship and
//! address set with and without workflows, and `publish.sh`'s issues write.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::path::PathBuf;
use std::time::Duration;

use mintswarm_core::mint::{MintSource, Role};
use mintswarm_domain::tracker::AssignmentReason;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{RetryPolicy, STEER_MARKER};
use mintswarm_server::assign::{self, Action};
use mintswarm_server::comment::{self, Marker};
use mintswarm_server::records::RecordArgs;
use mintswarm_server::token;
use support::{Home, KEEPER_SLUG, script_mint};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const REPO: &str = "mintswarm/mintswarm";
const NUMBER: u64 = 7;
const OWNER: &str = "alice";
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const TEXT: &str = "The maintainer asked for the smaller footprint.\n";
const CLA_MARKER: &str = "<!-- mintswarm: cla -->";
const COMMENTS_PATH: &str = "/repos/mintswarm/mintswarm/issues/7/comments";
const ASSIGNEES_PATH: &str = "/repos/mintswarm/mintswarm/issues/7/assignees";

/// The dogfood's project setup file as `.mintswarm/dogfood/project-setup.yaml` holds it: the
/// project, its repository, its one tracker with no role, its locations, memories and decision
/// tracker.
const DOGFOOD_SETUP: &str = "\
project: mintswarm
repositories:
  - { repo_key: mintswarm--mintswarm, repo: mintswarm/mintswarm, work_branch: master, required_ci: [gates] }
trackers:
  - { tracker_key: mintswarm--mintswarm, repo: mintswarm/mintswarm }
locations:
  definitions: { repo: mintswarm/mintswarm, ref: master, path: .mintswarm }
  settings:    { repo: mintswarm/mintswarm, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: mintswarm/mintswarm, branch: mintswarm-memories }
decision_tracker: mintswarm--mintswarm
";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

/// The test's world: a home with the keeper's App config, and the dogfood's setup file at
/// `.mintswarm/dogfood/project-setup.yaml` under it.
struct World {
    home: Home,
    setup: PathBuf,
}

impl World {
    fn new() -> Self {
        let home = Home::new();
        home.put_keeper();
        let dogfood = home.path().join(".mintswarm").join("dogfood");
        std::fs::create_dir_all(&dogfood).expect("the dogfood directory is created");
        let setup = dogfood.join("project-setup.yaml");
        std::fs::write(&setup, DOGFOOD_SETUP).expect("the setup file is written");
        Self { home, setup }
    }

    fn records(&self) -> RecordArgs {
        RecordArgs {
            config: None,
            project_setup: Some(self.setup.clone()),
        }
    }

    fn source(&self, server: &Responder) -> MintSource {
        MintSource {
            api_base: server.base.clone(),
            retry: RetryPolicy {
                attempts: 1,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(1),
                ..RetryPolicy::default()
            },
            tools: self.home.tools.clone(),
        }
    }

    /// Runs the `assign` or `release` line for `reason`, `assign` with `--base`.
    async fn assign(&self, server: &Responder, action: Action, reason: AssignmentReason) {
        let request = assign::Request {
            repo: REPO.to_owned(),
            issue: NUMBER,
            reason,
            base: (action == Action::Assign).then(|| BASE.to_owned()),
            records: self.records(),
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = assign::run(
            action,
            &request,
            &self.source(server),
            |_: &str| None,
            self.home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        assert_eq!(
            code,
            0,
            "{} {reason:?}: {}",
            action.name(),
            String::from_utf8_lossy(&stderr)
        );
    }

    /// Runs a `comment` line with `marker`, `key` and `external`.
    async fn comment(
        &self,
        server: &Responder,
        marker: Option<Marker>,
        key: Option<&str>,
        external: bool,
    ) -> String {
        let body_file = self.home.path().join("body.md");
        std::fs::write(&body_file, TEXT).expect("the body file is written");
        let request = comment::Request {
            repo: REPO.to_owned(),
            issue: NUMBER,
            body_file,
            marker,
            key: key.map(str::to_owned),
            external,
            records: self.records(),
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = comment::run(
            &request,
            &self.source(server),
            |_: &str| None,
            self.home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        assert_eq!(code, 0, "comment: {}", String::from_utf8_lossy(&stderr));
        String::from_utf8(stdout).expect("stdout is UTF-8")
    }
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

/// GitHub's JSON for issue 7, filed by [`OWNER`], assigned to `assignees`.
fn issue_json(assignees: &[&str]) -> String {
    serde_json::json!({
        "id": 3_000_007, "number": NUMBER, "title": "Issue 7", "body": "", "state": "open",
        "labels": [], "user": user(OWNER),
        "assignees": assignees.iter().map(|login| user(login)).collect::<Vec<_>>(),
        "html_url": "https://github.com/mintswarm/mintswarm/issues/7",
        "created_at": "2026-12-01T10:00:00Z", "updated_at": "2026-12-01T10:00:00Z",
    })
    .to_string()
}

fn url(id: u64) -> String {
    format!("https://github.com/mintswarm/mintswarm/issues/7#issuecomment-{id}")
}

/// GitHub's JSON for comment `id` by the keeper with `body`.
fn comment_json(id: u64, body: &str) -> String {
    serde_json::json!({
        "id": id, "node_id": format!("IC_kwDOMint{id}"), "html_url": url(id),
        "user": { "login": keeper_login(), "id": 359_856_779, "type": "Bot" },
        "body": body,
        "created_at": "2099-01-01T00:00:00Z", "updated_at": "2099-01-01T00:00:00Z",
    })
    .to_string()
}

fn writes<'a>(requests: &'a [Request], method: &str, path: &str) -> Vec<&'a Request> {
    requests
        .iter()
        .filter(|request| request.method == method && request.path == path)
        .collect()
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("the request body is JSON")
}

/// Scripts an `assign` of issue 7's owner: the mint, the issue, its events, the assignee read
/// and GitHub's answer assigning the owner.
fn script_assign(server: &Responder) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, issue_json(&[]));
    server.reply(200, "[]");
    server.reply(200, issue_json(&[]));
    server.reply(201, issue_json(&[OWNER]));
}

/// Scripts a `release` of the owner the keeper assigned: the mint, the issue, its `assigned`
/// event by the keeper's App, and GitHub's answer to the removal.
fn script_release(server: &Responder) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(200, issue_json(&[OWNER]));
    server.reply(
        200,
        serde_json::json!([{
            "id": 1, "event": "assigned", "assignee": user(OWNER),
            "actor": user(&keeper_login()), "assigner": user(&keeper_login()),
            "created_at": "2026-12-01T10:01:00Z",
            "performed_via_github_app": { "slug": KEEPER_SLUG },
        }])
        .to_string(),
    );
    server.reply(200, issue_json(&[]));
}

#[tokio::test]
async fn the_assign_and_release_lines_assign_and_release_the_owner() {
    let world = World::new();
    for (step, action, reason) in [
        ("step 6", Action::Release, AssignmentReason::Pr),
        ("step 7", Action::Assign, AssignmentReason::NeedsInput),
        ("step 7", Action::Release, AssignmentReason::NeedsInput),
        ("step 8", Action::Assign, AssignmentReason::ExternalSteps),
        ("step 8", Action::Release, AssignmentReason::ExternalSteps),
        ("step 11", Action::Release, AssignmentReason::Decomposition),
        ("step 11", Action::Assign, AssignmentReason::NeedsInput),
    ] {
        let server = Responder::start().await;
        match action {
            Action::Assign => script_assign(&server),
            Action::Release => script_release(&server),
        }
        world.assign(&server, action, reason).await;
        let requests = server.requests();
        let (method, other) = match action {
            Action::Assign => ("POST", "DELETE"),
            Action::Release => ("DELETE", "POST"),
        };
        let changed = writes(&requests, method, ASSIGNEES_PATH);
        assert_eq!(changed.len(), 1, "{step} {reason:?}: {requests:?}");
        assert_eq!(
            json(&changed[0].body),
            serde_json::json!({ "assignees": [OWNER] }),
            "{step} {reason:?}"
        );
        assert!(
            writes(&requests, other, ASSIGNEES_PATH).is_empty(),
            "{step} {reason:?}"
        );
    }
}

#[tokio::test]
async fn the_step_5_comment_lines_post_the_comment() {
    let world = World::new();
    let marked = format!("{STEER_MARKER}\n{TEXT}");
    for (marker, body) in [(None, TEXT.to_owned()), (Some(Marker::Steer), marked)] {
        let server = Responder::start().await;
        script_mint(&server, KEEPER_TOKEN);
        server.reply(201, comment_json(9301, &body));
        let printed = world.comment(&server, marker, None, false).await;
        assert_eq!(printed, format!("{}\n", url(9301)), "{marker:?}");
        let requests = server.requests();
        let posted = writes(&requests, "POST", COMMENTS_PATH);
        assert_eq!(posted.len(), 1, "{marker:?}: {requests:?}");
        assert_eq!(json(&posted[0].body), serde_json::json!({ "body": body }));
    }
}

#[tokio::test]
async fn the_cla_comment_lines_post_the_evidence_and_the_keyed_state() {
    let world = World::new();

    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(201, comment_json(9310, TEXT));
    let printed = world.comment(&server, None, None, true).await;
    assert_eq!(printed, format!("{}\n", url(9310)));
    let requests = server.requests();
    let posted = writes(&requests, "POST", COMMENTS_PATH);
    assert_eq!(posted.len(), 1, "{requests:?}");
    assert_eq!(json(&posted[0].body), serde_json::json!({ "body": TEXT }));

    let server = Responder::start().await;
    let keyed = format!("{CLA_MARKER}\n{TEXT}");
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, issue_json(&[]));
    server.reply(200, "[]");
    server.reply(201, comment_json(9311, &keyed));
    let printed = world.comment(&server, None, Some("cla"), true).await;
    assert_eq!(printed, format!("{}\n", url(9311)));
    let requests = server.requests();
    let posted = writes(&requests, "POST", COMMENTS_PATH);
    assert_eq!(posted.len(), 1, "{requests:?}");
    assert_eq!(json(&posted[0].body), serde_json::json!({ "body": keyed }));
}

#[tokio::test]
async fn the_bee_token_line_mints_every_set_the_dogfood_asks_for() {
    let world = World::new();
    for permissions in [
        r#"{"issues":"read"}"#,
        r#"{"pull_requests":"read","issues":"read","checks":"read","statuses":"read","metadata":"read"}"#,
        r#"{"contents":"write","pull_requests":"write","issues":"write"}"#,
        r#"{"contents":"write","pull_requests":"write","issues":"write","workflows":"write"}"#,
        r#"{"issues":"write"}"#,
    ] {
        let server = Responder::start().await;
        script_mint(&server, KEEPER_TOKEN);
        let request = token::Request {
            role: Role::Bee,
            repo: REPO.to_owned(),
            permissions: permissions.to_owned(),
            records: world.records(),
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = token::run(
            &request,
            &world.source(&server),
            |_: &str| None,
            world.home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        assert_eq!(
            code,
            0,
            "{permissions}: {}",
            String::from_utf8_lossy(&stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&stdout),
            format!("{KEEPER_TOKEN}\n")
        );
        let body = json(&server.requests()[1].body);
        assert_eq!(body["permissions"], json(permissions), "{permissions}");
    }
}
