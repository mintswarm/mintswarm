//! `mintswarm-server project setup memories` against a scripted GitHub that also serves the
//! device flow: the store branch is created as an orphan branch once and left alone after, the
//! two rulesets are created once and left alone when they match, a differing ruleset is named
//! with nothing written, the read-back reads the branch rules and each ruleset by id, each
//! missing envoy precondition is refused before any ruleset write, the bee's installation id is
//! reported, and no secret reaches the output. Every test runs in a temporary `HOME`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{EMPTY_TREE, PullRequestRule, RetryPolicy, Rule, Ruleset};
use mintswarm_server::setup_memories::{
    self, CHANGE_RULESET, FAILED, REFUSED, SAMPLE_CHANGE_BRANCH, STORE_RULESET, expected_change,
    expected_store,
};
use support::{
    BEE_APP_ID, ENVOY_APP_ID, Home, KEEPER_APP_ID, assert_no_leak, binary, pem_body, private_key,
    split_warnings, windows,
};

const REPO: &str = "acme/widgets";
const BRANCH: &str = "mintswarm-memories";
const BEE_INSTALLATION: u64 = 4242;
const ENVOY_INSTALLATION: u64 = 77;
const BEE_TOKEN: &str = "ghs_BeeMintedT0ken0123456789abcdef";
const DEVICE_CODE: &str = "3584d83530557fdd1f46af8289938c8ef79f9dc5";
const USER_CODE: &str = "WDJB-MJHT";
const USER_TOKEN: &str = "ghu_EnvoyUserT0ken0123456789abcdef";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const STORE_ID: u64 = 101;
const CHANGE_ID: u64 = 102;
const PREFIX: &str = "mintswarm-server project setup memories: ";

const SETUP: &str = "\
project: p
repositories:
  - { repo_key: a, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: issues, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: issues
";

/// One test's world: a temporary home with the bee, keeper and envoy configs, a setup file and
/// the scripted GitHub.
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
    async fn new() -> Self {
        let home = Home::new();
        home.put_keeper();
        home.put_envoy();
        let setup = home.path().join("project-setup.yaml");
        std::fs::write(&setup, SETUP).unwrap();
        Self {
            home,
            setup,
            server: Responder::start().await,
        }
    }

    /// `HOME` and the three role config variables, pointing into the home.
    fn vars(&self) -> Vec<(&'static str, OsString)> {
        vec![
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
    }

    /// Runs the step once through the library, with only `vars` as the environment.
    async fn run(&self) -> Outcome {
        let vars: HashMap<String, OsString> = self
            .vars()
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
        let request = setup_memories::Request {
            setup: self.setup.clone(),
            web_base: self.server.base.clone(),
        };
        let before = self.server.requests().len();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = setup_memories::run(
            &request,
            &source,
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

    /// The bee's installation lookup, its token and the store branch's ref, at `head` or absent.
    fn script_bee(&self, head: Option<&str>) {
        self.server
            .reply(200, format!(r#"{{"id": {BEE_INSTALLATION}}}"#));
        self.server.reply(
            201,
            format!(
                r#"{{"token": "{BEE_TOKEN}", "expires_at": "2099-01-01T00:00:00Z",
                    "repositories": [{{"full_name": "{REPO}"}}],
                    "permissions": {{"contents": "write", "metadata": "read"}}}}"#
            ),
        );
        match head {
            Some(sha) => self.server.reply(
                200,
                format!(
                    r#"{{"ref": "refs/heads/{BRANCH}", "object": {{"sha": "{sha}", "type": "commit"}}}}"#
                ),
            ),
            None => self.server.reply(404, r#"{"message": "Not Found"}"#),
        }
    }

    /// The device flow's start, then a pending poll, a `slow_down` and the user token.
    fn script_device(&self) {
        self.script_device_start();
        self.server
            .reply(200, r#"{"error": "authorization_pending"}"#);
        self.server
            .reply(200, r#"{"error": "slow_down", "interval": 0}"#);
        self.server.reply(
            200,
            format!(r#"{{"access_token": "{USER_TOKEN}", "token_type": "bearer", "scope": ""}}"#),
        );
    }

    fn script_device_start(&self) {
        self.server.reply(
            200,
            format!(
                r#"{{"device_code": "{DEVICE_CODE}", "user_code": "{USER_CODE}",
                    "verification_uri": "https://github.com/login/device",
                    "expires_in": 900, "interval": 0}}"#
            ),
        );
    }

    /// The envoy's installation with `level` on administration, then its repositories.
    fn script_envoy(&self, level: &str, repositories: &[&str]) {
        self.script_installations(&serde_json::json!([{
            "id": ENVOY_INSTALLATION,
            "app_id": ENVOY_APP_ID,
            "permissions": {"administration": level, "metadata": "read"},
        }]));
        let repositories: Vec<_> = repositories
            .iter()
            .map(|name| serde_json::json!({ "full_name": name }))
            .collect();
        self.server.reply(
            200,
            serde_json::json!({"total_count": repositories.len(), "repositories": repositories})
                .to_string(),
        );
    }

    fn script_installations(&self, installations: &serde_json::Value) {
        self.server.reply(
            200,
            serde_json::json!({"total_count": 1, "installations": installations}).to_string(),
        );
    }

    /// The ruleset list holding `present`, each read by id after it.
    fn script_present(&self, present: &[(u64, &Ruleset)]) {
        let listed: Vec<_> = present
            .iter()
            .map(|(id, ruleset)| {
                serde_json::json!({
                    "id": id, "name": ruleset.name, "target": "branch",
                    "source_type": "Repository", "source": REPO, "enforcement": "active",
                })
            })
            .collect();
        self.server
            .reply(200, serde_json::Value::Array(listed).to_string());
        for (id, ruleset) in present {
            self.server.reply(200, ruleset_json(*id, ruleset));
        }
    }

    /// The orphan commit and its ref.
    fn script_branch_create(&self) {
        self.server.reply(
            201,
            format!(r#"{{"sha": "{HEAD}", "tree": {{"sha": "{EMPTY_TREE}"}}, "parents": []}}"#),
        );
        self.server.reply(
            201,
            format!(
                r#"{{"ref": "refs/heads/{BRANCH}", "object": {{"sha": "{HEAD}", "type": "commit"}}}}"#
            ),
        );
    }

    /// The read-back: the rules on the store branch and the sample change branch, then each
    /// ruleset by id.
    fn script_read_back(&self, store_rules: &[Rule], store: &Ruleset, change: &Ruleset) {
        self.server.reply(200, branch_rules(STORE_ID, store_rules));
        self.server
            .reply(200, branch_rules(CHANGE_ID, &change.rules));
        self.server.reply(200, ruleset_json(STORE_ID, store));
        self.server.reply(200, ruleset_json(CHANGE_ID, change));
    }

    /// A whole first run on an empty repository: everything created.
    fn script_fresh(&self) {
        let (store, change) = expected();
        self.script_bee(None);
        self.script_device();
        self.script_envoy("write", &[REPO]);
        self.script_present(&[]);
        self.script_branch_create();
        self.server.reply(201, ruleset_json(STORE_ID, &store));
        self.server.reply(201, ruleset_json(CHANGE_ID, &change));
        self.script_read_back(&store.rules, &store, &change);
    }

    /// A whole run on a repository already set up: nothing written.
    fn script_settled(&self, store: &Ruleset, change: &Ruleset) {
        self.script_bee(Some(HEAD));
        self.script_device();
        self.script_envoy("write", &[REPO]);
        self.script_present(&[(STORE_ID, store), (CHANGE_ID, change)]);
        self.script_read_back(&store.rules, store, change);
    }
}

/// The two rulesets the step expects, for the test's keeper and bee.
fn expected() -> (Ruleset, Ruleset) {
    (
        expected_store(KEEPER_APP_ID, &BranchName(BRANCH.to_owned())),
        expected_change(BEE_APP_ID),
    )
}

/// GitHub's JSON for `ruleset` read by id `id`.
fn ruleset_json(id: u64, ruleset: &Ruleset) -> String {
    let mut body = serde_json::to_value(ruleset).unwrap();
    body["id"] = serde_json::json!(id);
    body["source_type"] = serde_json::json!("Repository");
    body["source"] = serde_json::json!(REPO);
    body.to_string()
}

/// GitHub's JSON for `rules` on a branch, each from ruleset `id`.
fn branch_rules(id: u64, rules: &[Rule]) -> String {
    let items: Vec<_> = rules
        .iter()
        .map(|rule| {
            let mut item = serde_json::to_value(rule).unwrap();
            item["ruleset_id"] = serde_json::json!(id);
            item["ruleset_source_type"] = serde_json::json!("Repository");
            item["ruleset_source"] = serde_json::json!(REPO);
            item
        })
        .collect();
    serde_json::Value::Array(items).to_string()
}

/// The writes among `requests`: every POST but the bee's mint and the device flow's.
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

/// The POSTs to the rulesets endpoint among `requests`.
fn ruleset_writes(requests: &[Request]) -> Vec<&Request> {
    writes(requests)
        .into_iter()
        .filter(|request| request.path.ends_with("/rulesets"))
        .collect()
}

fn assert_failed(outcome: &Outcome, code: u8, needle: &str) {
    assert_eq!(outcome.code, code, "{}", outcome.stderr);
    assert!(
        outcome.stderr.starts_with(PREFIX) && outcome.stderr.matches('\n').count() == 1,
        "{:?}",
        outcome.stderr
    );
    assert!(outcome.stderr.contains(needle), "{:?}", outcome.stderr);
}

#[tokio::test]
async fn creates_the_orphan_branch_then_leaves_it_on_a_second_run() {
    let world = World::new().await;
    world.script_fresh();
    let first = world.run().await;
    assert_eq!(first.code, 0, "{}", first.stderr);
    let commit = first
        .requests
        .iter()
        .find(|request| request.path == "/repos/acme/widgets/git/commits")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&commit.body).unwrap();
    assert_eq!(body["parents"], serde_json::json!([]));
    assert_eq!(body["tree"], serde_json::json!(EMPTY_TREE));
    let new_ref = first
        .requests
        .iter()
        .find(|request| request.path == "/repos/acme/widgets/git/refs")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&new_ref.body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"ref": "refs/heads/mintswarm-memories", "sha": HEAD})
    );
    assert!(
        first
            .stdout
            .contains(&format!("branch {BRANCH} {HEAD} created\n")),
        "{}",
        first.stdout
    );

    let (store, change) = expected();
    world.script_settled(&store, &change);
    let second = world.run().await;
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert!(writes(&second.requests).is_empty());
    assert!(
        second
            .stdout
            .contains(&format!("branch {BRANCH} {HEAD} already present\n")),
        "{}",
        second.stdout
    );
}

#[tokio::test]
async fn a_failed_ref_read_exits_1_with_no_write() {
    let world = World::new().await;
    world
        .server
        .reply(200, format!(r#"{{"id": {BEE_INSTALLATION}}}"#));
    world.server.reply(
        201,
        format!(
            r#"{{"token": "{BEE_TOKEN}", "expires_at": "2099-01-01T00:00:00Z",
                "repositories": [{{"full_name": "{REPO}"}}]}}"#
        ),
    );
    world.server.reply(500, r#"{"message": "boom"}"#);
    let outcome = world.run().await;
    assert_failed(&outcome, FAILED, BRANCH);
    assert!(writes(&outcome.requests).is_empty());
    assert!(
        !outcome
            .requests
            .iter()
            .any(|request| request.path.starts_with("/login/"))
    );
}

#[tokio::test]
async fn creates_both_rulesets_then_writes_none_when_they_match() {
    let world = World::new().await;
    world.script_fresh();
    let first = world.run().await;
    assert_eq!(first.code, 0, "{}", first.stderr);
    let created = ruleset_writes(&first.requests);
    assert_eq!(created.len(), 2);
    let (store, change) = expected();
    let bodies: Vec<serde_json::Value> = created
        .iter()
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect();
    assert_eq!(bodies[0], serde_json::to_value(&store).unwrap());
    assert_eq!(bodies[1], serde_json::to_value(&change).unwrap());
    let change_types: Vec<&str> = bodies[1]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rule| rule["type"].as_str().unwrap())
        .collect();
    assert!(!change_types.contains(&"deletion"), "{change_types:?}");
    assert!(
        first
            .stdout
            .contains(&format!("ruleset {STORE_RULESET} {STORE_ID} created\n"))
    );
    assert!(
        first
            .stdout
            .contains(&format!("ruleset {CHANGE_RULESET} {CHANGE_ID} created\n"))
    );

    // The same rulesets as GitHub holds them: rules in another order.
    let (mut store, mut change) = expected();
    store.rules.reverse();
    change.rules.reverse();
    world.script_settled(&store, &change);
    let second = world.run().await;
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert!(ruleset_writes(&second.requests).is_empty());
    assert!(second.stdout.contains(&format!(
        "ruleset {STORE_RULESET} {STORE_ID} already present\n"
    )));
    assert!(second.stdout.contains(&format!(
        "ruleset {CHANGE_RULESET} {CHANGE_ID} already present\n"
    )));
}

#[tokio::test]
async fn a_differing_ruleset_is_named_and_nothing_is_written() {
    let (store, _) = expected();
    let mut counted = store.clone();
    counted.rules[3] = Rule::PullRequest(PullRequestRule {
        required_approving_review_count: 1,
        dismiss_stale_reviews_on_push: false,
        require_code_owner_review: false,
        require_last_push_approval: false,
        required_review_thread_resolution: false,
    });
    let mut no_update = store.clone();
    no_update.rules.retain(|rule| *rule != Rule::Update);
    for (differing, needle) in [
        (counted, "pull_request.required_approving_review_count"),
        (no_update, "rule update"),
    ] {
        let world = World::new().await;
        world.script_bee(None);
        world.script_device();
        world.script_envoy("write", &[REPO]);
        world.script_present(&[(STORE_ID, &differing)]);
        let outcome = world.run().await;
        assert_failed(&outcome, REFUSED, needle);
        assert!(outcome.stderr.contains(STORE_RULESET), "{}", outcome.stderr);
        assert!(writes(&outcome.requests).is_empty(), "{needle}");
    }
}

#[tokio::test]
async fn read_back_fetches_each_ruleset_by_id() {
    let world = World::new().await;
    world.script_fresh();
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    let last_create = outcome
        .requests
        .iter()
        .rposition(|request| request.method == "POST" && request.path.ends_with("/rulesets"))
        .unwrap();
    let after: Vec<&str> = outcome.requests[last_create + 1..]
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    assert!(
        after
            .iter()
            .any(|path| path.starts_with("/repos/acme/widgets/rules/branches/mintswarm-memories?")),
        "{after:?}"
    );
    let sample = format!("/repos/acme/widgets/rules/branches/{SAMPLE_CHANGE_BRANCH}?");
    assert!(
        after.iter().any(|path| path.starts_with(&sample)),
        "{after:?}"
    );
    for id in [STORE_ID, CHANGE_ID] {
        let path = format!("/repos/acme/widgets/rulesets/{id}");
        assert!(after.contains(&path.as_str()), "{after:?}");
    }
}

#[tokio::test]
async fn read_back_fails_without_update_deletion_or_keeper() {
    let (store, change) = expected();
    let without = |dropped: &Rule| -> Vec<Rule> {
        store
            .rules
            .iter()
            .filter(|rule| *rule != dropped)
            .cloned()
            .collect()
    };
    let mut no_keeper = store.clone();
    no_keeper.bypass_actors.clear();
    for (rules, read, needle) in [
        (without(&Rule::Update), store.clone(), "lack update"),
        (without(&Rule::Deletion), store.clone(), "lack deletion"),
        (store.rules.clone(), no_keeper, "bypass actor Integration"),
    ] {
        let world = World::new().await;
        world.script_bee(Some(HEAD));
        world.script_device();
        world.script_envoy("write", &[REPO]);
        world.script_present(&[]);
        world.server.reply(201, ruleset_json(STORE_ID, &store));
        world.server.reply(201, ruleset_json(CHANGE_ID, &change));
        world.script_read_back(&rules, &read, &change);
        let outcome = world.run().await;
        assert_failed(&outcome, FAILED, needle);
        assert!(outcome.stderr.contains("read-back"), "{}", outcome.stderr);
    }
}

#[tokio::test]
async fn refuses_before_any_ruleset_write() {
    for case in [
        "refused",
        "not installed",
        "administration read",
        "not covered",
    ] {
        let world = World::new().await;
        world.script_bee(None);
        let needle = match case {
            "refused" => {
                world.script_device_start();
                world.server.reply(200, r#"{"error": "access_denied"}"#);
                "device flow was refused"
            }
            "not installed" => {
                world.script_device();
                world.script_installations(&serde_json::json!([{
                    "id": 9, "app_id": 999, "permissions": {"administration": "write"},
                }]));
                "is not installed"
            }
            "administration read" => {
                world.script_device();
                world.script_envoy("read", &[REPO]);
                "lacks administration: write"
            }
            _ => {
                world.script_device();
                world.script_envoy("write", &["acme/other"]);
                "does not cover acme/widgets"
            }
        };
        let outcome = world.run().await;
        assert_failed(&outcome, REFUSED, needle);
        assert!(ruleset_writes(&outcome.requests).is_empty(), "{case}");
        // The checks come first, so no branch write is sent either.
        assert!(writes(&outcome.requests).is_empty(), "{case}");
    }
}

#[tokio::test]
async fn reports_the_bee_installation_id() {
    let world = World::new().await;
    world.script_fresh();
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome.requests[0].path == "/repos/acme/widgets/installation",
        "{:?}",
        outcome.requests[0].path
    );
    assert!(
        outcome
            .stdout
            .contains(&format!("bee installation {BEE_INSTALLATION}\n")),
        "{}",
        outcome.stdout
    );
}

/// What no output may hold: the key, the minted tokens and the device code.
fn needles() -> Vec<String> {
    let mut needles = windows(&pem_body(private_key()));
    needles.extend([
        BEE_TOKEN.to_owned(),
        DEVICE_CODE.to_owned(),
        USER_TOKEN.to_owned(),
    ]);
    needles
}

#[tokio::test]
async fn no_secret_reaches_the_output() {
    let world = World::new().await;
    world.script_fresh();
    let outcome = world.run().await;
    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert!(
        outcome.stdout.starts_with(&format!(
            "sign in: open https://github.com/login/device and enter {USER_CODE}\n"
        )),
        "{}",
        outcome.stdout
    );
    let needles = needles();
    assert_no_leak("stdout", &outcome.stdout, &needles);
    assert_no_leak("stderr", &outcome.stderr, &needles);

    // A failure after the sign-in shows none either.
    let world = World::new().await;
    world.script_bee(None);
    world.script_device();
    world.server.reply(500, r#"{"message": "boom"}"#);
    let outcome = world.run().await;
    assert_eq!(outcome.code, FAILED, "{}", outcome.stderr);
    assert_no_leak("stdout", &outcome.stdout, &needles);
    assert_no_leak("stderr", &outcome.stderr, &needles);
}

#[tokio::test]
async fn the_binary_runs_against_the_flags() {
    let world = World::new().await;
    world.script_fresh();
    // A `git` that says no directory is in a work tree, so the file key store under the build
    // directory is accepted; nothing else is on PATH.
    let bin = world.home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(&git, "#!/bin/sh\necho false\n").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let setup = world.setup.to_str().unwrap().to_owned();
    let base = world.server.base.clone();
    let mut vars = world.vars();
    vars.push(("PATH", bin.into_os_string()));
    // The responder answers on this test's runtime while the binary runs on a blocking thread.
    let output = tokio::task::spawn_blocking(move || {
        let vars: Vec<(&str, &OsString)> =
            vars.iter().map(|(name, value)| (*name, value)).collect();
        binary(
            &[
                "project",
                "setup",
                "memories",
                "--setup",
                &setup,
                "--github-api",
                &base,
                "--github-web",
                &base,
            ],
            &vars,
        )
    });
    let output = output.await.unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(
        stdout.contains(&format!("branch {BRANCH} {HEAD} created\n")),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("bee installation {BEE_INSTALLATION}\n")),
        "{stdout}"
    );
    // The run read a key from the file store, which warns, and signed and minted with it.
    let (warnings, rest) = split_warnings(&stderr);
    assert!(!warnings.is_empty() && rest.is_empty(), "{stderr}");
    for warning in &warnings {
        assert_eq!(warning["target"], "mintswarm_github::key_store", "{stderr}");
    }
    let needles = needles();
    assert_no_leak("stdout", &stdout, &needles);
    assert_no_leak("stderr", &stderr, &needles);
}
