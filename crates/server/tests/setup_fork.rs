//! `mintswarm-server project setup settings` on a fork, against a scripted GitHub: with no
//! tracking tracker, the finding with the three fixes, the offer of the fork and its parent with
//! one recommended, or why neither can serve, each a `NoTrackingTracker` refusal that writes
//! nothing and sends only `GET`s; a fork's settings on its own settings branch and never in its
//! parent; the upstream advice for settings or definitions on a fork's work branch, and none for
//! a repository that is not a fork; and a failed repository read refused with nothing written.
//! Every test runs in a temporary `HOME` with the keeper's role config and key.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_config::load_project_setup;
use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::setup::{self, REFUSED};
use serde_json::{Value, json};
use support::Home;

const FORK: &str = "me/widgets";
const PARENT: &str = "up/widgets";
const FORK_PATH: &str = "/repos/me/widgets";
const PARENT_PATH: &str = "/repos/up/widgets";
const FORK_INSTALLATION: &str = "/repos/me/widgets/installation";
const PARENT_INSTALLATION: &str = "/repos/up/widgets/installation";
const NO_TRACKING: &str = "the project has no tracker with the tracking role";

/// Trackers with the source role only.
const SOURCES_ONLY: &str = "trackers:\n  - { tracker_key: upstream, repo: up/widgets, role: source, target: mine }\ndecision_tracker: upstream\n";
/// No trackers at all.
const NO_TRACKERS: &str = "trackers: []\ndecision_tracker: mine\n";
/// The fork as the tracking tracker.
const TRACKING: &str =
    "trackers:\n  - { tracker_key: mine, repo: me/widgets }\ndecision_tracker: mine\n";

/// A setup file with one code repository `repo` on `main`, `trackers` (its `trackers` and
/// `decision_tracker` lines), definitions at `definitions` and `settings` when given.
fn setup_text(repo: &str, trackers: &str, definitions: &str, settings: Option<&str>) -> String {
    let settings = settings.map_or_else(String::new, |entry| format!("  settings: {entry}\n"));
    format!(
        "project: p\nrepositories:\n  - {{ repo_key: w, repo: {repo}, work_branch: main }}\n\
         locations:\n  definitions: {{ {definitions} }}\n{settings}\
         memories: {{ backend: github-branch, repo: {repo}, branch: mintswarm-memories }}\n{trackers}"
    )
}

/// A repository reply: `parent` when it is a fork, `has_issues`, and the operator's
/// `permissions` when given.
fn repository(parent: Option<&str>, has_issues: bool, permissions: Option<Value>) -> String {
    let mut body = json!({"name": "widgets", "has_issues": has_issues});
    if let Some(parent) = parent {
        body["fork"] = json!(true);
        body["parent"] = json!({"full_name": parent});
    }
    if let Some(permissions) = permissions {
        body["permissions"] = permissions;
    }
    body.to_string()
}

/// The operator's `permissions` with `push` and below.
fn push() -> Value {
    json!({"admin": false, "maintain": false, "push": true, "triage": true, "pull": true})
}

/// The operator's `permissions` with `maintain` and below.
fn maintain() -> Value {
    json!({"admin": false, "maintain": true, "push": true, "triage": true, "pull": true})
}

/// One test's world: a temporary home with the keeper's config and key, the token file, the
/// setup file and `--dir`, and the scripted GitHub.
struct World {
    home: Home,
    setup: PathBuf,
    dir: PathBuf,
    token: PathBuf,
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
    async fn new(text: &str) -> Self {
        let home = Home::new();
        home.put_keeper();
        let setup = home.path().join("project-setup.yaml");
        std::fs::write(&setup, text).unwrap();
        let dir = home.path().join("settings");
        std::fs::create_dir(&dir).unwrap();
        let token = home.path().join("token");
        std::fs::write(&token, "ghp_operatorT0ken\n").unwrap();
        Self {
            home,
            setup,
            dir,
            token,
            server: Responder::start().await,
        }
    }

    fn reply(&self, status: u16, body: impl Into<String>) {
        self.server.reply(status, body);
    }

    /// The keeper's installation with `issues` at `level`.
    fn installation(&self, level: &str) {
        self.reply(
            200,
            json!({"id": 4242, "permissions": {"issues": level, "metadata": "read"}}).to_string(),
        );
    }

    fn no_installation(&self) {
        self.reply(404, r#"{"message":"Not Found"}"#);
    }

    async fn run(&self, definitions_on_main: bool) -> Outcome {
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
        let request = setup::Request {
            setup: self.setup.clone(),
            dir: self.dir.clone(),
            definitions_on_main,
            token_file: self.token.clone(),
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = setup::run(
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
            requests: self.server.requests(),
        }
    }

    fn setup_string(&self) -> String {
        std::fs::read_to_string(&self.setup).unwrap()
    }

    fn dir_is_empty(&self) -> bool {
        std::fs::read_dir(&self.dir).unwrap().next().is_none()
    }
}

/// Asserts a refusal with nothing written: exit 2, one stderr line ending with the
/// `NoTrackingTracker` text when `no_tracking`, every request a `GET`, the setup file's bytes
/// unchanged and `--dir` empty.
fn assert_refused(world: &World, outcome: &Outcome, text: &str, no_tracking: bool) {
    assert_eq!(outcome.code, REFUSED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr.lines().count(), 1, "{:?}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .starts_with("mintswarm-server project setup settings: "),
        "{:?}",
        outcome.stderr
    );
    if no_tracking {
        assert!(
            outcome.stderr.trim_end().ends_with(NO_TRACKING),
            "{:?}",
            outcome.stderr
        );
    }
    for request in &outcome.requests {
        assert_eq!(request.method, "GET", "{} {}", request.method, request.path);
    }
    assert_eq!(world.setup_string(), text);
    assert!(world.dir_is_empty());
}

fn paths(outcome: &Outcome) -> Vec<&str> {
    outcome
        .requests
        .iter()
        .map(|request| request.path.as_str())
        .collect()
}

#[tokio::test]
async fn a_fork_with_issues_off_and_no_tracking_tracker_gets_the_three_fixes_and_no_write() {
    for trackers in [SOURCES_ONLY, NO_TRACKERS] {
        let text = setup_text(
            FORK,
            trackers,
            "repo: up/widgets, ref: main, path: .mintswarm",
            None,
        );
        let world = World::new(&text).await;
        world.reply(200, repository(Some(PARENT), false, Some(push())));
        world.reply(200, repository(None, true, Some(push())));
        world.installation("write");
        world.no_installation();
        let outcome = world.run(false).await;
        assert_refused(&world, &outcome, &text, true);
        assert_eq!(
            outcome.stdout,
            "finding fork me/widgets: a fork of up/widgets, and no tracker in the setup file has \
             the tracking role\n\
             fix: turn issues on in me/widgets\n\
             fix: add me/widgets as a tracking tracker and as the decision tracker\n\
             fix: add up/widgets as a source tracker whose target is me/widgets's tracker\n",
            "{trackers}"
        );
        assert_eq!(
            paths(&outcome),
            [
                FORK_PATH,
                PARENT_PATH,
                FORK_INSTALLATION,
                PARENT_INSTALLATION
            ]
        );
    }
}

#[tokio::test]
async fn an_app_that_writes_the_parent_offers_both_and_recommends_the_fork_to_a_non_maintainer() {
    // (the keeper's installation on the fork, the operator's permissions on the parent, the
    // fork's needs, whether the fork is recommended)
    let cases = [
        (Some("write"), push(), "", true),
        (
            None,
            push(),
            "; it needs: install the keeper on me/widgets with issues at write",
            true,
        ),
        (Some("write"), maintain(), "", false),
    ];
    for (fork_install, permissions, needs, fork_recommended) in cases {
        let text = setup_text(
            FORK,
            SOURCES_ONLY,
            "repo: up/widgets, ref: main, path: .mintswarm",
            None,
        );
        let world = World::new(&text).await;
        world.reply(200, repository(Some(PARENT), true, None));
        world.reply(200, repository(None, true, Some(permissions)));
        match fork_install {
            Some(level) => world.installation(level),
            None => world.no_installation(),
        }
        world.installation("write");
        let outcome = world.run(false).await;
        assert_refused(&world, &outcome, &text, true);
        let offers: Vec<&str> = outcome
            .stdout
            .lines()
            .filter(|line| line.starts_with("offer: "))
            .collect();
        assert_eq!(offers.len(), 2, "{:?}", outcome.stdout);
        let (fork_mark, parent_mark) = if fork_recommended {
            (" (recommended: you do not maintain up/widgets)", "")
        } else {
            ("", " (recommended: you maintain it)")
        };
        assert_eq!(
            offers[0],
            format!(
                "offer: me/widgets as the tracking tracker and the decision tracker, with \
                 up/widgets as a source tracker whose target is me/widgets's tracker{needs}{fork_mark}"
            )
        );
        assert_eq!(
            offers[1],
            format!(
                "offer: up/widgets as the tracking tracker and the decision tracker{parent_mark}"
            )
        );
        assert_eq!(outcome.stdout.matches("(recommended: ").count(), 1);
        assert!(!outcome.stdout.contains("fix: "), "{:?}", outcome.stdout);
    }
}

#[tokio::test]
async fn neither_fork_nor_parent_serving_tracking_refuses_with_no_tracking_tracker_and_the_finding()
{
    let text = setup_text(
        FORK,
        SOURCES_ONLY,
        "repo: up/widgets, ref: main, path: .mintswarm",
        None,
    );
    let world = World::new(&text).await;
    world.reply(200, repository(Some(PARENT), true, None));
    world.reply(200, repository(None, true, Some(push())));
    world.no_installation();
    world.no_installation();
    let outcome = world.run(false).await;
    assert_refused(&world, &outcome, &text, true);
    assert_eq!(
        outcome.stdout,
        "finding fork me/widgets: a fork of up/widgets, and no tracker in the setup file has the \
         tracking role\n\
         cannot serve tracking: me/widgets: the keeper's installation does not cover it\n\
         cannot serve tracking: up/widgets: the keeper's installation does not cover it\n"
    );
}

#[tokio::test]
async fn a_forks_settings_go_to_its_settings_branch_and_never_the_parent() {
    for definitions_on_main in [false, true] {
        let text = setup_text(
            FORK,
            TRACKING,
            "repo: up/widgets, ref: main, path: .mintswarm",
            None,
        );
        let world = World::new(&text).await;
        world.reply(200, repository(Some(PARENT), true, None));
        let outcome = world.run(definitions_on_main).await;
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        let edited = world.setup_string();
        assert!(
            edited.contains(
                "\n  settings: { repo: me/widgets, ref: mintswarm-settings, path: \"\" }\n"
            ),
            "{edited:?}"
        );
        let record = load_project_setup(&edited).unwrap().into_record().unwrap();
        assert_eq!(record.settings().repository, FORK);
        assert_ne!(record.settings().repository, PARENT);
        assert_eq!(
            outcome
                .stdout
                .contains("definitions in the parent: up/widgets"),
            definitions_on_main,
            "{:?}",
            outcome.stdout
        );
        assert!(!outcome.stdout.contains("advice "), "{:?}", outcome.stdout);
        assert_eq!(paths(&outcome), [FORK_PATH]);
    }
}

#[tokio::test]
async fn settings_on_a_forks_work_branch_are_accepted_with_the_upstream_advice() {
    // (definitions, a named settings location, --definitions-on-main)
    let cases = [
        (
            "repo: me/widgets, ref: defs, path: .mintswarm",
            Some("{ repo: me/widgets, ref: main, path: .mintswarm }"),
            false,
        ),
        ("repo: me/widgets, ref: main, path: .mintswarm", None, true),
    ];
    for (definitions, settings, definitions_on_main) in cases {
        let text = setup_text(FORK, TRACKING, definitions, settings);
        let world = World::new(&text).await;
        world.reply(200, repository(Some(PARENT), true, None));
        let outcome = world.run(definitions_on_main).await;
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        assert!(
            outcome.stdout.contains(
                "advice settings: me/widgets is a fork of up/widgets and holds the settings on \
                 its work branch main, so every pull request from the work branch carries the \
                 settings upstream to up/widgets\n"
            ),
            "{:?}",
            outcome.stdout
        );
        let record = load_project_setup(&world.setup_string())
            .unwrap()
            .into_record()
            .unwrap();
        assert!(record.in_tree(record.settings()));
    }
}

#[tokio::test]
async fn definitions_on_a_forks_work_branch_get_advice_in_setup() {
    let text = setup_text(
        FORK,
        TRACKING,
        "repo: me/widgets, ref: main, path: .mintswarm",
        None,
    );
    let world = World::new(&text).await;
    world.reply(200, repository(Some(PARENT), true, None));
    let outcome = world.run(false).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(
        outcome.stdout.contains(
            "advice definitions: me/widgets is a fork of up/widgets and holds the definitions on \
             its work branch main, so every pull request from the work branch carries the \
             definitions upstream to up/widgets\n"
        ),
        "{:?}",
        outcome.stdout
    );
    assert!(
        !outcome.stdout.contains("advice settings:"),
        "{:?}",
        outcome.stdout
    );
}

#[tokio::test]
async fn a_repository_that_is_not_a_fork_gets_no_advice() {
    let trackers = "trackers:\n  - { tracker_key: mine, repo: o/a }\ndecision_tracker: mine\n";
    for definitions_on_main in [false, true] {
        let text = setup_text(
            "o/a",
            trackers,
            "repo: o/a, ref: main, path: .mintswarm",
            None,
        );
        let world = World::new(&text).await;
        world.reply(200, repository(None, true, Some(push())));
        let outcome = world.run(definitions_on_main).await;
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        assert!(!outcome.stdout.contains("advice"), "{:?}", outcome.stdout);
        assert!(!outcome.stdout.contains("fork"), "{:?}", outcome.stdout);
    }
}

#[tokio::test]
async fn a_failed_repository_read_refuses_and_writes_nothing() {
    for trackers in [TRACKING, SOURCES_ONLY] {
        let text = setup_text(
            FORK,
            trackers,
            "repo: up/widgets, ref: main, path: .mintswarm",
            None,
        );
        let world = World::new(&text).await;
        world.reply(403, r#"{"message":"Resource not accessible"}"#);
        let outcome = world.run(false).await;
        assert_refused(&world, &outcome, &text, false);
        assert!(
            outcome
                .stderr
                .contains("cannot read whether me/widgets is a fork"),
            "{:?}",
            outcome.stderr
        );
        assert_eq!(outcome.stdout, "");
    }
}
