//! `tool landing-floor` run as the built binary in a sandbox repository whose `.mintswarm/dogfood/`
//! holds only the project setup file, which every base commit holds too. The tag `base` holds a
//! config with a `lines_factor` of 1.15, no `.github/workflows` and landing mode `shadow`; `clean`
//! edits the library with a comment line and adds a file; `binary` adds a binary file to that;
//! `loose` adds a file over the base's line limits and loosens the config at the head; `sub` adds a
//! gitlink with a `.gitmodules` `ignore = all`; `humanbase` is a base under landing mode `human` with `humanhead` on it; `noconfig` is a root commit without a config with
//! `noconfighead` on it.
//!
//! - the clean and the hit run: exit codes, stdout lines and a record that deserialises;
//! - every unusable class: exit 2, no verdict even where a stale one was, one stderr line;
//! - the hardening: the config at the base alone, the environment, `diff.external`, `.gitmodules`
//!   and a head the base contains;
//! - the facts refusals, the tripwire stubs, and no dogfood script.

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{env, fs};

use mintswarm_domain::records::LandingFloorRecord;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const CONFIG: &str = ".mintswarm/config.yaml";
const VERDICT: &str = ".mintswarm/job/outputs/landing-floor.json";
const LIB: &str = "crates/core/src/lib.rs";
const NEW: &str = "crates/core/src/new.rs";
const LONG: &str = "crates/core/src/long.rs";
const BINARY: &str = "crates/core/logo.png";
const FACTS: &str = "cases/facts.json";

fn real_git() -> PathBuf {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is on PATH")
}

fn config(mode: &str, lines_factor: &str) -> String {
    format!(
        "components:
  core:
    paths: [\"crates/core/**\"]
pipeline:
  plan:
    approval:
      mode: shadow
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
    mode: {mode}
    footprint: {{ lines_factor: {lines_factor} }}
"
    )
}

/// A plan whose frontmatter footprint declares `files` and `new_files`, in the footprint's key
/// order.
fn plan(files: &[&str], new_files: &[&str]) -> String {
    let list = |paths: &[&str]| serde_json::to_string(paths).expect("JSON");
    format!(
        "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n\
         footprint: {{\"files\": {}, \"new_files\": {}, \"estimated_lines\": 100, \
         \"production_lines\": 80, \"new_dependencies\": [], \"external_steps\": [], \
         \"gate_changes\": [], \"overridden_assumptions\": []}}\n\
         size: {{value: M, reasons: [One change.]}}\nglossary: {{terms: [], remove: []}}\n---\n# Plan\n\n## Steps\n1. Change it.\n",
        list(files),
        list(new_files)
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

/// The project setup file for the sandbox's repository on `master`, with both locations at the
/// in-tree definitions directory. It is committed in the base and in `noconfig`, since the floor
/// reads it at the base commit.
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
        sandbox.put(CONFIG, &config("shadow", "1.15"));
        sandbox.put(LIB, "fn a() {}\n");
        sandbox.put("scripts/lint.sh", "true\n");
        sandbox.put(mintswarm_config::SETUP_FILE, &setup());
        sandbox.commit(
            "base",
            &[CONFIG, LIB, "scripts/lint.sh", mintswarm_config::SETUP_FILE],
        );
        sandbox.git(&["tag", "base"]);

        sandbox.git(&["checkout", "-q", "-b", "clean"]);
        sandbox.put(LIB, "// a comment\nfn a() {}\nfn b() {}\n");
        sandbox.put(NEW, "fn c() {}\n");
        sandbox.commit("clean", &[LIB, NEW]);

        sandbox.git(&["checkout", "-q", "-b", "binary"]);
        sandbox.put(BINARY, "\u{0}logo\n");
        sandbox.commit("binary", &[BINARY]);

        sandbox.git(&["checkout", "-q", "clean"]);
        sandbox.git(&["checkout", "-q", "-b", "sub"]);
        sandbox.put(".gitmodules", "[submodule \"vendor/sub\"]\n\tpath = vendor/sub\n\turl = https://example.invalid/sub\n\tignore = all\n");
        sandbox.git(&[
            "update-index",
            "--add",
            "--cacheinfo",
            "160000,0123456789abcdef0123456789abcdef01234567,vendor/sub",
        ]);
        sandbox.commit("sub", &[".gitmodules"]);

        sandbox.git(&["checkout", "-q", "base"]);
        sandbox.git(&["checkout", "-q", "-b", "loose"]);
        sandbox.put(CONFIG, &config("judged", "100"));
        sandbox.put(LONG, &"fn d() {}\n".repeat(200));
        sandbox.commit("loose", &[CONFIG, LONG]);

        sandbox.git(&["checkout", "-q", "base"]);
        sandbox.git(&["checkout", "-q", "-b", "humanbase"]);
        sandbox.put(CONFIG, &config("human", "1.15"));
        sandbox.commit("human base", &[CONFIG]);
        sandbox.git(&["checkout", "-q", "-b", "humanhead"]);
        sandbox.put(LIB, "fn a() {}\nfn b() {}\n");
        sandbox.commit("human head", &[LIB]);

        sandbox.git(&["checkout", "-q", "--orphan", "noconfig"]);
        sandbox.git(&["rm", "-q", "-r", "--cached", "."]);
        sandbox.commit("noconfig", &[mintswarm_config::SETUP_FILE]);
        sandbox.git(&["checkout", "-q", "-b", "noconfighead"]);
        sandbox.git(&["commit", "-q", "--allow-empty", "-m", "noconfig head"]);

        sandbox.git(&["checkout", "-q", "-f", "master"]);
        sandbox.git(&["clean", "-q", "-f", "-d", "-e", "cases"]);
        sandbox.write("cases/plan.md", &plan(&[LIB, NEW], &[NEW]));
        sandbox.write("cases/loose.md", &plan(&[CONFIG, LONG], &[LONG]));
        sandbox.write(
            "cases/sub.md",
            &plan(
                &[LIB, NEW, ".gitmodules", "vendor/sub"],
                &[NEW, ".gitmodules", "vendor/sub"],
            ),
        );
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

    fn write(&self, path: &str, text: &str) {
        self.put(path, text);
    }

    fn commit_of(&self, reference: &str) -> String {
        self.git(&["rev-parse", &format!("{reference}^{{commit}}")])
    }

    /// Write the facts for `base` and `head`, bound to the plan at `plan`.
    fn facts_for(&self, base: &str, head: &str, plan: &str) {
        let plan = fs::read(self.repo.join(plan)).expect("the plan");
        self.write(
            FACTS,
            &facts(&self.commit_of(base), &self.commit_of(head), &sha256(&plan)),
        );
    }

    fn verdict(&self) -> PathBuf {
        self.repo.join(VERDICT)
    }

    /// The tool on `args` with `PATH` as given and `envs` added, after a stale verdict is
    /// written.
    fn run_with(&self, args: &[&str], path: &OsStr, envs: &[(&str, &str)]) -> Output {
        let verdict = self.verdict();
        fs::create_dir_all(verdict.parent().expect("a parent")).expect("the outputs");
        if !verdict.is_dir() {
            fs::write(&verdict, "{\"stale\": true}\n").expect("a stale verdict");
        }
        Command::new(BIN)
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("TMPDIR", &self.tmp)
            .envs(envs.iter().copied())
            .args(["tool", "landing-floor", "--worktree", "."])
            .args(args)
            .output()
            .expect("the tool runs")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &env::var_os("PATH").unwrap_or_default(), &[])
    }

    /// The tool on the case `plan`, `base` and `head`, with the facts for them.
    fn case(&self, plan: &str, base: &str, head: &str) -> Output {
        self.facts_for(base, head, plan);
        self.run(&args(plan, base, head, FACTS))
    }

    fn text(&self) -> String {
        fs::read_to_string(self.verdict()).expect("a verdict")
    }

    fn record(&self) -> Value {
        serde_json::from_str(&self.text()).expect("the verdict is JSON")
    }
}

fn args<'a>(plan: &'a str, base: &'a str, head: &'a str, facts: &'a str) -> Vec<&'a str> {
    vec![
        "--plan",
        plan,
        "--components",
        "core",
        "--base",
        base,
        "--head",
        head,
        "--facts",
        facts,
    ]
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The rule results of a record, by rule.
fn results(record: &Value) -> Vec<(String, String)> {
    record["rules"]
        .as_array()
        .expect("rules")
        .iter()
        .map(|rule| {
            (
                rule["rule"].as_str().expect("a rule").to_owned(),
                rule["result"].as_str().expect("a result").to_owned(),
            )
        })
        .collect()
}

fn result_of(record: &Value, name: &str) -> String {
    results(record)
        .into_iter()
        .find(|(rule, _)| rule == name)
        .map(|(_, result)| result)
        .unwrap_or_else(|| panic!("no rule {name}"))
}

#[test]
fn a_clean_run_exits_0_with_a_record_that_deserialises() {
    let sandbox = Sandbox::new();
    let output = sandbox.case("cases/plan.md", "base", "clean");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(output.stderr.is_empty(), "{}", stderr(&output));
    let out = stdout(&output);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 7, "{out}");
    assert!(
        lines[..6].iter().all(|line| line.starts_with("clean   ")),
        "{out}"
    );
    assert_eq!(lines[0], "clean   footprint");
    assert_eq!(lines[6], "floor: clean");
    let record: LandingFloorRecord =
        serde_json::from_str(&sandbox.text()).expect("a LandingFloorRecord");
    assert_eq!(record.tool, LandingFloorRecord::TOOL);
    assert_eq!(record.version, LandingFloorRecord::VERSION);
    assert_eq!(record.head.commit.0, sandbox.commit_of("clean"));
    assert_eq!(record.head.reference, "clean");
    assert_eq!(record.base.commit.0, sandbox.commit_of("base"));
    assert_eq!(record.merge_base.0, sandbox.commit_of("base"));
    assert_eq!(record.mode.name(), "shadow");
    assert_eq!(record.plan.path, "cases/plan.md");
    assert_eq!(record.facts.path, FACTS);
    assert!(sandbox.text().ends_with("}\n"));
}

#[test]
fn a_hit_exits_1_with_the_record() {
    let sandbox = Sandbox::new();
    let output = sandbox.case("cases/plan.md", "base", "binary");
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let out = stdout(&output);
    assert!(out.ends_with("floor: hit\n"), "{out}");
    assert!(out.contains(&format!("hit     size: {BINARY}")), "{out}");
    let record = sandbox.record();
    assert_eq!(record["verdict"], "hit");
    assert_eq!(result_of(&record, "size"), "hit");
}

#[test]
fn unusable_inputs_exit_2_and_leave_no_verdict() {
    let sandbox = Sandbox::new();
    sandbox.facts_for("base", "clean", "cases/plan.md");
    sandbox.write("cases/malformed.json", "{\"tool\": ");
    let mut extra = args("cases/plan.md", "base", "clean", FACTS);
    extra.extend(["--extra", "x"]);
    let cases: Vec<(&str, Vec<&str>)> = vec![
        ("unknown flag", extra),
        (
            "missing facts",
            args("cases/plan.md", "base", "clean", FACTS)[..8].to_vec(),
        ),
        (
            "head starting with -",
            args("cases/plan.md", "base", "-clean", FACTS),
        ),
        (
            "base starting with -",
            args("cases/plan.md", "-base", "clean", FACTS),
        ),
        (
            "unresolved base",
            args("cases/plan.md", "nosuch", "clean", FACTS),
        ),
        (
            "unresolved head",
            args("cases/plan.md", "base", "nosuch", FACTS),
        ),
        (
            "malformed facts",
            args("cases/plan.md", "base", "clean", "cases/malformed.json"),
        ),
        (
            "missing facts file",
            args("cases/plan.md", "base", "clean", "cases/none.json"),
        ),
        (
            "missing plan",
            args("cases/none.md", "base", "clean", FACTS),
        ),
    ];
    for (name, case) in &cases {
        let output = sandbox.run(case);
        let err = stderr(&output);
        assert_eq!(output.status.code(), Some(2), "{name}: {err}");
        assert!(!sandbox.verdict().exists(), "{name}: a verdict is left");
        assert!(output.stdout.is_empty(), "{name}");
        assert_eq!(err.lines().count(), 1, "{name}: {err}");
        assert!(err.starts_with("landing-floor: "), "{name}: {err}");
    }
    let output = sandbox.run(&args("cases/plan.md", "base", "-clean", FACTS));
    assert_eq!(
        stderr(&output),
        "landing-floor: --head must not start with '-': '-clean'\n"
    );
    let output = sandbox.run(&args("cases/plan.md", "base", "nosuch", FACTS));
    assert_eq!(
        stderr(&output),
        "landing-floor: head ref 'nosuch' does not resolve to a commit\n"
    );

    // no config at the base, and mode human, each with facts of their own
    for (base, head, wanted) in [
        ("noconfig", "noconfighead", "no .mintswarm/config.yaml at"),
        (
            "humanbase",
            "humanhead",
            "mode human: the landing floor does not run",
        ),
    ] {
        let output = sandbox.case("cases/plan.md", base, head);
        let err = stderr(&output);
        assert_eq!(output.status.code(), Some(2), "{base}: {err}");
        assert!(!sandbox.verdict().exists(), "{base}");
        assert!(output.stdout.is_empty(), "{base}");
        assert!(err.contains(wanted), "{base}: {err}");
    }
}

#[test]
fn a_stale_verdict_is_removed_before_the_arguments_are_read() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["--bogus"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(!sandbox.verdict().exists());
    assert!(stderr(&output).starts_with("landing-floor: unknown argument '--bogus'; usage: "));
}

#[test]
fn a_stale_verdict_that_cannot_be_deleted_is_exit_2() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.verdict().join("inside")).expect("a directory in its place");
    let output = sandbox.case("cases/plan.md", "base", "clean");
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stderr(&output),
        "landing-floor: cannot delete the stale verdict .mintswarm/job/outputs/landing-floor.json\n"
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn a_loosened_config_in_the_worktree_or_at_the_head_changes_nothing() {
    let sandbox = Sandbox::new();
    let output = sandbox.case("cases/loose.md", "base", "loose");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let record = sandbox.record();
    // the head's config says judged and a factor no change passes; the base's is read
    assert_eq!(record["mode"], "shadow");
    let evidence: Vec<&str> = record["evidence"]
        .as_array()
        .expect("evidence")
        .iter()
        .map(|line| line.as_str().expect("a line"))
        .collect();
    assert_eq!(evidence.len(), 2, "{evidence:?}");
    assert!(
        evidence
            .iter()
            .all(|line| line.ends_with(" × lines_factor 1.15)")),
        "{evidence:?}"
    );
    let plain = sandbox.text();

    // the worktree's config loosened too, uncommitted
    sandbox.put(CONFIG, &config("judged", "100"));
    let output = sandbox.run(&args("cases/loose.md", "base", "loose", FACTS));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.text(), plain);
}

#[test]
fn git_config_parameters_change_nothing() {
    let sandbox = Sandbox::new();
    let output = sandbox.case("cases/plan.md", "base", "clean");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let plain = sandbox.text();
    let marker = sandbox.dir.path().join("external-ran");
    let external = sandbox.dir.path().join("external.sh");
    script(&external, &format!("touch '{}'", marker.display()));
    let attributes = sandbox.dir.path().join("attributes");
    fs::write(&attributes, "*.rs -diff\n").expect("an attributes file");
    let parameters = format!(
        "'diff.noprefix'='true' 'diff.context'='7' 'diff.external'='{}' 'core.attributesFile'='{}'",
        external.display(),
        attributes.display()
    );
    let output = sandbox.run_with(
        &args("cases/plan.md", "base", "clean", FACTS),
        &env::var_os("PATH").unwrap_or_default(),
        &[("GIT_CONFIG_PARAMETERS", &parameters)],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.text(), plain);
    assert!(!marker.exists(), "the external diff ran");
}

#[test]
fn a_diff_external_setting_changes_nothing() {
    let sandbox = Sandbox::new();
    let output = sandbox.case("cases/plan.md", "base", "clean");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let plain = sandbox.text();
    let marker = sandbox.dir.path().join("external-ran");
    let external = sandbox.dir.path().join("external.sh");
    script(&external, &format!("touch '{}'", marker.display()));
    sandbox.git(&["config", "diff.external", external.to_str().expect("UTF-8")]);
    sandbox.git(&["config", "diff.noprefix", "true"]);
    let output = sandbox.run(&args("cases/plan.md", "base", "clean", FACTS));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.text(), plain);
    assert!(!marker.exists(), "the external diff ran");
}

#[test]
fn a_gitmodules_ignore_setting_hides_no_gitlink() {
    let sandbox = Sandbox::new();
    // the worktree's .gitmodules says ignore too
    sandbox.put(
        ".gitmodules",
        "[submodule \"vendor/sub\"]\n\tpath = vendor/sub\n\turl = https://example.invalid/sub\n\tignore = all\n",
    );
    sandbox.git(&["config", "diff.ignoreSubmodules", "all"]);
    let output = sandbox.case("cases/sub.md", "base", "sub");
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let record = sandbox.record();
    assert_eq!(result_of(&record, "size"), "hit");
    let reasons = &record["rules"]
        .as_array()
        .expect("rules")
        .iter()
        .find(|rule| rule["rule"] == "size")
        .expect("size")["reasons"];
    assert!(reasons.to_string().contains("vendor/sub"), "{reasons}");
}

#[test]
fn a_head_the_base_contains_is_exit_2() {
    let sandbox = Sandbox::new();
    let output = sandbox.case("cases/plan.md", "clean", "base");
    let err = stderr(&output);
    assert_eq!(output.status.code(), Some(2), "{err}");
    assert!(err.contains("there is no change to judge"), "{err}");
    assert!(!sandbox.verdict().exists());
}

fn refused_facts(sandbox: &Sandbox, facts: &str) {
    let output = sandbox.run(&args("cases/plan.md", "base", "clean", facts));
    assert_eq!(output.status.code(), Some(2), "{}", stderr(&output));
    assert_eq!(
        stderr(&output),
        format!("landing-floor: the facts '{facts}' is a symbolic link or not a regular file\n")
    );
    assert!(!sandbox.verdict().exists());
    assert!(output.stdout.is_empty());
}

#[test]
fn a_facts_symlink_is_exit_2() {
    let sandbox = Sandbox::new();
    sandbox.facts_for("base", "clean", "cases/plan.md");
    std::os::unix::fs::symlink("facts.json", sandbox.repo.join("cases/link.json"))
        .expect("a link to valid facts");
    refused_facts(&sandbox, "cases/link.json");
}

#[test]
fn a_facts_directory_is_exit_2() {
    let sandbox = Sandbox::new();
    fs::create_dir(sandbox.repo.join("cases/dir.json")).expect("a directory");
    refused_facts(&sandbox, "cases/dir.json");
}

#[test]
fn a_facts_fifo_is_exit_2_without_blocking() {
    let sandbox = Sandbox::new();
    let fifo = sandbox.repo.join("cases/fifo.json");
    let status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo runs");
    assert!(status.success());
    refused_facts(&sandbox, "cases/fifo.json");
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("an executable");
}

/// With logging, failing stubs of `python3`, `yq`, `gh` and `bash` first on `PATH` and the real
/// `PATH` after them, the floor gives a verdict and no stub runs.
#[test]
fn spawns_nothing_but_git() {
    let sandbox = Sandbox::new();
    sandbox.facts_for("base", "clean", "cases/plan.md");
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
    let output = sandbox.run_with(&args("cases/plan.md", "base", "clean", FACTS), &path, &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.record()["verdict"], "clean");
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

#[test]
fn works_with_no_dogfood_script() {
    let sandbox = Sandbox::new();
    assert_eq!(dogfood_entries(&sandbox), ["project-setup.yaml"]);
    let output = sandbox.case("cases/plan.md", "base", "clean");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(sandbox.record()["verdict"], "clean");
}
