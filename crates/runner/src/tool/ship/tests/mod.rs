//! `tool ship`, called in-process through `run_with` on temporary repositories: a job checkout, a
//! bare `file://` remote standing for GitHub, a bee config and `HOME` of their own, gate slots and
//! kept rounds in directories of their own, and the scripted responder standing for the API. Each
//! run happens on a blocking thread of a multi-thread test runtime, so ship's own runtime does
//! not nest in the test's. Failures are checked by exit class, ship's own wording, the remote's
//! refs and the requests sent, never by git's text.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::time::format_utc_seconds;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::test_fixtures::writes::{ARTIFACT_CREATED, ARTIFACT_UPDATED, REFUSED};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Settings, closing_line, pipeline_state, read_status, run_with, steps};
use crate::exec::git::tests::fixture_command;

/// The bee's slug and bot user id in the fixtures.
const SLUG: &str = "msw-bee";
const BOT_ID: u64 = 4242;
/// The token in the fixtures' environment.
const TOKEN: &str = "ghs_sh1pFixtureT0ken";
/// The job branch.
const BRANCH: &str = "mintswarm/1-job";
/// The PR's title.
const TITLE: &str = "feat(runner): the job";
/// The fixed clock, 2026-12-02 in UTC.
const NOW: u64 = 1_796_220_000;

const LOOKUP_PATH: &str =
    "/repos/acme/widgets/pulls?state=open&head=acme%3Amintswarm%2F1-job&per_page=100&page=1";
const PULLS_PATH: &str = "/repos/acme/widgets/pulls";
const LIST_PATH: &str = "/repos/acme/widgets/issues/1/artifacts?per_page=100&page=1";
const ARTIFACTS_PATH: &str = "/repos/acme/widgets/issues/1/artifacts";
const STATE_PATH: &str = "/repos/acme/widgets/issues/1/artifacts/1";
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

/// Someone who writes commits.
#[derive(Clone, Copy)]
struct Who {
    name: &'static str,
    email: &'static str,
}

const ADA: Who = Who {
    name: "Ada Lovelace",
    email: "ada@example.com",
};
const BOT: Who = Who {
    name: "msw-bee[bot]",
    email: "4242+msw-bee[bot]@users.noreply.github.com",
};

/// A config valid for `load_repo_config`, whose one gate runs `gate`, with the state written as a
/// label and the issue status left alone, so the label write is the last request.
fn config(gate: &str) -> String {
    format!(
        "components:
  runner:
    paths: [\"src/**\"]
tracker:
  state:
    source: labels
    field: msw-state
    label: \"msw-state:{{option}}\"
    status: off
    options:
      - {{ name: none }}
      - {{ name: queued }}
      - {{ name: blocked }}
      - {{ name: planning }}
      - {{ name: awaiting approval }}
      - {{ name: plan approved }}
      - {{ name: implementing }}
      - {{ name: in review }}
      - {{ name: awaiting merge }}
      - {{ name: done }}
  plan_verdict:
    source: field
    field: msw-plan
    label: \"msw-plan:{{option}}\"
  short_title:
    source: labels
    field: msw-short-title
    label: \"msw-short-title:{{option}}\"
pipeline:
  plan:
    approval:
      mode: human
      limits: {{ files: 10, lines: 500, new_files: 3 }}
  landing:
    mode: human
    footprint: {{ lines_factor: 1.5 }}
  gates:
    run:
      - name: check
        command: \"{gate}\"
"
    )
}

/// What a run gave.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Ran {
    /// The names on the `step <name>: ` lines, in order.
    fn steps(&self) -> Vec<&str> {
        self.stdout
            .lines()
            .filter_map(|line| line.strip_prefix("step "))
            .filter_map(|line| line.split_once(':').map(|(name, _)| name))
            .collect()
    }
}

/// A job: a bare remote holding `master` with the config and `status.txt`, a checkout on
/// [`BRANCH`] forked from it with `src.txt` staged, the job's files, and a bee config.
struct Job {
    dir: TempDir,
    env: HashMap<String, OsString>,
    /// The commit the job branch forked from.
    fork: String,
}

impl Job {
    /// A job whose one gate runs `gate`.
    fn new(gate: &str) -> Job {
        let dir = TempDir::new().expect("a temporary directory");
        let mut job = Job {
            dir,
            env: HashMap::new(),
            fork: String::new(),
        };
        run(
            job.dir.path(),
            &["init", "--quiet", "--bare", "remote.git"],
            ADA,
        );
        std::fs::create_dir_all(job.home()).expect("HOME");
        std::fs::create_dir_all(job.slots()).expect("the slot root");
        std::fs::write(
            job.bee_config(),
            format!(
                r#"{{"app_id": 1, "slug": "{SLUG}", "client_id": "Iv1.fixture", "keychain_service": "mintswarm-bee", "bot_user_id": {BOT_ID}}}"#
            ),
        )
        .expect("the bee config");
        for (name, value) in [
            ("MSW_TOKEN", OsString::from(TOKEN)),
            ("HOME", job.home().into()),
            ("MSW_APP_CONFIG", job.bee_config().into()),
            ("MSW_GATE_SLOTS", "1".into()),
            ("MSW_GATE_WAIT_SECS", "60".into()),
        ] {
            job.env.insert(name.to_owned(), value);
        }
        run(
            job.dir.path(),
            &["init", "--quiet", "-b", "master", "work"],
            ADA,
        );
        job.fork = job.commit(
            &[
                (".mintswarm/config.yaml", Some(config(gate).as_str())),
                ("status.txt", Some("bad\n")),
                ("README", Some("hello\n")),
            ],
            ADA,
        );
        let remote = job.remote_url();
        job.git(&["push", "--quiet", &remote, "HEAD:refs/heads/master"]);
        job.git(&["checkout", "--quiet", "-b", BRANCH]);
        job.stage("src.txt", "work\n");
        for (path, text) in [
            (
                ".mintswarm/job/inputs/issue.md",
                "# feat(runner): the job\n",
            ),
            (
                ".mintswarm/job/inputs/artefacts/plan.md",
                "# Plan: the job\n",
            ),
            (
                ".mintswarm/job/saved/handoff.md",
                "# Handoff: the job\n\nDone.\n",
            ),
            (".mintswarm/job/saved/body.md", "The body.\n"),
        ] {
            job.write(path, text);
        }
        job
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn bee_config(&self) -> PathBuf {
        self.home().join("bee-app.json")
    }

    fn slots(&self) -> PathBuf {
        self.dir.path().join("slots")
    }

    fn rounds(&self) -> PathBuf {
        self.dir.path().join("rounds")
    }

    fn remote(&self) -> PathBuf {
        self.dir.path().join("remote.git")
    }

    fn remote_url(&self) -> String {
        format!("file://{}", self.remote().display())
    }

    /// `relative` in the checkout.
    fn path(&self, relative: &str) -> PathBuf {
        self.work().join(relative)
    }

    fn write(&self, relative: &str, text: &str) {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        std::fs::write(path, text).expect("the file");
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.path(relative))
            .unwrap_or_else(|error| panic!("{relative}: {error}"))
    }

    /// Writes `relative` and stages it.
    fn stage(&self, relative: &str, text: &str) {
        self.write(relative, text);
        self.git(&["add", "--", relative]);
    }

    /// Fixture git in the checkout, as Ada; its standard output.
    fn git(&self, args: &[&str]) -> String {
        run(&self.work(), args, ADA)
    }

    /// Writes `files`, stages them and commits as `who`; the new commit's id.
    fn commit(&self, files: &[(&str, Option<&str>)], who: Who) -> String {
        for (path, text) in files {
            match text {
                Some(text) => self.stage(path, text),
                None => {
                    self.git(&["rm", "--quiet", "--", path]);
                }
            }
        }
        run(&self.work(), &["commit", "--quiet", "-m", "change"], who);
        self.head()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    /// The parent of `commit`.
    fn parent(&self, commit: &str) -> String {
        self.git(&["rev-parse", &format!("{commit}^")])
    }

    /// The number of commits on the job branch.
    fn count(&self) -> String {
        self.git(&["rev-list", "--count", "HEAD"])
    }

    /// Commits `files` on the remote's `master` from a clone of it, as Ada; the new commit.
    fn advance_master(&self, files: &[(&str, &str)]) -> String {
        let other = self.dir.path().join("other");
        if !other.exists() {
            run(
                self.dir.path(),
                &[
                    "clone",
                    "--quiet",
                    "--branch",
                    "master",
                    &self.remote().display().to_string(),
                    "other",
                ],
                ADA,
            );
        }
        for (path, text) in files {
            let file = other.join(path);
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("the parent");
            std::fs::write(&file, text).expect("the file");
            run(&other, &["add", "--", path], ADA);
        }
        run(&other, &["commit", "--quiet", "-m", "master moves"], ADA);
        run(&other, &["push", "--quiet", "origin", "HEAD:master"], ADA);
        run(&other, &["rev-parse", "HEAD"], ADA)
    }

    /// Where `branch` is on the remote, if anywhere.
    fn remote_at(&self, branch: &str) -> Option<String> {
        let output = fixture_command(Some(&self.remote()))
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .output()
            .expect("git runs");
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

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

    /// The command line with `--local-gates --rounds DIR`.
    fn local_gates(&self) -> Vec<String> {
        vec![
            "--local-gates".to_owned(),
            "--rounds".to_owned(),
            self.rounds().display().to_string(),
        ]
    }

    /// Runs ship in the checkout with `extra`, against the API at `api`.
    async fn ship(&self, api: &str, extra: &[String]) -> Ran {
        let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
        let argv = self.argv(&extra);
        let env = self.env.clone();
        let cwd = self.work();
        let remote = self.remote_url();
        let slots = self.slots();
        let api = api.to_owned();
        tokio::task::spawn_blocking(move || {
            let lookup = |name: &str| env.get(name).cloned();
            let converter = Stdio::null;
            let clock = || UNIX_EPOCH + Duration::from_secs(NOW);
            let settings = Settings {
                api_base: &api,
                slot_root: &slots,
                prune: false,
                converter_output: &converter,
                remote_url: Some(&remote),
                clock: &clock,
            };
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            let outcome = run_with(&argv, &cwd, &lookup, &settings, &mut stdout, &mut stderr);
            Ran {
                code: mintswarm_rules::exit::code(&outcome),
                stdout: String::from_utf8(stdout).expect("UTF-8"),
                stderr: String::from_utf8(stderr).expect("UTF-8"),
            }
        })
        .await
        .expect("the run's thread")
    }
}

/// Fixture git in `dir` as `who`; its standard output, trimmed. It must succeed.
fn run(dir: &Path, args: &[&str], who: Who) -> String {
    let output = command(dir, who).args(args).output().expect("git runs");
    assert!(
        output.status.success(),
        "fixture git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8")
        .trim()
        .to_owned()
}

fn command(dir: &Path, who: Who) -> Command {
    let mut command = fixture_command(None);
    command
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", who.name)
        .env("GIT_AUTHOR_EMAIL", who.email)
        .env("GIT_COMMITTER_NAME", who.name)
        .env("GIT_COMMITTER_EMAIL", who.email);
    command
}

/// The issue's artefact list, holding the artefacts named in `names`, numbered from 1.
fn artefacts(names: &[&str]) -> String {
    let listed: Vec<Value> = names
        .iter()
        .zip(1u64..)
        .map(|(name, number)| {
            json!({
                "id": 154_963 + number,
                "number": number,
                "name": name,
                "body": "# An artefact",
                "html_url": format!("https://github.com/acme/widgets/issues/1/artifacts/{number}"),
            })
        })
        .collect();
    Value::from(listed).to_string()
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

/// The issue with these label names.
fn issue(labels: &[&str]) -> String {
    let labels: Vec<Value> = labels.iter().map(|name| json!({ "name": name })).collect();
    json!({ "number": 1, "node_id": "I_kwDOAcme1", "labels": labels, "status": null }).to_string()
}

/// Scripts the replies of a run from the `pr` step to the end, the PR opened when `opened`.
fn script_from_pr(responder: &Responder, opened: bool) {
    let both = artefacts(&["Pipeline state", "Handoff"]);
    if opened {
        responder.reply(200, "[]");
        responder.reply(201, CREATED_PULL);
    } else {
        responder.reply(200, open_pull());
    }
    // handoff-artefact
    responder.reply(200, artefacts(&["Pipeline state"]));
    responder.reply(201, ARTIFACT_CREATED);
    responder.reply(200, both.clone());
    // pipeline-state
    responder.reply(200, open_pull());
    responder.reply(200, both.clone());
    responder.reply(
        200,
        json!({ "artifact": { "name": "Pipeline state", "body": STATE } }).to_string(),
    );
    responder.reply(200, both.clone());
    responder.reply(200, ARTIFACT_UPDATED);
    responder.reply(200, both);
    // state
    responder.reply(200, issue(&["mintswarm"]));
    responder.reply(200, "[]");
}

/// The requests of a run from the `pr` step to the end, the PR opened when `opened`.
fn requests_from_pr(opened: bool) -> Vec<(String, String)> {
    let mut pairs = vec![("GET", LOOKUP_PATH)];
    if opened {
        pairs.push(("POST", PULLS_PATH));
    }
    pairs.extend([
        ("GET", LIST_PATH),
        ("POST", ARTIFACTS_PATH),
        ("GET", LIST_PATH),
        ("GET", LOOKUP_PATH),
        ("GET", LIST_PATH),
        ("GET", STATE_PATH),
        ("GET", LIST_PATH),
        ("PATCH", STATE_PATH),
        ("GET", LIST_PATH),
        ("GET", ISSUE_PATH),
        ("POST", LABELS_PATH),
    ]);
    pairs
        .into_iter()
        .map(|(method, path)| (method.to_owned(), path.to_owned()))
        .collect()
}

fn methods_and_paths(requests: &[Request]) -> Vec<(String, String)> {
    requests
        .iter()
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect()
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).expect("a JSON body")
}

/// Assert `ran` exited `code`, showing its output otherwise.
fn assert_exit(ran: &Ran, code: u8) {
    assert_eq!(
        ran.code, code,
        "stdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
}

/// Assert that a run stopped at `step` with exit `code`, as the driver's line says.
fn assert_stopped(ran: &Ran, step: &str, code: u8) {
    assert_exit(ran, code);
    assert!(
        ran.stderr
            .contains(&format!("ship: stopped at step {step} (exit {code})")),
        "{}",
        ran.stderr
    );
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
    assert_eq!(
        job.read(".mintswarm/job/outputs/handoff.md"),
        "# Handoff: the job\n\nDone.\n"
    );
    assert_eq!(
        job.read(".mintswarm/job/inputs/base-config.yaml"),
        config("true")
    );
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
    assert_eq!(body(&requests[3])["name"], "Handoff");
    let date = format_utc_seconds(NOW);
    let state = body(&requests[9]);
    assert_eq!(
        state["body"],
        format!(
            "# Pipeline state\n\n**Status:** Reviewing, round 1 (PR #42); the implement stage runs.\n\n| Date | Event |\n| --- | --- |\n| 2026-12-01 | Plan approved |\n| {} | Implemented; committed by the runner; local gates passed; pushed; draft PR #42; review round 1 dispatched |\n",
            &date[..10]
        )
    );
    let last = requests.last().expect("a request");
    assert_eq!(body(last), json!({ "labels": ["msw-state:in review"] }));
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
        body(&responder.requests()[9])["body"]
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
fn a_rename_record_s_original_path_is_not_an_entry() {
    let status = read_status(b"R  new.txt\0?? old name\0?? stray.txt\0 M edited\0");
    assert_eq!(status.staged, 1);
    assert_eq!(status.untracked, vec![b"stray.txt".to_vec()]);
    assert_eq!(status.unstaged, vec![b"edited".to_vec()]);
    let status = read_status(b"UU both\0?? .mintswarm/job/x\0?? a/__pycache__/b.pyc\0");
    assert_eq!(status.unmerged, vec![b"both".to_vec()]);
    assert!(status.untracked.is_empty());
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
