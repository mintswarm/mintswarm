//! `mintswarm-runner tool intake-trust` against a scripted local GitHub, in a temporary git
//! repository whose config is committed at a base: `intake_trust::check` is called with an
//! environment closure and the responder's address, so the caller's `MSW_TOKEN`, App configs and
//! `HOME` play no part. Each exit class, who may set the label, and what stops the tool.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_rules::exit;
use mintswarm_runner::tool::intake_trust;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const TOKEN: &str = "ghs_1ntakeTrustT0ken";
const REFUSED: &str = "refused: issue-not-eligible\n";

const SETUP_FILE: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file for `acme/widgets` on `master`, with both locations at `.mintswarm`.
const SETUP: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: master }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: master, path: .mintswarm }
  settings: { repo: acme/widgets, ref: master, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// A config trusting the labels `mintswarm` and `factory`, set by `zmij`.
const CONFIG: &str = "tracker:
  ingest:
    trusted: { labels: [mintswarm, factory], authors: [zmij] }
components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// What a tool run gave: its exit code, stdout and stderr.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A repository with the config committed at its base, and the two App configs outside it.
struct Fixture {
    repo: TempDir,
    apps: TempDir,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let repo = TempDir::new().unwrap();
        let apps = TempDir::new().unwrap();
        for (path, text) in [(SETUP_FILE, SETUP), (".mintswarm/config.yaml", CONFIG)] {
            let path = repo.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        for slug in ["keeper", "bee"] {
            let config = json!({
                "app_id": 1,
                "slug": format!("acme-{slug}"),
                "client_id": "Iv1.fixture",
                "keychain_service": "mintswarm-fixture",
                "bot_user_id": 7,
            });
            fs::write(apps.path().join(format!("{slug}.json")), config.to_string()).unwrap();
        }
        git(repo.path(), &["init", "-q"]);
        git(repo.path(), &["add", SETUP_FILE, ".mintswarm/config.yaml"]);
        git(repo.path(), &["commit", "-q", "-m", "config"]);
        let base = git(repo.path(), &["rev-parse", "HEAD"]);
        // The tool reads the base, never the work tree.
        fs::write(
            repo.path().join(".mintswarm/config.yaml"),
            "not: a config\n",
        )
        .unwrap();
        Self { repo, apps, base }
    }

    fn app(&self, role: &str) -> PathBuf {
        self.apps.path().join(format!("{role}.json"))
    }

    /// The tool on issue 7 at the base, against `api`.
    async fn run(&self, api: &str, token: bool) -> Ran {
        let args = [
            "--issue",
            "7",
            "--base",
            &self.base,
            "--repo",
            "acme/widgets",
        ];
        self.run_args(api, &args, token).await
    }

    async fn run_args(&self, api: &str, args: &[&str], token: bool) -> Ran {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let env = |name: &str| match name {
            "MSW_TOKEN" if token => Some(OsString::from(TOKEN)),
            "MSW_KEEPER_CONFIG" => Some(self.app("keeper").into_os_string()),
            "MSW_APP_CONFIG" => Some(self.app("bee").into_os_string()),
            _ => None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome =
            intake_trust::check(&argv, self.repo.path(), &env, api, &mut out, &mut err).await;
        Ran {
            code: exit::code(&outcome),
            stdout: String::from_utf8(out).unwrap(),
            stderr: String::from_utf8(err).unwrap(),
        }
    }
}

/// Runs git in `dir` with a fixed identity; its trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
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

/// Issue 7, filed by a login no config names, with `labels`.
fn issue(labels: &[&str]) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({
        "number": 7,
        "title": "An issue",
        "body": "",
        "state": "open",
        "created_at": "2026-12-18T08:00:00Z",
        "updated_at": "2026-12-18T09:00:00Z",
        "html_url": "https://github.com/acme/widgets/issues/7",
        "user": { "login": "reporter", "type": "User" },
        "labels": labels,
    })
    .to_string()
}

fn person(login: &str) -> Value {
    json!({ "__typename": "User", "login": login })
}

fn app(slug: &str) -> Value {
    json!({ "__typename": "Bot", "login": slug })
}

/// A label history in which each of `setters` set its label, oldest first.
fn history(setters: &[(&str, Value)]) -> String {
    let nodes: Vec<Value> = setters
        .iter()
        .map(|(label, actor)| {
            json!({ "__typename": "LabeledEvent", "label": { "name": label }, "actor": actor })
        })
        .collect();
    json!({ "data": { "repository": { "issue": { "timelineItems": {
        "pageInfo": { "hasPreviousPage": false, "startCursor": null },
        "nodes": nodes,
    } } } } })
    .to_string()
}

/// A run on issue 7 carrying `labels`, with this label history; every request carries the token.
async fn judged(labels: &[&str], setters: &[(&str, Value)]) -> Ran {
    let responder = Responder::start().await;
    responder.reply(200, issue(labels));
    responder.reply(200, history(setters));
    let ran = Fixture::new().run(&responder.base, true).await;
    let requests = responder.requests();
    let paths: Vec<(&str, &str)> = requests
        .iter()
        .map(|request| (request.method.as_str(), request.path.as_str()))
        .collect();
    assert_eq!(
        paths,
        [
            ("GET", "/repos/acme/widgets/issues/7"),
            ("POST", "/graphql")
        ]
    );
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
    ran
}

#[tokio::test]
async fn a_label_a_trusted_actor_set_makes_the_issue_eligible() {
    // Neither App is listed in the config; the issue's author never is.
    for (actor, login) in [
        (person("ZMIJ"), "ZMIJ"),
        (app("acme-bee"), "acme-bee[bot]"),
        (app("acme-keeper"), "acme-keeper[bot]"),
    ] {
        let ran = judged(&["bug", "mintswarm"], &[("mintswarm", actor)]).await;
        assert_eq!(ran.code, 0, "{ran:?}");
        assert_eq!(
            ran.stdout,
            format!("#7 is eligible: label \"mintswarm\" set by {login}\n")
        );
        assert_eq!(ran.stderr, "");
    }
    // One good label is enough, and it is the one named.
    let ran = judged(
        &["mintswarm", "factory"],
        &[("mintswarm", person("ann")), ("factory", person("zmij"))],
    )
    .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert!(ran.stdout.contains("\"factory\" set by zmij"), "{ran:?}");
}

#[tokio::test]
async fn a_label_no_trusted_actor_set_is_refused_with_the_reason() {
    for (actor, reason) in [
        (person("ann"), "set by ann, who is not trusted"),
        // A person named like the bee's slug, and another App.
        (person("acme-bee"), "set by acme-bee, who is not trusted"),
        (app("other"), "set by other[bot], who is not trusted"),
        (Value::Null, "is unknown"),
    ] {
        let ran = judged(&["mintswarm"], &[("mintswarm", actor)]).await;
        assert_eq!(ran.code, 1, "{ran:?}");
        assert_eq!(ran.stdout, "");
        assert!(ran.stderr.starts_with(REFUSED), "{ran:?}");
        assert!(ran.stderr.contains(reason), "{ran:?}");
        assert!(
            ran.stderr.contains("remove the label and set it again"),
            "{ran:?}"
        );
    }
}

#[tokio::test]
async fn an_issue_with_no_trusted_label_is_refused_after_one_request() {
    let responder = Responder::start().await;
    responder.reply(200, issue(&["bug"]));
    let ran = Fixture::new().run(&responder.base, true).await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with(REFUSED), "{ran:?}");
    assert!(ran.stderr.contains("no trusted label"), "{ran:?}");
    assert_eq!(responder.requests().len(), 1);
}

/// Asserts that `ran` failed without a verdict.
fn assert_failed(ran: &Ran) {
    assert_eq!(ran.code, 2, "{ran:?}");
    assert_eq!(ran.stdout, "");
    assert!(ran.stderr.starts_with("intake-trust: "), "{ran:?}");
    assert_eq!(ran.stderr.lines().count(), 1, "{ran:?}");
    assert!(!ran.stderr.contains("refused:"), "{ran:?}");
}

#[tokio::test]
async fn an_app_config_that_cannot_be_read_fails_the_run_and_is_named() {
    for role in ["bee", "keeper"] {
        let fixture = Fixture::new();
        fs::remove_file(fixture.app(role)).unwrap();
        let responder = Responder::start().await;
        let ran = fixture.run(&responder.base, true).await;
        assert_failed(&ran);
        assert!(
            ran.stderr.contains(&format!("the {role}'s config")),
            "{ran:?}"
        );
        assert!(responder.requests().is_empty());
    }
}

#[tokio::test]
async fn a_missing_token_and_unusable_arguments_fail_before_any_request() {
    let fixture = Fixture::new();
    let responder = Responder::start().await;
    assert_failed(&fixture.run(&responder.base, false).await);
    let base = fixture.base.as_str();
    for args in [
        &["--issue", "7", "--base", base][..],
        &["--issue", "x", "--base", base, "--repo", "acme/widgets"],
        &["--issue", "7", "--base", "master", "--repo", "acme/widgets"],
        &["--issue", "7", "--base", base, "--repo", "acme"],
    ] {
        assert_failed(&fixture.run_args(&responder.base, args, true).await);
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_failed_read_is_no_verdict() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message": "Not Found"}"#);
    assert_failed(&Fixture::new().run(&responder.base, true).await);

    let responder = Responder::start().await;
    responder.reply(200, issue(&["mintswarm"]));
    responder.reply(404, r#"{"message": "Not Found"}"#);
    assert_failed(&Fixture::new().run(&responder.base, true).await);
}

#[test]
fn the_binary_needs_the_worktree() {
    let output = Command::new(BIN)
        .args(["tool", "intake-trust", "--issue", "7"])
        .env_remove("MSW_TOKEN")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("refused:"));
}
