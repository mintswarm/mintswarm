//! `mintswarm-runner tool field` against a scripted local GitHub, in temporary git repositories
//! whose configs are committed at a base: `field::set` is called with an environment closure and
//! the responder's address, so the caller's `MSW_TOKEN`, field id cache and `HOME` play no part.
//! Failures are checked by exit class, the stderr prefix and the requests sent, and by the
//! tool's own words only where two failures must be told apart.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_rules::exit;
use mintswarm_runner::tool::field;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const TOKEN: &str = "ghs_f1eldWr1teT0ken";

const VALUES_PATH: &str = "/repos/acme/widgets/issues/7/issue-field-values";
const ISSUE_PATH: &str = "/repos/acme/widgets/issues/7";
const LABELS_PATH: &str = "/repos/acme/widgets/issues/7/labels";
const ORG_PATH: &str = "/orgs/acme/issue-fields?per_page=100&page=1";
const GRAPHQL_PATH: &str = "/graphql";

/// The components and pipeline blocks every config needs.
const PIPELINE: &str = "components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// How a test config sets its roles.
#[derive(Clone, Copy)]
struct Modes {
    state: &'static str,
    status: &'static str,
    short_title: &'static str,
}

const FIELDS: Modes = Modes {
    state: "field",
    status: "issue_status",
    short_title: "field",
};

const LABELS: Modes = Modes {
    state: "labels",
    status: "issue_status",
    short_title: "labels",
};

/// A config with `tracker.state`, `tracker.plan_verdict` and `tracker.short_title` in `modes`.
fn config(modes: Modes) -> String {
    format!(
        "tracker:
  state:
    source: {state}
    field: msw-state
    label: \"msw-state:{{option}}\"
    status: {status}
    options:
      - {{ name: none }}
      - {{ name: queued, status: Todo }}
      - {{ name: blocked, status: Todo }}
      - {{ name: planning, status: In progress }}
      - {{ name: awaiting approval, status: In review }}
      - {{ name: plan approved, status: In progress }}
      - {{ name: implementing, status: In progress }}
      - {{ name: in review, status: In review }}
      - {{ name: awaiting merge, status: In review }}
      - {{ name: escalated, status: In review }}
      - {{ name: done, status: Done }}
  plan_verdict:
    source: field
    field: msw-plan
    label: \"msw-plan:{{option}}\"
  short_title:
    source: {short_title}
    field: msw-short-title
    label: \"msw-short-title:{{option}}\"
{PIPELINE}",
        state = modes.state,
        status = modes.status,
        short_title = modes.short_title,
    )
}

/// What a tool run gave: its exit code, stdout and stderr.
#[derive(Debug)]
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A repository with a config committed at its base, and a directory outside it for the field id
/// cache and the tripwire marker.
struct Fixture {
    repo: TempDir,
    outside: TempDir,
    base: String,
}

impl Fixture {
    fn new(modes: Modes) -> Fixture {
        Fixture::with_config(&config(modes))
    }

    fn with_config(text: &str) -> Fixture {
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
        fixture.base = fixture.commit_config(text);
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

    /// Commits `text` as the config; the new commit's id.
    fn commit_config(&self, text: &str) -> String {
        self.write(".mintswarm/config.yaml", text);
        self.git(&["add", ".mintswarm/config.yaml"]);
        self.git(&["commit", "-q", "-m", "config"]);
        self.git(&["rev-parse", "HEAD"])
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

    /// The field id cache's path, outside the repository.
    fn cache(&self) -> PathBuf {
        self.outside.path().join("issue-fields.json")
    }

    /// Writes the field id cache with `ids` for the account `Acme`.
    fn cache_ids(&self, ids: Value) {
        fs::write(self.cache(), json!({ "Acme": ids }).to_string()).unwrap();
    }

    /// Runs `tool field` with `args`, then `--issue 7 --base <base> --repo acme/widgets`, against
    /// `api`, with the token when `token` is set.
    async fn run(&self, api: &str, args: &[&str], token: bool) -> Ran {
        self.run_at(api, args, &self.base, token).await
    }

    async fn run_at(&self, api: &str, args: &[&str], base: &str, token: bool) -> Ran {
        self.run_full(api, args, base, "acme/widgets", token).await
    }

    async fn run_full(&self, api: &str, args: &[&str], base: &str, repo: &str, token: bool) -> Ran {
        let mut argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        for arg in ["--issue", "7", "--base", base, "--repo", repo] {
            argv.push(OsString::from(arg));
        }
        let cache = self.cache();
        let env = |name: &str| match name {
            "MSW_TOKEN" if token => Some(OsString::from(TOKEN)),
            "MSW_FIELD_CACHE" => Some(cache.clone().into_os_string()),
            _ => None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = field::set(&argv, self.dir(), &env, api, &mut out, &mut err).await;
        Ran {
            code: exit::code(&outcome),
            stdout: String::from_utf8(out).unwrap(),
            stderr: String::from_utf8(err).unwrap(),
        }
    }
}

fn methods_and_paths(requests: &[Request]) -> Vec<(String, String)> {
    requests
        .iter()
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect()
}

fn expect(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(method, path)| ((*method).to_owned(), (*path).to_owned()))
        .collect()
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn assert_authorised(requests: &[Request]) {
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

/// One `issue-field-values` entry of a single-select field.
fn select(id: u64, name: &str, option: &str) -> Value {
    json!({
        "issue_field_id": id,
        "issue_field_name": name,
        "single_select_option": { "id": 900, "name": option },
    })
}

/// One `issue-field-values` entry of a text field.
fn text(id: u64, name: &str, value: &str) -> Value {
    json!({ "issue_field_id": id, "issue_field_name": name, "value": value })
}

/// An issue with these label names, its node id and status.
fn issue(labels: &[&str], status: Option<&str>) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({
        "number": 7,
        "node_id": "I_kwDOAcme7",
        "labels": labels,
        "status": status.map(|name| json!({ "name": name })),
    })
    .to_string()
}

/// The repository's issue statuses.
fn statuses() -> String {
    json!({ "data": { "node": { "repository": { "planningStatuses": { "nodes": [
        { "id": "IS_todo", "name": "Todo" },
        { "id": "IS_progress", "name": "In progress" },
        { "id": "IS_review", "name": "In review" },
        { "id": "IS_done", "name": "Done" },
    ] } } } } })
    .to_string()
}

const STATUS_SET: &str = r#"{"data": {"setIssueStatus": {"clientMutationId": null}}}"#;

/// Scripts the status sync: the issue at `before`, the statuses, the mutation, and the issue
/// read back at `after`.
fn script_status(responder: &Responder, before: Option<&str>, after: &str) {
    responder.reply(200, issue(&[], before));
    responder.reply(200, statuses());
    responder.reply(200, STATUS_SET);
    responder.reply(200, issue(&[], Some(after)));
}

/// The requests of a status sync.
const STATUS_REQUESTS: [(&str, &str); 4] = [
    ("GET", ISSUE_PATH),
    ("POST", GRAPHQL_PATH),
    ("POST", GRAPHQL_PATH),
    ("GET", ISSUE_PATH),
];

fn with_status(pairs: &[(&'static str, &'static str)]) -> Vec<(String, String)> {
    let mut all = pairs.to_vec();
    all.extend(STATUS_REQUESTS);
    expect(&all)
}

/// The field-mode write of `implementing` with id 11 from the issue's own entry, and its status.
async fn state_in_field_mode(fixture: &Fixture, responder: &Responder) -> Ran {
    responder.reply(
        200,
        json!([
            select(11, "msw-state", "queued"),
            text(21, "msw-short-title", "")
        ])
        .to_string(),
    );
    responder.reply(
        200,
        json!([select(11, "msw-state", "implementing")]).to_string(),
    );
    script_status(responder, Some("Todo"), "In progress");
    fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await
}

/// The labels-mode write of `implementing` over `msw-state:queued`, and its status.
async fn state_in_labels_mode(fixture: &Fixture, responder: &Responder) -> Ran {
    responder.reply(200, issue(&["bug", "msw-state:queued", "mintswarm"], None));
    responder.reply(200, "[]");
    responder.reply(200, "[]");
    script_status(responder, Some("Todo"), "In progress");
    fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await
}

#[tokio::test]
async fn state_is_written_to_the_field_in_field_mode() {
    // The id from the issue's own entry.
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    let ran = state_in_field_mode(&fixture, &responder).await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: implementing\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        with_status(&[("GET", VALUES_PATH), ("POST", VALUES_PATH)])
    );
    assert_eq!(
        body(&requests[1]),
        json!({ "issue_field_values": [{ "field_id": 11, "value": "implementing" }] })
    );
    assert_authorised(&requests);

    // The id from the cache, keyed by the owner in another case.
    let fixture = Fixture::new(FIELDS);
    fixture.cache_ids(json!({ "msw-state": 12 }));
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(
        200,
        json!([select(12, "msw-state", "implementing")]).to_string(),
    );
    script_status(&responder, None, "In progress");
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: implementing\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        with_status(&[("GET", VALUES_PATH), ("POST", VALUES_PATH)])
    );
    assert_eq!(body(&requests[1])["issue_field_values"][0]["field_id"], 12);

    // The id from the organisation, with no cache.
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(
        200,
        json!([{ "id": 5, "name": "Effort" }, { "id": 13, "name": "msw-state" }]).to_string(),
    );
    responder.reply(
        200,
        json!([select(13, "msw-state", "implementing")]).to_string(),
    );
    script_status(&responder, None, "In progress");
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: implementing\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        with_status(&[
            ("GET", VALUES_PATH),
            ("GET", ORG_PATH),
            ("POST", VALUES_PATH)
        ])
    );
    assert_eq!(body(&requests[2])["issue_field_values"][0]["field_id"], 13);
}

#[tokio::test]
async fn state_is_written_as_the_one_label_in_labels_mode() {
    let fixture = Fixture::new(LABELS);
    let responder = Responder::start().await;
    let ran = state_in_labels_mode(&fixture, &responder).await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: implementing\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        with_status(&[
            ("GET", ISSUE_PATH),
            ("POST", LABELS_PATH),
            (
                "DELETE",
                "/repos/acme/widgets/issues/7/labels/msw-state%3Aqueued"
            ),
        ])
    );
    assert_eq!(
        body(&requests[1]),
        json!({ "labels": ["msw-state:implementing"] })
    );
    assert_authorised(&requests);
}

#[tokio::test]
async fn the_base_config_chooses_the_mode_not_the_worktree() {
    let fixture = Fixture::new(LABELS);
    let labels_base = fixture.base.clone();
    // A later commit and the worktree both say field mode; the base still says labels.
    fixture.commit_config(&config(FIELDS));
    let responder = Responder::start().await;
    responder.reply(200, issue(&["msw-state:queued"], None));
    responder.reply(200, "[]");
    responder.reply(200, "[]");
    script_status(&responder, Some("Todo"), "In progress");
    let ran = fixture
        .run_at(
            &responder.base,
            &["state", "set", "implementing"],
            &labels_base,
            true,
        )
        .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests[..2]),
        expect(&[("GET", ISSUE_PATH), ("POST", LABELS_PATH)])
    );

    // And the other way round: field mode at the base, labels in the worktree.
    let fixture = Fixture::new(FIELDS);
    fixture.write(".mintswarm/config.yaml", &config(LABELS));
    let responder = Responder::start().await;
    let ran = state_in_field_mode(&fixture, &responder).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(responder.requests()[1].path, VALUES_PATH);
}

#[tokio::test]
async fn a_current_value_sends_no_field_write() {
    // Field mode: the status is still set and read back.
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(
        200,
        json!([select(11, "msw-state", "implementing")]).to_string(),
    );
    script_status(&responder, Some("In review"), "In progress");
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: unchanged\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        with_status(&[("GET", VALUES_PATH)])
    );
    assert_eq!(body(&requests[3])["variables"]["status"], "IS_progress");

    // Labels mode, matched in any case, with the mapped status already set: nothing is written.
    let fixture = Fixture::new(LABELS);
    let responder = Responder::start().await;
    responder.reply(200, issue(&["bug", "MSW-State:Implementing"], None));
    responder.reply(200, issue(&[], Some("In progress")));
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: unchanged\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[("GET", ISSUE_PATH), ("GET", ISSUE_PATH)])
    );
}

#[tokio::test]
async fn a_rejected_write_resolves_again_once() {
    // A stale cached id: the write is rejected, the organisation gives another, and the retry
    // lands.
    let fixture = Fixture::new(FIELDS);
    fixture.cache_ids(json!({ "msw-state": 11 }));
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(422, r#"{"message": "Validation Failed"}"#);
    responder.reply(200, "[]");
    responder.reply(200, json!([{ "id": 14, "name": "msw-state" }]).to_string());
    responder.reply(
        200,
        json!([select(14, "msw-state", "implementing")]).to_string(),
    );
    script_status(&responder, None, "In progress");
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: implementing\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        with_status(&[
            ("GET", VALUES_PATH),
            ("POST", VALUES_PATH),
            ("GET", VALUES_PATH),
            ("GET", ORG_PATH),
            ("POST", VALUES_PATH),
        ])
    );
    assert_eq!(body(&requests[1])["issue_field_values"][0]["field_id"], 11);
    assert_eq!(body(&requests[4])["issue_field_values"][0]["field_id"], 14);
}

#[tokio::test]
async fn no_id_exits_1_naming_fields_resolve() {
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stdout.is_empty());
    assert!(
        ran.stderr.starts_with("field: no field id"),
        "{}",
        ran.stderr
    );
    assert!(ran.stderr.contains("fields resolve"), "{}", ran.stderr);
    assert_eq!(ran.stderr.lines().count(), 1);
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[("GET", VALUES_PATH), ("GET", ORG_PATH)])
    );
}

#[tokio::test]
async fn a_rejected_write_with_no_other_id_exits_1_naming_both_causes() {
    let fixture = Fixture::new(FIELDS);
    fixture.cache_ids(json!({ "msw-state": 11 }));
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(422, r#"{"message": "Validation Failed"}"#);
    responder.reply(200, "[]");
    responder.reply(200, json!([{ "id": 11, "name": "msw-state" }]).to_string());
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stdout.is_empty());
    assert!(
        ran.stderr.starts_with("field: GitHub rejected the write"),
        "{}",
        ran.stderr
    );
    assert!(ran.stderr.contains("no other field id"), "{}", ran.stderr);
    assert!(ran.stderr.contains("organisation admin"), "{}", ran.stderr);
    assert!(ran.stderr.contains("fields resolve"), "{}", ran.stderr);
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[
            ("GET", VALUES_PATH),
            ("POST", VALUES_PATH),
            ("GET", VALUES_PATH),
            ("GET", ORG_PATH),
        ])
    );
}

#[tokio::test]
async fn a_short_title_that_appears_before_the_retry_is_not_written() {
    let fixture = Fixture::new(FIELDS);
    fixture.cache_ids(json!({ "msw-short-title": 21 }));
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(422, r#"{"message": "Validation Failed"}"#);
    responder.reply(
        200,
        json!([text(22, "msw-short-title", "Board service")]).to_string(),
    );
    let ran = fixture
        .run(&responder.base, &["short-title", "set", "Tool field"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "short-title: already set\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[
            ("GET", VALUES_PATH),
            ("POST", VALUES_PATH),
            ("GET", VALUES_PATH)
        ])
    );
}

/// Runs `args` with no reply scripted and checks it exits 2 having sent nothing.
async fn refused(fixture: &Fixture, args: &[&str]) {
    let responder = Responder::start().await;
    let ran = fixture.run(&responder.base, args, true).await;
    assert_eq!(ran.code, 2, "{args:?}: {ran:?}");
    assert!(ran.stdout.is_empty(), "{args:?}");
    assert!(
        ran.stderr.starts_with("field: "),
        "{args:?}: {}",
        ran.stderr
    );
    assert!(responder.requests().is_empty(), "{args:?}");
}

#[tokio::test]
async fn a_value_outside_the_options_exits_2_and_sends_nothing() {
    for modes in [FIELDS, LABELS] {
        let fixture = Fixture::new(modes);
        for value in ["bogus", "Implementing", "in progress", ""] {
            refused(&fixture, &["state", "set", value]).await;
        }
    }
}

#[tokio::test]
async fn a_field_name_without_a_role_exits_2_and_sends_nothing() {
    let fixture = Fixture::new(FIELDS);
    for name in ["colour", "State", "short_title"] {
        refused(&fixture, &[name, "set", "queued"]).await;
    }
}

#[tokio::test]
async fn a_role_the_tool_does_not_write_exits_2_and_sends_nothing() {
    let fixture = Fixture::new(FIELDS);
    refused(&fixture, &["size", "set", "M"]).await;
    refused(&fixture, &["plan-verdict", "set", "safe"]).await;
}

#[tokio::test]
async fn a_malformed_short_title_exits_2_and_sends_nothing() {
    let fixture = Fixture::new(FIELDS);
    for value in [
        "Tool",
        "Tool  field",
        "Tool field!",
        "One two three four",
        "Tööl field",
    ] {
        refused(&fixture, &["short-title", "set", value]).await;
    }
}

#[tokio::test]
async fn bad_arguments_and_a_missing_block_exit_2_and_send_nothing() {
    let fixture = Fixture::new(FIELDS);
    refused(&fixture, &["state", "get", "queued"]).await;
    refused(&fixture, &["state", "set"]).await;
    let responder = Responder::start().await;
    let short = &fixture.base[..12];
    let ran = fixture
        .run_at(&responder.base, &["state", "set", "queued"], short, true)
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(responder.requests().is_empty());
    // A repository name GitHub refuses, refused before the token is read.
    for repo in ["ac me/widgets", "-x/widgets", "acme/wid gets"] {
        let ran = fixture
            .run_full(
                &responder.base,
                &["state", "set", "queued"],
                &fixture.base,
                repo,
                false,
            )
            .await;
        assert_eq!(ran.code, 2, "{repo}: {ran:?}");
        assert!(
            ran.stderr.starts_with("field: --repo"),
            "{repo}: {}",
            ran.stderr
        );
    }
    assert!(responder.requests().is_empty());

    let without = config(FIELDS).replace(
        "  short_title:\n    source: field\n    field: msw-short-title\n    label: \"msw-short-title:{option}\"\n",
        "",
    );
    let fixture = Fixture::with_config(&without);
    refused(&fixture, &["short-title", "set", "Tool field"]).await;
}

#[tokio::test]
async fn issue_status_mode_sets_the_status_the_option_names() {
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    let ran = state_in_field_mode(&fixture, &responder).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let requests = responder.requests();
    let query = body(&requests[3]);
    assert!(
        query["query"]
            .as_str()
            .unwrap()
            .contains("planningStatuses")
    );
    assert_eq!(query["variables"]["id"], "I_kwDOAcme7");
    let mutation = body(&requests[4]);
    assert!(
        mutation["query"]
            .as_str()
            .unwrap()
            .contains("setIssueStatus")
    );
    assert_eq!(
        mutation["variables"],
        json!({ "issue": "I_kwDOAcme7", "status": "IS_progress" })
    );
}

#[tokio::test]
async fn a_status_read_back_that_differs_exits_1() {
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(200, json!([select(11, "msw-state", "queued")]).to_string());
    responder.reply(
        200,
        json!([select(11, "msw-state", "implementing")]).to_string(),
    );
    script_status(&responder, Some("Todo"), "Todo");
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stdout.is_empty());
    assert!(ran.stderr.starts_with("field: "), "{}", ran.stderr);
    assert_eq!(responder.requests().len(), 6);
}

#[tokio::test]
async fn status_off_leaves_the_status_alone() {
    let fixture = Fixture::new(Modes {
        status: "off",
        ..FIELDS
    });
    let responder = Responder::start().await;
    responder.reply(200, json!([select(11, "msw-state", "queued")]).to_string());
    responder.reply(
        200,
        json!([select(11, "msw-state", "implementing")]).to_string(),
    );
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: implementing\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[("GET", VALUES_PATH), ("POST", VALUES_PATH)])
    );
}

#[tokio::test]
async fn an_option_without_status_leaves_it_alone() {
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(200, json!([select(11, "msw-state", "queued")]).to_string());
    responder.reply(200, json!([select(11, "msw-state", "none")]).to_string());
    let ran = fixture
        .run(&responder.base, &["state", "set", "none"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "state: none\n"),
        "{}",
        ran.stderr
    );
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[("GET", VALUES_PATH), ("POST", VALUES_PATH)])
    );
}

#[tokio::test]
async fn an_unknown_status_exits_1() {
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(200, json!([select(11, "msw-state", "queued")]).to_string());
    responder.reply(
        200,
        json!([select(11, "msw-state", "implementing")]).to_string(),
    );
    responder.reply(200, issue(&[], Some("Todo")));
    responder.reply(
        200,
        json!({ "data": { "node": { "repository": { "planningStatuses": { "nodes": [
            { "id": "IS_todo", "name": "Todo" },
        ] } } } } })
        .to_string(),
    );
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], true)
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stderr.starts_with("field: "), "{}", ran.stderr);
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[
            ("GET", VALUES_PATH),
            ("POST", VALUES_PATH),
            ("GET", ISSUE_PATH),
            ("POST", GRAPHQL_PATH),
        ])
    );
}

#[tokio::test]
async fn short_title_is_not_written_when_the_field_holds_text() {
    for held in ["Board service", "none"] {
        let fixture = Fixture::new(FIELDS);
        let responder = Responder::start().await;
        responder.reply(200, json!([text(21, "msw-short-title", held)]).to_string());
        let ran = fixture
            .run(&responder.base, &["short-title", "set", "Tool field"], true)
            .await;
        assert_eq!(
            (ran.code, ran.stdout.as_str()),
            (0, "short-title: already set\n"),
            "{held}: {}",
            ran.stderr
        );
        assert_eq!(
            methods_and_paths(&responder.requests()),
            expect(&[("GET", VALUES_PATH)])
        );
    }
}

#[tokio::test]
async fn short_title_is_not_written_when_a_label_matches() {
    for labels in [
        &["bug", "msw-short-title:Board service"][..],
        &["MSW-Short-Title:none"][..],
        &["msw-short-title:Board service", "msw-short-title:Other one"][..],
    ] {
        let fixture = Fixture::new(LABELS);
        let responder = Responder::start().await;
        responder.reply(200, issue(labels, None));
        let ran = fixture
            .run(&responder.base, &["short-title", "set", "Tool field"], true)
            .await;
        assert_eq!(
            (ran.code, ran.stdout.as_str()),
            (0, "short-title: already set\n"),
            "{labels:?}: {}",
            ran.stderr
        );
        assert_eq!(
            methods_and_paths(&responder.requests()),
            expect(&[("GET", ISSUE_PATH)])
        );
    }
}

#[tokio::test]
async fn a_failing_labels_read_exits_1() {
    let fixture = Fixture::new(LABELS);
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message": "Not Found"}"#);
    let ran = fixture
        .run(&responder.base, &["short-title", "set", "Tool field"], true)
        .await;
    assert_eq!(ran.code, 1, "{ran:?}");
    assert!(ran.stdout.is_empty());
    assert!(ran.stderr.starts_with("field: "), "{}", ran.stderr);
    assert_eq!(
        methods_and_paths(&responder.requests()),
        expect(&[("GET", ISSUE_PATH)])
    );
}

#[tokio::test]
async fn short_title_is_written_when_empty() {
    // Field mode: an empty text is no short title.
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    responder.reply(200, json!([text(21, "msw-short-title", "")]).to_string());
    responder.reply(
        200,
        json!([text(21, "msw-short-title", "Tool field")]).to_string(),
    );
    let ran = fixture
        .run(&responder.base, &["short-title", "set", "Tool field"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "short-title: Tool field\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        expect(&[("GET", VALUES_PATH), ("POST", VALUES_PATH)])
    );
    assert_eq!(
        body(&requests[1]),
        json!({ "issue_field_values": [{ "field_id": 21, "value": "Tool field" }] })
    );

    // Labels mode: other labels are left alone.
    let fixture = Fixture::new(LABELS);
    let responder = Responder::start().await;
    responder.reply(200, issue(&["bug", "msw-state:queued"], None));
    responder.reply(200, "[]");
    let ran = fixture
        .run(&responder.base, &["short-title", "set", "Tool field"], true)
        .await;
    assert_eq!(
        (ran.code, ran.stdout.as_str()),
        (0, "short-title: Tool field\n"),
        "{}",
        ran.stderr
    );
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests),
        expect(&[("GET", ISSUE_PATH), ("POST", LABELS_PATH)])
    );
    assert_eq!(
        body(&requests[1]),
        json!({ "labels": ["msw-short-title:Tool field"] })
    );
}

#[tokio::test]
async fn without_msw_token_the_tool_exits_2_before_any_request() {
    let fixture = Fixture::new(FIELDS);
    let responder = Responder::start().await;
    let ran = fixture
        .run(&responder.base, &["state", "set", "implementing"], false)
        .await;
    assert_eq!(ran.code, 2, "{ran:?}");
    assert!(ran.stderr.starts_with("field: "), "{}", ran.stderr);
    assert!(responder.requests().is_empty());

    // The built binary, with the variable removed from its environment.
    let output = Command::new(BIN)
        .args([
            "tool",
            "field",
            "state",
            "set",
            "implementing",
            "--issue",
            "7",
            "--base",
        ])
        .arg(&fixture.base)
        .args(["--repo", "acme/widgets"])
        .current_dir(fixture.dir())
        .env_remove("MSW_TOKEN")
        .env_remove("GIT_DIR")
        .env("MSW_FIELD_CACHE", fixture.cache())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .starts_with("field: ")
    );
}

#[tokio::test]
async fn no_dogfood_script_runs() {
    for modes in [FIELDS, LABELS] {
        let fixture = Fixture::new(modes);
        let marker = fixture.outside.path().join("ran");
        let script = format!("#!/bin/sh\ntouch '{}'\n", marker.display());
        for path in [
            ".mintswarm/dogfood/github/msw-state.py",
            ".mintswarm/dogfood/runner-at-base.sh",
        ] {
            fixture.write(path, &script);
            let full = fixture.dir().join(path);
            fs::set_permissions(&full, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fixture.git(&["add", ".mintswarm/dogfood"]);
        fixture.git(&["commit", "-q", "-m", "tripwires"]);
        let responder = Responder::start().await;
        let ran = if modes.state == "field" {
            state_in_field_mode(&fixture, &responder).await
        } else {
            state_in_labels_mode(&fixture, &responder).await
        };
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        assert!(!marker.exists(), "a dogfood script ran");
    }
}
