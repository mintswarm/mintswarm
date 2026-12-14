//! `tool plan-floor` and `tool plan-decision` run as the built binary in a sandbox job repository
//! whose base commit holds the config crate's repository config snapshot, with a plan and its
//! documents beside it.
//!
//! - `runs_no_yq_and_no_python`: with only `git` and stubs of `yq`, `python3` and `python` on
//!   `PATH`, both tools give a verdict and no stub runs;
//! - `the_store_is_fresh_in_tmpdir_and_removed`: every content read and fetch runs in a fresh
//!   object store in TMPDIR, which is empty again after the run;
//! - `a_failed_write_is_one_line_exit_2`: with read-only outputs, the floor exits 2 with one line
//!   naming the verdict and leaves no file;
//! - `the_floor_records_the_config_source_path`: with both locations at `factory`, the floor
//!   reads `factory/config.yaml` and records that path.
//! - `the_decision_takes_the_assessment_artefact_by_number`: the record keeps the number, and an
//!   artefact URL, the old `--assessment-artifact` or a bad `--repo` exits 2 with no record.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{env, fs};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The `git` on `PATH`.
fn real_git() -> PathBuf {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is on PATH")
}

/// The project setup file for the sandbox's repository on `master`, with both locations at
/// `location`. It is committed with the config, since the floors read it at the base.
fn setup(location: &str) -> String {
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

/// A job repository with the repository's config and the setup file committed, a plan and the
/// documents, and a TMPDIR of its own.
struct Sandbox {
    dir: TempDir,
    repo: PathBuf,
    tmp: PathBuf,
    base: String,
}

impl Sandbox {
    fn new() -> Sandbox {
        Sandbox::at(mintswarm_config::DEFINITIONS_DIR)
    }

    /// A sandbox whose definitions and settings are both at `location`.
    fn at(location: &str) -> Sandbox {
        let dir = TempDir::new().expect("a temporary directory");
        let repo = dir.path().join("repo");
        let tmp = dir.path().join("tmpdir");
        let config = format!("{location}/{}", mintswarm_config::CONFIG_FILE);
        fs::create_dir_all(repo.join(location)).expect("the repository");
        fs::create_dir(&tmp).expect("a TMPDIR");
        let sandbox = Sandbox {
            dir,
            repo,
            tmp,
            base: String::new(),
        };
        // The repository config snapshot the config crate exports.
        fs::write(
            sandbox.repo.join(&config),
            mintswarm_config::test_fixtures::REPO_CONFIG,
        )
        .expect("the config");
        let setup_file = sandbox.repo.join(mintswarm_config::SETUP_FILE);
        fs::create_dir_all(setup_file.parent().expect("a parent")).expect("the setup directory");
        fs::write(&setup_file, setup(location)).expect("the setup file");
        sandbox.git(&["init", "-q", "-b", "master"]);
        sandbox.git(&["add", &config, mintswarm_config::SETUP_FILE]);
        sandbox.git(&["commit", "-q", "-m", "chore(agents): config"]);
        let base = sandbox.git(&["rev-parse", "HEAD"]);
        for (name, text) in [
            ("plan.md", "# Plan: a case\n\nNo footprint.\n"),
            ("issue.md", "# An issue\n"),
            ("analysis.md", "# Analysis: a case\n"),
            ("assessment.md", "# Assessment\n"),
        ] {
            fs::write(sandbox.repo.join(name), text).expect("a document");
        }
        Sandbox { base, ..sandbox }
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
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim_end()
            .to_owned()
    }

    fn floor_args(&self) -> Vec<String> {
        [
            "--plan",
            "plan.md",
            "--components",
            "runner",
            "--base",
            &self.base,
            "--issue-document",
            "issue.md",
            "--analysis",
            "analysis.md",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn decision_args(&self) -> Vec<String> {
        [
            "--issue",
            "186",
            "--components",
            "runner",
            "--plan",
            "plan.md",
            "--issue-document",
            "issue.md",
            "--analysis",
            "analysis.md",
            "--assessment",
            "assessment.md",
            "--assessment-artefact",
            "3",
            "--repo",
            "acme/widgets",
            "--base",
            &self.base,
            "--harness",
            "claude",
            "--model",
            "sonnet",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// `BIN tool <tool> args` in the repository, with `PATH` as given and the sandbox's TMPDIR.
    fn run(&self, tool: &str, args: &[String], path: &std::ffi::OsStr) -> Output {
        Command::new(BIN)
            .current_dir(&self.repo)
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("TMPDIR", &self.tmp)
            .arg("tool")
            .arg(tool)
            .args(["--worktree", "."])
            .args(args)
            .output()
            .expect("the tool runs")
    }

    fn outputs(&self) -> PathBuf {
        self.repo.join(".mintswarm/job/outputs")
    }

    fn tmp_entries(&self) -> Vec<String> {
        fs::read_dir(&self.tmp)
            .expect("a readable TMPDIR")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }
}

fn script(path: &Path, body: &str) {
    fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("a script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("an executable");
}

/// Stands in for the self-test's `unusable yq missing` and `decision unusable yq missing`: with
/// only `git` and stubs of `yq`, `python3` and `python` on `PATH`, both tools give a verdict and
/// no stub runs.
#[test]
fn runs_no_yq_and_no_python() {
    let sandbox = Sandbox::new();
    let bin = sandbox.dir.path().join("bin");
    fs::create_dir(&bin).expect("a bin directory");
    std::os::unix::fs::symlink(real_git(), bin.join("git")).expect("a git link");
    let marker = sandbox.dir.path().join("ran");
    for stub in ["yq", "python3", "python"] {
        script(
            &bin.join(stub),
            &format!("echo {stub} >> '{}'\nexit 1", marker.display()),
        );
    }
    let floor = sandbox.run("plan-floor", &sandbox.floor_args(), bin.as_os_str());
    assert!(
        matches!(floor.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&floor.stderr)
    );
    assert!(sandbox.outputs().join("floor.json").is_file());
    let decision = sandbox.run("plan-decision", &sandbox.decision_args(), bin.as_os_str());
    assert!(
        matches!(decision.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&decision.stderr)
    );
    assert!(sandbox.outputs().join("decision.json").is_file());
    assert!(
        !marker.exists(),
        "a stub ran: {:?}",
        fs::read_to_string(&marker)
    );
}

/// The git subcommand and its arguments in a line of the logging wrapper, `GIT_DIR` and the
/// global options before it left out.
fn git_command(line: &str) -> Vec<&str> {
    let words: Vec<&str> = line.split(' ').collect();
    let mut i = 1;
    while i < words.len() {
        match words[i] {
            "-c" => i += 2,
            word if word.starts_with("--") => i += 1,
            _ => break,
        }
    }
    words[i.min(words.len())..].to_vec()
}

/// Stands in for the self-test's `object store: the store is made in TMPDIR, and the base,
/// config and history are read through it` and its `no store is left` checks: for `plan-floor`
/// and then `plan-decision`, git is run with `GIT_DIR` at a store in a `msw-floor-objects-`
/// directory of TMPDIR, which is empty again after each clean run and after an exit 2 run. Every
/// content read and fetch runs in the store; on the job repository git runs only `rev-parse`,
/// `config --list -z` and `hash-object` without `-w`.
#[test]
fn the_store_is_fresh_in_tmpdir_and_removed() {
    let sandbox = Sandbox::new();
    let bin = sandbox.dir.path().join("logging");
    fs::create_dir(&bin).expect("a bin directory");
    let log = sandbox.dir.path().join("git.log");
    script(
        &bin.join("git"),
        &format!(
            "printf '%s %s\\n' \"$GIT_DIR\" \"$*\" >> '{}'\nexec '{}' \"$@\"",
            log.display(),
            real_git().display()
        ),
    );
    let path = env::join_paths(
        [bin.clone()]
            .into_iter()
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )
    .expect("a PATH");
    let store = format!("{}/msw-floor-objects-", sandbox.tmp.display());
    for (tool, args) in [
        ("plan-floor", sandbox.floor_args()),
        ("plan-decision", sandbox.decision_args()),
    ] {
        fs::write(&log, "").expect("an empty log");
        let ran = sandbox.run(tool, &args, &path);
        assert!(
            matches!(ran.status.code(), Some(0 | 1)),
            "{tool}: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
        let calls = fs::read_to_string(&log).expect("git ran through the wrapper");
        for line in calls.lines() {
            let (in_store, command) = (line.starts_with(&store), git_command(line));
            match command.first().copied() {
                Some("ls-tree" | "cat-file" | "log" | "diff" | "show" | "rev-list" | "fetch") => {
                    assert!(in_store, "{tool}: a content read outside the store: {line}");
                }
                _ if in_store => {}
                Some("rev-parse") => {}
                Some("config") => assert_eq!(command, ["config", "--list", "-z"], "{tool}: {line}"),
                Some("hash-object") => assert!(!command.contains(&"-w"), "{tool}: a write: {line}"),
                _ => {
                    panic!("{tool}: a git call on the job repository outside the allowlist: {line}")
                }
            }
        }
        for step in [" fetch ", " rev-list "] {
            assert!(
                calls
                    .lines()
                    .any(|line| line.starts_with(&store) && line.contains(step)),
                "{tool}: no{step}in the store: {calls}"
            );
        }
        assert_eq!(sandbox.tmp_entries(), Vec::<String>::new(), "{tool}");
    }

    let mut missing_plan = sandbox.floor_args();
    missing_plan[1] = "missing.md".to_owned();
    let refused = sandbox.run("plan-floor", &missing_plan, &path);
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(sandbox.tmp_entries(), Vec::<String>::new());
}

/// Stands in for the self-test's `read-only outputs, no stale verdict: exit 2 from the
/// catch-all`: with the outputs read-only and no stale verdict, the floor exits 2 with one line
/// naming the verdict, and leaves no `.floor.*` file.
#[test]
fn a_failed_write_is_one_line_exit_2() {
    let sandbox = Sandbox::new();
    let outputs = sandbox.outputs();
    fs::create_dir_all(&outputs).expect("the outputs");
    fs::set_permissions(&outputs, fs::Permissions::from_mode(0o555)).expect("read-only outputs");
    if fs::write(outputs.join("probe"), "").is_ok() {
        // running as root: read-only directories do not stop a write
        fs::remove_file(outputs.join("probe")).expect("the probe is removed");
        fs::set_permissions(&outputs, fs::Permissions::from_mode(0o755)).expect("writable");
        return;
    }
    let path = env::var_os("PATH").unwrap_or_default();
    let floor = sandbox.run("plan-floor", &sandbox.floor_args(), &path);
    let names: Vec<String> = fs::read_dir(&outputs)
        .expect("readable outputs")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    fs::set_permissions(&outputs, fs::Permissions::from_mode(0o755)).expect("writable");
    assert_eq!(floor.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&floor.stderr),
        "plan-floor: cannot write the verdict .mintswarm/job/outputs/floor.json\n"
    );
    assert!(floor.stdout.is_empty());
    assert_eq!(names, Vec::<String>::new());
}

/// With both locations at `factory`, plan-floor reads the config at `factory/config.yaml` and
/// records that path as the verdict's `config`.
#[test]
fn the_floor_records_the_config_source_path() {
    let sandbox = Sandbox::at("factory");
    let path = env::var_os("PATH").unwrap_or_default();
    let floor = sandbox.run("plan-floor", &sandbox.floor_args(), &path);
    assert!(
        matches!(floor.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&floor.stderr)
    );
    let verdict: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(sandbox.outputs().join("floor.json")).expect("the verdict"),
    )
    .expect("the verdict is JSON");
    assert_eq!(verdict["config"], "factory/config.yaml");
}

/// The floor reads the setup file at the base, never the worktree's: a working copy the runner
/// refuses, naming another location, leaves the verdict's `config` the base's.
#[test]
fn the_floor_reads_the_setup_file_at_the_base() {
    let sandbox = Sandbox::new();
    fs::write(
        sandbox.repo.join(mintswarm_config::SETUP_FILE),
        format!("{}unknown_key: 1\n", setup("factory")),
    )
    .expect("the worktree's setup file");
    let path = env::var_os("PATH").unwrap_or_default();
    let floor = sandbox.run("plan-floor", &sandbox.floor_args(), &path);
    assert!(
        matches!(floor.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&floor.stderr)
    );
    let verdict: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(sandbox.outputs().join("floor.json")).expect("the verdict"),
    )
    .expect("the verdict is JSON");
    assert_eq!(verdict["config"], ".mintswarm/config.yaml");
}

/// With no setup file at the base there is no project record, whatever the worktree holds:
/// plan-floor exits 2 with one stderr line and writes no verdict.
#[test]
fn no_setup_file_is_unusable() {
    let mut sandbox = Sandbox::new();
    sandbox.git(&["rm", "-q", "--cached", mintswarm_config::SETUP_FILE]);
    sandbox.git(&["commit", "-q", "-m", "chore: drop the setup file"]);
    sandbox.base = sandbox.git(&["rev-parse", "HEAD"]);
    assert!(sandbox.repo.join(mintswarm_config::SETUP_FILE).is_file());
    let path = env::var_os("PATH").unwrap_or_default();
    let floor = sandbox.run("plan-floor", &sandbox.floor_args(), &path);
    assert_eq!(floor.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&floor.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("plan-floor: "), "{stderr}");
    assert!(floor.stdout.is_empty());
    assert!(!sandbox.outputs().join("floor.json").exists());
}

/// The decision records the assessment artefact's number; an artefact given as a URL, under the
/// old `--assessment-artifact` name, or with a `--repo` that is not `owner/name`, exits 2 with one
/// stderr line and no record.
#[test]
fn the_decision_takes_the_assessment_artefact_by_number() {
    let sandbox = Sandbox::new();
    let path = env::var_os("PATH").unwrap_or_default();
    let floor = sandbox.run("plan-floor", &sandbox.floor_args(), &path);
    assert!(matches!(floor.status.code(), Some(0 | 1)));
    let decision = sandbox.run("plan-decision", &sandbox.decision_args(), &path);
    assert!(
        matches!(decision.status.code(), Some(0 | 1)),
        "{}",
        String::from_utf8_lossy(&decision.stderr)
    );
    let record: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(sandbox.outputs().join("decision.json")).expect("the record"),
    )
    .expect("the record is JSON");
    assert_eq!(record["version"], 5);
    assert_eq!(record["layers"]["judgement"]["artefact"], 3);
    assert!(record["layers"]["judgement"].get("artifact").is_none());

    let with = |name: &str, value: &str| {
        let mut args = sandbox.decision_args();
        let at = args
            .iter()
            .position(|arg| arg == name)
            .expect("the argument");
        args[at + 1] = value.to_owned();
        args
    };
    let mut renamed = sandbox.decision_args();
    let at = renamed
        .iter()
        .position(|arg| arg == "--assessment-artefact")
        .expect("the argument");
    renamed[at] = "--assessment-artifact".to_owned();
    for args in [
        with(
            "--assessment-artefact",
            "https://github.com/acme/widgets/issues/186/artifacts/3",
        ),
        with("--assessment-artefact", "0"),
        with("--repo", "https://github.com/acme/widgets"),
        renamed,
    ] {
        let refused = sandbox.run("plan-decision", &args, &path);
        assert_eq!(refused.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
        assert!(stderr.starts_with("plan-decision: "), "{stderr}");
        assert!(
            !sandbox.outputs().join("decision.json").exists(),
            "{args:?}"
        );
    }
}
