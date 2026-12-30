//! `mintswarm-runner tool decision` against a scripted local GitHub, in temporary git
//! repositories whose configs are committed at a base with a setup file for `acme/widgets`, the
//! project's decision tracker, which the tool reads at the base, never from the work tree.
//! `decision::run` is called with an environment closure and the responder's address, so the
//! caller's `MSW_TOKEN`, bee config, field id cache and `HOME` play no part. Failures are checked
//! by exit code, the stderr prefix and the requests sent, never by GitHub's wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_domain::decision::{DecisionBody, decision_key, split_key};
use mintswarm_domain::issue_key::{marker, with_key};
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_runner::tool::decision;
use serde_json::{Value, json};
use tempfile::TempDir;

const TOKEN: &str = "ghs_dec1s10nT00lT0ken";
const SOURCE: &str = "https://github.com/acme/widgets/issues/7#issuecomment-70";
const ISSUES: &str = "/repos/acme/widgets/issues";
const LISTING: &str = "/repos/acme/widgets/issues?creator=acme-bee%5Bbot%5D&state=all&sort=created&direction=desc&since=1970-01-01T00%3A00%3A00Z&per_page=100&page=1";
const ISSUE_601: &str = "/repos/acme/widgets/issues/601";
const VALUES_601: &str = "/repos/acme/widgets/issues/601/issue-field-values";
const ISSUE_500: &str = "/repos/acme/widgets/issues/500";
const VALUES_500: &str = "/repos/acme/widgets/issues/500/issue-field-values";
const URL_601: &str = "https://github.com/acme/widgets/issues/601";
const URL_500: &str = "https://github.com/acme/widgets/issues/500";
const FIELD_ID: u64 = 50_430_001;
const STATEMENT: &str = "Decisions are Decision issues";
const DATE: (&str, &str) = ("Date", "Tue, 29 Dec 2026 10:00:00 GMT");

/// The setup file's path in the tree.
const SETUP_FILE: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file for `acme/widgets` on `master`, the decision tracker, with both locations at
/// `.mintswarm`.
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

/// The mode a config keeps the kind and the state in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// The Decision issue type and the `msw-decision` field.
    Field,
    /// The `kind:decision` label and `msw-decision:{option}` labels.
    Labels,
}

/// A config in `mode`.
fn config(mode: Mode) -> String {
    let (kinds, source) = match mode {
        Mode::Field => (
            "source: issue_types\n    implementation: { issue_type: Task }\n    decision: { issue_type: Decision }",
            "field",
        ),
        Mode::Labels => (
            "source: labels\n    implementation: { label: \"kind:implementation\" }\n    decision: { label: \"kind:decision\" }",
            "labels",
        ),
    };
    format!(
        "tracker:
  kinds:
    {kinds}
  components:
    source: labels
    label: \"component:{{name}}\"
  decision:
    source: {source}
    field: msw-decision
    label: \"msw-decision:{{option}}\"
    options: [standing, superseded, revoked]
{PIPELINE}"
    )
}

/// A config with no decision kind or no decision section.
fn config_without(what: &str) -> String {
    let full = config(Mode::Field);
    let without = match what {
        "kind" => full.replace("\n    decision: { issue_type: Decision }", ""),
        _ => full.replace(
            "  decision:\n    source: field\n    field: msw-decision\n    label: \"msw-decision:{option}\"\n    options: [standing, superseded, revoked]\n",
            "",
        ),
    };
    assert_ne!(without, full, "{what} is left out");
    without
}

/// What a tool run gave: its exit code, stdout and stderr.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A repository with a config committed at its base, a sections file in its work tree, and a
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
        fixture.write(
            "sections.json",
            &json!({
                "context": "Standing decisions had no home.",
                "rejected": "A wiki page: no stage reads it.",
                "depends_on": null,
            })
            .to_string(),
        );
        fs::write(
            fixture.bee_config(),
            json!({
                "app_id": 1, "slug": "acme-bee", "client_id": "Iv1.fixture",
                "keychain_service": "mintswarm-fixture", "bot_user_id": 7,
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            fixture.cache(),
            json!({ "acme": { "msw-decision": FIELD_ID } }).to_string(),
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

    /// `sub`, then `extra`, then `--base`.
    fn args(&self, sub: &[&str], extra: &[&str]) -> Vec<String> {
        sub.iter()
            .chain(extra)
            .map(|arg| (*arg).to_owned())
            .chain(["--base".to_owned(), self.base.clone()])
            .collect()
    }

    /// The arguments of a filing from [`SOURCE`] for `runner` and `docs`, then `extra`.
    fn file_args(&self, extra: &[&str]) -> Vec<String> {
        let mut args = vec![
            "--statement",
            STATEMENT,
            "--sections",
            "sections.json",
            "--source",
            SOURCE,
            "--components",
            "runner,docs",
        ];
        args.extend(extra);
        self.args(&["file"], &args)
    }

    /// Runs `tool decision` with `args` and the fixture's environment, against `api`.
    async fn run(&self, api: &str, args: Vec<String>) -> Ran {
        self.run_with(api, args, self.env()).await
    }

    /// Runs `tool decision` with `args` and `vars` as the only environment, against `api`.
    async fn run_with(
        &self,
        api: &str,
        args: Vec<String>,
        vars: BTreeMap<String, OsString>,
    ) -> Ran {
        let argv: Vec<OsString> = args.into_iter().map(OsString::from).collect();
        let dir = self.dir().to_owned();
        let api = api.to_owned();
        tokio::task::spawn_blocking(move || {
            let env = |name: &str| vars.get(name).cloned();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = decision::run(&argv, &dir, &env, &api, &mut out, &mut err);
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

/// Whether any request reopens an issue.
fn reopens(requests: &[Request]) -> bool {
    requests
        .iter()
        .filter(|r| !r.body.is_empty())
        .any(|r| body(r)["state"] == "open")
}

/// The key of a filing from [`SOURCE`] with no part.
fn key_marker() -> String {
    marker(&decision_key(SOURCE, None))
}

/// The body of a decision filed from [`SOURCE`], its key marker included.
fn decision_body(revoked: Option<&str>) -> String {
    let body = DecisionBody {
        context: "Standing decisions had no home.".into(),
        rejected: Some("A wiki page: no stage reads it.".into()),
        components: vec!["runner".into(), "docs".into()],
        sources: vec![SOURCE.into()],
        revoked: revoked.map(str::to_owned),
        ..DecisionBody::default()
    };
    with_key(&body.render(), &decision_key(SOURCE, None))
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

/// The decision #500 as GitHub reads it: closed with `reason`, typed `kind` or labelled.
fn issue_500(kind: Option<&str>, labels: &[&str], reason: &str, body: &str) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({
        "id": 5000, "number": 500, "title": "An older decision", "body": body,
        "html_url": URL_500, "state": "closed", "state_reason": reason,
        "labels": labels,
        "type": kind.map(|name| json!({ "id": 9, "name": name })),
        "user": { "login": "acme-bee[bot]" },
        "created_at": "2026-12-01T10:00:00Z",
        "updated_at": "2026-12-02T10:00:00Z",
    })
    .to_string()
}

/// The field values of an issue holding `state` in `msw-decision`.
fn values(state: &str) -> String {
    json!([{
        "issue_field_id": FIELD_ID, "issue_field_name": "msw-decision",
        "single_select_option": { "id": 1, "name": state },
    }])
    .to_string()
}

fn closed(reason: &str) -> String {
    json!({ "state": "closed", "state_reason": reason }).to_string()
}

/// Queues a text update's answer, holding the title and the body the request sent.
fn echo_text(responder: &Responder, title: &'static str) {
    responder.reply_from(200, move |requests| {
        let sent = body(requests.last().unwrap());
        json!({
            "number": 500,
            "title": sent.get("title").and_then(Value::as_str).unwrap_or(title),
            "body": sent["body"],
        })
        .to_string()
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn file_files_a_closed_standing_decision() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(
        201,
        created(&["component:runner", "component:docs"], Some("Decision")),
    );
    responder.reply(200, "[]");
    responder.reply(200, values("standing"));
    responder.reply(200, closed("completed"));
    let ran = fixture.run(&responder.base, fixture.file_args(&[])).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(ran.stdout, format!("601 {URL_601}\n"));
    let requests = responder.requests();
    assert_eq!(requests.len(), 5, "{requests:?}");
    assert_eq!(requests[0].path, LISTING);
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
    let sent = body(&requests[1]);
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("POST", ISSUES)
    );
    assert_eq!(sent["title"], STATEMENT);
    assert_eq!(sent["type"], "Decision");
    assert_eq!(
        sent["labels"],
        json!(["component:runner", "component:docs"])
    );
    let text = sent["body"].as_str().unwrap();
    let (rest, key) = split_key(text);
    assert_eq!(key, Some(decision_key(SOURCE, None)));
    let parsed = DecisionBody::parse(rest).unwrap();
    assert_eq!(parsed.context, "Standing decisions had no home.");
    assert_eq!(parsed.components, ["runner", "docs"]);
    assert_eq!(parsed.sources, [SOURCE]);
    assert_eq!(parsed.depends_on, None);
    assert_eq!(requests[3].method, "POST");
    assert_eq!(requests[3].path, VALUES_601);
    assert_eq!(
        body(&requests[3]),
        json!({ "issue_field_values": [{ "field_id": FIELD_ID, "value": "standing" }] })
    );
    assert_eq!(requests[4].method, "PATCH");
    assert_eq!(requests[4].path, ISSUE_601);
    assert_eq!(
        body(&requests[4]),
        json!({ "state": "closed", "state_reason": "completed" })
    );
    assert!(!reopens(&requests));
}

#[tokio::test(flavor = "multi_thread")]
async fn file_in_labels_mode_adds_the_kind_and_state_labels() {
    let fixture = Fixture::new(&config(Mode::Labels));
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(
        201,
        created(
            &[
                "component:runner",
                "component:docs",
                "kind:decision",
                "msw-decision:standing",
            ],
            None,
        ),
    );
    responder.reply(200, closed("completed"));
    let ran = fixture.run(&responder.base, fixture.file_args(&[])).await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    let sent = body(&requests[1]);
    assert!(sent.get("type").is_none(), "{sent}");
    assert_eq!(
        sent["labels"],
        json!([
            "component:runner",
            "component:docs",
            "kind:decision",
            "msw-decision:standing"
        ])
    );
    assert_eq!(body(&requests[2])["state_reason"], "completed");
}

#[tokio::test(flavor = "multi_thread")]
async fn filing_again_from_the_same_source_files_nothing() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        json!([{
            "id": 6010, "number": 601, "title": STATEMENT, "body": decision_body(None),
            "html_url": URL_601, "state": "closed", "state_reason": "completed",
            "user": { "login": "acme-bee[bot]" }, "created_at": "2026-12-01T10:00:00Z",
        }])
        .to_string(),
    );
    responder.reply(200, values("standing"));
    let ran = fixture.run(&responder.base, fixture.file_args(&[])).await;
    assert_eq!(ran.code, decision::FOUND, "{ran:?}");
    assert_eq!(ran.stdout, format!("601 {URL_601}\n"));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests.iter().all(|r| r.method == "GET"), "{requests:?}");
    assert!(decision_body(None).ends_with(&key_marker()));
}

#[tokio::test(flavor = "multi_thread")]
async fn supersedes_sets_the_old_decision_superseded_and_closes_it_as_a_duplicate() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    // #500 is read and its state checked before any write.
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "completed", "Old body."),
    );
    responder.reply(200, values("standing"));
    // The filing.
    responder.reply(200, "[]");
    responder.reply(
        201,
        created(&["component:runner", "component:docs"], Some("Decision")),
    );
    responder.reply(200, "[]");
    responder.reply(200, values("standing"));
    responder.reply(200, closed("completed"));
    // The new issue's database id, then #500's state and close.
    responder.reply(200, created(&[], Some("Decision")));
    responder.reply(200, values("standing"));
    responder.reply(200, values("superseded"));
    responder.reply(200, closed("duplicate"));
    let ran = fixture
        .run(&responder.base, fixture.file_args(&["--supersedes", "500"]))
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(ran.stdout, format!("601 {URL_601}\nsuperseded 500\n"));
    let requests = responder.requests();
    assert_eq!(requests.len(), 11, "{requests:?}");
    assert_eq!(requests[0].path, ISSUE_500);
    assert_eq!(requests[1].path, VALUES_500);
    // Nothing is written before the filing's create.
    assert!(requests[..3].iter().all(|r| r.method == "GET"));
    assert_eq!(requests[3].method, "POST");
    assert_eq!(
        (requests[7].method.as_str(), requests[7].path.as_str()),
        ("GET", ISSUE_601)
    );
    assert_eq!(
        (requests[9].method.as_str(), requests[9].path.as_str()),
        ("POST", VALUES_500)
    );
    assert_eq!(
        body(&requests[9]),
        json!({ "issue_field_values": [{ "field_id": FIELD_ID, "value": "superseded" }] })
    );
    assert_eq!(
        (requests[10].method.as_str(), requests[10].path.as_str()),
        ("PATCH", ISSUE_500)
    );
    assert_eq!(
        body(&requests[10]),
        json!({ "state": "closed", "state_reason": "duplicate", "duplicate_issue_id": 6010 })
    );
    assert!(!reopens(&requests));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_of_a_supersede_finishes_without_reopening() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "duplicate", "Old body."),
    );
    responder.reply(200, values("superseded"));
    // The key's lookup finds this filing, so #500's supersede was this one's.
    responder.reply(200, json!([found_601()]).to_string());
    responder.reply(200, json!([found_601()]).to_string());
    responder.reply(200, values("standing"));
    responder.reply(200, created(&[], Some("Decision")));
    responder.reply(200, values("superseded"));
    responder.reply(200, closed("duplicate"));
    let ran = fixture
        .run(&responder.base, fixture.file_args(&["--supersedes", "500"]))
        .await;
    assert_eq!(ran.code, decision::FOUND, "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests.len(), 8, "{requests:?}");
    assert_eq!(requests[2].path, LISTING);
    // The state already holds: no field write, only the close of #500 again.
    assert_eq!(
        requests.iter().filter(|r| r.method != "GET").count(),
        1,
        "{requests:?}"
    );
    assert!(!reopens(&requests));
}

/// The listing entry of #601, the decision filed from [`SOURCE`], carrying its key.
fn found_601() -> Value {
    json!({
        "id": 6010, "number": 601, "title": STATEMENT, "body": decision_body(None),
        "html_url": URL_601, "state": "closed", "state_reason": "completed",
        "user": { "login": "acme-bee[bot]" }, "created_at": "2026-12-01T10:00:00Z",
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_decision_another_one_superseded_is_refused_before_any_write() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "duplicate", "Old body."),
    );
    responder.reply(200, values("superseded"));
    // No issue carries this filing's key: another decision superseded #500.
    responder.reply(200, "[]");
    let ran = fixture
        .run(&responder.base, fixture.file_args(&["--supersedes", "500"]))
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("decision file: #500 "), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(requests.iter().all(|r| r.method == "GET"), "{requests:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn revoke_sets_revoked_and_closes_as_not_planned() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "completed", &decision_body(None)),
    );
    responder.reply(200, values("standing"));
    echo_text(&responder, "An older decision");
    responder.reply(200, values("standing"));
    responder.reply(200, values("revoked"));
    responder.reply(200, closed("not_planned"));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["revoke", "500"], &["--reason", "Overtaken by #600."]),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(ran.stdout, format!("500 {URL_500}\n"));
    let requests = responder.requests();
    assert_eq!(requests.len(), 6, "{requests:?}");
    assert_eq!(
        (requests[2].method.as_str(), requests[2].path.as_str()),
        ("PATCH", ISSUE_500)
    );
    let text = body(&requests[2]);
    assert!(text.get("title").is_none(), "{text}");
    assert!(text.get("state").is_none(), "{text}");
    assert_eq!(
        text["body"],
        decision_body(Some("Overtaken by #600.")),
        "the Revoked section is written and the key kept"
    );
    assert_eq!(
        body(&requests[4]),
        json!({ "issue_field_values": [{ "field_id": FIELD_ID, "value": "revoked" }] })
    );
    assert_eq!(
        body(&requests[5]),
        json!({ "state": "closed", "state_reason": "not_planned" })
    );
    assert!(!reopens(&requests));

    // A rerun finds everything in place and writes nothing.
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(
            Some("Decision"),
            &[],
            "not_planned",
            &decision_body(Some("Overtaken by #600.")),
        ),
    );
    responder.reply(200, values("revoked"));
    responder.reply(200, values("revoked"));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["revoke", "500"], &["--reason", "Overtaken by #600."]),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let requests = responder.requests();
    assert!(requests.iter().all(|r| r.method == "GET"), "{requests:?}");
    assert!(!reopens(&requests));
}

#[tokio::test(flavor = "multi_thread")]
async fn revoke_in_labels_mode_replaces_the_state_label() {
    let fixture = Fixture::new(&config(Mode::Labels));
    let labels = ["kind:decision", "msw-decision:standing", "component:runner"];
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(None, &labels, "completed", &decision_body(None)),
    );
    // The state read, then the write's own read of the labels.
    responder.reply(
        200,
        issue_500(None, &labels, "completed", &decision_body(None)),
    );
    echo_text(&responder, "An older decision");
    responder.reply(
        200,
        issue_500(None, &labels, "completed", &decision_body(None)),
    );
    responder.reply(200, "[]");
    responder.reply(200, "[]");
    responder.reply(200, closed("not_planned"));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["revoke", "500"], &["--reason", "Withdrawn."]),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests.len(), 7, "{requests:?}");
    assert_eq!(requests[4].method, "POST");
    assert_eq!(
        body(&requests[4]),
        json!({ "labels": ["msw-decision:revoked"] })
    );
    assert_eq!(requests[5].method, "DELETE");
    assert!(
        requests[5]
            .path
            .ends_with("/labels/msw-decision%3Astanding"),
        "{requests:?}"
    );
    assert_eq!(body(&requests[6])["state_reason"], "not_planned");
}

#[tokio::test(flavor = "multi_thread")]
async fn cite_adds_a_source_and_changes_only_the_body() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "completed", &decision_body(None)),
    );
    echo_text(&responder, "An older decision");
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(
                &["cite", "500"],
                &["--source", "https://github.com/acme/widgets/pull/9"],
            ),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(ran.stdout, format!("500 {URL_500}\n"));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("PATCH", ISSUE_500)
    );
    let sent = body(&requests[1]);
    assert_eq!(sent.as_object().unwrap().len(), 1, "{sent}");
    let (rest, key) = split_key(sent["body"].as_str().unwrap());
    assert_eq!(key, Some(decision_key(SOURCE, None)));
    assert_eq!(
        DecisionBody::parse(rest).unwrap().sources,
        [SOURCE, "https://github.com/acme/widgets/pull/9"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn cite_of_a_listed_source_changes_nothing() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "completed", &decision_body(None)),
    );
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["cite", "500"], &["--source", SOURCE]),
        )
        .await;
    assert_eq!(ran.code, decision::FOUND, "{ran:?}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn reword_keeps_sources_and_key_and_writes_only_the_text() {
    let fixture = Fixture::new(&config(Mode::Field));
    fixture.write(
        "reword.json",
        &json!({ "context": "Decisions had no home anywhere.", "gate": "rust-test" }).to_string(),
    );
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "completed", &decision_body(None)),
    );
    responder.reply(200, values("standing"));
    echo_text(&responder, "An older decision");
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(
                &["reword", "500"],
                &[
                    "--statement",
                    "Decisions live in Decision issues",
                    "--sections",
                    "reword.json",
                ],
            ),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    let requests = responder.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert_eq!(
        requests.iter().filter(|r| r.method != "GET").count(),
        1,
        "{requests:?}"
    );
    let sent = body(&requests[2]);
    assert_eq!(
        (requests[2].method.as_str(), requests[2].path.as_str()),
        ("PATCH", ISSUE_500)
    );
    assert_eq!(sent.as_object().unwrap().len(), 2, "{sent}");
    assert_eq!(sent["title"], "Decisions live in Decision issues");
    let (rest, key) = split_key(sent["body"].as_str().unwrap());
    assert_eq!(key, Some(decision_key(SOURCE, None)));
    let parsed = DecisionBody::parse(rest).unwrap();
    assert_eq!(parsed.context, "Decisions had no home anywhere.");
    assert_eq!(parsed.gate.as_deref(), Some("rust-test"));
    assert_eq!(
        parsed.rejected.as_deref(),
        Some("A wiki page: no stage reads it.")
    );
    assert_eq!(parsed.sources, [SOURCE]);
    assert_eq!(parsed.components, ["runner", "docs"]);

    // The same wording again writes nothing.
    let responder = Responder::start().await;
    responder.reply(
        200,
        json!({
            "id": 5000, "number": 500, "title": "Decisions live in Decision issues",
            "body": sent["body"], "html_url": URL_500, "state": "closed",
            "state_reason": "completed", "labels": [], "type": { "id": 9, "name": "Decision" },
            "user": { "login": "acme-bee[bot]" }, "created_at": "2026-12-01T10:00:00Z",
        })
        .to_string(),
    );
    responder.reply(200, values("standing"));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(
                &["reword", "500"],
                &[
                    "--statement",
                    "Decisions live in Decision issues",
                    "--sections",
                    "reword.json",
                ],
            ),
        )
        .await;
    assert_eq!(ran.code, decision::FOUND, "{ran:?}");
    assert!(responder.requests().iter().all(|r| r.method == "GET"));
}

/// A listing entry: issue `number` titled `title`, with `labels`, `kind` and `state` in its
/// field values.
fn listed(
    number: u64,
    title: &str,
    kind: Option<&str>,
    labels: &[&str],
    state: Option<&str>,
) -> Value {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    let values: Vec<Value> = state
        .map(|state| {
            json!({
                "issue_field_id": FIELD_ID, "issue_field_name": "msw-decision",
                "single_select_option": { "id": 1, "name": state },
            })
        })
        .into_iter()
        .collect();
    json!({
        "id": number * 10, "number": number, "title": title, "body": "",
        "html_url": format!("https://github.com/acme/widgets/issues/{number}"),
        "state": "closed", "state_reason": "completed", "labels": labels,
        "type": kind.map(|name| json!({ "id": 9, "name": name })),
        "user": { "login": "acme-bee[bot]" },
        "created_at": "2026-12-01T10:00:00Z", "updated_at": format!("2026-12-0{}T10:00:00Z", number % 9 + 1),
        "issue_field_values": values,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn list_prints_only_standing_decisions_of_the_component() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    let decision = Some("Decision");
    responder.reply_with(
        200,
        &[DATE],
        json!([
            listed(
                704,
                "Runner and docs",
                decision,
                &["component:docs", "component:runner"],
                Some("standing")
            ),
            listed(
                703,
                "Superseded",
                decision,
                &["component:runner"],
                Some("superseded")
            ),
            listed(
                702,
                "Revoked",
                decision,
                &["component:runner"],
                Some("revoked")
            ),
            listed(
                701,
                "A task",
                Some("Task"),
                &["component:runner"],
                Some("standing")
            ),
            listed(
                700,
                "Docs only",
                decision,
                &["component:docs"],
                Some("standing")
            ),
            listed(
                699,
                "Runner alone",
                decision,
                &["component:runner"],
                Some("standing")
            ),
        ])
        .to_string(),
    );
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["list"], &["--component", "runner"]),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        ran.stdout,
        "699\tRunner alone\trunner\t2026-12-07T10:00:00Z\n\
         704\tRunner and docs\tdocs,runner\t2026-12-03T10:00:00Z\n"
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .path
            .starts_with(&format!("{ISSUES}?state=all&creator=acme-bee%5Bbot%5D")),
        "{requests:?}"
    );

    let responder = Responder::start().await;
    responder.reply_with(
        200,
        &[DATE],
        json!([
            listed(
                704,
                "Runner and docs",
                decision,
                &["component:docs", "component:runner"],
                Some("standing")
            ),
            listed(700, "Docs only", decision, &[], Some("standing")),
        ])
        .to_string(),
    );
    let ran = fixture
        .run(&responder.base, fixture.args(&["list"], &[]))
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(
        ran.stdout,
        "700\tDocs only\t-\t2026-12-08T10:00:00Z\n\
         704\tRunner and docs\tdocs,runner\t2026-12-03T10:00:00Z\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn list_in_labels_mode_reads_the_state_label() {
    let fixture = Fixture::new(&config(Mode::Labels));
    let responder = Responder::start().await;
    responder.reply_with(
        200,
        &[DATE],
        json!([
            listed(
                704,
                "Standing",
                None,
                &["kind:decision", "msw-decision:standing", "component:runner"],
                None
            ),
            listed(
                703,
                "Superseded",
                None,
                &[
                    "kind:decision",
                    "msw-decision:superseded",
                    "component:runner"
                ],
                None
            ),
            listed(
                702,
                "No kind",
                None,
                &["msw-decision:standing", "component:runner"],
                None
            ),
            listed(
                701,
                "Docs",
                None,
                &["kind:decision", "msw-decision:standing", "component:docs"],
                None
            ),
        ])
        .to_string(),
    );
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["list"], &["--component", "runner"]),
        )
        .await;
    assert_eq!(ran.code, 0, "{ran:?}");
    assert_eq!(ran.stdout, "704\tStanding\trunner\t2026-12-03T10:00:00Z\n");
    let path = &responder.requests()[0].path;
    assert!(
        path.contains("labels=kind%3Adecision,msw-decision%3Astanding"),
        "{path}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn every_refusal_exits_2_before_any_request() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    fixture.write("heading.json", r##"{"context": "Why.\n## Sources"}"##);
    fixture.write("nocontext.json", r#"{"rejected": "x"}"#);
    let cases: Vec<Vec<String>> = vec![
        vec!["supersede".to_owned()],
        fixture.file_args(&["--bogus", "x"]),
        fixture.args(&["file"], &["--statement", STATEMENT]),
        fixture.file_args(&["--supersedes", "0"]),
        {
            let mut args = fixture.file_args(&[]);
            args[8] = "runner,web".to_owned();
            args
        },
        {
            let mut args = fixture.file_args(&[]);
            args[4] = "heading.json".to_owned();
            args
        },
        {
            let mut args = fixture.file_args(&[]);
            args[4] = "nocontext.json".to_owned();
            args
        },
        fixture.args(&["cite"], &["--source", SOURCE]),
        fixture.args(&["cite", "x"], &["--source", SOURCE]),
        fixture.args(&["reword", "500"], &[]),
        fixture.args(&["revoke", "500"], &[]),
        fixture.args(&["revoke", "500"], &["--reason", "   "]),
        fixture.args(&["list"], &["--component", "web"]),
    ];
    for args in cases {
        let shown = format!("{args:?}");
        let ran = fixture.run(&responder.base, args).await;
        assert_eq!(ran.code, 2, "{shown}: {ran:?}");
        assert!(ran.stderr.starts_with("decision"), "{shown}: {ran:?}");
        assert_eq!(ran.stderr.lines().count(), 1, "{shown}: {ran:?}");
        assert!(ran.stdout.is_empty(), "{shown}: {ran:?}");
    }
    let no_token = fixture
        .env()
        .into_iter()
        .filter(|(name, _)| name != "MSW_TOKEN")
        .collect();
    let ran = fixture
        .run_with(
            &responder.base,
            fixture.args(&["cite", "500"], &["--source", SOURCE]),
            no_token,
        )
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("decision cite: "), "{ran:?}");
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mapping_without_the_kind_or_the_section_exits_2() {
    for what in ["kind", "section"] {
        let fixture = Fixture::new(&config_without(what));
        let responder = Responder::start().await;
        let ran = fixture
            .run(
                &responder.base,
                fixture.args(&["cite", "500"], &["--source", SOURCE]),
            )
            .await;
        assert_eq!(ran.code, 2, "{what}: {ran:?}");
        assert!(ran.stderr.starts_with("decision cite: "), "{what}: {ran:?}");
        assert!(responder.requests().is_empty(), "{what}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_issue_that_is_no_decision_exits_1() {
    let fixture = Fixture::new(&config(Mode::Field));
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Task"), &[], "completed", &decision_body(None)),
    );
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["cite", "500"], &["--source", SOURCE]),
        )
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("decision cite: #500 "), "{ran:?}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_decision_in_the_wrong_state_exits_1_writing_nothing() {
    let fixture = Fixture::new(&config(Mode::Field));
    // Revoking a superseded decision.
    let responder = Responder::start().await;
    responder.reply(
        200,
        issue_500(Some("Decision"), &[], "duplicate", &decision_body(None)),
    );
    responder.reply(200, values("superseded"));
    let ran = fixture
        .run(
            &responder.base,
            fixture.args(&["revoke", "500"], &["--reason", "No."]),
        )
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("decision revoke: #500 "), "{ran:?}");
    assert!(responder.requests().iter().all(|r| r.method == "GET"));

    // Superseding a revoked one files nothing.
    let responder = Responder::start().await;
    responder.reply(200, issue_500(Some("Decision"), &[], "not_planned", "Old."));
    responder.reply(200, values("revoked"));
    let ran = fixture
        .run(&responder.base, fixture.file_args(&["--supersedes", "500"]))
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_mode_filing_with_no_field_id_exits_1_naming_fields_resolve() {
    let fixture = Fixture::new(&config(Mode::Field));
    fs::write(fixture.cache(), json!({ "acme": {} }).to_string()).unwrap();
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(
        201,
        created(&["component:runner", "component:docs"], Some("Decision")),
    );
    responder.reply(200, "[]");
    // The repository's issue fields refused, as GitHub's GraphQL API answers, then the
    // organisation's.
    responder.reply(
        200,
        r#"{"data":{"repository":null},"errors":[{"type":"FORBIDDEN","path":["repository"],"message":"Resource not accessible by integration"}]}"#,
    );
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let ran = fixture.run(&responder.base, fixture.file_args(&[])).await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("decision file: #601: "), "{ran:?}");
    assert!(
        ran.stderr.contains("msw-state.py fields resolve"),
        "{ran:?}"
    );
    let requests = responder.requests();
    assert_eq!(requests[3].path, "/graphql");
    assert!(requests[4].path.starts_with("/orgs/acme/issue-fields"));
    assert_eq!(requests.len(), 5);
}
