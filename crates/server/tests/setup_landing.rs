//! `mintswarm-server project setup landing` against a scripted GitHub that also serves the
//! device flow, at a fixed clock: the bootstrap check refuses before any sign-in or write when
//! the keeper's `mintswarm/landing` or a `required_ci` check has no run by its App completed
//! within seven days on a pull request into the work branch, reads no check runs of a pull
//! request updated outside the window, and stops reading heads once every check has passed. When
//! it passes, the ruleset `mintswarm-landing` is created requiring exactly `mintswarm/landing`
//! from the keeper and the `required_ci` names from the github-actions App found, a matching one
//! is left alone, a differing one is named with nothing written, and no secret reaches the
//! output. Every test runs in a temporary `HOME`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{Clock, RetryPolicy, Rule, Ruleset};
use mintswarm_server::setup_landing::{self, BOOTSTRAP_WINDOW, FAILED, REFUSED, expected_landing};
use support::{
    ENVOY_APP_ID, Home, KEEPER_APP_ID, KEEPER_SLUG, assert_no_leak, pem_body, private_key, windows,
};

const REPO: &str = "acme/widgets";
const WORK_BRANCH: &str = "main";
const KEEPER_INSTALLATION: u64 = 4242;
const ENVOY_INSTALLATION: u64 = 77;
const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abc";
const DEVICE_CODE: &str = "3584d83530557fdd1f46af8289938c8ef79f9dc5";
const USER_CODE: &str = "WDJB-MJHT";
const USER_TOKEN: &str = "ghu_EnvoyUserT0ken0123456789abcdef";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const OTHER_HEAD: &str = "89abcdef0123456789abcdef0123456789abcdef";
const ACTIONS_ID: u64 = 15368;
const LANDING_ID: u64 = 301;
/// 2026-12-14T12:00:00Z.
const NOW: u64 = 1_797_249_600;
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const PREFIX: &str = "mintswarm-server project setup landing: ";

/// The setup file with `required_ci` on the repository entry, or none for the default.
fn setup_text(required_ci: Option<&str>) -> String {
    let ci = required_ci.map_or_else(String::new, |ci| format!(", required_ci: {ci}"));
    format!(
        "\
project: p
repositories:
  - {{ repo_key: a, repo: acme/widgets, work_branch: main{ci} }}
trackers:
  - {{ tracker_key: issues, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: main, path: .mintswarm }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: issues
"
    )
}

/// The UTC time `seconds` before [`NOW`].
fn ago(seconds: u64) -> String {
    format_utc_seconds(NOW - seconds)
}

/// One test's world: a temporary home with the keeper and envoy configs, a setup file and the
/// scripted GitHub.
struct World {
    home: Home,
    setup: PathBuf,
    server: Responder,
}

/// One run: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

impl World {
    /// A world whose setup lists `required_ci` (YAML), or none for the default `[gates]`.
    async fn new(required_ci: Option<&str>) -> Self {
        let home = Home::new();
        home.put_keeper();
        home.put_envoy();
        let setup = home.path().join("project-setup.yaml");
        std::fs::write(&setup, setup_text(required_ci)).unwrap();
        Self {
            home,
            setup,
            server: Responder::start().await,
        }
    }

    /// Runs the step once through the library for `repo`, with only the role config variables
    /// as the environment.
    async fn run_for(&self, repo: &str) -> Outcome {
        let vars: HashMap<String, OsString> = [
            ("HOME", self.home.path().as_os_str().to_owned()),
            (
                "MSW_APP_CONFIG",
                self.home.config("bee-app.json").into_os_string(),
            ),
            (
                "MSW_KEEPER_CONFIG",
                self.home.config("keeper-app.json").into_os_string(),
            ),
            (
                "MSW_ENVOY_CONFIG",
                self.home.config("envoy-app.json").into_os_string(),
            ),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
        let source = MintSource {
            api_base: self.server.base.clone(),
            retry: RetryPolicy {
                attempts: 1,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(1),
                ..RetryPolicy::default()
            },
            tools: self.home.tools.clone(),
        };
        let request = setup_landing::Request {
            setup: self.setup.clone(),
            repo: repo.to_owned(),
            web_base: self.server.base.clone(),
        };
        let before = self.server.requests().len();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = setup_landing::run(
            &request,
            &source,
            &Clock::from_fn(|| NOW),
            |name| vars.get(name).cloned(),
            self.home.key_env(),
            &mut stdout,
            &mut stderr,
        )
        .await;
        Outcome {
            code,
            stdout: String::from_utf8(stdout).unwrap(),
            stderr: String::from_utf8(stderr).unwrap(),
            requests: self.server.requests().split_off(before),
        }
    }

    async fn run(&self) -> Outcome {
        self.run_for(REPO).await
    }

    /// The keeper's installation lookup and its read token.
    fn script_keeper(&self) {
        self.server
            .reply(200, format!(r#"{{"id": {KEEPER_INSTALLATION}}}"#));
        self.server.reply(
            201,
            format!(
                r#"{{"token": "{KEEPER_TOKEN}", "expires_at": "2099-01-01T00:00:00Z",
                    "repositories": [{{"full_name": "{REPO}"}}],
                    "permissions": {{"checks": "read", "pull_requests": "read", "metadata": "read"}}}}"#
            ),
        );
    }

    /// The listing of pull requests into the work branch: each `(head, updated seconds ago)`.
    fn script_pulls(&self, pulls: &[(&str, u64)]) {
        let listed: Vec<_> = pulls
            .iter()
            .enumerate()
            .map(|(index, (head, updated))| {
                serde_json::json!({
                    "number": 500 + index,
                    "state": "open",
                    "draft": false,
                    "head": { "ref": format!("feature-{index}"), "sha": head },
                    "base": { "ref": WORK_BRANCH, "sha": HEAD },
                    "updated_at": ago(*updated),
                    "closed_at": null,
                    "merged_at": null,
                })
            })
            .collect();
        self.server
            .reply(200, serde_json::Value::Array(listed).to_string());
    }

    /// The check runs on one head.
    fn script_runs(&self, runs: &[serde_json::Value]) {
        self.server.reply(
            200,
            serde_json::json!({ "total_count": runs.len(), "check_runs": runs }).to_string(),
        );
    }

    /// The device flow's start and the user token.
    fn script_device(&self) {
        self.server.reply(
            200,
            format!(
                r#"{{"device_code": "{DEVICE_CODE}", "user_code": "{USER_CODE}",
                    "verification_uri": "https://github.com/login/device",
                    "expires_in": 900, "interval": 0}}"#
            ),
        );
        self.server.reply(
            200,
            format!(r#"{{"access_token": "{USER_TOKEN}", "token_type": "bearer", "scope": ""}}"#),
        );
    }

    /// The envoy's installation with administration write over the repository.
    fn script_envoy(&self) {
        self.server.reply(
            200,
            serde_json::json!({"total_count": 1, "installations": [{
                "id": ENVOY_INSTALLATION,
                "app_id": ENVOY_APP_ID,
                "permissions": {"administration": "write", "metadata": "read"},
            }]})
            .to_string(),
        );
        self.server.reply(
            200,
            serde_json::json!({"total_count": 1, "repositories": [{ "full_name": REPO }]})
                .to_string(),
        );
    }

    /// The ruleset list holding `present` under [`LANDING_ID`], read by id after it.
    fn script_present(&self, present: Option<&Ruleset>) {
        let listed: Vec<_> = present
            .iter()
            .map(|ruleset| {
                serde_json::json!({
                    "id": LANDING_ID, "name": ruleset.name, "target": "branch",
                    "source_type": "Repository", "source": REPO, "enforcement": "active",
                })
            })
            .collect();
        self.server
            .reply(200, serde_json::Value::Array(listed).to_string());
        if let Some(ruleset) = present {
            self.server.reply(200, ruleset_json(ruleset));
        }
    }

    /// The read-back: the rules on the work branch, then the ruleset by id.
    fn script_read_back(&self, ruleset: &Ruleset) {
        self.server.reply(200, branch_rules(&ruleset.rules));
        self.server.reply(200, ruleset_json(ruleset));
    }

    /// Everything after a passing bootstrap check, with `present` already there or created.
    fn script_after_bootstrap(&self, expected: &Ruleset, present: Option<&Ruleset>) {
        self.script_device();
        self.script_envoy();
        self.script_present(present);
        if present.is_none() {
            self.server.reply(201, ruleset_json(expected));
        }
        self.script_read_back(expected);
    }
}

/// A check run of `name` by the App `app_id` with `slug`, completed `seconds` ago.
fn check_run(name: &str, app_id: u64, slug: &str, seconds: u64) -> serde_json::Value {
    serde_json::json!({
        "id": seconds + 1, "name": name, "status": "completed", "conclusion": "success",
        "completed_at": ago(seconds),
        "app": { "id": app_id, "slug": slug },
    })
}

fn keeper_landing(seconds: u64) -> serde_json::Value {
    check_run("mintswarm/landing", KEEPER_APP_ID, KEEPER_SLUG, seconds)
}

fn actions(name: &str, seconds: u64) -> serde_json::Value {
    check_run(name, ACTIONS_ID, "github-actions", seconds)
}

/// The ruleset the step expects with `ci` tied to the github-actions App.
fn expected(ci: &[&str]) -> Ruleset {
    let ci: Vec<(String, u64)> = ci
        .iter()
        .map(|name| ((*name).to_owned(), ACTIONS_ID))
        .collect();
    expected_landing(KEEPER_APP_ID, &BranchName(WORK_BRANCH.to_owned()), &ci)
}

/// GitHub's JSON for `ruleset` read by id [`LANDING_ID`].
fn ruleset_json(ruleset: &Ruleset) -> String {
    let mut body = serde_json::to_value(ruleset).unwrap();
    body["id"] = serde_json::json!(LANDING_ID);
    body["source_type"] = serde_json::json!("Repository");
    body["source"] = serde_json::json!(REPO);
    body.to_string()
}

/// GitHub's JSON for `rules` on the work branch, each from ruleset [`LANDING_ID`].
fn branch_rules(rules: &[Rule]) -> String {
    let items: Vec<_> = rules
        .iter()
        .map(|rule| {
            let mut item = serde_json::to_value(rule).unwrap();
            item["ruleset_id"] = serde_json::json!(LANDING_ID);
            item["ruleset_source_type"] = serde_json::json!("Repository");
            item["ruleset_source"] = serde_json::json!(REPO);
            item
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

/// The writes among `requests`: every POST but the keeper's mint and the device flow's.
fn writes(requests: &[Request]) -> Vec<&Request> {
    requests
        .iter()
        .filter(|request| {
            request.method == "POST"
                && !request.path.starts_with("/app/installations/")
                && !request.path.starts_with("/login/")
        })
        .collect()
}

/// Whether the device flow was started.
fn signed_in(requests: &[Request]) -> bool {
    requests
        .iter()
        .any(|request| request.path.starts_with("/login/"))
}

/// The check-run reads among `requests`.
fn run_reads(requests: &[Request]) -> Vec<&str> {
    requests
        .iter()
        .filter(|request| request.path.contains("/check-runs"))
        .map(|request| request.path.as_str())
        .collect()
}

/// The checks of the one created ruleset, as `(context, integration id)`.
fn created_checks(outcome: &Outcome) -> Vec<(String, u64)> {
    let posts = writes(&outcome.requests);
    assert_eq!(posts.len(), 1, "{:?}", outcome.requests);
    let body: serde_json::Value = serde_json::from_str(&posts[0].body).unwrap();
    body["rules"][0]["parameters"]["required_status_checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|check| {
            (
                check["context"].as_str().unwrap().to_owned(),
                check["integration_id"].as_u64().unwrap(),
            )
        })
        .collect()
}

/// A refusal: exit 2, one stderr line under the prefix holding each of `needles`, no sign-in
/// and no write.
fn assert_refused_before_sign_in(outcome: &Outcome, needles: &[&str]) {
    assert_eq!(outcome.code, REFUSED, "{}", outcome.stderr);
    assert!(
        outcome.stderr.starts_with(PREFIX) && outcome.stderr.matches('\n').count() == 1,
        "{:?}",
        outcome.stderr
    );
    for needle in needles {
        assert!(
            outcome.stderr.contains(needle),
            "{needle}: {:?}",
            outcome.stderr
        );
    }
    assert!(writes(&outcome.requests).is_empty());
    assert!(!signed_in(&outcome.requests));
}

#[tokio::test]
async fn no_pull_request_updated_within_the_window_refuses_before_any_sign_in() {
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, 8 * DAY)]);
    let outcome = world.run().await;
    assert_refused_before_sign_in(
        &outcome,
        &[
            "mintswarm/landing by mintswarm-dev-keeper (none found)",
            "seven days",
            "pull request into main",
        ],
    );
    assert!(run_reads(&outcome.requests).is_empty());
    let listing = outcome
        .requests
        .iter()
        .find(|request| request.path.contains("/pulls?"))
        .unwrap();
    assert!(
        listing.path.starts_with(
            "/repos/acme/widgets/pulls?state=all&base=main&sort=updated&direction=desc"
        ),
        "{}",
        listing.path
    );
}

#[tokio::test]
async fn a_keeper_landing_run_older_than_seven_days_refuses_naming_its_date() {
    let world = World::new(Some("[]")).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(8 * DAY)]);
    let outcome = world.run().await;
    let latest = format!("latest completed {}", ago(8 * DAY));
    assert_refused_before_sign_in(
        &outcome,
        &[
            "mintswarm/landing by mintswarm-dev-keeper",
            &latest,
            "seven days",
        ],
    );
}

#[tokio::test]
async fn a_matching_ruleset_does_not_spare_the_bootstrap_check() {
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[actions("gates", HOUR)]);
    // Never reached: the step refuses before it signs in or lists the rulesets.
    world.script_after_bootstrap(&expected(&["gates"]), Some(&expected(&["gates"])));
    let outcome = world.run().await;
    assert_refused_before_sign_in(&outcome, &["mintswarm/landing by mintswarm-dev-keeper"]);
    assert!(
        !outcome
            .requests
            .iter()
            .any(|request| request.path.ends_with("/rulesets"))
    );
}

#[tokio::test]
async fn the_ruleset_requires_the_landing_check_and_exactly_the_required_ci() {
    let world = World::new(Some("[gates]")).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[
        keeper_landing(HOUR),
        actions("gates", 2 * HOUR),
        actions("gate (rust)", 2 * HOUR),
        actions("gate (web)", 2 * HOUR),
        actions("docs-links", 2 * HOUR),
    ]);
    let ruleset = expected(&["gates"]);
    world.script_after_bootstrap(&ruleset, None);
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        created_checks(&outcome),
        [
            ("mintswarm/landing".to_owned(), KEEPER_APP_ID),
            ("gates".to_owned(), ACTIONS_ID),
        ]
    );
    let post = writes(&outcome.requests)[0];
    assert_eq!(post.path, "/repos/acme/widgets/rulesets");
    let body: serde_json::Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(body["name"], "mintswarm-landing");
    assert_eq!(
        body["conditions"]["ref_name"]["include"],
        serde_json::json!(["refs/heads/main"])
    );
    assert_eq!(
        body["bypass_actors"],
        serde_json::json!([{
            "actor_id": KEEPER_APP_ID, "actor_type": "Integration", "bypass_mode": "pull_request",
        }])
    );
    assert_eq!(
        outcome.stdout,
        format!(
            "bootstrap mintswarm/landing {KEEPER_APP_ID} {}\n\
             bootstrap gates {ACTIONS_ID} {}\n\
             sign in: open https://github.com/login/device and enter {USER_CODE}\n\
             ruleset mintswarm-landing {LANDING_ID} created\n",
            ago(HOUR),
            ago(2 * HOUR)
        )
    );
}

#[tokio::test]
async fn an_empty_required_ci_requires_only_the_landing_check() {
    let world = World::new(Some("[]")).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(HOUR), actions("gates", HOUR)]);
    world.script_after_bootstrap(&expected(&[]), None);
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        created_checks(&outcome),
        [("mintswarm/landing".to_owned(), KEEPER_APP_ID)]
    );
}

#[tokio::test]
async fn reading_heads_stops_once_every_check_has_passed() {
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR), (OTHER_HEAD, 2 * HOUR), (HEAD, 3 * HOUR)]);
    world.script_runs(&[keeper_landing(HOUR)]);
    world.script_runs(&[actions("gates", 2 * HOUR)]);
    world.script_after_bootstrap(&expected(&["gates"]), None);
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(
        run_reads(&outcome.requests),
        [
            format!("/repos/acme/widgets/commits/{HEAD}/check-runs?filter=all&per_page=100&page=1"),
            format!(
                "/repos/acme/widgets/commits/{OTHER_HEAD}/check-runs?filter=all&per_page=100&page=1"
            ),
        ]
    );
}

#[tokio::test]
async fn a_matching_ruleset_is_left_alone() {
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(HOUR), actions("gates", HOUR)]);
    let ruleset = expected(&["gates"]);
    world.script_after_bootstrap(&ruleset, Some(&ruleset));
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(writes(&outcome.requests).is_empty());
    assert!(
        outcome.stdout.ends_with(&format!(
            "ruleset mintswarm-landing {LANDING_ID} already present\n"
        )),
        "{}",
        outcome.stdout
    );
}

#[tokio::test]
async fn a_differing_ruleset_is_named_with_nothing_written() {
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(HOUR), actions("gates", HOUR)]);
    let differing = expected_landing(
        KEEPER_APP_ID,
        &BranchName(WORK_BRANCH.to_owned()),
        &[("gates".to_owned(), 999)],
    );
    world.script_device();
    world.script_envoy();
    world.script_present(Some(&differing));
    let outcome = world.run().await;
    assert_eq!(outcome.code, REFUSED, "{}", outcome.stderr);
    assert!(outcome.stderr.starts_with(PREFIX), "{}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .contains("required_status_checks check gates (15368): missing"),
        "{}",
        outcome.stderr
    );
    assert!(writes(&outcome.requests).is_empty());
}

#[tokio::test]
async fn a_required_ci_check_without_a_recent_github_actions_run_refuses_naming_it() {
    let world = World::new(Some("[gates]")).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[
        keeper_landing(HOUR),
        check_run("gates", 99, "other-ci", HOUR),
        actions("gates", 8 * DAY),
    ]);
    let outcome = world.run().await;
    let latest = format!(
        "gates by github-actions (latest completed {})",
        ago(8 * DAY)
    );
    assert_refused_before_sign_in(&outcome, &[&latest]);
    assert!(
        !outcome.stderr.contains("mintswarm/landing by"),
        "{}",
        outcome.stderr
    );
}

#[tokio::test]
async fn a_pull_request_updated_outside_the_window_has_no_check_run_read() {
    let world = World::new(Some("[]")).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, 8 * DAY)]);
    // Never read: the pull request was last updated outside the window.
    world.script_runs(&[keeper_landing(HOUR)]);
    let outcome = world.run().await;
    assert_refused_before_sign_in(&outcome, &["mintswarm/landing"]);
    assert!(run_reads(&outcome.requests).is_empty());
}

#[tokio::test]
async fn an_unknown_repository_is_refused_before_any_request() {
    let world = World::new(None).await;
    let outcome = world.run_for("acme/elsewhere").await;
    assert_eq!(outcome.code, REFUSED, "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("acme/elsewhere"),
        "{}",
        outcome.stderr
    );
    assert!(outcome.requests.is_empty());
}

#[tokio::test]
async fn a_repository_is_matched_ignoring_ascii_case() {
    let world = World::new(Some("[]")).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(HOUR)]);
    world.script_after_bootstrap(&expected(&[]), None);
    let outcome = world.run_for("Acme/Widgets").await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
}

#[tokio::test]
async fn a_failed_check_run_read_exits_1_with_no_write() {
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.server.reply(500, r#"{"message": "boom"}"#);
    let outcome = world.run().await;
    assert_eq!(outcome.code, FAILED, "{}", outcome.stderr);
    assert!(outcome.stderr.starts_with(PREFIX), "{}", outcome.stderr);
    assert!(writes(&outcome.requests).is_empty());
    assert!(!signed_in(&outcome.requests));
}

#[tokio::test]
async fn no_secret_reaches_the_output() {
    let mut needles = windows(&pem_body(private_key()));
    needles.extend([
        KEEPER_TOKEN.to_owned(),
        DEVICE_CODE.to_owned(),
        USER_TOKEN.to_owned(),
    ]);

    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(HOUR), actions("gates", HOUR)]);
    world.script_after_bootstrap(&expected(&["gates"]), None);
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_no_leak("stdout", &outcome.stdout, &needles);
    assert_no_leak("stderr", &outcome.stderr, &needles);

    // A refusal and a failure after the sign-in show none either.
    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[actions("gates", HOUR)]);
    let outcome = world.run().await;
    assert_eq!(outcome.code, REFUSED, "{}", outcome.stderr);
    assert_no_leak("stderr", &outcome.stderr, &needles);

    let world = World::new(None).await;
    world.script_keeper();
    world.script_pulls(&[(HEAD, HOUR)]);
    world.script_runs(&[keeper_landing(HOUR), actions("gates", HOUR)]);
    world.script_device();
    world.server.reply(500, r#"{"message": "boom"}"#);
    let outcome = world.run().await;
    assert_eq!(outcome.code, FAILED, "{}", outcome.stderr);
    assert_no_leak("stdout", &outcome.stdout, &needles);
    assert_no_leak("stderr", &outcome.stderr, &needles);
}

#[test]
fn the_window_is_seven_days() {
    assert_eq!(BOOTSTRAP_WINDOW, 7 * DAY);
}
