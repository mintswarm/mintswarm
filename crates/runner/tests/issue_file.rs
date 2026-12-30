//! `mintswarm-runner tool issue file` against a scripted local GitHub, in temporary git
//! repositories whose configs are committed at a base with a setup file for `acme/widgets`, which
//! the tool reads at the base, never from the work tree. `issue::run` is called with an
//! environment closure and the responder's address, so the caller's `MSW_TOKEN`, bee config,
//! field id cache and `HOME` play no part. Failures are checked by exit code, the stderr prefix
//! and the requests sent, never by GitHub's wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_runner::tool::issue;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_1ssueF1l1ngT0ken";
const KEY: &str = "qa/790:q1";
const MARKER: &str = "<!-- mintswarm: key qa/790:q1 -->";
const ISSUES: &str = "/repos/acme/widgets/issues";
const LISTING: &str = "/repos/acme/widgets/issues?creator=acme-bee%5Bbot%5D&state=all&sort=created&direction=desc&since=1970-01-01T00%3A00%3A00Z&per_page=100&page=1";
const VALUES_601: &str = "/repos/acme/widgets/issues/601/issue-field-values";
const URL_601: &str = "https://github.com/acme/widgets/issues/601";

/// The setup file's path in the tree.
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

/// The components and pipeline blocks every config needs.
const PIPELINE: &str = "components:
  runner:
    paths: [\"crates/runner/**\"]
  docs:
    paths: [\"docs/**\"]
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

/// A config whose `tracker.kinds` reads GitHub's issue types.
fn types_config() -> String {
    format!(
        "tracker:
  kinds:
    source: issue_types
    implementation: {{ issue_type: Task }}
    idea: {{ issue_type: Idea }}
  components:
    source: labels
    label: \"component:{{name}}\"
{PIPELINE}"
    )
}

/// A config whose `tracker.kinds` reads labels.
fn labels_config() -> String {
    format!(
        "tracker:
  kinds:
    source: labels
    implementation: {{ label: \"kind:implementation\" }}
  components:
    source: labels
    label: \"component:{{name}}\"
{PIPELINE}"
    )
}

/// What a tool run gave: its exit code, stdout and stderr.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A repository with a config committed at its base, a body file in its work tree, and a
/// directory outside it for the bee's App config and the field id cache.
struct Fixture {
    repo: TempDir,
    outside: TempDir,
    base: String,
}

impl Fixture {
    fn new(config: &str) -> Fixture {
        let repo = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let status = Command::new("git")
            .args(["-c", "init.defaultBranch=master", "init", "-q"])
            .arg(repo.path())
            .env_remove("GIT_DIR")
            .status()
            .unwrap();
        assert!(status.success(), "git init");
        let mut fixture = Fixture {
            repo,
            outside,
            base: String::new(),
        };
        fixture.write(SETUP_FILE, SETUP);
        fixture.write(".mintswarm/config.yaml", config);
        fixture.git(&["add", SETUP_FILE, ".mintswarm/config.yaml"]);
        fixture.git(&["commit", "-q", "-m", "config"]);
        fixture.base = fixture.git(&["rev-parse", "HEAD"]);
        fixture.write("body.md", "## Problem\n\nIssues are filed by hand.\n");
        fs::write(
            fixture.bee_config(),
            json!({
                "app_id": 1, "slug": "acme-bee", "client_id": "Iv1.fixture",
                "keychain_service": "mintswarm-fixture", "bot_user_id": 7,
            })
            .to_string(),
        )
        .unwrap();
        fixture
    }

    fn dir(&self) -> &Path {
        self.repo.path()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn bee_config(&self) -> PathBuf {
        self.outside.path().join("bee.json")
    }

    fn cache(&self) -> PathBuf {
        self.outside.path().join("issue-fields.json")
    }

    /// Runs git in the repository with a fixed identity; its trimmed stdout.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.dir())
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

    /// The environment of a run: the token, the bee's config and the field id cache.
    fn env(&self) -> BTreeMap<String, OsString> {
        BTreeMap::from([
            ("MSW_TOKEN".to_owned(), OsString::from(TOKEN)),
            (
                "MSW_APP_CONFIG".to_owned(),
                self.bee_config().into_os_string(),
            ),
            ("MSW_FIELD_CACHE".to_owned(), self.cache().into_os_string()),
        ])
    }

    /// The standard arguments, then `extra`.
    fn args(&self, extra: &[&str]) -> Vec<String> {
        let mut args: Vec<String> = [
            "file",
            "--title",
            "Idea: file issues through the runner",
            "--body-file",
            "body.md",
            "--key",
            KEY,
            "--base",
            &self.base,
            "--repo",
            "acme/widgets",
        ]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
        args.extend(extra.iter().map(|arg| (*arg).to_owned()));
        args
    }

    /// Runs `tool issue` with `args` and `vars` as the only environment, against `api`.
    async fn run(&self, api: &str, args: Vec<String>, vars: BTreeMap<String, OsString>) -> Ran {
        let argv: Vec<OsString> = args.into_iter().map(OsString::from).collect();
        let dir = self.dir().to_owned();
        let api = api.to_owned();
        tokio::task::spawn_blocking(move || {
            let env = |name: &str| vars.get(name).cloned();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = issue::run(&argv, &dir, &env, &api, &mut out, &mut err);
            Ran {
                code,
                stdout: String::from_utf8(out).unwrap(),
                stderr: String::from_utf8(err).unwrap(),
            }
        })
        .await
        .unwrap()
    }
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn posts_to_issues(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == ISSUES)
        .count()
}

/// An issue as GitHub answers a create, with `labels` and the type `kind`.
fn created(labels: &[&str], kind: Option<&str>) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({
        "id": 6010, "number": 601, "html_url": URL_601, "state": "open",
        "labels": labels,
        "type": kind.map(|name| json!({ "id": 3, "name": name })),
    })
    .to_string()
}

/// A listing entry by the bee carrying the key.
fn listed_with_key(number: u64) -> Value {
    json!({
        "id": number * 10, "number": number, "title": "Idea: file issues through the runner",
        "body": format!("## Problem\n\nIssues are filed by hand.\n{MARKER}"),
        "html_url": format!("https://github.com/acme/widgets/issues/{number}"),
        "state": "open", "state_reason": null,
        "user": { "login": "acme-bee[bot]" },
        "created_at": "2026-12-01T10:00:00Z",
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn every_refusal_exits_2_before_any_request() {
    let fixture = Fixture::new(&types_config());
    fixture.write("marked.md", &format!("Text.\n{MARKER}\n"));
    let responder = Responder::start().await;
    let cases: Vec<(Vec<String>, BTreeMap<String, OsString>)> = vec![
        (fixture.args(&["--bogus", "x"]), fixture.env()),
        (vec!["list".to_owned()], fixture.env()),
        (
            {
                let mut args = fixture.args(&[]);
                args[6] = "a b".to_owned();
                args
            },
            fixture.env(),
        ),
        (
            {
                let mut args = fixture.args(&[]);
                args[4] = "marked.md".to_owned();
                args
            },
            fixture.env(),
        ),
        (fixture.args(&["--duplicate-of", "12"]), fixture.env()),
        (fixture.args(&["--closed", "duplicate"]), fixture.env()),
        (fixture.args(&["--kind", "epic"]), fixture.env()),
        // The config names no goal.
        (fixture.args(&["--kind", "goal"]), fixture.env()),
        (fixture.args(&["--components", "web"]), fixture.env()),
        (fixture.args(&["--since", "yesterday"]), fixture.env()),
        (fixture.args(&["--milestone", "0"]), fixture.env()),
        (
            {
                let mut args = fixture.args(&["--kind", "implementation"]);
                args[10] = "acme/other".to_owned();
                args
            },
            fixture.env(),
        ),
        (
            fixture.args(&[]),
            fixture
                .env()
                .into_iter()
                .filter(|(name, _)| name != "MSW_TOKEN")
                .collect(),
        ),
        (
            fixture.args(&[]),
            fixture
                .env()
                .into_iter()
                .map(|(name, value)| match name.as_str() {
                    "MSW_APP_CONFIG" => (name, OsString::from("/nonexistent/bee.json")),
                    _ => (name, value),
                })
                .collect(),
        ),
    ];
    for (args, vars) in cases {
        let shown = format!("{args:?}");
        let ran = fixture.run(&responder.base, args, vars).await;
        assert_eq!(ran.code, 2, "{shown}: {ran:?}");
        assert!(ran.stderr.starts_with("issue file: "), "{shown}: {ran:?}");
        assert_eq!(ran.stderr.lines().count(), 1, "{shown}: {ran:?}");
        assert!(ran.stdout.is_empty(), "{shown}: {ran:?}");
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bee_config_with_no_usable_slug_exits_2() {
    let fixture = Fixture::new(&types_config());
    let config = json!({
        "app_id": 1, "slug": "", "client_id": "Iv1.fixture",
        "keychain_service": "mintswarm-fixture", "bot_user_id": 7,
    });
    fs::write(fixture.bee_config(), config.to_string()).unwrap();
    let responder = Responder::start().await;
    let ran = fixture
        .run(&responder.base, fixture.args(&[]), fixture.env())
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("issue file: "), "{ran:?}");
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_filing_sends_the_kinds_type_and_prints_the_issue() {
    let fixture = Fixture::new(&types_config());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&["mintswarm"], Some("Task")));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--kind", "implementation", "--labels", "mintswarm"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(ran.stdout, format!("601 {URL_601}\n"));
    let requests = responder.requests();
    assert_eq!(requests[0].path, LISTING);
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    assert_eq!(posts_to_issues(&requests), 1);
    let sent = body(&requests[1]);
    assert_eq!(sent["type"], "Task");
    assert_eq!(sent["labels"], json!(["mintswarm"]));
    assert_eq!(
        sent["body"],
        format!("## Problem\n\nIssues are filed by hand.\n{MARKER}")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn labels_mode_adds_the_kinds_label_and_sends_no_type() {
    let fixture = Fixture::new(&labels_config());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&["kind:implementation"], None));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--kind", "implementation"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let sent = body(&responder.requests()[1]);
    assert!(sent.get("type").is_none(), "{sent}");
    assert_eq!(sent["labels"], json!(["kind:implementation"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn components_become_labels_through_the_config() {
    let fixture = Fixture::new(&types_config());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&["component:runner", "component:docs"], None));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--components", "runner,docs"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let sent = body(&responder.requests()[1]);
    assert_eq!(
        sent["labels"],
        json!(["component:runner", "component:docs"])
    );
    assert!(sent.get("type").is_none(), "{sent}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bare_template_and_per_name_labels_build_the_components_labels() {
    let config = types_config().replace(
        "    label: \"component:{name}\"\n",
        "    label: \"{name}\"\n    labels:\n      runner: \"svc:runner\"\n",
    );
    let fixture = Fixture::new(&config);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&["svc:runner", "docs"], None));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--components", "runner,docs"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let sent = body(&responder.requests()[1]);
    assert_eq!(sent["labels"], json!(["svc:runner", "docs"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_same_key_on_a_bee_issue_prints_it_and_exits_3() {
    let fixture = Fixture::new(&types_config());
    let responder = Responder::start().await;
    responder.reply(200, json!([listed_with_key(588)]).to_string());
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--kind", "idea"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, issue::FOUND, "{ran:?}");
    assert_eq!(
        ran.stdout,
        "588 https://github.com/acme/widgets/issues/588\n"
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(posts_to_issues(&requests), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_id_comes_from_the_cache_when_the_issue_has_no_entry() {
    let fixture = Fixture::new(&types_config());
    fs::write(
        fixture.cache(),
        json!({ "Acme": { "Effort": 11 } }).to_string(),
    )
    .unwrap();
    fixture.write("fields.json", r#"{"Effort": "S"}"#);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&[], None));
    responder.reply(200, "[]");
    responder.reply(
        200,
        json!([{ "issue_field_id": 11, "issue_field_name": "Effort", "value": "S" }]).to_string(),
    );
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--fields", "fields.json"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests[2].path, VALUES_601);
    assert_eq!(requests[3].method, "POST");
    assert_eq!(requests[3].path, VALUES_601);
    assert_eq!(
        body(&requests[3]),
        json!({ "issue_field_values": [{ "field_id": 11, "value": "S" }] })
    );
    assert!(requests.iter().all(|r| !r.path.starts_with("/orgs/")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_with_no_cached_id_and_a_refused_organisation_read_exits_1() {
    let fixture = Fixture::new(&types_config());
    fs::write(fixture.cache(), json!({ "Acme": {} }).to_string()).unwrap();
    fixture.write("fields.json", r#"{"Effort": "S"}"#);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&[], None));
    responder.reply(200, "[]");
    // The repository's issue fields refused, as GitHub's GraphQL API answers.
    responder.reply(
        200,
        r#"{"data":{"repository":null},"errors":[{"type":"FORBIDDEN","path":["repository"],"message":"Resource not accessible by integration"}]}"#,
    );
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--fields", "fields.json"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("issue file: #601: "), "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests[3].method, "POST");
    assert_eq!(requests[3].path, "/graphql");
    assert!(requests[4].path.starts_with("/orgs/acme/issue-fields"));
    assert_eq!(requests.len(), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failure_after_the_create_exits_1_naming_the_issue() {
    let fixture = Fixture::new(&types_config());
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, created(&[], None));
    let closed = json!({ "state": "closed", "state_reason": "completed" }).to_string();
    responder.reply(200, closed.clone());
    responder.reply(200, closed);
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["--closed", "not_planned"]),
            fixture.env(),
        )
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("issue file: #601: "), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
}
