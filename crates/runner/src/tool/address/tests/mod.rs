//! `tool address`, called in-process through `run_with` on the composites' shared fixture: a job
//! checkout whose branch is already pushed to a bare `file://` remote standing for GitHub, a bee
//! config and `HOME` of their own, gate slots and kept rounds in directories of their own, and the
//! scripted responder standing for the API. Failures are checked by exit class, address's own
//! wording, the remote's refs and the requests sent, never by git's text.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_config::SETUP_FILE;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes::{ARTIFACT_CREATED, REFUSED};
use mintswarm_rules::render::artefact::name;
use serde_json::{Value, json};

use super::{run_with, steps};
use crate::tool::artefact::PIPELINE_STATE;
use crate::tool::composite::tests::{
    ADA, BOT, BRANCH, Job, REVIEW, Ran, TITLE, artefacts, assert_exit, body, issue,
    methods_and_paths, refused_setup, run, transcript,
};
use crate::tool::ship::tests::{handoff_name, read_reply, script_from_pr};

const LIST_PATH: &str = "/repos/acme/widgets/issues/1/artifacts?per_page=100&page=1";
const ARTIFACTS_PATH: &str = "/repos/acme/widgets/issues/1/artifacts";
const ISSUE_PATH: &str = "/repos/acme/widgets/issues/1";
const LABELS_PATH: &str = "/repos/acme/widgets/issues/1/labels";

/// The saved address document, relative to the checkout.
const SAVED: &str = ".mintswarm/job/saved/address.md";

/// The steps the issue documents, in order.
const DOCUMENTED: [&str; 12] = [
    "worktree",
    "commit",
    "address",
    "base-config",
    "gates",
    "keep-gates",
    "vcs-json",
    "push",
    "threads",
    "address-artefact",
    "review-inputs",
    "state",
];

/// Set in the child process the tripwire test starts: the file a stub writes when it runs.
const TRIPWIRE_MARKER: &str = "MSW_TEST_ADDRESS_TRIPWIRE";
/// Set with it: the file the child writes `done` to, so a filter that matched nothing cannot
/// pass.
const TRIPWIRE_DONE: &str = "MSW_TEST_ADDRESS_TRIPWIRE_DONE";

/// The address document of round `round`.
fn document(round: u32) -> String {
    format!(
        "---\nstatus: complete\nartefact: address\nreason: \"\"\nresponses: []\n---\n\
         # Address round {round}: the job\n\nOne finding fixed.\n"
    )
}

/// A job as ship leaves it: the staged work committed as the bot and pushed, the local
/// `origin/master` at the fork, nothing staged, and round 1's address document saved.
fn pushed(gate: &str) -> Job {
    let job = Job::new(gate);
    run(&job.work(), &["commit", "--quiet", "-m", TITLE], BOT);
    job.git(&[
        "push",
        "--quiet",
        &job.remote_url(),
        &format!("HEAD:refs/heads/{BRANCH}"),
    ]);
    job.git(&["update-ref", "refs/remotes/origin/master", &job.fork]);
    job.write(SAVED, &document(1));
    job
}

impl Job {
    /// Address's command line for `round`, with `extra` after it.
    fn address_argv(&self, round: u32, extra: &[&str]) -> Vec<OsString> {
        let mut args: Vec<OsString> = [
            &round.to_string(),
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
        args.extend(["--address".into(), self.path(SAVED).into()]);
        args.extend(extra.iter().map(OsString::from));
        args
    }

    /// Runs address round `round` in the checkout with `extra`, against the API at `api`.
    async fn address(&self, api: &str, round: u32, extra: &[String]) -> Ran {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let argv = self.address_argv(round, &extra);
        self.run_tool(api, run_with, argv).await
    }
}

/// The address artefact's rendered name on issue 1 at `round`.
fn address_name(round: u32) -> String {
    name(ArtefactKind::Address, &IssueNumber(1), round)
}

/// The artefacts on issue 1 before round `round` publishes: the pipeline state, the handoff and
/// the earlier rounds' address artefacts, numbered from 1.
fn listed_before(round: u32) -> Vec<String> {
    let mut names = vec![PIPELINE_STATE.to_owned(), handoff_name()];
    names.extend((1..round).map(address_name));
    names
}

/// Scripts the replies of round `round` from the `address-artefact` step to the end: the list,
/// each earlier round's address artefact read and found to hold other bytes, the artefact
/// created, listed and read back, then the issue read without the `in review` label, the label
/// written and the issue read once more for `state_changed`.
fn script_from_artefact(responder: &Responder, round: u32) {
    script_reading_back(responder, round, &document(round));
}

/// As [`script_from_artefact`], with the created artefact reading back as `read_back`.
fn script_reading_back(responder: &Responder, round: u32, read_back: &str) {
    let mut names = listed_before(round);
    let listed: Vec<&str> = names.iter().map(String::as_str).collect();
    responder.reply(200, artefacts(&listed));
    for earlier in 1..round {
        responder.reply(200, read_reply(&address_name(earlier), &document(earlier)));
    }
    responder.reply(201, ARTIFACT_CREATED);
    names.push(address_name(round));
    let listed: Vec<&str> = names.iter().map(String::as_str).collect();
    responder.reply(200, artefacts(&listed));
    responder.reply(200, read_reply(&address_name(round), read_back));
    responder.reply(200, issue(&["mintswarm"]));
    responder.reply(200, "[]");
    responder.reply(200, issue(&["mintswarm", "msw-state:in review"]));
}

/// The requests of round `round` from the `address-artefact` step to the end.
fn requests_from_artefact(round: u32) -> Vec<(String, String)> {
    let read = |number: u32| ("GET".to_owned(), format!("{ARTIFACTS_PATH}/{number}"));
    let pair = |method: &str, path: &str| (method.to_owned(), path.to_owned());
    let mut pairs = vec![pair("GET", LIST_PATH)];
    pairs.extend((1..round).map(|earlier| read(earlier + 2)));
    pairs.extend([pair("POST", ARTIFACTS_PATH), pair("GET", LIST_PATH)]);
    pairs.push(read(round + 2));
    pairs.extend([
        pair("GET", ISSUE_PATH),
        pair("POST", LABELS_PATH),
        pair("GET", ISSUE_PATH),
    ]);
    pairs
}

/// Whether `requests` hold an issue read or a label write.
fn writes_state(requests: &[Request]) -> bool {
    requests
        .iter()
        .any(|request| request.path == ISSUE_PATH || request.path == LABELS_PATH)
}

/// Assert that a run of round `round` stopped at `step` with exit `code`, as the driver's line
/// says.
fn assert_stopped(ran: &Ran, round: u32, step: &str, code: u8) {
    crate::tool::composite::tests::assert_stopped(ran, &format!("address-{round}"), step, code);
}

/// The names of the steps the record of round `round` holds.
fn recorded(job: &Job, round: u32) -> Vec<String> {
    let record: Value =
        serde_json::from_str(&job.read(&format!(".mintswarm/job/steps/address-{round}.json")))
            .expect("the record");
    record["steps"]
        .as_array()
        .expect("the steps")
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn the_steps_are_the_documented_twelve() {
    let names: Vec<&str> = steps().iter().map(|(name, _)| *name).collect();
    assert_eq!(names, DOCUMENTED);
    assert!(names.iter().all(|name| !name.contains("rebase")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_run_with_local_gates_takes_the_twelve_steps_in_order() {
    let job = pushed("true");
    job.stage("fix.txt", "fixed\n");
    let before = job.head();
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &job.local_gates()).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);

    // commit: one bot commit with the title and the Refs line
    let head = job.head();
    assert_eq!(job.parent(&head), before);
    assert_eq!(
        job.git(&["log", "-1", "--format=%an|%ae|%cn|%ce"]),
        format!("{0}|{1}|{0}|{1}", BOT.name, BOT.email)
    );
    assert_eq!(
        job.git(&["log", "-1", "--format=%B"]),
        format!("{TITLE}\n\nRefs #1")
    );
    // address, base-config, gates and keep-gates
    assert_eq!(job.read(".mintswarm/job/outputs/address.md"), document(1));
    assert!(
        job.read(".mintswarm/job/inputs/base-config.yaml")
            .contains("name: check")
    );
    let gates: Value =
        serde_json::from_str(&job.read(".mintswarm/job/inputs/gates.json")).expect("gates.json");
    assert_eq!(gates["gates"][0]["name"], "check");
    assert!(job.path(".mintswarm/job/outputs/gates.ctrf.json").is_file());
    assert!(job.path(".mintswarm/job/outputs/gates.md").is_file());
    let round: Value = serde_json::from_str(
        &std::fs::read_to_string(job.rounds().join("gates-1/round.json")).expect("round.json"),
    )
    .expect("a round record");
    assert_eq!(round["head"], head.as_str());
    // vcs-json and push
    assert_eq!(
        job.read(".mintswarm/job/inputs/vcs.json"),
        format!("{{\"base\": \"{}\"}}\n", job.fork)
    );
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
    // review-inputs
    let patch = job.read(".mintswarm/job/inputs/diff.patch");
    assert!(
        patch.contains("fix.txt") && patch.contains("src.txt"),
        "{patch}"
    );
    assert_eq!(job.read(".mintswarm/job/inputs/address.md"), document(1));
    assert!(!job.path(".mintswarm/job/steps/address-1.json").exists());

    // address-artefact and state, in that order, the label write last
    let requests = responder.requests();
    assert_eq!(methods_and_paths(&requests), requests_from_artefact(1));
    assert_eq!(body(&requests[1])["name"], address_name(1));
    assert_eq!(body(&requests[1])["body"], document(1));
    let label = &requests[requests.len() - 2];
    assert_eq!(body(label), json!({ "labels": ["msw-state:in review"] }));
    assert_eq!(
        ran.stdout.lines().rfind(|line| line.starts_with("step ")),
        Some("step state: in review")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn with_nothing_staged_no_commit_is_made() {
    let job = pushed("true");
    let (head, count) = (job.head(), job.count());
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!((job.head(), job.count()), (head, count));
    let lines: Vec<&str> = ran.stdout.lines().collect();
    let at = lines
        .iter()
        .position(|line| *line == "step commit: nothing staged")
        .expect("the commit step's line");
    assert!(
        lines[at + 1].starts_with("step address: "),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.steps(), DOCUMENTED);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setup_file_this_reader_refuses_in_the_job_still_addresses() {
    let job = pushed("true");
    job.commit(&[(SETUP_FILE, Some(refused_setup().as_str()))], BOT);
    job.stage("fix.txt", "fixed\n");
    let before = job.head();
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(job.parent(&job.head()), before);
    assert!(
        job.read(".mintswarm/job/inputs/base-config.yaml")
            .contains("name: check")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_resumes_at_the_failed_step() {
    let job = pushed("true");
    job.stage("fix.txt", "fixed\n");
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_stopped(&ran, 1, "address-artefact", 2);
    assert_eq!(recorded(&job, 1), DOCUMENTED[..9]);
    let (head, count) = (job.head(), job.count());

    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!((job.head(), job.count()), (head, count));
    assert_eq!(ran.steps(), DOCUMENTED[9..]);
    assert!(!job.path(".mintswarm/job/steps/address-1.json").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_after_a_failing_verdict_commits_the_staged_fix() {
    let job = pushed("grep -q ok status.txt");
    job.stage("first.txt", "first\n");
    let ran = job
        .address("http://127.0.0.1:9", 1, &job.local_gates())
        .await;
    assert_stopped(&ran, 1, "gates", 1);
    let first = job.head();

    job.stage("status.txt", "ok\n");
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &job.local_gates()).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    let second = job.head();
    assert_eq!(job.parent(&second), first);
    assert_eq!(job.git(&["log", "-1", "--format=%an"]), BOT.name.to_owned());
    assert!(ran.stdout.lines().any(|line| line == "step gates: passed"));
    assert_eq!(job.remote_at(BRANCH), Some(second));
}

#[tokio::test(flavor = "multi_thread")]
async fn address_1_after_a_completed_ship_runs_every_step() {
    let job = Job::new("true");
    let responder = Responder::start().await;
    script_from_pr(&responder, true);
    let ran = job.ship(&responder.base, &[]).await;
    assert_exit(&ran, 0);
    assert!(!job.path(".mintswarm/job/steps/ship.json").exists());
    let shipped = responder.requests().len();
    let head = job.head();
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));

    job.write(SAVED, &document(1));
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(job.head(), head);
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
    let requests = responder.requests();
    assert_eq!(
        methods_and_paths(&requests[shipped..]),
        requests_from_artefact(1)
    );
    let label = &requests[requests.len() - 2];
    assert_eq!(body(label), json!({ "labels": ["msw-state:in review"] }));
    let recorded: Vec<&str> = job.facts().iter().map(|fact| fact.kind().tag()).collect();
    assert!(recorded.ends_with(&["state_changed"]), "{recorded:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_rounds_in_a_row_with_nothing_staged_each_run_every_step() {
    let job = pushed("true");
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);

    job.write(SAVED, &document(2));
    script_from_artefact(&responder, 2);
    let ran = job.address(&responder.base, 2, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(job.read(".mintswarm/job/inputs/address.md"), document(2));

    let requests = responder.requests();
    let mut both = requests_from_artefact(1);
    both.extend(requests_from_artefact(2));
    assert_eq!(methods_and_paths(&requests), both);
    assert_eq!(body(&requests[1])["name"], address_name(1));
    assert_eq!(body(&requests[9])["name"], address_name(2));
    let labels = json!({ "labels": ["msw-state:in review"] });
    assert_eq!(body(&requests[5]), labels);
    assert_eq!(body(&requests[13]), labels);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copied_round_after_a_transcript_round_publishes_its_own_bytes() {
    // Round 1 is saved from a transcript, with its record; round 2 is copied as given, which
    // removes round 1's record, so round 2 publishes its own bytes by kind.
    let job = pushed("true");
    job.write(SAVED, &transcript(&document(1)));
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert!(job.path(OUT_RECORD).is_file());

    job.write(SAVED, &document(2));
    script_from_artefact(&responder, 2);
    let ran = job.address(&responder.base, 2, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(job.read(OUT_ADDRESS), document(2));
    assert!(!job.path(OUT_RECORD).exists());
    let requests = responder.requests();
    let mut both = requests_from_artefact(1);
    both.extend(requests_from_artefact(2));
    assert_eq!(methods_and_paths(&requests), both);
    assert_eq!(body(&requests[9])["name"], address_name(2));
    assert_eq!(body(&requests[9])["body"], document(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_that_stops_early_sets_no_state() {
    let job = pushed("true");
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_stopped(&ran, 1, "address-artefact", 2);
    assert!(!writes_state(&responder.requests()));
    assert!(!ran.steps().contains(&"state"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_verdict_exits_1_before_push() {
    let job = pushed("false");
    job.stage("fix.txt", "fixed\n");
    let remote = job.remote_at(BRANCH);
    let responder = Responder::start().await;
    let ran = job.address(&responder.base, 1, &job.local_gates()).await;
    assert_stopped(&ran, 1, "gates", 1);
    assert_eq!(job.remote_at(BRANCH), remote);
    assert!(!ran.steps().contains(&"push"));
    assert!(responder.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_push_exits_2_naming_it() {
    let job = pushed("true");
    job.commit(&[("ada.txt", Some("Ada's\n"))], ADA);
    let remote = job.remote_at(BRANCH);
    let ran = job.address("http://127.0.0.1:9", 1, &[]).await;
    assert_stopped(&ran, 1, "push", 2);
    assert!(ran.stderr.contains("push: "), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), remote);
}

/// Rewrites the job branch's tip as the bot, as a rebase round leaves it: the branch on the remote
/// is no longer an ancestor of HEAD. The remote tip before.
fn rewrite(job: &Job) -> String {
    let tip = job.remote_at(BRANCH).expect("the pushed branch");
    run(
        &job.work(),
        &["commit", "--amend", "--quiet", "-m", "rewritten"],
        BOT,
    );
    assert_ne!(job.head(), tip);
    tip
}

#[tokio::test(flavor = "multi_thread")]
async fn with_a_lease_a_rewritten_branch_is_pushed() {
    let job = pushed("true");
    let tip = rewrite(&job);
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let lease = format!("--force-with-lease={tip}");
    let ran = job.address(&responder.base, 1, &[lease]).await;
    assert_exit(&ran, 0);
    assert_eq!(job.remote_at(BRANCH), Some(job.head()));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_lease_a_rewritten_branch_is_not_forced() {
    let job = pushed("true");
    let tip = rewrite(&job);
    let ran = job.address("http://127.0.0.1:9", 1, &[]).await;
    assert_stopped(&ran, 1, "push", 2);
    assert_eq!(job.remote_at(BRANCH), Some(tip));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_lease_is_refused() {
    let job = pushed("true");
    let tip = rewrite(&job);
    let lease = format!("--force-with-lease={}", job.fork);
    let ran = job.address("http://127.0.0.1:9", 1, &[lease]).await;
    assert_stopped(&ran, 1, "push", 2);
    assert_eq!(job.remote_at(BRANCH), Some(tip));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bare_force_with_lease_is_a_usage_error() {
    let job = pushed("true");
    let tip = rewrite(&job);
    for extra in [
        vec!["--force-with-lease".to_owned()],
        vec!["--force-with-lease=".to_owned()],
        vec![
            format!("--force-with-lease={tip}"),
            format!("--force-with-lease={tip}"),
        ],
    ] {
        let ran = job.address("http://127.0.0.1:9", 1, &extra).await;
        assert_exit(&ran, 2);
        assert!(ran.stderr.starts_with("address: "), "{}", ran.stderr);
        assert!(ran.steps().is_empty(), "{}", ran.stdout);
        assert!(!job.path(".mintswarm/job/steps/address-1.json").exists());
    }
    assert_eq!(job.remote_at(BRANCH), Some(tip));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_usage_error_exits_2_before_any_step() {
    let job = pushed("true");
    for argv in [
        // no round
        job.address_argv(1, &[]).split_off(1),
        job.address_argv(0, &[]),
        job.address_argv(1, &["--rounds", "r"]),
        job.address_argv(1, &["--local-gates"]),
        job.address_argv(1, &["--refs"]),
    ] {
        let ran = job.run_tool("http://127.0.0.1:9", run_with, argv).await;
        assert_exit(&ran, 2);
        assert!(ran.stderr.starts_with("address: "), "{}", ran.stderr);
        assert!(ran.steps().is_empty(), "{}", ran.stdout);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_dependency_inputs_are_needed() {
    let job = pushed("true");
    let dependencies = job.path(".mintswarm/job/inputs/dependencies");
    assert!(!dependencies.exists());
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &job.local_gates()).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert!(!dependencies.exists());
}

/// The first `name` on the test process's `PATH`, with its links resolved.
fn on_path(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").expect("a PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
        .and_then(|found| found.canonicalize().ok())
        .unwrap_or_else(|| panic!("no {name} on PATH"))
}

/// Writes a stub `name` in `dir` that records its name and arguments in `marker` and exits 1.
fn stub(dir: &Path, name: &str, marker: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\necho \"{name} $*\" >> '{}'\nexit 1\n",
            marker.display()
        ),
    )
    .expect("the stub");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("executable");
}

/// Criterion 9's tripwire. A full round with `--local-gates` runs in a child process whose `PATH`
/// is a directory holding only links to the real `git`, `bash` and `sh` and recording stubs for
/// `python3`, `python`, `yq` and `gh`; the round needs no other program. `bash` and `sh` are real
/// because they start only the configured gate commands (run-gates) and format commands
/// (`tool commit`), which the criterion leaves out. The child is a re-run of this test binary,
/// since the workspace denies the unsafe code `std::env::set_var` needs.
#[test]
fn a_full_run_with_local_gates_runs_no_dogfood_script() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).expect("the stub directory");
    for name in ["git", "bash", "sh"] {
        std::os::unix::fs::symlink(on_path(name), bin.join(name)).expect("a link");
    }
    let marker = dir.path().join("stubs-ran");
    for name in ["python3", "python", "yq", "gh"] {
        stub(&bin, name, &marker);
    }
    let done = dir.path().join("child-done");
    let output = Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "tool::address::tests::tripwire_run",
            "--exact",
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("PATH", &bin)
        .env(TRIPWIRE_MARKER, &marker)
        .env(TRIPWIRE_DONE, &done)
        .output()
        .expect("the child runs");
    assert!(
        output.status.success(),
        "the child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&done).expect("done"), "done");
    assert!(
        !marker.exists(),
        "a stub ran: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
}

/// The tripwire's child: does nothing unless [`TRIPWIRE_DONE`] is set.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "run by a_full_run_with_local_gates_runs_no_dogfood_script in a child process"]
async fn tripwire_run() {
    let Some(done) = std::env::var_os(TRIPWIRE_DONE) else {
        return;
    };
    let job = pushed("true");
    job.stage("fix.txt", "fixed\n");
    // The setup file is the only thing under the dogfood directory: no dogfood script is there.
    let dogfood: Vec<_> = std::fs::read_dir(job.path(".mintswarm/dogfood"))
        .expect("the dogfood directory")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert_eq!(dogfood, ["project-setup.yaml"]);
    let responder = Responder::start().await;
    script_from_artefact(&responder, 1);
    let ran = job.address(&responder.base, 1, &job.local_gates()).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    std::fs::write(done, "done").expect("the done file");
}

/// The address document and its record a run writes.
const OUT_ADDRESS: &str = ".mintswarm/job/outputs/address.md";
const OUT_RECORD: &str = ".mintswarm/job/outputs/address.result.json";

#[tokio::test(flavor = "multi_thread")]
async fn an_address_document_that_does_not_read_as_one_stops_with_nothing_written() {
    let without_list = document(1).replace("responses: []\n", "");
    let cases = [
        (
            "a copied address document without responses",
            without_list.clone(),
        ),
        (
            "a titled address document without frontmatter",
            "# Address round 1: the job\n\nOne finding fixed.\n".to_owned(),
        ),
        ("a copied review document", REVIEW.to_owned()),
        ("a transcript of a review", transcript(REVIEW)),
        ("a transcript without responses", transcript(&without_list)),
    ];
    for (name, saved) in cases {
        let job = pushed("true");
        job.write(SAVED, &saved);
        job.write(OUT_ADDRESS, "earlier\n");
        job.write(OUT_RECORD, "{}\n");
        let ran = job.address("http://127.0.0.1:9", 1, &[]).await;
        assert_stopped(&ran, 1, "address", 2);
        assert_eq!(job.read(OUT_ADDRESS), "earlier\n", "{name}");
        assert_eq!(job.read(OUT_RECORD), "{}\n", "{name}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_address_transcript_is_saved_with_its_record_naming_the_relative_path() {
    let job = pushed("true");
    let fixed = document(1).replace(
        "responses: []",
        "responses: [{ finding: F1, response: fixed, detail: Fixed. }]",
    );
    job.write(SAVED, &transcript(&fixed));
    let responder = Responder::start().await;
    // threads: no open pull request from the branch
    responder.reply(200, "[]");
    script_reading_back(&responder, 1, &fixed);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(job.read(OUT_ADDRESS), fixed);
    let record: Value = serde_json::from_str(&job.read(OUT_RECORD)).expect("the record is JSON");
    assert_eq!(record["outputs"][0]["path"], OUT_ADDRESS);
    // the saved output is published from its record, its bytes unchanged
    let sent = body(&responder.requests()[2]);
    assert_eq!(sent["name"], address_name(1));
    assert_eq!(sent["body"], fixed.as_str());
    let binding = format!(
        "address {} 3 ",
        record["outputs"][0]["sha256"].as_str().expect("a sha256")
    );
    assert!(
        ran.stdout
            .lines()
            .any(|line| line.starts_with(&format!("step address-artefact: {binding}"))),
        "{}",
        ran.stdout
    );
}

/// The open pull requests from the job branch, as the threads step lists them.
const OPEN_PULLS_PATH: &str =
    "/repos/acme/widgets/pulls?state=open&head=acme%3Amintswarm%2F1-job&per_page=100&page=1";
/// The GraphQL endpoint.
const GRAPHQL_PATH: &str = "/graphql";
/// The commit a fixed response names in the thread tests.
const FIX: &str = "1111111111111111111111111111111111111111";

/// The address document of round `title` with `responses` in place of the empty list.
fn answering(title: u32, responses: &str) -> String {
    document(title).replace("responses: []", &format!("responses: {responses}"))
}

/// A listing of the branch's one open pull request, number 42.
fn open_pull() -> String {
    json!([{
        "number": 42,
        "state": "open",
        "draft": false,
        "head": { "ref": BRANCH, "sha": "0123456789abcdef0123456789abcdef01234567" },
        "base": { "ref": "master" },
        "updated_at": "2026-12-01T09:00:00Z",
        "closed_at": null,
        "merged_at": null,
    }])
    .to_string()
}

/// The first comment of a bee thread raising `finding` in review round `round`.
fn raised(finding: &str, round: u32) -> String {
    format!("**{finding} · major** (round {round}) The finding.")
}

/// One page of review threads, each `(id, author, first body)` and open, followed by the page
/// at cursor `next` when there is one.
fn threads_page(threads: &[(&str, &str, &str)], next: Option<&str>) -> String {
    let nodes: Vec<Value> = threads
        .iter()
        .map(|(id, author, first)| {
            json!({
                "id": id,
                "isResolved": false,
                "comments": { "nodes": [{ "body": first, "author": { "login": author } }] },
            })
        })
        .collect();
    json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
        "nodes": nodes,
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
    } } } } })
    .to_string()
}

/// A thread as the reply's read finds it: whether it is resolved, and its last comment.
fn thread_state(resolved: bool, last: &str) -> String {
    json!({ "data": { "node": {
        "isResolved": resolved,
        "comments": { "nodes": [{ "body": last }] },
    } } })
    .to_string()
}

/// GitHub's answer to the reply-and-resolve mutation.
fn replied_and_resolved() -> String {
    json!({ "data": {
        "addPullRequestReviewThreadReply": { "comment": { "id": "C_1" } },
        "resolveReviewThread": { "thread": { "isResolved": true } },
    } })
    .to_string()
}

/// The GraphQL requests among `requests`, as their bodies.
fn graphql(requests: &[Request]) -> Vec<Value> {
    requests
        .iter()
        .filter(|request| request.path == GRAPHQL_PATH)
        .map(body)
        .collect()
}

/// The thread ids the mutations among `requests` name, in order.
fn mutated(requests: &[Request]) -> Vec<String> {
    graphql(requests)
        .iter()
        .filter(|sent| {
            sent["query"]
                .as_str()
                .is_some_and(|q| q.starts_with("mutation"))
        })
        .filter_map(|sent| sent["variables"]["thread"].as_str().map(str::to_owned))
        .collect()
}

/// The `step threads: ` line of `ran`.
fn threads_line(ran: &Ran) -> &str {
    ran.stdout
        .lines()
        .find(|line| line.starts_with("step threads: "))
        .unwrap_or_else(|| panic!("no threads step: {}", ran.stdout))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixed_findings_thread_is_resolved_and_a_disputed_one_left_open() {
    let job = pushed("true");
    let doc = answering(
        1,
        &format!(
            "[{{ finding: F1, response: fixed, commit: \"{FIX}\", detail: Fixed. }}, \
             {{ finding: F2, response: disputed, detail: Not a defect. }}]"
        ),
    );
    job.write(SAVED, &doc);
    let responder = Responder::start().await;
    responder.reply(200, open_pull());
    responder.reply(
        200,
        threads_page(
            &[
                ("PRRT_fixed", "msw-bee", &raised("F1", 1)),
                ("PRRT_disputed", "msw-bee", &raised("F2", 1)),
                ("PRRT_later", "msw-bee", &raised("F1", 2)),
                ("PRRT_other", "ada", &raised("F1", 1)),
            ],
            None,
        ),
    );
    responder.reply(200, thread_state(false, &raised("F1", 1)));
    responder.reply(200, replied_and_resolved());
    script_reading_back(&responder, 1, &doc);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(
        threads_line(&ran),
        "step threads: resolved 1 thread(s) of round 1: F1"
    );

    let requests = responder.requests();
    let graphql_call = ("POST".to_owned(), GRAPHQL_PATH.to_owned());
    let mut expected = vec![("GET".to_owned(), OPEN_PULLS_PATH.to_owned())];
    expected.extend([graphql_call.clone(), graphql_call.clone(), graphql_call]);
    expected.extend(requests_from_artefact(1));
    assert_eq!(methods_and_paths(&requests), expected);
    assert_eq!(graphql(&requests)[0]["variables"]["number"], 42);
    assert_eq!(mutated(&requests), ["PRRT_fixed"]);
    let mutation = &graphql(&requests)[2];
    assert_eq!(
        mutation["variables"]["body"],
        format!("Fixed in {FIX} (address round 1).")
    );
    for left_open in ["PRRT_disputed", "PRRT_later", "PRRT_other"] {
        assert!(
            requests
                .iter()
                .all(|request| !request.body.contains(left_open)),
            "a request names {left_open}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixed_finding_without_a_commit_cites_the_pushed_head() {
    let job = pushed("true");
    let doc = answering(1, "[{ finding: F1, response: fixed, detail: Fixed. }]");
    job.write(SAVED, &doc);
    let responder = Responder::start().await;
    responder.reply(200, open_pull());
    responder.reply(
        200,
        threads_page(&[("PRRT_1", "msw-bee", &raised("F1", 1))], None),
    );
    responder.reply(200, thread_state(false, &raised("F1", 1)));
    responder.reply(200, replied_and_resolved());
    script_reading_back(&responder, 1, &doc);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    let head = job.head();
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(head.as_str()));
    let requests = responder.requests();
    assert_eq!(mutated(&requests), ["PRRT_1"]);
    assert_eq!(
        graphql(&requests)[2]["variables"]["body"],
        format!("Fixed in {head} (address round 1).")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_fixed_thread_on_the_second_page_is_resolved() {
    let job = pushed("true");
    let doc = answering(
        1,
        &format!("[{{ finding: F3, response: fixed, commit: \"{FIX}\", detail: Fixed. }}]"),
    );
    job.write(SAVED, &doc);
    let responder = Responder::start().await;
    responder.reply(200, open_pull());
    responder.reply(
        200,
        threads_page(
            &[("PRRT_first", "msw-bee", &raised("F1", 1))],
            Some("CURSOR_1"),
        ),
    );
    responder.reply(
        200,
        threads_page(&[("PRRT_second", "msw-bee", &raised("F3", 1))], None),
    );
    responder.reply(200, thread_state(false, &raised("F3", 1)));
    responder.reply(200, replied_and_resolved());
    script_reading_back(&responder, 1, &doc);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    let requests = responder.requests();
    let sent = graphql(&requests);
    assert_eq!(sent[0]["variables"]["after"], Value::Null);
    assert_eq!(sent[1]["variables"]["after"], "CURSOR_1");
    assert_eq!(mutated(&requests), ["PRRT_second"]);
    assert_eq!(
        threads_line(&ran),
        "step threads: resolved 1 thread(s) of round 1: F3"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_with_no_open_pull_request_resolves_nothing_and_completes() {
    let job = pushed("true");
    let doc = answering(1, "[{ finding: F1, response: fixed, detail: Fixed. }]");
    job.write(SAVED, &doc);
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    script_reading_back(&responder, 1, &doc);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(
        threads_line(&ran),
        format!("step threads: no open pull request from {BRANCH}; no thread resolved")
    );
    let requests = responder.requests();
    assert!(graphql(&requests).is_empty());
    let mut expected = vec![("GET".to_owned(), OPEN_PULLS_PATH.to_owned())];
    expected.extend(requests_from_artefact(1));
    assert_eq!(methods_and_paths(&requests), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_round_with_nothing_fixed_sends_no_request_at_threads() {
    // Titled with another round: a document that answers nothing fixed is not title-checked.
    let job = pushed("true");
    let doc = answering(
        2,
        "[{ finding: F1, response: disputed, detail: Not a defect. }]",
    );
    job.write(SAVED, &doc);
    let responder = Responder::start().await;
    script_reading_back(&responder, 1, &doc);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED);
    assert_eq!(
        threads_line(&ran),
        "step threads: no finding answered fixed"
    );
    assert_eq!(
        methods_and_paths(&responder.requests()),
        requests_from_artefact(1)
    );
}

/// Asserts that `ran`, round 1, stopped at `address` with a line naming rounds 2 and 1.
fn assert_title_refused(ran: &Ran) {
    assert_stopped(ran, 1, "address", 2);
    assert!(
        ran.stderr.lines().any(|line| line.starts_with("address: ")
            && line.contains("round 2")
            && line.contains("round 1")),
        "{}",
        ran.stderr
    );
    assert!(!ran.steps().contains(&"push"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_title_round_other_than_n_stops_at_address() {
    let job = pushed("true");
    let fixed = "[{ finding: F1, response: fixed, detail: Fixed. }]";
    job.write(SAVED, &answering(2, fixed));
    job.write(OUT_ADDRESS, "earlier\n");
    job.write(OUT_RECORD, "{}\n");
    let remote = job.remote_at(BRANCH);
    let responder = Responder::start().await;
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_title_refused(&ran);
    assert_eq!(job.read(OUT_ADDRESS), "earlier\n");
    assert_eq!(job.read(OUT_RECORD), "{}\n");
    assert_eq!(job.remote_at(BRANCH), remote);
    assert!(responder.requests().is_empty());

    let corrected = answering(1, fixed);
    job.write(SAVED, &corrected);
    responder.reply(200, "[]");
    script_reading_back(&responder, 1, &corrected);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED[2..]);
    assert_eq!(job.read(OUT_ADDRESS), corrected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_transcript_titled_with_another_round_stops_at_address() {
    let job = pushed("true");
    job.write(
        SAVED,
        &transcript(&answering(
            2,
            "[{ finding: F1, response: fixed, detail: Fixed. }]",
        )),
    );
    job.write(OUT_ADDRESS, "earlier\n");
    job.write(OUT_RECORD, "{}\n");
    let remote = job.remote_at(BRANCH);
    let ran = job.address("http://127.0.0.1:9", 1, &[]).await;
    assert_title_refused(&ran);
    assert_eq!(job.read(OUT_ADDRESS), "earlier\n");
    assert_eq!(job.read(OUT_RECORD), "{}\n");
    assert_eq!(job.remote_at(BRANCH), remote);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_resolution_stops_at_threads_and_a_rerun_does_not_reply_twice() {
    let job = pushed("true");
    let doc = answering(
        1,
        &format!("[{{ finding: F1, response: fixed, commit: \"{FIX}\", detail: Fixed. }}]"),
    );
    job.write(SAVED, &doc);
    let reply = format!("Fixed in {FIX} (address round 1).");
    let thread = [("PRRT_1", "msw-bee", raised("F1", 1))];
    let thread: Vec<(&str, &str, &str)> = thread
        .iter()
        .map(|(id, who, first)| (*id, *who, first.as_str()))
        .collect();
    let responder = Responder::start().await;
    responder.reply(200, open_pull());
    responder.reply(200, threads_page(&thread, None));
    responder.reply(200, thread_state(false, &raised("F1", 1)));
    // the reply landed, the resolve was refused
    responder.reply(
        200,
        json!({ "errors": [{ "type": "FORBIDDEN" }] }).to_string(),
    );
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_stopped(&ran, 1, "threads", 2);
    assert_eq!(recorded(&job, 1), DOCUMENTED[..8]);
    assert!(!writes_state(&responder.requests()));
    let first = responder.requests().len();

    responder.reply(200, open_pull());
    responder.reply(200, threads_page(&thread, None));
    responder.reply(200, thread_state(false, &reply));
    responder.reply(
        200,
        json!({ "data": { "resolveReviewThread": { "thread": { "isResolved": true } } } })
            .to_string(),
    );
    script_reading_back(&responder, 1, &doc);
    let ran = job.address(&responder.base, 1, &[]).await;
    assert_exit(&ran, 0);
    assert_eq!(ran.steps(), DOCUMENTED[8..]);
    let requests = responder.requests();
    let replies = graphql(&requests)
        .iter()
        .filter(|sent| {
            sent["query"]
                .as_str()
                .is_some_and(|q| q.contains("addPullRequestReviewThreadReply"))
        })
        .count();
    assert_eq!(replies, 1);
    let rerun = graphql(&requests[first..]);
    let resolve = rerun.last().expect("the resolve");
    assert!(
        resolve["query"]
            .as_str()
            .is_some_and(|q| q.starts_with("mutation") && !q.contains("Reply")),
        "{resolve}"
    );
    assert_eq!(resolve["variables"]["thread"], "PRRT_1");
}
