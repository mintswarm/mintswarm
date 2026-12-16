//! `tool landing-decision` run as the built binary in a sandbox repository whose
//! `.mintswarm/dogfood/` holds only the project setup file, committed at the root. For each
//! landing mode the tags `<mode>-base` hold a config in that mode and `<mode>-head` edits the
//! library on it;
//! `unrelated` is a root commit of its own. The landing floor's verdict is written by
//! `tool landing-floor` on the same case, so it is bound as the session's is.
//!
//! - auto (exit 0), human (exit 1) and their records, stdout and stderr;
//! - the mode rules: `human`, `--landing` under each mode, a lone `--landing-model`;
//! - the layers a missing verdict and mismatched facts make unusable;
//! - every unusable class: exit 2, no record even where a stale one was, one stderr line;
//! - the config at the base alone, the tripwire stubs, and no dogfood script.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{env, fs};

use mintswarm_domain::records::{Decision, LandingDecisionRecord, LayerStatus};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const CONFIG: &str = ".mintswarm/config.yaml";
const RECORD: &str = ".mintswarm/job/outputs/landing.json";
const VERDICT: &str = ".mintswarm/job/outputs/landing-floor.json";
const LANDING: &str = ".mintswarm/job/outputs/landing.md";
const LIB: &str = "crates/core/src/lib.rs";
const NEW: &str = "crates/core/src/new.rs";
const FACTS: &str = "cases/facts.json";
const PLAN: &str = "cases/plan.md";
const MODES: [&str; 4] = ["human", "shadow", "judged", "dangerously-auto"];

fn real_git() -> PathBuf {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is on PATH")
}

fn config(mode: &str, min_confidence: u32) -> String {
    format!(
        "components:
  core:
    paths: [\"crates/core/**\"]
pipeline:
  agent:
    harness: claude
    model: opus
    effort: high
  plan:
    approval:
      mode: shadow
      limits: {{ files: 10, lines: 500, new_files: 3 }}
  non_production: [\"**/tests/**\"]
  gates:
    run:
      - name: lint
        command: \"scripts/lint.sh\"
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    agent: {{ model: sonnet }}
    mode: {mode}
    min_confidence: {min_confidence}
    require_human:
      paths: [\"secrets/**\"]
    footprint: {{ lines_factor: 1.15 }}
"
    )
}

fn plan() -> String {
    format!(
        "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n\
         footprint: {{\"files\": [\"{LIB}\", \"{NEW}\"], \"new_files\": [\"{NEW}\"], \
         \"estimated_lines\": 100, \"production_lines\": 80, \"new_dependencies\": [], \
         \"external_steps\": [], \"gate_changes\": [], \"overridden_assumptions\": []}}\n\
         size: {{value: M, reasons: [One change.]}}\nglossary: {{terms: [], remove: []}}\n---\n# Plan\n\n## Steps\n1. Change it.\n"
    )
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The landing facts for `base` and `head`, a passing review at the head, green checks and a
/// human approval of the plan whose sha256 is `plan_sha`, with `pr: 1`.
fn facts(base: &str, head: &str, plan_sha: &str) -> String {
    serde_json::to_string_pretty(&json!({
        "tool": "mintswarm-landing-facts",
        "version": 3,
        "pr": 1,
        "issue": 2,
        "head": head,
        "base": base,
        "fetched_at": "2026-12-01T00:00:00Z",
        "checks": [
            { "name": "rust-test", "conclusion": "success", "source": "check-run", "app": "github-actions" }
        ],
        "gate_rounds": [],
        "review_rounds": [
            { "round": 1, "commit": head, "current": true, "verdict": "pass" }
        ],
        "steers": [],
        "review_requests": [],
        "approval": {
            "approver": "zmij",
            "approved_at": "2026-12-01T00:00:00Z",
            "approval_ref": null,
            "decision": {
                "path": "decision.json",
                "sha256": "e".repeat(64),
                "record": {
                    "tool": "mintswarm-approval-decision",
                    "approval": "plan",
                    "decision": "human",
                    "subject": { "plan": { "sha256": plan_sha } }
                }
            }
        }
    }))
    .expect("JSON")
        + "\n"
}

/// A landing document whose envelope holds `confidence` and `band`, with a doubt when the band
/// is `likely-safe`.
fn landing(confidence: u32, band: &str) -> String {
    let doubts = if band == "likely-safe" {
        r#"{"statement": "the stub is right", "consequence": "a wrong merge", "resolution": "read it"}"#
    } else {
        ""
    };
    format!(
        "---\nstatus: complete\nartefact: landing\nquestions: []\nreason: \"\"\nenvelope: \
         {{\"confidence\": {confidence}, \"band\": \"{band}\", \"hard_triggers\": [], \
         \"reason\": \"the change does what the plan says\", \"doubts\": [{doubts}]}}\n---\n\
         # Landing: x\n\nThe judgement.\n"
    )
}

/// The project setup file for the sandbox's repository on `master`, with both locations at the
/// in-tree definitions directory. It is committed at the root, since the floor and the decision
/// read it at the base commit.
fn setup() -> String {
    let location = mintswarm_config::DEFINITIONS_DIR;
    format!(
        "project: widgets
repositories:
  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: master }}
trackers:
  - {{ tracker_key: acme--widgets, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: master, path: {location} }}
  settings: {{ repo: acme/widgets, ref: master, path: {location} }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: acme--widgets
"
    )
}

struct Sandbox {
    dir: TempDir,
    repo: PathBuf,
    tmp: PathBuf,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = TempDir::new().expect("a temporary directory");
        let repo = dir.path().join("repo");
        let tmp = dir.path().join("tmpdir");
        fs::create_dir_all(repo.join("cases")).expect("the repository");
        fs::create_dir(&tmp).expect("a TMPDIR");
        let sandbox = Sandbox { dir, repo, tmp };
        sandbox.git(&["init", "-q", "-b", "master"]);
        sandbox.put(LIB, "fn a() {}\n");
        sandbox.put("scripts/lint.sh", "true\n");
        sandbox.put(mintswarm_config::SETUP_FILE, &setup());
        sandbox.commit(
            "start",
            &[LIB, "scripts/lint.sh", mintswarm_config::SETUP_FILE],
        );
        for mode in MODES {
            sandbox.git(&["checkout", "-q", "master"]);
            sandbox.git(&["checkout", "-q", "-b", &format!("{mode}-base")]);
            sandbox.put(CONFIG, &config(mode, 95));
            sandbox.commit(&format!("{mode} base"), &[CONFIG]);
            sandbox.git(&["checkout", "-q", "-b", &format!("{mode}-head")]);
            sandbox.put(LIB, "// a comment\nfn a() {}\nfn b() {}\n");
            sandbox.put(NEW, "fn c() {}\n");
            sandbox.commit(&format!("{mode} head"), &[LIB, NEW]);
        }
        sandbox.git(&["checkout", "-q", "--orphan", "unrelated"]);
        sandbox.git(&["rm", "-q", "-r", "--cached", "."]);
        sandbox.git(&["commit", "-q", "--allow-empty", "-m", "unrelated"]);

        sandbox.git(&["checkout", "-q", "-f", "master"]);
        sandbox.git(&["clean", "-q", "-f", "-d", "-e", "cases"]);
        sandbox.put(PLAN, &plan());
        assert_eq!(dogfood_entries(&sandbox), ["project-setup.yaml"]);
        sandbox
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new(real_git())
            .current_dir(&self.repo)
            .env_clear()
            .envs([
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_AUTHOR_NAME", "Ada"),
                ("GIT_AUTHOR_EMAIL", "ada@example.invalid"),
                ("GIT_COMMITTER_NAME", "Ada"),
                ("GIT_COMMITTER_EMAIL", "ada@example.invalid"),
            ])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim_end()
            .to_owned()
    }

    fn put(&self, path: &str, text: &str) {
        let file = self.repo.join(path);
        fs::create_dir_all(file.parent().expect("a parent")).expect("a directory");
        fs::write(file, text).expect("a file");
    }

    fn commit(&self, message: &str, paths: &[&str]) {
        let mut args = vec!["add", "--"];
        args.extend(paths);
        self.git(&args);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn commit_of(&self, reference: &str) -> String {
        self.git(&["rev-parse", &format!("{reference}^{{commit}}")])
    }

    /// Write the facts for `base` and `head`, bound to the plan.
    fn facts_for(&self, base: &str, head: &str) {
        let plan = fs::read(self.repo.join(PLAN)).expect("the plan");
        self.put(
            FACTS,
            &facts(&self.commit_of(base), &self.commit_of(head), &sha256(&plan)),
        );
    }

    fn record_path(&self) -> PathBuf {
        self.repo.join(RECORD)
    }

    fn command(&self, tool: &str, args: &[&str], path: &OsStr) -> Command {
        let mut command = Command::new(BIN);
        command
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("TMPDIR", &self.tmp)
            .args(["tool", tool, "--worktree", "."])
            .args(args);
        command
    }

    /// The landing floor on `base` and `head`, which writes the verdict the decision reads.
    fn floor(&self, base: &str, head: &str) {
        let output = self
            .command(
                "landing-floor",
                &[
                    "--plan",
                    PLAN,
                    "--components",
                    "core",
                    "--base",
                    base,
                    "--head",
                    head,
                    "--facts",
                    FACTS,
                ],
                &env::var_os("PATH").unwrap_or_default(),
            )
            .output()
            .expect("the floor runs");
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    }

    /// The facts and the floor's verdict for the case `mode`, and `landing` as the landing
    /// document when given.
    fn prepare(&self, mode: &str, landing: Option<&str>) {
        let (base, head) = (format!("{mode}-base"), format!("{mode}-head"));
        self.facts_for(&base, &head);
        // the floor refuses mode human, so its verdict is borrowed from shadow there
        if mode == "human" {
            self.facts_for("shadow-base", "shadow-head");
            self.floor("shadow-base", "shadow-head");
            self.facts_for(&base, &head);
        } else {
            self.floor(&base, &head);
        }
        let _ = fs::remove_file(self.repo.join(LANDING));
        if let Some(text) = landing {
            self.put(LANDING, text);
        }
    }

    /// The decision on `args` with `PATH` as given, after a stale record is written.
    fn run_with(&self, args: &[&str], path: &OsStr) -> Output {
        let record = self.record_path();
        fs::create_dir_all(record.parent().expect("a parent")).expect("the outputs");
        if !record.is_dir() {
            fs::write(&record, "{\"stale\": true}\n").expect("a stale record");
        }
        self.command("landing-decision", args, path)
            .output()
            .expect("the tool runs")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &env::var_os("PATH").unwrap_or_default())
    }

    fn text(&self) -> String {
        fs::read_to_string(self.record_path()).expect("a record")
    }

    fn record(&self) -> LandingDecisionRecord {
        serde_json::from_str(&self.text()).expect("a LandingDecisionRecord")
    }

    fn value(&self) -> Value {
        serde_json::from_str(&self.text()).expect("the record is JSON")
    }
}

/// The decision's arguments for the case `mode`, with `extra` after them.
fn args(mode: &str, extra: &[&str]) -> Vec<String> {
    let mut args: Vec<String> = [
        "--pr",
        "1",
        "--components",
        "core",
        "--plan",
        PLAN,
        "--base",
        &format!("{mode}-base"),
        "--head",
        &format!("{mode}-head"),
        "--facts",
        FACTS,
    ]
    .iter()
    .map(|arg| (*arg).to_owned())
    .collect();
    args.extend(extra.iter().map(|arg| (*arg).to_owned()));
    args
}

fn refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// `output` is an unusable run: exit 2, no record, no stdout and one `landing-decision: ` line.
fn assert_unusable(sandbox: &Sandbox, output: &Output, name: &str) -> String {
    let err = stderr(output);
    assert_eq!(output.status.code(), Some(2), "{name}: {err}");
    assert!(!sandbox.record_path().exists(), "{name}: a record is left");
    assert!(output.stdout.is_empty(), "{name}");
    assert_eq!(err.lines().count(), 1, "{name}: {err}");
    assert!(err.starts_with("landing-decision: "), "{name}: {err}");
    err
}

#[test]
fn a_judged_safe_change_is_auto_with_its_record_and_comment() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    let output = sandbox.run(&refs(&args(
        "judged",
        &["--landing", LANDING, "--landing-model", "sonnet"],
    )));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(record.tool, LandingDecisionRecord::TOOL);
    assert_eq!(record.version, LandingDecisionRecord::VERSION);
    assert_eq!(record.effective, Decision::Auto);
    assert_eq!(record.would_be, Decision::Auto);
    assert_eq!(record.mode.name(), "judged");
    assert_eq!(record.layers.floor.status, LayerStatus::Usable);
    assert_eq!(record.layers.judgement.status, LayerStatus::Usable);
    assert_eq!(
        record.subject.head.commit.0,
        sandbox.commit_of("judged-head")
    );
    assert_eq!(record.subject.base.reference, "judged-base");
    assert!(!record.acts);
    assert!(sandbox.text().ends_with("}\n"));
    let out = stdout(&output);
    assert!(out.starts_with("### Landing decision\n"), "{out}");
    assert!(out.contains("- **Effective decision:** `auto`"), "{out}");
    assert_eq!(
        stderr(&output),
        "landing decision: auto (mode judged, floor clean, judgement safe 97, would_be auto)\n"
    );
}

#[test]
fn a_low_confidence_is_human() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(85, "likely-safe")));
    let output = sandbox.run(&refs(&args("judged", &["--landing", LANDING])));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(record.effective, Decision::Human);
    assert_eq!(record.would_be, Decision::Human);
    assert!(stdout(&output).contains("- **Effective decision:** `human`"));
}

#[test]
fn shadow_is_human_with_the_would_be_recorded() {
    let sandbox = Sandbox::new();
    sandbox.prepare("shadow", Some(&landing(97, "safe")));
    let output = sandbox.run(&refs(&args("shadow", &["--landing", LANDING])));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(record.effective, Decision::Human);
    assert_eq!(record.would_be, Decision::Auto);
    assert!(stdout(&output).starts_with("### Shadow record: landing\n"));
}

#[test]
fn dangerously_auto_decides_on_the_floor_alone() {
    let sandbox = Sandbox::new();
    sandbox.prepare("dangerously-auto", None);
    let output = sandbox.run(&refs(&args("dangerously-auto", &[])));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(record.effective, Decision::Auto);
    assert_eq!(record.layers.judgement.status, LayerStatus::NotRun);
    assert_eq!(record.layers.judgement.path, "");
    // no warning line: stderr is decision.py's one line
    assert_eq!(stderr(&output).lines().count(), 1, "{}", stderr(&output));
}

#[test]
fn a_missing_verdict_and_facts_for_another_head_make_layers_unusable() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    fs::remove_file(sandbox.repo.join(VERDICT)).expect("the verdict");
    let output = sandbox.run(&refs(&args("judged", &["--landing", LANDING])));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(record.layers.floor.status, LayerStatus::Unusable);
    assert_eq!(record.effective, Decision::Human);

    sandbox.prepare("judged", Some(&landing(97, "safe")));
    sandbox.facts_for("judged-base", "shadow-head");
    let output = sandbox.run(&refs(&args("judged", &["--landing", LANDING])));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value = sandbox.value();
    assert_eq!(value["layers"]["floor"]["status"], "unusable");
    assert_eq!(value["subject"]["issue"], Value::Null);
}

#[test]
fn unrelated_histories_make_the_floor_unusable() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    let mut case = args("judged", &["--landing", LANDING]);
    case[9] = "unrelated".to_owned();
    let output = sandbox.run(&refs(&case));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(sandbox.record().layers.floor.status, LayerStatus::Unusable);
}

#[test]
fn the_mode_rules_refuse_with_exit_2() {
    let sandbox = Sandbox::new();
    sandbox.prepare("human", Some(&landing(97, "safe")));
    let output = sandbox.run(&refs(&args("human", &["--landing", LANDING])));
    assert_unusable(&sandbox, &output, "human");

    for mode in ["shadow", "judged"] {
        sandbox.prepare(mode, Some(&landing(97, "safe")));
        let output = sandbox.run(&refs(&args(mode, &[])));
        assert_unusable(&sandbox, &output, mode);
        let output = sandbox.run(&refs(&args(mode, &["--landing-model", "sonnet"])));
        assert_unusable(&sandbox, &output, mode);
    }

    sandbox.prepare("dangerously-auto", Some(&landing(97, "safe")));
    for extra in [
        vec!["--landing", LANDING],
        vec!["--landing-model", "sonnet"],
        vec!["--landing", LANDING, "--landing-model", "sonnet"],
    ] {
        let output = sandbox.run(&refs(&args("dangerously-auto", &extra)));
        assert_unusable(&sandbox, &output, &format!("{extra:?}"));
    }
}

#[test]
fn unusable_arguments_exit_2_and_leave_no_record() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    let good = args("judged", &["--landing", LANDING]);
    let with = |index: usize, value: &str| {
        let mut case = good.clone();
        case[index] = value.to_owned();
        case
    };
    let cases: Vec<(&str, Vec<String>)> = vec![
        ("pr zero", with(1, "0")),
        ("pr not a number", with(1, "x1")),
        ("pr past u64", with(1, "99999999999999999999")),
        ("head starting with -", with(9, "-judged-head")),
        ("base starting with -", with(7, "-judged-base")),
        ("unresolved head", with(9, "nosuch")),
        ("unresolved base", with(7, "nosuch")),
        ("unknown component", with(3, "nosuch")),
        ("missing plan", with(5, "cases/none.md")),
        (
            "unknown flag",
            [good.clone(), vec!["--extra".into(), "x".into()]].concat(),
        ),
        ("missing facts flag", good[..10].to_vec()),
    ];
    for (name, case) in &cases {
        let output = sandbox.run(&refs(case));
        assert_unusable(&sandbox, &output, name);
    }
}

#[test]
fn a_stale_record_that_cannot_be_deleted_is_exit_2() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    fs::create_dir_all(sandbox.record_path().join("inside")).expect("a directory in its place");
    let output = sandbox.run(&refs(&args("judged", &["--landing", LANDING])));
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).starts_with("landing-decision: "));
    assert!(output.stdout.is_empty());
}

#[test]
fn a_worktree_config_changes_neither_mode_nor_threshold() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    let case = args("judged", &["--landing", LANDING]);
    let output = sandbox.run(&refs(&case));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let plain = sandbox.text();
    // the worktree's config says shadow with a lower threshold, uncommitted
    sandbox.put(CONFIG, &config("shadow", 50));
    let output = sandbox.run(&refs(&case));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(record.mode.name(), "judged");
    assert_eq!(record.min_confidence, 95);
    assert_eq!(sandbox.text(), plain);
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("an executable");
}

/// With logging, failing stubs of `python3`, `yq`, `gh` and `bash` first on `PATH` and the real
/// `PATH` after them, the decision gives a record and no stub runs.
#[test]
fn spawns_nothing_but_git() {
    let sandbox = Sandbox::new();
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    let bin = sandbox.dir.path().join("bin");
    fs::create_dir(&bin).expect("a bin directory");
    let marker = sandbox.dir.path().join("ran");
    for stub in ["python3", "yq", "gh", "bash"] {
        script(
            &bin.join(stub),
            &format!("echo {stub} >> '{}'\nexit 1", marker.display()),
        );
    }
    let mut path = bin.into_os_string();
    path.push(":");
    path.push(env::var_os("PATH").unwrap_or_default());
    let output = sandbox.run_with(&refs(&args("judged", &["--landing", LANDING])), &path);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.record().effective, Decision::Auto);
    assert!(
        !marker.exists(),
        "a stub ran: {:?}",
        fs::read_to_string(&marker)
    );
}

/// The names in the sandbox's `.mintswarm/dogfood/`.
fn dogfood_entries(sandbox: &Sandbox) -> Vec<String> {
    fs::read_dir(sandbox.repo.join(".mintswarm/dogfood"))
        .expect("the dogfood directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// The command needs no dogfood script: its one input from `.mintswarm/dogfood/` is
/// `project-setup.yaml` at the base, which names where the config is read from (the approved plan,
/// assumption q1).
#[test]
fn works_with_no_dogfood_script() {
    let sandbox = Sandbox::new();
    assert_eq!(dogfood_entries(&sandbox), ["project-setup.yaml"]);
    sandbox.prepare("judged", Some(&landing(97, "safe")));
    let output = sandbox.run(&refs(&args("judged", &["--landing", LANDING])));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.record().effective, Decision::Auto);
}
