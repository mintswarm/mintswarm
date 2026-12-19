//! `mintswarm-runner tool artefact` and `tool pr open` against a scripted local GitHub, the fake
//! GitHub of the publish helper's cases (a) to (i):
//! each tool's `run` is called with an environment closure and the responder's address, so the
//! caller's `MSW_TOKEN` plays no part. `pr open` runs in a temporary repository whose config is
//! committed at `--config-commit`, and records `pr_opened` in a temporary `MINTSWARM_JOURNAL`.
//! Failures are checked by exit class and the stderr prefix, never by wording.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::PrAuthor;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes::{ARTIFACT_CREATED, ARTIFACT_UPDATED};
use mintswarm_rules::exit::{self, Outcome};
use mintswarm_rules::render::artefact::name;
use mintswarm_runner::journal;
use mintswarm_runner::tool::artefact::{self, PIPELINE_STATE};
use mintswarm_runner::tool::pr;
use serde_json::Value;
use tempfile::TempDir;

const TOKEN: &str = "ghs_tr4ckerWr1teT0ken";
const ARTIFACTS_PATH: &str = "/repos/acme/widgets/issues/7/artifacts";
const LIST_PATH: &str = "/repos/acme/widgets/issues/7/artifacts?per_page=100&page=1";
const ARTEFACT_URL: &str = "https://github.com/acme/widgets/issues/7/artifacts/1";
const PULLS_PATH: &str = "/repos/acme/widgets/pulls";
const LOOKUP_PATH: &str =
    "/repos/acme/widgets/pulls?state=open&head=acme%3Amintswarm%2F941-x&per_page=100&page=1";
const LABELS_PATH: &str = "/repos/acme/widgets/issues/42/labels";
const ISSUE_PATH: &str = "/repos/acme/widgets/issues/941";
const CREATED_PULL: &str =
    r#"{"number": 42, "html_url": "https://github.com/acme/widgets/pull/42", "state": "open"}"#;

/// What a tool run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// The tool a test runs.
#[derive(Clone, Copy)]
enum Tool {
    Artefact,
    Pr,
}

/// The setup file the item config is read through: `acme/widgets` on `master`, with both
/// locations at `.mintswarm`.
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

/// The config committed in the repository `pr open` runs in.
const CONFIG: &str = "tracker:
  kinds:
    implementation: { issue_type: Task }
  components:
    source: labels
    label: \"component:{name}\"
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

/// A repository with [`CONFIG`] committed, and a journal directory beside it.
struct Repo {
    dir: TempDir,
    journal: TempDir,
    commit: String,
}

impl Repo {
    fn new() -> Repo {
        let dir = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(dir.path())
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
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["-c", "init.defaultBranch=master", "init", "-q"]);
        std::fs::create_dir_all(dir.path().join(".mintswarm")).unwrap();
        std::fs::write(dir.path().join(".mintswarm/config.yaml"), CONFIG).unwrap();
        std::fs::create_dir_all(dir.path().join(".mintswarm/dogfood")).unwrap();
        std::fs::write(
            dir.path().join(".mintswarm/dogfood/project-setup.yaml"),
            SETUP,
        )
        .unwrap();
        git(&[
            "add",
            ".mintswarm/config.yaml",
            ".mintswarm/dogfood/project-setup.yaml",
        ]);
        git(&["commit", "-q", "-m", "config"]);
        let commit = git(&["rev-parse", "HEAD"]);
        Repo {
            dir,
            journal: TempDir::new().unwrap(),
            commit,
        }
    }

    /// The facts in the journal, in line order.
    fn facts(&self) -> Vec<Fact> {
        journal::read(self.journal.path())
            .unwrap()
            .flat_map(|day| day.unwrap().facts)
            .collect()
    }
}

/// Issue 941 as GitHub answers it: a Task with the runner component.
fn issue_941() -> String {
    serde_json::json!({
        "number": 941,
        "type": { "name": "Task" },
        "labels": [{ "name": "mintswarm" }, { "name": "component:runner" }],
        "created_at": "2026-12-01T08:00:00Z",
    })
    .to_string()
}

/// Runs `tool` with `args` on a blocking thread, so its own runtime does not nest in the test's,
/// with `token` and the repository's journal as the only environment, the repository as the
/// working directory and the responder's address as the API.
async fn run(tool: Tool, args: Vec<String>, token: Option<&str>, base: &str) -> Ran {
    let repo = Repo::new();
    run_in(&repo, tool, args, token, base).await
}

async fn run_in(
    repo: &Repo,
    tool: Tool,
    args: Vec<String>,
    token: Option<&str>,
    base: &str,
) -> Ran {
    run_with_journal(
        repo.dir.path(),
        repo.journal.path(),
        tool,
        args,
        token,
        base,
    )
    .await
}

async fn run_with_journal(
    cwd: &Path,
    journal: &Path,
    tool: Tool,
    args: Vec<String>,
    token: Option<&str>,
    base: &str,
) -> Ran {
    let token = token.map(OsString::from);
    let base = base.to_owned();
    let cwd: PathBuf = cwd.to_owned();
    let journal = journal.as_os_str().to_owned();
    tokio::task::spawn_blocking(move || {
        let argv: Vec<OsString> = args.into_iter().map(OsString::from).collect();
        let env = |name: &str| match name {
            "MSW_TOKEN" => token.clone(),
            "MINTSWARM_JOURNAL" => Some(journal.clone()),
            _ => None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome: Outcome = match tool {
            Tool::Artefact => artefact::run(&argv, &env, &base, &mut out, &mut err),
            Tool::Pr => pr::run(&argv, &cwd, &env, &base, &mut out, &mut err),
        };
        Ran {
            code: exit::code(&outcome),
            stdout: String::from_utf8(out).unwrap(),
            stderr: String::from_utf8(err).unwrap(),
        }
    })
    .await
    .unwrap()
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// `pr open` from `mintswarm/941-x` into `master` with `body`, for issue 941 with the config at
/// `commit`, plus `extra`.
fn open_args_at(body: &Path, commit: &str, extra: &[&str]) -> Vec<String> {
    let mut args = open_args(body, &["--issue", "941", "--config-commit", commit]);
    args.extend(strings(extra));
    args
}

/// `pr open` from `mintswarm/941-x` into `master` with `body`, plus `extra`, without the issue.
fn open_args(body: &Path, extra: &[&str]) -> Vec<String> {
    let mut args = strings(&[
        "open",
        "--repo",
        "acme/widgets",
        "--head",
        "mintswarm/941-x",
        "--base",
        "master",
        "--title",
        "feat(runner): x",
        "--body-file",
        body.to_str().unwrap(),
    ]);
    args.extend(strings(extra));
    args
}

/// The issue's artefact list, holding the artefacts named in `names`, numbered from 1.
fn artefacts(names: &[&str]) -> String {
    let listed: Vec<Value> = names
        .iter()
        .zip(1u64..)
        .map(|(name, number)| {
            serde_json::json!({
                "id": 154_963 + number,
                "number": number,
                "name": name,
                "body": "# Scratch artefact",
                "html_url": format!("https://github.com/acme/widgets/issues/7/artifacts/{number}"),
            })
        })
        .collect();
    Value::from(listed).to_string()
}

/// A listing of the head's one open pull request, number 42.
fn open_pull() -> String {
    serde_json::json!([{
        "number": 42,
        "state": "open",
        "draft": true,
        "head": { "ref": "mintswarm/941-x", "sha": "0123456789abcdef0123456789abcdef01234567" },
        "base": { "ref": "master" },
        "updated_at": "2026-12-01T09:00:00Z",
        "closed_at": null,
        "merged_at": null,
    }])
    .to_string()
}

fn methods(requests: &[Request]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request.method.as_str())
        .collect()
}

fn paths(requests: &[Request]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request.path.as_str())
        .collect()
}

fn json(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

/// Every request carries the token in its `authorization` header.
fn assert_authorised(requests: &[Request]) {
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

/// A temporary file holding `text`, in a directory that lives as long as the returned guard.
fn file(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("body.md");
    std::fs::write(&path, text).unwrap();
    (dir, path)
}

/// A saved plan document and its result record in a directory of their own, the record's sha256
/// the document's.
fn saved_plan(document: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("plan.md"), document).unwrap();
    let record = serde_json::json!({
        "status": "complete",
        "artefact": "plan",
        "round": 1,
        "outputs": [{ "kind": "plan", "path": "plan.md", "sha256": sha256_hex(document.as_bytes()) }],
        "questions": [],
        "reason": "",
        "commit": null,
        "pr_title": null,
    });
    let path = dir.path().join("plan.result.json");
    std::fs::write(&path, record.to_string()).unwrap();
    (dir, path)
}

/// `artefact publish --result` of `record` on issue 7.
fn result_args(record: &Path) -> Vec<String> {
    strings(&[
        "publish",
        "--repo",
        "acme/widgets",
        "--issue",
        "7",
        "--result",
        record.to_str().unwrap(),
    ])
}

/// `artefact publish --kind KIND --file PATH` on issue 7.
fn kind_args(kind: &str, file: &Path) -> Vec<String> {
    strings(&[
        "publish",
        "--repo",
        "acme/widgets",
        "--issue",
        "7",
        "--kind",
        kind,
        "--file",
        file.to_str().unwrap(),
    ])
}

/// The rendered name of a `kind` artefact on issue 7 at `round`.
fn rendered(kind: ArtefactKind, round: u32) -> String {
    name(kind, &IssueNumber(7), round)
}

/// GitHub's answer to reading the artefact `name` holding `body`.
fn read_reply(name: &str, body: &str) -> String {
    serde_json::json!({ "artifact": { "name": name, "body": body } }).to_string()
}

/// The path that reads artefact `number` on issue 7.
fn read_path(number: u64) -> String {
    format!("{ARTIFACTS_PATH}/{number}")
}

/// The binding line of artefact `number` with `kind` and the sha256 of `bound`.
fn binding(kind: &str, bound: &str, number: u64) -> String {
    format!(
        "{kind} {} {number} https://github.com/acme/widgets/issues/7/artifacts/{number}\n",
        sha256_hex(bound.as_bytes())
    )
}

const PLAN: &str = "---\nartefact: plan\n---\n# Plan: x\n\nThe steps.\n";

/// Scripts a create on an issue whose artefacts before it are `before`, none of them holding the
/// body: the list, a read of each `taken` number, the create, the list with `created` added and
/// the read-back holding `read_back`.
fn script_create(
    responder: &Responder,
    before: &[&str],
    taken: &[(&str, &str)],
    created: &str,
    read_back: &str,
) {
    responder.reply(200, artefacts(before));
    for (name, body) in taken {
        responder.reply(200, read_reply(name, body));
    }
    responder.reply(201, ARTIFACT_CREATED);
    let after: Vec<&str> = before.iter().copied().chain([created]).collect();
    responder.reply(200, artefacts(&after));
    responder.reply(200, read_reply(created, read_back));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_saved_output_is_published_under_its_rendered_name_with_its_exact_bytes() {
    // (a): the POST carries the rendered name and the .md's bytes; stdout is the binding line
    let (_dir, record) = saved_plan(PLAN);
    let r1 = rendered(ArtefactKind::Plan, 1);
    let responder = Responder::start().await;
    script_create(&responder, &[], &[], &r1, PLAN);
    let ran = run(
        Tool::Artefact,
        result_args(&record),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, binding("plan", PLAN, 1));
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "POST", "GET", "GET"]);
    assert_eq!(
        paths(&requests),
        [LIST_PATH, ARTIFACTS_PATH, LIST_PATH, read_path(1).as_str()]
    );
    assert_eq!(
        json(&requests[1]),
        serde_json::json!({ "name": r1, "body": PLAN })
    );
    assert_authorised(&requests);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_output_of_the_kind_takes_the_next_round() {
    // (b): r1 holds other bytes, so the plan goes to r2
    let (_dir, record) = saved_plan(PLAN);
    let (r1, r2) = (
        rendered(ArtefactKind::Plan, 1),
        rendered(ArtefactKind::Plan, 2),
    );
    let responder = Responder::start().await;
    script_create(&responder, &[&r1], &[(&r1, "# Plan: earlier\n")], &r2, PLAN);
    let ran = run(
        Tool::Artefact,
        result_args(&record),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, binding("plan", PLAN, 2));
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [
            LIST_PATH,
            read_path(1).as_str(),
            ARTIFACTS_PATH,
            LIST_PATH,
            read_path(2).as_str()
        ]
    );
    assert_eq!(json(&requests[2])["name"], r2);
}

#[tokio::test(flavor = "multi_thread")]
async fn identical_bytes_are_never_published_twice() {
    // (c): r1 already holds the bytes, with CRLF line endings: no POST, r1's binding
    let (_dir, record) = saved_plan(PLAN);
    let r1 = rendered(ArtefactKind::Plan, 1);
    let responder = Responder::start().await;
    responder.reply(200, artefacts(&[&r1]));
    responder.reply(200, read_reply(&r1, &PLAN.replace('\n', "\r\n")));
    let ran = run(
        Tool::Artefact,
        result_args(&record),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, binding("plan", PLAN, 1));
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "GET"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_back_differing_only_in_line_endings_or_the_final_newline_binds() {
    // (d)
    for read_back in [
        PLAN.replace('\n', "\r\n"),
        PLAN.trim_end_matches('\n').to_owned(),
    ] {
        let (_dir, record) = saved_plan(PLAN);
        let r1 = rendered(ArtefactKind::Plan, 1);
        let responder = Responder::start().await;
        script_create(&responder, &[], &[], &r1, &read_back);
        let ran = run(
            Tool::Artefact,
            result_args(&record),
            Some(TOKEN),
            &responder.base,
        )
        .await;
        assert_eq!(ran.code, 0, "{read_back:?}: {}", ran.stderr);
        assert_eq!(ran.stdout, binding("plan", PLAN, 1));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_back_with_other_text_exits_1_without_a_binding() {
    // (e)
    let (_dir, record) = saved_plan(PLAN);
    let r1 = rendered(ArtefactKind::Plan, 1);
    let responder = Responder::start().await;
    script_create(&responder, &[], &[], &r1, "# Plan: x\n\nOther steps.\n");
    let ran = run(
        Tool::Artefact,
        result_args(&record),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 1, "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    assert!(ran.stderr.starts_with("artefact: "), "{}", ran.stderr);
    assert_eq!(ran.stderr.lines().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_explicit_kind_sends_the_canonical_form() {
    // (f)
    let (_dir, path) = file("{\"verdict\": \"approve\"}\r\n\r\n");
    let canonical = "{\"verdict\": \"approve\"}\n";
    let r1 = rendered(ArtefactKind::Decision, 1);
    let responder = Responder::start().await;
    script_create(&responder, &[], &[], &r1, canonical);
    let ran = run(
        Tool::Artefact,
        kind_args("decision", &path),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, binding("decision", canonical, 1));
    let requests = responder.requests();
    assert_eq!(
        json(&requests[1]),
        serde_json::json!({ "name": r1, "body": canonical })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn state_creates_then_updates_in_place() {
    // (g)
    let (_dir, path) = file("# Pipeline state\n\nVersion 1.");
    let args = strings(&[
        "state",
        "--repo",
        "acme/widgets",
        "--issue",
        "7",
        "--file",
        path.to_str().unwrap(),
    ]);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, ARTIFACT_CREATED);
    responder.reply(200, artefacts(&[PIPELINE_STATE]));
    let ran = run(Tool::Artefact, args.clone(), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("{ARTEFACT_URL}\n"));
    let created = responder.requests();
    assert_eq!(methods(&created), ["GET", "POST", "GET"]);
    assert_eq!(paths(&created), [LIST_PATH, ARTIFACTS_PATH, LIST_PATH]);
    assert_eq!(
        json(&created[1]),
        serde_json::json!({ "name": PIPELINE_STATE, "body": "# Pipeline state\n\nVersion 1." })
    );
    assert_authorised(&created);

    std::fs::write(&path, "# Pipeline state\n\nVersion 2.").unwrap();
    responder.reply(200, artefacts(&[PIPELINE_STATE]));
    responder.reply(200, ARTIFACT_UPDATED);
    responder.reply(200, artefacts(&[PIPELINE_STATE]));
    let ran = run(Tool::Artefact, args, Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, format!("{ARTEFACT_URL}\n"));
    let updated = &responder.requests()[created.len()..];
    assert_eq!(methods(updated), ["GET", "PATCH", "GET"]);
    assert_eq!(updated[1].path, format!("{ARTIFACTS_PATH}/1"));
    assert_eq!(
        json(&updated[1]),
        serde_json::json!({ "body": "# Pipeline state\n\nVersion 2." })
    );
    assert_authorised(updated);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_past_a_gap_holding_the_bytes_is_reused() {
    // (h): r1 is free, r2 holds the bytes: r2 is reused with no POST
    let (_dir, record) = saved_plan(PLAN);
    let r2 = rendered(ArtefactKind::Plan, 2);
    let responder = Responder::start().await;
    responder.reply(200, artefacts(&[PIPELINE_STATE, &r2]));
    responder.reply(200, read_reply(&r2, PLAN));
    let ran = run(
        Tool::Artefact,
        result_args(&record),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, binding("plan", PLAN, 2));
    assert_eq!(
        paths(&responder.requests()),
        [LIST_PATH, read_path(2).as_str()]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_artefacts_under_one_candidate_name_write_nothing() {
    // (i)
    let (_dir, record) = saved_plan(PLAN);
    let r1 = rendered(ArtefactKind::Plan, 1);
    let responder = Responder::start().await;
    responder.reply(200, artefacts(&[&r1, &r1]));
    let ran = run(
        Tool::Artefact,
        result_args(&record),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    assert!(ran.stderr.starts_with("artefact: "), "{}", ran.stderr);
    assert_eq!(methods(&responder.requests()), ["GET"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_open_opens_a_draft_with_labels_once() {
    let (_dir, body) = file("The body.");
    let repo = Repo::new();
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, CREATED_PULL);
    responder.reply(200, r#"[{"name":"mintswarm"},{"name":"component:runner"}]"#);
    responder.reply(200, issue_941());
    // A space after the comma is trimmed, so the second name is the component label itself.
    let args = open_args_at(
        &body,
        &repo.commit,
        &["--labels", "mintswarm, component:runner"],
    );
    let ran = run_in(&repo, Tool::Pr, args.clone(), Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "42\n");
    let first = responder.requests();
    assert_eq!(methods(&first), ["GET", "POST", "POST", "GET"]);
    assert_eq!(
        paths(&first),
        [LOOKUP_PATH, PULLS_PATH, LABELS_PATH, ISSUE_PATH]
    );
    let sent = json(&first[1]);
    assert_eq!(sent["draft"], true);
    assert_eq!(sent["head"], "mintswarm/941-x");
    assert_eq!(sent["base"], "master");
    assert_eq!(sent["title"], "feat(runner): x");
    assert_eq!(sent["body"], "The body.");
    assert_eq!(
        json(&first[2]),
        serde_json::json!({ "labels": ["mintswarm", "component:runner"] })
    );
    assert_authorised(&first);

    responder.reply(200, open_pull());
    responder.reply(200, r#"[{"name":"mintswarm"},{"name":"component:runner"}]"#);
    responder.reply(200, issue_941());
    let ran = run_in(&repo, Tool::Pr, args, Some(TOKEN), &responder.base).await;
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert_eq!(ran.stdout, "42\n");
    let second = &responder.requests()[first.len()..];
    assert_eq!(paths(second), [LOOKUP_PATH, LABELS_PATH, ISSUE_PATH]);
    assert!(
        second
            .iter()
            .all(|request| !(request.method == "POST" && request.path == PULLS_PATH))
    );

    // Each run recorded pr_opened; the found PR derives the same fact id.
    let facts = repo.facts();
    assert_eq!(facts.len(), 2);
    for fact in &facts {
        let Fact::PrOpened(log) = fact else {
            panic!("not pr_opened: {fact:?}");
        };
        assert_eq!(log.attributes.pr.number, 42);
        assert_eq!(log.attributes.pr.authored_by, PrAuthor::Factory);
        assert_eq!(log.item.key().to_string(), "github.com/acme/widgets#941");
        assert_eq!(log.item.components(), ["runner"]);
    }
    assert_eq!(facts[0].fact_id(), facts[1].fact_id());
}

#[tokio::test(flavor = "multi_thread")]
async fn pr_open_exits_2_when_the_fact_is_not_recorded() {
    let (dir, body) = file("The body.");
    let repo = Repo::new();
    let not_a_directory = dir.path().join("journal-file");
    std::fs::write(&not_a_directory, "").unwrap();
    let responder = Responder::start().await;
    responder.reply(200, open_pull());
    responder.reply(200, issue_941());
    let ran = run_with_journal(
        repo.dir.path(),
        &not_a_directory,
        Tool::Pr,
        open_args_at(&body, &repo.commit, &[]),
        Some(TOKEN),
        &responder.base,
    )
    .await;
    assert_eq!(ran.code, 2, "{}", ran.stderr);
    assert!(ran.stderr.starts_with("pr: "), "{}", ran.stderr);
    assert!(ran.stdout.is_empty());
    assert_eq!(paths(&responder.requests()), [LOOKUP_PATH, ISSUE_PATH]);
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_token_neither_tool_sends_a_request() {
    let (_dir, path) = file("Text.");
    let repo = Repo::new();
    let responder = Responder::start().await;
    for token in [None, Some("")] {
        for (tool, args, prefix) in [
            (Tool::Artefact, kind_args("plan", &path), "artefact: "),
            (
                Tool::Pr,
                open_args_at(&path, &repo.commit, &["--labels", "mintswarm"]),
                "pr: ",
            ),
        ] {
            let ran = run_in(&repo, tool, args, token, &responder.base).await;
            assert_eq!(ran.code, 2, "{token:?}");
            assert!(ran.stderr.starts_with(prefix), "{}", ran.stderr);
            assert!(ran.stderr.contains("MSW_TOKEN"), "{}", ran.stderr);
            assert!(ran.stdout.is_empty());
        }
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_errors_send_no_request() {
    let (_dir, path) = file("Text.");
    let repo = Repo::new();
    let commit = repo.commit.as_str();
    let responder = Responder::start().await;
    let missing = path.with_file_name("missing.md");
    let cases: Vec<(Tool, Vec<String>)> = vec![
        (
            Tool::Artefact,
            strings(&["publish", "--repo", "acme/widgets"]),
        ),
        (Tool::Artefact, strings(&["show"])),
        (Tool::Artefact, kind_args("nonsense", &path)),
        (Tool::Artefact, kind_args("plan", &missing)),
        (Tool::Artefact, result_args(&path)),
        (
            Tool::Artefact,
            result_args(&missing.with_file_name("missing.result.json")),
        ),
        (Tool::Pr, strings(&["open", "--repo", "acme/widgets"])),
        (Tool::Pr, strings(&[])),
        (
            Tool::Pr,
            open_args_at(&path, commit, &["--labels", "mintswarm,"]),
        ),
        (
            Tool::Pr,
            open_args_at(&path, commit, &["--labels", "mintswarm, ,x"]),
        ),
        (Tool::Pr, open_args_at(&missing, commit, &[])),
        // Without the issue, with an issue that is no number, and with a commit that is not one.
        (Tool::Pr, open_args(&path, &["--config-commit", commit])),
        (Tool::Pr, open_args(&path, &["--issue", "941"])),
        (
            Tool::Pr,
            open_args(&path, &["--issue", "x", "--config-commit", commit]),
        ),
        (
            Tool::Pr,
            open_args(
                &path,
                &["--issue", "941", "--config-commit", &"0".repeat(40)],
            ),
        ),
        (
            Tool::Pr,
            strings(&[
                "open",
                "--repo",
                "acme/widgets",
                "--head",
                "master",
                "--base",
                "master",
                "--title",
                "t",
                "--body-file",
                path.to_str().unwrap(),
                "--issue",
                "941",
                "--config-commit",
                commit,
            ]),
        ),
    ];
    for (tool, args) in cases {
        let ran = run_in(&repo, tool, args.clone(), Some(TOKEN), &responder.base).await;
        assert_eq!(ran.code, 2, "{args:?}");
        assert!(ran.stdout.is_empty(), "{args:?}");
        let prefix = match tool {
            Tool::Artefact => "artefact: ",
            Tool::Pr => "pr: ",
        };
        assert!(ran.stderr.starts_with(prefix), "{args:?}: {}", ran.stderr);
    }
    assert!(responder.requests().is_empty());
}
