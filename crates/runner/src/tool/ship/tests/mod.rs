//! `tool ship`, called in-process through `run_with` on the composites' shared fixture: a job
//! checkout, a bare `file://` remote standing for GitHub, a bee config and `HOME` of their own,
//! gate slots and kept rounds in directories of their own, and the scripted responder standing for
//! the API. Failures are checked by exit class, ship's own wording, the remote's refs and the
//! requests sent, never by git's text.

use std::ffi::OsString;

use mintswarm_config::SETUP_FILE;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::writes::{ARTIFACT_CREATED, ARTIFACT_UPDATED, REFUSED};
use mintswarm_rules::render::artefact::name;
use serde_json::{Value, json};

use super::{closing_line, pipeline_state, run_with, steps};
use crate::tool::artefact::PIPELINE_STATE;
use crate::tool::composite::tests::{
    ADA, BOT, BRANCH, HANDOFF, Job, NOW, REVIEW, Ran, TITLE, artefacts, assert_exit, body, config,
    issue, methods_and_paths, refused_setup, transcript,
};

const LOOKUP_PATH: &str =
    "/repos/acme/widgets/pulls?state=open&head=acme%3Amintswarm%2F1-job&per_page=100&page=1";
const PULLS_PATH: &str = "/repos/acme/widgets/pulls";
const LIST_PATH: &str = "/repos/acme/widgets/issues/1/artifacts?per_page=100&page=1";
const ARTIFACTS_PATH: &str = "/repos/acme/widgets/issues/1/artifacts";
const STATE_PATH: &str = "/repos/acme/widgets/issues/1/artifacts/1";
const HANDOFF_PATH: &str = "/repos/acme/widgets/issues/1/artifacts/2";
const ISSUE_PATH: &str = "/repos/acme/widgets/issues/1";
const LABELS_PATH: &str = "/repos/acme/widgets/issues/1/labels";
const CREATED_PULL: &str =
    r#"{"number": 42, "html_url": "https://github.com/acme/widgets/pull/42", "state": "open"}"#;

/// The Pipeline state before ship.
const STATE: &str = "# Pipeline state\n\n**Status:** Implementing; the implement stage runs.\n\n| Date | Event |\n| --- | --- |\n| 2026-12-01 | Plan approved |\n";

/// The steps the issue documents, in order.
const DOCUMENTED: [&str; 14] = [
    "worktree",
    "commit",
    "fetch",
    "vcs-json",
    "handoff",
    "base-config",
    "gates",
    "keep-gates",
    "push",
    "pr",
    "handoff-artefact",
    "review-inputs",
    "pipeline-state",
    "state",
];

impl Job {
    /// The command line, with `extra` after it.
    fn argv(&self, extra: &[&str]) -> Vec<OsString> {
        let body = self.path(".mintswarm/job/saved/body.md");
        let handoff = self.path(".mintswarm/job/saved/handoff.md");
        let mut args: Vec<OsString> = [
            "--repo",
            "acme/widgets",
            "--issue",
            "1",
            "--branch",
            BRANCH,
            "--work-branch",
            "master",
            "--title",
            TITLE,
        ]
        .iter()
        .map(OsString::from)
        .collect();
        args.extend([
            "--body-file".into(),
            body.into(),
            "--handoff".into(),
            handoff.into(),
        ]);
        args.extend(extra.iter().map(OsString::from));
        args
    }

    /// Runs ship in the checkout with `extra`, against the API at `api`.
    pub(crate) async fn ship(&self, api: &str, extra: &[String]) -> Ran {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let argv = self.argv(&extra);
        self.run_tool(api, run_with, argv).await
    }
}

/// A listing of the branch's one open pull request, number 42.
fn open_pull() -> String {
    json!([{
        "number": 42,
        "state": "open",
        "draft": true,
        "head": { "ref": BRANCH, "sha": "0123456789abcdef0123456789abcdef01234567" },
        "base": { "ref": "master" },
        "updated_at": "2026-12-01T09:00:00Z",
        "closed_at": null,
        "merged_at": null,
    }])
    .to_string()
}

/// The handoff artefact's rendered name on issue 1, round 1.
pub(crate) fn handoff_name() -> String {
    name(ArtefactKind::Handoff, &IssueNumber(1), 1)
}

/// GitHub's answer to reading the artefact `name` holding `body`.
pub(crate) fn read_reply(name: &str, body: &str) -> String {
    json!({ "artifact": { "name": name, "body": body } }).to_string()
}

/// Scripts the replies of a run from the `pr` step to the end, the PR opened when `opened`.
pub(crate) fn script_from_pr(responder: &Responder, opened: bool) {
    let handoff = handoff_name();
    let both = artefacts(&[PIPELINE_STATE, &handoff]);
    if opened {
        responder.reply(200, "[]");
        responder.reply(201, CREATED_PULL);
    } else {
        responder.reply(200, open_pull());
    }
    // the issue read for pr_opened
    responder.reply(200, issue(&["mintswarm"]));
    // handoff-artefact: the list, the create, the list again and the read-back
    responder.reply(200, artefacts(&[PIPELINE_STATE]));
    responder.reply(201, ARTIFACT_CREATED);
    responder.reply(200, both.clone());
    responder.reply(200, read_reply(&handoff, HANDOFF));
    // pipeline-state
    responder.reply(200, open_pull());
    responder.reply(200, both.clone());
    responder.reply(200, read_reply(PIPELINE_STATE, STATE));
    responder.reply(200, both.clone());
    responder.reply(200, ARTIFACT_UPDATED);
    responder.reply(200, both);
    // state, then the issue read for state_changed
    responder.reply(200, issue(&["mintswarm"]));
    responder.reply(200, "[]");
    responder.reply(200, issue(&["mintswarm", "msw-state:in review"]));
}

/// The requests of a run from the `pr` step to the end, the PR opened when `opened`.
fn requests_from_pr(opened: bool) -> Vec<(String, String)> {
    let mut pairs = vec![("GET", LOOKUP_PATH)];
    if opened {
        pairs.push(("POST", PULLS_PATH));
    }
    pairs.extend([
        ("GET", ISSUE_PATH),
        ("GET", LIST_PATH),
        ("POST", ARTIFACTS_PATH),
        ("GET", LIST_PATH),
        ("GET", HANDOFF_PATH),
        ("GET", LOOKUP_PATH),
        ("GET", LIST_PATH),
        ("GET", STATE_PATH),
        ("GET", LIST_PATH),
        ("PATCH", STATE_PATH),
        ("GET", LIST_PATH),
        ("GET", ISSUE_PATH),
        ("POST", LABELS_PATH),
        ("GET", ISSUE_PATH),
    ]);
    pairs
        .into_iter()
        .map(|(method, path)| (method.to_owned(), path.to_owned()))
        .collect()
}

/// Assert that a run stopped at `step` with exit `code`, as the driver's line says.
fn assert_stopped(ran: &Ran, step: &str, code: u8) {
    crate::tool::composite::tests::assert_stopped(ran, "ship", step, code);
}

#[test]
fn the_steps_are_the_documented_fourteen() {
    let names: Vec<&str> = steps().iter().map(|(name, _)| *name).collect();
    assert_eq!(names, DOCUMENTED);
    assert!(names.iter().all(|name| !name.contains("rebase")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_run_with_local_gates_takes_the_fourteen_steps_in_order() {
    let job = Job::new("true");
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &job.local_gates()).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);

    // commit: one bot commit with the title, the body and the closing line
    let head = job.head();
    assert_eq!(job.parent(&head), job.fork);
    assert_eq!(
        job.git(&["log", "-1", "--format=%an|%ae|%cn|%ce"]),
        format!("{0}|{1}|{0}|{1}", BOT.name, BOT.email)
    );
    assert_eq!(
        job.git(&["log", "-1", "--format=%B"]),
        format!("{TITLE}\n\nThe body.\n\nCloses #1")
    );
    // vcs-json, handoff and base-config
    assert_eq!(
        job.read(".mintswarm/job/inputs/vcs.json"),
        format!("{{\"base\": \"{}\"}}\n", job.fork)
    );
    assert_eq!(job.read(".mintswarm/job/outputs/handoff.md"), HANDOFF);
    assert_eq!(
        job.read(".mintswarm/job/inputs/base-config.yaml"),
        config("true")
    );
    let run = mintswarm_config::load_repo_config(&config("true"))
        .expect("the fixture config")
        .value()
        .pointer("/pipeline/gates/run")
        .cloned()
        .expect("the fixture gates");
    let mut expected = serde_json::to_string_pretty(&json!({ "gates": run })).expect("gates");
    expected.push('\n');
    assert_eq!(job.read(".mintswarm/job/inputs/gates.json"), expected);
    let gates: Value =
        serde_json::from_str(&job.read(".mintswarm/job/inputs/gates.json")).expect("gates.json");
    assert_eq!(gates["gates"][0]["name"], "check");
    // gates and keep-gates
    assert!(job.path(".mintswarm/job/outputs/gates.ctrf.json").is_file());
    let gates_md = job.read(".mintswarm/job/outputs/gates.md");
    assert!(
        gates_md.starts_with("# Gates: feat(runner): the job\n\n1 of 1 gates passed\n"),
        "{gates_md}"
    );
    let round: Value = serde_json::from_str(
        &std::fs::read_to_string(job.rounds().join("gates-1/round.json")).expect("round.json"),
    )
    .expect("a round record");
    assert_eq!(round["head"], head.as_str());
    // push
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
    // review-inputs
    assert!(job.path(".mintswarm/job/held/artefacts/plan.md").is_file());
    assert!(!job.path(".mintswarm/job/inputs/artefacts").exists());
    assert!(
        job.read(".mintswarm/job/inputs/diff.patch")
            .contains("src.txt")
    );
    // no dependency inputs were read or made, and the record is gone
    assert!(!job.path(".mintswarm/job/inputs/dependencies").exists());
    assert!(!job.path(".mintswarm/job/steps/ship.json").exists());

    // pr, handoff-artefact, pipeline-state and state, in that order, the label write last
    let requests = responder.requests();
    assert_eq!(methods_and_paths(&requests), requests_from_pr(true));
    let opened = body(&requests[1]);
    assert_eq!(opened["draft"], true);
    assert_eq!(opened["head"], BRANCH);
    assert_eq!(opened["base"], "master");
    assert_eq!(opened["title"], TITLE);
    assert_eq!(opened["body"], "The body.\n\nCloses #1\n");
    assert_eq!(body(&requests[4])["name"], handoff_name());
    assert_eq!(body(&requests[4])["body"], HANDOFF);
    let binding = format!(
        "step handoff-artefact: handoff {} 2 https://github.com/acme/widgets/issues/1/artifacts/2",
        mintswarm_domain::digest::sha256_hex(HANDOFF.as_bytes())
    );
    assert!(
        ran.stdout.lines().any(|line| line == binding),
        "{}",
        ran.stdout
    );
    let date = format_utc_seconds(NOW);
    let state = body(&requests[11]);
    assert_eq!(
        state["body"],
        format!(
            "# Pipeline state\n\n**Status:** Reviewing, round 1 (PR #42); the implement stage runs.\n\n| Date | Event |\n| --- | --- |\n| 2026-12-01 | Plan approved |\n| {} | Implemented; committed by the runner; local gates passed; pushed; draft PR #42; review round 1 dispatched |\n",
            &date[..10]
        )
    );
    let label = &requests[requests.len() - 2];
    assert_eq!(body(label), json!({ "labels": ["msw-state:in review"] }));
    // pr_opened after the pr step, state_changed after the state step
    let recorded: Vec<&str> = job.facts().iter().map(|fact| fact.kind().tag()).collect();
    assert_eq!(recorded, ["pr_opened", "state_changed"]);
    assert!(
        ran.stdout
            .lines()
            .any(|line| line == "step state: in review")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_local_gates_no_gate_runs() {
    let job = Job::new("false");
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert!(
        ran.stdout
            .lines()
            .any(|line| line == "step gates: left to CI")
    );
    assert!(!job.path(".mintswarm/job/outputs/gates.ctrf.json").exists());
    assert!(!job.path(".mintswarm/job/outputs/gates.md").exists());
    assert!(!job.rounds().exists());
    assert!(
        body(&responder.requests()[11])["body"]
            .as_str()
            .is_some_and(|text| text.contains("gates left to CI; pushed; draft PR #42"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_untracked_file_outside_the_job_refuses_before_committing() {
    let job = Job::new("true");
    job.write("notes.txt", "scratch\n");
    let before = job.head();
    let ran = job.ship("http://127.0.0.1:9", &[]).await;
    assert_stopped(&ran, "worktree", 2);
    assert!(ran.stderr.contains("notes.txt"), "{}", ran.stderr);
    assert_eq!(job.head(), before);
    assert_eq!(job.git(&["diff", "--cached", "--name-only"]), "src.txt");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_work_branch_without_the_setup_file_stops_at_base_config() {
    let job = Job::new("true");
    job.remove_on_master(SETUP_FILE);
    let ran = job.ship("http://127.0.0.1:9", &[]).await;
    assert_stopped(&ran, "base-config", 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_without_the_setup_file_still_passes_base_config() {
    let job = Job::new("true");
    job.git(&["rm", "--quiet", SETUP_FILE]);
    let ran = job.ship("http://127.0.0.1:9", &[]).await;
    assert!(
        ran.steps().contains(&"base-config"),
        "{}\n{}",
        ran.stdout,
        ran.stderr
    );
    assert_eq!(
        job.read(".mintswarm/job/inputs/base-config.yaml"),
        config("true")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setup_file_this_reader_refuses_in_the_job_still_ships() {
    let job = Job::new("true");
    job.stage(SETUP_FILE, &refused_setup());
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(
        job.git(&["show", &format!("HEAD:{SETUP_FILE}")]),
        refused_setup().trim_end()
    );
    assert_eq!(
        job.read(".mintswarm/job/inputs/base-config.yaml"),
        config("true")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unstaged_change_refuses_before_committing() {
    let job = Job::new("true");
    job.write("README", "changed\n");
    let before = job.head();
    let ran = job.ship("http://127.0.0.1:9", &[]).await;
    assert_stopped(&ran, "worktree", 2);
    assert!(ran.stderr.contains("README"), "{}", ran.stderr);
    assert_eq!(job.head(), before);
    assert_eq!(job.git(&["diff", "--cached", "--name-only"]), "src.txt");
}

#[tokio::test(flavor = "multi_thread")]
async fn job_files_and_pycache_are_allowed() {
    let job = Job::new("true");
    job.write(".mintswarm/job/outputs/notes.md", "# Notes\n");
    job.write("tools/__pycache__/helper.cpython-312.pyc", "bytes");
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps().first(), Some(&"worktree"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_staged_rename_passes_the_worktree_step() {
    let job = Job::new("true");
    job.git(&["mv", "README", "README.md"]);
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert!(
        ran.stdout
            .lines()
            .any(|line| line == "step worktree: 2 staged"),
        "{}",
        ran.stdout
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpushed_branch_is_not_rebased() {
    let job = Job::new("true");
    job.advance_master(&[("later.txt", "later\n")]);
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    let head = job.head();
    assert_eq!(job.parent(&head), job.fork);
    assert_eq!(
        job.read(".mintswarm/job/inputs/vcs.json"),
        format!("{{\"base\": \"{}\"}}\n", job.fork)
    );
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pushed_branch_is_not_rebased() {
    let job = Job::new("true");
    let pushed = job.commit(&[("first.txt", Some("first\n"))], BOT);
    job.git(&[
        "push",
        "--quiet",
        &job.remote_url(),
        &format!("HEAD:refs/heads/{BRANCH}"),
    ]);
    job.stage("second.txt", "second\n");
    job.advance_master(&[("later.txt", "later\n")]);
    let responder = Responder::start().await;
    script_from_pr(&responder, false);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    let head = job.head();
    assert_eq!(job.parent(&head), pushed);
    assert_eq!(job.parent(&pushed), job.fork);
    assert_eq!(
        job.read(".mintswarm/job/inputs/vcs.json"),
        format!("{{\"base\": \"{}\"}}\n", job.fork)
    );
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
    assert_eq!(
        methods_and_paths(&responder.requests()),
        requests_from_pr(false)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflicting_work_branch_leaves_the_branch_unrebased() {
    let job = Job::new("true");
    job.advance_master(&[("src.txt", "conflicting\n")]);
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    let head = job.head();
    assert_eq!(job.parent(&head), job.fork);
    assert_eq!(job.read("src.txt"), "work\n");
    for state in ["rebase-merge", "rebase-apply"] {
        let path = job.git(&["rev-parse", "--git-path", state]);
        assert!(!job.work().join(&path).exists(), "{path}");
    }
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
    assert!(ran.stdout.lines().any(|line| line == "step pr: PR #42"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_verdict_exits_1_before_push() {
    let job = Job::new("false");
    let ran = job.ship("http://127.0.0.1:9", &job.local_gates()).await;
    assert_stopped(&ran, "gates", 1);
    assert_eq!(job.remote_at(BRANCH), None);
    assert!(!ran.steps().contains(&"push"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_pr_step_exits_2_naming_it() {
    let job = Job::new("true");
    // nothing scripted: the responder answers 500 to every request
    let responder = Responder::start().await;
    let ran = job.ship(&responder.base, &[]).await;
    assert_stopped(&ran, "pr", 2);
    assert!(ran.stderr.contains("ship: pr: "), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), Some(job.head()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_push_exits_2() {
    let job = Job::new("true");
    job.commit(&[("ada.txt", Some("Ada's\n"))], ADA);
    job.stage("second.txt", "second\n");
    let ran = job.ship("http://127.0.0.1:9", &[]).await;
    assert_stopped(&ran, "push", 2);
    assert!(ran.stderr.contains("push: "), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_resumes_at_the_failed_step() {
    let job = Job::new("true");
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let ran = job.ship(&responder.base, &[]).await;
    assert_stopped(&ran, "pr", 2);
    let record: Value =
        serde_json::from_str(&job.read(".mintswarm/job/steps/ship.json")).expect("the record");
    let recorded: Vec<&str> = record["steps"]
        .as_array()
        .expect("the steps")
        .iter()
        .filter_map(|entry| entry["name"].as_str())
        .collect();
    assert_eq!(recorded, DOCUMENTED[..9]);
    let (head, count) = (job.head(), job.count());

    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!((job.head(), job.count()), (head, count));
    assert_eq!(ran.steps(), DOCUMENTED[9..]);
    assert!(!job.path(".mintswarm/job/steps/ship.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn keep_gates_numbers_the_round_after_the_newest_when_kept_rounds_have_a_gap() {
    let job = Job::new("true");
    for number in [1, 3] {
        let dir = job.rounds().join(format!("gates-{number}"));
        std::fs::create_dir_all(&dir).expect("a kept round");
        std::fs::write(dir.join("round.json"), "{\"head\": \"0000000\"}\n").expect("round.json");
    }
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &job.local_gates()).await;
    assert_exit(&ran, 0);
    let round: Value = serde_json::from_str(
        &std::fs::read_to_string(job.rounds().join("gates-4/round.json")).expect("round.json"),
    )
    .expect("a round record");
    assert_eq!(round["head"], job.head().as_str());
    assert!(!job.rounds().join("gates-2").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_after_a_failing_verdict_commits_the_staged_fix() {
    let job = Job::new("grep -q ok status.txt");
    let ran = job.ship("http://127.0.0.1:9", &job.local_gates()).await;
    assert_stopped(&ran, "gates", 1);
    let first = job.head();
    assert_eq!(job.parent(&first), job.fork);

    job.stage("status.txt", "ok\n");
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &job.local_gates()).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    let second = job.head();
    assert_eq!(job.parent(&second), first);
    assert_eq!(job.git(&["log", "-1", "--format=%an"]), BOT.name.to_owned());
    assert!(ran.stdout.lines().any(|line| line == "step gates: passed"));
    let round: Value = serde_json::from_str(
        &std::fs::read_to_string(job.rounds().join("gates-1/round.json")).expect("round.json"),
    )
    .expect("a round record");
    assert_eq!(round["head"], second.as_str());
    assert_eq!(job.remote_at(BRANCH), Some(second));
}

#[test]
fn a_repeated_pipeline_state_step_appends_one_row() {
    let once = pipeline_state(STATE, 42, "2026-12-02", "gates left to CI").expect("a Status line");
    let twice = pipeline_state(&once, 42, "2026-12-03", "gates left to CI").expect("a Status line");
    assert_eq!(twice, once);
    assert_eq!(
        once.matches("draft PR #42; review round 1 dispatched")
            .count(),
        1
    );
    assert!(once.contains("**Status:** Reviewing, round 1 (PR #42); the implement stage runs."));
    assert_eq!(
        pipeline_state("# Pipeline state\n\nNo status.\n", 42, "d", "g"),
        None
    );
    assert_eq!(
        pipeline_state("**Status:** Implementing\nnext; line\n", 42, "d", "g"),
        None
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn review_inputs_with_no_artefacts_goes_on_to_the_patch() {
    let job = Job::new("true");
    std::fs::remove_dir_all(job.path(".mintswarm/job/inputs/artefacts")).expect("removed");
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert!(
        job.read(".mintswarm/job/inputs/diff.patch")
            .contains("src.txt")
    );
    assert!(!job.path(".mintswarm/job/held/artefacts").exists());
}

#[test]
fn closing_lines_are_found_in_any_case() {
    for line in ["Closes #12", "fixes #3 and more", "RESOLVES #9"] {
        assert!(closing_line(line), "{line}");
    }
    for line in ["Refs #12", "closes #x", " Closes #1", "Closes 12"] {
        assert!(!closing_line(line), "{line}");
    }
}

/// The saved handoff and the handoff a run writes, with its record.
const SAVED_HANDOFF: &str = ".mintswarm/job/saved/handoff.md";
const OUT_HANDOFF: &str = ".mintswarm/job/outputs/handoff.md";
const OUT_RECORD: &str = ".mintswarm/job/outputs/handoff.result.json";

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_that_does_not_read_as_one_stops_with_nothing_written() {
    let without_list = HANDOFF.replace("verification: []\n", "");
    let cases = [
        (
            "a copied handoff without verification",
            without_list.clone(),
        ),
        (
            "a titled handoff without frontmatter",
            "# Handoff: the job\n\nDone.\n".to_owned(),
        ),
        ("a copied review document", REVIEW.to_owned()),
        ("a transcript of a review", transcript(REVIEW)),
        (
            "a transcript of a handoff without verification",
            transcript(&without_list),
        ),
    ];
    for (name, saved) in cases {
        let job = Job::new("true");
        job.write(SAVED_HANDOFF, &saved);
        job.write(OUT_HANDOFF, "earlier\n");
        job.write(OUT_RECORD, "{}\n");
        let ran = job.ship("http://127.0.0.1:9", &[]).await;
        assert_stopped(&ran, "handoff", 2);
        assert_eq!(job.read(OUT_HANDOFF), "earlier\n", "{name}");
        assert_eq!(job.read(OUT_RECORD), "{}\n", "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_handoff_transcript_is_saved_with_its_record_naming_the_relative_path() {
    let job = Job::new("true");
    job.write(SAVED_HANDOFF, &transcript(HANDOFF));
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(job.read(OUT_HANDOFF), HANDOFF);
    let record: Value = serde_json::from_str(&job.read(OUT_RECORD)).expect("the record is JSON");
    assert_eq!(record["outputs"][0]["path"], OUT_HANDOFF);
    assert_eq!(record["artefact"], "handoff");
}
