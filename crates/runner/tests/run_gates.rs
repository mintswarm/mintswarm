//! `mintswarm-runner tool run-gates`, called in-process with a temporary worktree, a temporary
//! slot root, its own environment and the cargo sweep off, so that no test touches the live slots,
//! the process environment or a Cargo target; the binary itself only for a mode that exits before
//! the slot. Failures are checked by exit class and the tool's own wording only.
//!
//! The cargo sweep cases need the real cargo-sweep on `PATH` and fail with one message without it;
//! they build a scratch dependency-free workspace in its own target under a temporary directory,
//! through a cargo wrapper that drops any inherited target directory setting.
//!
//! The selection cases write small git repositories, which git-ignore `.mintswarm/job/` and
//! `ignored/`; the crate cases write a tiny Cargo workspace and run the real `cargo metadata`
//! from `PATH` there. The cache cases give `--cache` a temporary directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use mintswarm_domain::time::format_utc_seconds;
use mintswarm_runner::exec::gate_slots::{GateSlotSettings, GateSlots};
use mintswarm_runner::gate_cache;
use mintswarm_runner::tool::run_gates;
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A commit id that names no commit.
const MISSING: &str = "0123456789abcdef0123456789abcdef01234567";

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

/// A job worktree, the runner's work directory and its slot root.
struct Job {
    dir: TempDir,
    work_dir: TempDir,
    slots: Arc<TempDir>,
}

impl Job {
    /// A job in a plain directory, with its own slot root.
    fn new() -> Job {
        Job::sharing(Arc::new(TempDir::new().expect("a slot root")))
    }

    /// A job in a plain directory, with the slot root `slots`.
    fn sharing(slots: Arc<TempDir>) -> Job {
        Job {
            dir: TempDir::new().expect("a worktree"),
            work_dir: TempDir::new().expect("a work directory"),
            slots,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.path().join(rel);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
        fs::write(path, text).expect("the file");
    }

    /// Writes the gates input: each gate's name, command and timeout.
    fn gates(&self, gates: &[(&str, &str, u64)]) {
        let gates: Vec<Value> = gates
            .iter()
            .map(|(name, command, timeout)| {
                serde_json::json!({"name": name, "command": command, "timeout": timeout})
            })
            .collect();
        self.write(
            ".mintswarm/job/inputs/gates.json",
            &serde_json::json!({ "gates": gates }).to_string(),
        );
    }

    /// The tool with `args`, one slot and a 60 s wait.
    fn run(&self, args: &[&str]) -> Ran {
        self.run_with(args, "60")
    }

    /// The tool with `args`, one slot and a wait of `wait` seconds.
    fn run_with(&self, args: &[&str], wait: &str) -> Ran {
        self.run_env(args, &|name: &str| match name {
            "MSW_GATE_SLOTS" => Some("1".into()),
            "MSW_GATE_WAIT_SECS" => Some(wait.into()),
            _ => None,
        })
    }

    /// The tool with `args` and the environment `env`.
    fn run_env(&self, args: &[&str], env: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Ran {
        let argv: Vec<_> = args.iter().map(Into::into).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run_gates::run(
            &argv,
            self.path(),
            self.work_dir.path(),
            env,
            self.slots.path(),
            None,
            &mut stdout,
            &mut stderr,
        );
        Ran {
            code,
            stdout: String::from_utf8(stdout).expect("UTF-8"),
            stderr: String::from_utf8(stderr).expect("UTF-8"),
        }
    }

    fn report_path(&self) -> PathBuf {
        self.path().join(".mintswarm/job/outputs/gates.ctrf.json")
    }

    fn report(&self) -> Value {
        serde_json::from_slice(&fs::read(self.report_path()).expect("a report")).expect("JSON")
    }

    /// The report's test named `name`.
    fn test(&self, name: &str) -> Value {
        self.report()["results"]["tests"]
            .as_array()
            .expect("tests")
            .iter()
            .find(|test| test["name"] == name)
            .expect("the test")
            .clone()
    }

    /// Holds the only slot of this job's slot root.
    fn hold_slot(&self) -> mintswarm_runner::exec::gate_slots::GateSlot {
        let settings = GateSlotSettings {
            slots: std::num::NonZeroU32::MIN,
            wait: Duration::from_secs(5),
        };
        GateSlots::open(self.slots.path(), settings)
            .expect("the slots")
            .acquire(&mut std::io::sink())
            .expect("the slot")
    }
}

/// Polls until the process whose pid is in `file` is gone, for at most 10 s.
fn gone(file: &Path) -> bool {
    let pid: i32 = fs::read_to_string(file)
        .expect("the pid file")
        .trim()
        .parse()
        .expect("a pid");
    let pid = rustix::process::Pid::from_raw(pid).expect("a positive pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if rustix::process::test_kill_process(pid).is_err() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn passing_gates_exit_0() {
    let job = Job::new();
    job.gates(&[("a", "true", 60), ("b", "echo hello", 60)]);
    let ran = job.run(&[]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines[0],
        "gate selection: every gate runs (no .mintswarm/job/inputs/vcs.json)"
    );
    assert!(lines[1].starts_with("pass    a ("), "{}", ran.stdout);
    assert!(lines[2].starts_with("pass    b ("), "{}", ran.stdout);
    assert_eq!(lines[3], "cargo sweep: skipped (off)");
    assert!(
        lines[4].starts_with("modified tracked files: unknown ("),
        "{}",
        ran.stdout
    );
    let report = job.report();
    assert_eq!(report["generatedBy"], "mintswarm-runner tool run-gates");
    assert_eq!(report["results"]["tool"]["name"], "mintswarm-gates");
    assert_eq!(report["results"]["summary"]["passed"], 2);
    assert_eq!(job.test("b")["stdout"], serde_json::json!(["hello"]));
    assert!(job.test("a").get("stdout").is_none());
}

#[test]
fn a_failing_gate_exits_1_and_reads_back() {
    let job = Job::new();
    job.gates(&[("a", "true", 60), ("b", "echo broken; exit 3", 60)]);
    let ran = job.run(&[]);
    assert_eq!(ran.code, 1);
    assert!(ran.stdout.contains("\nFAIL    b ("), "{}", ran.stdout);
    let b = job.test("b");
    assert_eq!(b["status"], "failed");
    assert_eq!(b["message"], "exit code 3");
    assert_eq!(b["trace"], "broken");
    assert_eq!(b["extra"]["mintswarm.gate"]["exitCode"], 3);

    let failures = job.run(&["--failures"]);
    assert_eq!(failures.code, 0);
    assert_eq!(failures.stdout, "== b: exit code 3\nbroken\n");
    let verdict = job.run(&["--verdict"]);
    assert_eq!(verdict.code, 1);
    assert!(
        verdict.stdout.starts_with("gates failed: "),
        "{}",
        verdict.stdout
    );
}

#[test]
fn unusable_arguments_and_input_exit_2_without_a_report() {
    let job = Job::new();
    for args in [&["--bogus"][..], &["--verdict", "--failures"]] {
        let ran = job.run(args);
        assert_eq!(ran.code, 2);
        assert!(
            ran.stderr.starts_with("run-gates: usage: "),
            "{}",
            ran.stderr
        );
    }
    let ran = job.run(&[]);
    assert_eq!(ran.code, 2);
    assert!(
        ran.stderr
            .starts_with("run-gates: unusable .mintswarm/job/inputs/gates.json: "),
        "{}",
        ran.stderr
    );
    job.write(".mintswarm/job/inputs/gates.json", r#"{"gates": []}"#);
    job.write(".mintswarm/job/outputs/gates.ctrf.json", "stale");
    let ran = job.run(&[]);
    assert_eq!(ran.code, 2);
    assert!(!job.report_path().exists(), "the stale report is deleted");
}

#[test]
fn the_binary_refuses_unknown_arguments() {
    let dir = TempDir::new().expect("a directory");
    let output = Command::new(BIN)
        .args(["tool", "run-gates", "--worktree", ".", "--bogus"])
        .current_dir(dir.path())
        .output()
        .expect("the binary runs");
    assert_eq!(output.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&output.stderr).starts_with("run-gates: usage: "),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_slot_wait_that_reaches_its_deadline_exits_2() {
    let job = Job::new();
    job.gates(&[("a", "true", 60)]);
    let _slot = job.hold_slot();
    let ran = job.run_with(&[], "1");
    assert_eq!(ran.code, 2);
    assert!(
        ran.stderr.contains("run-gates: gate slot wait reached"),
        "{}",
        ran.stderr
    );
    assert!(!job.report_path().exists());
}

#[test]
fn the_work_directory_runner_yaml_sets_the_slots_and_the_worktree_one_is_not_read() {
    let job = Job::new();
    job.gates(&[("a", "true", 60)]);
    fs::write(
        job.work_dir.path().join("runner.yaml"),
        "gate_slots: 1\ngate_wait: 1\n",
    )
    .expect("the work directory's runner.yaml");
    // read, this one would refuse the run as an invalid runner config
    job.write("runner.yaml", "gate_wait: never\n");
    let _slot = job.hold_slot();
    let ran = job.run_env(&[], &|_| None);
    assert_eq!(ran.code, 2);
    assert!(
        ran.stderr.contains("run-gates: gate slot wait reached"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_timeout_kills_the_gate_and_its_group() {
    let job = Job::new();
    let pid = job.path().join("bg.pid");
    let command = format!("sleep 600 & echo $! > '{}'; sleep 600", pid.display());
    job.gates(&[("slow", &command, 1)]);
    let ran = job.run(&[]);
    assert_eq!(ran.code, 1);
    assert!(ran.stdout.contains("\ntimeout slow ("), "{}", ran.stdout);
    let slow = job.test("slow");
    assert_eq!(slow["rawStatus"], "timeout");
    assert_eq!(slow["message"], "timed out after 1 s");
    assert_eq!(slow["extra"]["mintswarm.gate"]["timedOut"], true);
    assert_eq!(slow["extra"]["mintswarm.gate"]["exitCode"], Value::Null);
    assert!(gone(&pid), "the background child is killed");
}

#[test]
fn a_background_child_left_behind_is_killed_and_the_gate_passes() {
    let job = Job::new();
    let pid = job.path().join("bg.pid");
    let command = format!("sleep 600 & echo $! > '{}'", pid.display());
    job.gates(&[("leaves", &command, 60)]);
    let started = Instant::now();
    let ran = job.run(&[]);
    assert_eq!(ran.code, 0, "{}", ran.stdout);
    assert!(started.elapsed() < Duration::from_secs(30));
    assert!(gone(&pid), "the background child is killed");
}

#[test]
fn a_gate_sees_cargo_incremental_off() {
    let job = Job::new();
    job.gates(&[("env", "test \"$CARGO_INCREMENTAL\" = 0", 60)]);
    assert_eq!(job.run(&[]).code, 0);
}

#[test]
fn verdict_and_failures_after_a_passing_round_and_without_a_report() {
    let job = Job::new();
    job.gates(&[("a", "true", 60)]);
    let verdict = job.run(&["--verdict"]);
    assert_eq!(verdict.code, 1);
    assert!(
        verdict.stdout.starts_with("gates failed: no report"),
        "{}",
        verdict.stdout
    );
    let failures = job.run(&["--failures"]);
    assert_eq!(failures.code, 2);
    assert!(
        failures
            .stderr
            .starts_with("run-gates: unreadable report: "),
        "{}",
        failures.stderr
    );

    assert_eq!(job.run(&[]).code, 0);
    let verdict = job.run(&["--verdict"]);
    assert_eq!(
        (verdict.code, verdict.stdout.as_str()),
        (0, "gates passed\n")
    );
    let failures = job.run(&["--failures"]);
    assert_eq!(
        (failures.code, failures.stdout.as_str()),
        (0, "no failed gates\n")
    );
}

#[test]
fn two_rounds_on_one_slot_run_one_after_the_other() {
    let slots = Arc::new(TempDir::new().expect("a slot root"));
    let log_dir = TempDir::new().expect("a log directory");
    let log = log_dir.path().join("log");
    let barrier = Arc::new(Barrier::new(2));
    let threads: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|name| {
            let job = Job::sharing(Arc::clone(&slots));
            let command = format!(
                "echo 'start {name}' >> '{log}'; sleep 2; echo 'end {name}' >> '{log}'",
                log = log.display()
            );
            job.gates(&[(name, &command, 60)]);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                job.run(&[]).code
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().expect("the round"), 0);
    }
    let text = fs::read_to_string(&log).expect("the log");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    let first = lines[0].strip_prefix("start ").expect("a start first");
    assert_eq!(lines[1], format!("end {first}"), "{text}");
    assert!(lines[2].starts_with("start "), "{text}");
}

#[test]
fn a_timeout_counts_from_the_gate_not_from_the_slot_wait() {
    let job = Arc::new(Job::new());
    job.gates(&[("quick", "true", 1)]);
    let slot = job.hold_slot();
    let waiting = {
        let job = Arc::clone(&job);
        std::thread::spawn(move || job.run_with(&[], "30").code)
    };
    std::thread::sleep(Duration::from_secs(2));
    drop(slot);
    assert_eq!(waiting.join().expect("the round"), 0);
    let quick = job.test("quick");
    assert_eq!(quick["extra"]["mintswarm.gate"]["timedOut"], false);
    assert_eq!(quick["status"], "passed");
}

// --- selection in git repositories --------------------------------------------------------------

/// A config whose gates are `whitespace` (no paths), `alpha` (`a/**`) and `beta` (`b/**`), then
/// `extra` appended to `pipeline.gates.run`.
fn config(extra: &str) -> String {
    format!(
        "components: {{}}\n\
         pipeline:\n  \
           plan:\n    approval:\n      mode: human\n      \
             limits: {{ files: 10, lines: 500, new_files: 3 }}\n  \
           plan-review: {{ max_rounds: 3 }}\n  \
           design-review: {{ max_rounds: 3 }}\n  \
           decomposition-review: {{ max_rounds: 3 }}\n  \
           review: {{ max_rounds: 5 }}\n  \
           landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             run:\n      \
               - name: whitespace\n        command: \"true\"\n      \
               - name: alpha\n        command: \"echo alpha\"\n        paths: [\"a/**\"]\n      \
               - name: beta\n        command: \"echo beta\"\n        paths: [\"b/**\"]\n\
         {extra}"
    )
}

/// The setup file the selection reads the project record from, at the merge base.
const SETUP: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file with one repository on `work` and both locations at `.mintswarm`.
const SETUP_TEXT: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: work }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: work, path: .mintswarm }
  settings: { repo: acme/widgets, ref: work, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// A job in a git repository whose first commit holds `files` and the setup file.
struct Repo {
    job: Job,
    /// The first commit.
    root: String,
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Repo {
        let job = Job::new();
        let mut repo = Repo {
            job,
            root: String::new(),
        };
        repo.git(&["-c", "init.defaultBranch=work", "init", "-q"]);
        repo.job
            .write(".git/info/exclude", ".mintswarm/job/\n/ignored/\n");
        repo.job.write(SETUP, SETUP_TEXT);
        for (path, text) in files {
            repo.job.write(path, text);
        }
        repo.git(&["add", "."]);
        repo.root = repo.commit("root");
        repo
    }

    /// The repository with the default config, `a/x` and `b/y`.
    fn plain() -> Repo {
        Repo::new(&[
            (".mintswarm/config.yaml", &config("")),
            ("a/x", "a\n"),
            ("b/y", "b\n"),
        ])
    }

    /// Runs git with a fixed identity and date; its trimmed stdout.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.job.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim()
            .to_owned()
    }

    fn commit(&self, message: &str) -> String {
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Appends to each of `paths` and commits; the root is the base.
    fn change(&self, paths: &[&str]) {
        for path in paths {
            let text = fs::read_to_string(self.job.path().join(path)).unwrap_or_default();
            self.job.write(path, &format!("{text}# changed\n"));
            self.git(&["add", path]);
        }
        self.commit("change");
        self.vcs(&self.root.clone());
    }

    fn vcs(&self, base: &str) {
        self.job.write(
            ".mintswarm/job/inputs/vcs.json",
            &serde_json::json!({ "base": base }).to_string(),
        );
    }
}

/// A gate of the input: its name, command and timeout.
type InputGate = (&'static str, &'static str, u64);

/// The default gates input, with `extra` gates after it.
fn input(extra: &[InputGate]) -> Vec<InputGate> {
    let mut gates = vec![
        ("whitespace", "true", 60),
        ("alpha", "echo alpha", 60),
        ("beta", "echo beta {packages}", 60),
    ];
    gates.extend_from_slice(extra);
    gates
}

#[test]
fn an_unaffected_gate_is_skipped_with_its_reason() {
    let repo = Repo::plain();
    repo.job.gates(&input(&[]));
    repo.change(&["a/x"]);
    let ran = repo.job.run(&[]);
    assert_eq!(ran.code, 0, "{}\n{}", ran.stdout, ran.stderr);
    assert!(
        ran.stdout
            .starts_with("gate selection: 2 of 3 gates selected\n"),
        "{}",
        ran.stdout
    );
    assert!(ran.stdout.contains("\nskip    beta ("), "{}", ran.stdout);
    let beta = repo.job.test("beta");
    assert_eq!(beta["status"], "skipped");
    assert_eq!(
        beta["message"],
        "not affected: no changed path or crate selects it"
    );
    assert_eq!(
        beta["extra"]["mintswarm.gate"]["command"],
        "echo beta {packages}"
    );
    assert_eq!(repo.job.report()["results"]["summary"]["skipped"], 1);
}

#[test]
fn without_a_usable_base_every_gate_runs_on_the_workspace() {
    let repo = Repo::plain();
    repo.job.gates(&input(&[]));
    let missing = serde_json::json!({ "base": MISSING }).to_string();
    for (vcs, why) in [
        (None, "no .mintswarm/job/inputs/vcs.json"),
        (Some("{"), "unusable .mintswarm/job/inputs/vcs.json"),
        (Some(missing.as_str()), "the base is not a full commit id"),
    ] {
        match vcs {
            Some(text) => repo.job.write(".mintswarm/job/inputs/vcs.json", text),
            None => {
                let _ = fs::remove_file(repo.job.path().join(".mintswarm/job/inputs/vcs.json"));
            }
        }
        let ran = repo.job.run(&[]);
        assert_eq!(ran.code, 0, "{}", ran.stderr);
        let expected = format!("gate selection: every gate runs ({why}");
        assert!(ran.stdout.starts_with(&expected), "{}", ran.stdout);
        let beta = repo.job.test("beta");
        assert_eq!(beta["status"], "passed");
        assert_eq!(
            beta["extra"]["mintswarm.gate"]["command"],
            "echo beta --workspace"
        );
    }
}

#[test]
fn a_gate_the_config_lacks_runs_on_the_workspace() {
    let repo = Repo::plain();
    repo.job
        .gates(&input(&[("unknown", "echo unknown {lib_packages}", 60)]));
    repo.change(&["a/x"]);
    let ran = repo.job.run(&[]);
    assert_eq!(ran.code, 0, "{}", ran.stdout);
    assert!(
        ran.stdout
            .starts_with("gate selection: 3 of 4 gates selected\n"),
        "{}",
        ran.stdout
    );
    let unknown = repo.job.test("unknown");
    assert_eq!(unknown["status"], "passed");
    assert_eq!(
        unknown["extra"]["mintswarm.gate"]["command"],
        "echo unknown --workspace"
    );
}

#[test]
fn the_tree_check_lists_a_tracked_file_a_gate_changed() {
    let repo = Repo::plain();
    repo.job.gates(&[("dirty", "echo more >> a/x", 60)]);
    let ran = repo.job.run(&[]);
    assert_eq!(ran.code, 0);
    assert!(
        ran.stdout.ends_with("modified tracked files:\na/x\n"),
        "{}",
        ran.stdout
    );
}

/// A package manifest for `name`.
fn manifest(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
}

/// A repository with a workspace of `alpha` and `beta` and a config whose `rust` gate is
/// `echo {packages}` over `crates`.
fn workspace(crates: &str) -> Repo {
    let config = config(&format!(
        "      - name: rust\n        command: \"echo {{packages}}\"\n        crates: {crates}\n"
    ));
    Repo::new(&[
        (".mintswarm/config.yaml", &config),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/alpha\", \"crates/beta\"]\nresolver = \"2\"\n",
        ),
        ("crates/alpha/Cargo.toml", &manifest("alpha")),
        ("crates/alpha/src/lib.rs", "pub fn alpha() {}\n"),
        ("crates/beta/Cargo.toml", &manifest("beta")),
        ("crates/beta/src/lib.rs", "pub fn beta() {}\n"),
        (".gitignore", "/target\n"),
    ])
}

#[test]
fn a_crate_gate_runs_on_the_changed_crate_read_at_head() {
    let repo = workspace("workspace");
    repo.job.gates(&input(&[("rust", "echo {packages}", 60)]));
    repo.change(&["crates/alpha/src/lib.rs"]);
    let ran = repo.job.run(&[]);
    assert_eq!(ran.code, 0, "{}\n{}", ran.stdout, ran.stderr);
    let rust = repo.job.test("rust");
    assert_eq!(rust["extra"]["mintswarm.gate"]["command"], "echo -p alpha");
    assert_eq!(rust["stdout"], serde_json::json!(["-p alpha"]));
}

#[test]
fn a_declared_crate_missing_at_head_runs_every_gate() {
    let repo = workspace("[ghost]");
    repo.job.gates(&input(&[("rust", "echo {packages}", 60)]));
    repo.change(&["crates/alpha/src/lib.rs"]);
    let ran = repo.job.run(&[]);
    assert_eq!(ran.code, 0, "{}", ran.stderr);
    assert!(
        ran.stdout.starts_with("gate selection: every gate runs ("),
        "{}",
        ran.stdout
    );
    let rust = repo.job.test("rust");
    assert_eq!(
        rust["extra"]["mintswarm.gate"]["command"],
        "echo --workspace"
    );
}

// --- the gate result cache ----------------------------------------------------------------------

/// A config whose `pipeline.gates.run` is `gates`, with no toolchain probes.
fn gates_config(gates: &str) -> String {
    format!(
        "components: {{}}\n\
         pipeline:\n  \
           plan:\n    approval:\n      mode: human\n      \
             limits: {{ files: 10, lines: 500, new_files: 3 }}\n  \
           plan-review: {{ max_rounds: 3 }}\n  \
           design-review: {{ max_rounds: 3 }}\n  \
           decomposition-review: {{ max_rounds: 3 }}\n  \
           review: {{ max_rounds: 5 }}\n  \
           landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             run:\n\
         {gates}"
    )
}

/// One `pipeline.gates.run` entry named `name`, running `command`, over `paths`, then `more`.
fn gate(name: &str, command: &str, paths: &str, more: &str) -> String {
    let command = serde_json::to_string(command).expect("a JSON string");
    format!("      - name: {name}\n        command: {command}\n        paths: [{paths}]\n{more}")
}

/// A job whose `mark` gate, over `a/**`, creates a marker outside the repository, whose `beta`
/// gate is over `b/**`, and whose `other` gate, over `a/**`, runs `other`; with `a/x` changed
/// since the root, a temporary cache directory, and the marker's directory. The config's
/// `always` gate, which every change selects and which has no key, is not in the input.
struct Cached {
    repo: Repo,
    cache: TempDir,
    markers: TempDir,
}

impl Cached {
    fn new(other: &str, more: &str) -> Cached {
        let markers = TempDir::new().expect("a marker directory");
        let marker = markers.path().join("mark");
        let config = gates_config(
            &[
                "      - name: always\n        command: \"true\"\n".to_owned(),
                gate(
                    "mark",
                    &format!("touch '{}'", marker.display()),
                    "\"a/**\"",
                    "",
                ),
                gate("beta", "echo beta", "\"b/**\"", ""),
                gate("other", other, "\"a/**\"", more),
            ]
            .concat(),
        );
        let repo = Repo::new(&[
            (".mintswarm/config.yaml", &config),
            ("a/x", "a\n"),
            ("b/y", "b\n"),
        ]);
        let input = format!("touch '{}'", marker.display());
        repo.job.gates(&[
            ("mark", &input, 60),
            ("beta", "echo beta", 60),
            ("other", other, 60),
        ]);
        repo.change(&["a/x"]);
        Cached {
            repo,
            cache: TempDir::new().expect("a cache directory"),
            markers,
        }
    }

    fn marker(&self) -> PathBuf {
        self.markers.path().join("mark")
    }

    /// A round with `--cache`.
    fn run(&self) -> Ran {
        self.run_with("60")
    }

    /// A round with `--cache` and a slot wait of `wait` seconds.
    fn run_with(&self, wait: &str) -> Ran {
        let dir = self.cache.path().to_str().expect("a UTF-8 path");
        self.repo.job.run_with(&["--cache", dir], wait)
    }

    /// The test named `name`'s `extra["mintswarm.gate"]`.
    fn extra(&self, name: &str) -> Value {
        self.repo.job.test(name)["extra"]["mintswarm.gate"].clone()
    }

    /// The entries under the cache directory.
    fn entries(&self) -> usize {
        let layout = self.cache.path().join("v1");
        let Ok(shards) = fs::read_dir(layout) else {
            return 0;
        };
        shards
            .map(|shard| {
                fs::read_dir(shard.expect("a shard").path())
                    .expect("a shard")
                    .count()
            })
            .sum()
    }

    /// Seeds an entry recorded 31 days ago; its path.
    fn seed_old(&self, digit: char) -> PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after the epoch")
            .as_secs();
        let key = format!("sha256:{}", digit.to_string().repeat(64));
        let entry = gate_cache::Entry {
            key: key.clone(),
            gate: "old".to_owned(),
            unit: None,
            head: MISSING.to_owned(),
            recorded_at: format_utc_seconds(now - 31 * 86_400),
            duration_ms: 1,
        };
        gate_cache::record(self.cache.path(), &entry).expect("the seed");
        gate_cache::entry_path(self.cache.path(), &key).expect("an entry path")
    }
}

/// The line of `ran`'s stdout that starts with `prefix`.
fn line<'a>(ran: &'a Ran, prefix: &str) -> &'a str {
    ran.stdout
        .lines()
        .find(|line| line.starts_with(prefix))
        .unwrap_or_else(|| panic!("no {prefix:?} line in {}", ran.stdout))
}

#[test]
fn a_second_round_reports_a_recorded_pass_as_a_cached_pass_without_running_it() {
    let job = Cached::new("true", "");
    let first = job.run();
    assert_eq!(first.code, 0, "{}\n{}", first.stdout, first.stderr);
    assert_eq!(
        line(&first, "gate selection: "),
        "gate selection: 2 of 3 gates selected"
    );
    assert_eq!(
        line(&first, "gate cache: "),
        "gate cache: recorded 2, evicted 0"
    );
    assert!(job.marker().exists());
    let ran = job.extra("mark");
    assert_eq!(ran["selected"], true);
    assert!(ran["command"].is_string());
    let key = ran["units"][0]["key"].as_str().expect("a key").to_owned();
    assert_eq!(ran["units"][0]["cached"], false);
    let pass = gate_cache::lookup(job.cache.path(), &key).expect("a recorded pass");
    assert_eq!(pass.head, job.repo.git(&["rev-parse", "HEAD"]));

    fs::remove_file(job.marker()).expect("the marker");
    let second = job.run();
    assert_eq!(second.code, 0, "{}\n{}", second.stdout, second.stderr);
    assert_eq!(
        line(&second, "gate selection: "),
        "gate selection: 2 of 3 gates selected, 2 from cache"
    );
    assert!(
        second.stdout.contains("\ncached  mark (0.0s)\n"),
        "{}",
        second.stdout
    );
    assert!(!job.marker().exists(), "a cached pass runs nothing");
    let mark = job.repo.job.test("mark");
    assert_eq!(mark["status"], "passed");
    assert_eq!(mark["duration"], 0);
    assert_eq!(mark["message"], "cached pass");
    let cached = &mark["extra"]["mintswarm.gate"];
    assert_eq!(cached["command"], Value::Null);
    assert_eq!(cached["selected"], true);
    assert_eq!(cached["units"][0]["cached"], true);
    assert_eq!(cached["units"][0]["pass"]["head"], pass.head.as_str());
    let beta = job.extra("beta");
    assert_eq!(beta["selected"], false);
    assert_eq!(beta["units"], serde_json::json!([]));
    assert_eq!(beta["command"], "echo beta");
    assert_eq!(
        line(&second, "gate cache: "),
        "gate cache: recorded 0, evicted 0"
    );

    let verdict = job.repo.job.run(&["--verdict"]);
    assert_eq!(
        (verdict.code, verdict.stdout.as_str()),
        (0, "gates passed\n")
    );
}

#[test]
fn a_round_of_cached_and_skipped_gates_takes_no_slot() {
    let job = Cached::new("true", "");
    assert_eq!(job.run().code, 0);
    let _slot = job.repo.job.hold_slot();
    let ran = job.run_with("1");
    assert_eq!(ran.code, 0, "{}\n{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("\ncargo sweep: "), "{}", ran.stdout);
    assert!(job.repo.job.report_path().exists());
}

#[test]
fn a_gate_without_a_key_runs_and_records_nothing() {
    let job = Cached::new("true", "        cache: false\n");
    assert_eq!(job.run().code, 0);
    assert_eq!(job.extra("other")["units"][0]["key"], Value::Null);
    assert_eq!(job.entries(), 1);
    let ran = job.run();
    assert!(ran.stdout.contains("\npass    other ("), "{}", ran.stdout);
    assert!(ran.stdout.contains("\ncached  mark ("), "{}", ran.stdout);
}

#[test]
fn a_gate_that_writes_an_ignored_file_still_records() {
    let job = Cached::new("mkdir -p ignored && touch ignored/out", "");
    let ran = job.run();
    assert_eq!(ran.code, 0, "{}", ran.stdout);
    assert_eq!(
        line(&ran, "gate cache: "),
        "gate cache: recorded 2, evicted 0"
    );
}

#[test]
fn a_failing_gate_records_nothing_and_old_entries_are_evicted() {
    let job = Cached::new("exit 1", "");
    let old = job.seed_old('a');
    let ran = job.run();
    assert_eq!(ran.code, 1);
    assert_eq!(
        line(&ran, "gate cache: "),
        "gate cache: recorded 1, evicted 1"
    );
    assert!(!old.exists());
    let other = job.extra("other");
    let key = other["units"][0]["key"].as_str().expect("a key");
    assert!(gate_cache::lookup(job.cache.path(), key).is_none());
}

#[test]
fn an_untracked_file_left_behind_records_nothing_but_still_evicts() {
    let job = Cached::new("touch left-behind", "");
    let old = job.seed_old('b');
    let ran = job.run();
    assert_eq!(ran.code, 0);
    assert_eq!(
        line(&ran, "gate cache: "),
        "gate cache: nothing recorded (the working tree is not clean after the gates), evicted 1"
    );
    assert_eq!(job.entries(), 0);
    assert!(!old.exists());
}

#[test]
fn a_gate_that_moves_head_records_nothing() {
    let job = Cached::new(
        "git -c user.name=Fixture -c user.email=fixture@example.invalid commit -q --allow-empty -m moved",
        "",
    );
    let ran = job.run();
    assert_eq!(ran.code, 0, "{}", ran.stdout);
    assert_eq!(
        line(&ran, "gate cache: "),
        "gate cache: nothing recorded (HEAD is not the selection's head), evicted 0"
    );
    assert_eq!(job.entries(), 0);
}

#[test]
fn a_dirty_tree_turns_the_cache_off_and_without_cache_nothing_is_written() {
    let job = Cached::new("true", "");
    let ran = job.repo.job.run(&[]);
    assert_eq!(ran.code, 0);
    assert!(!ran.stdout.contains("gate cache:"), "{}", ran.stdout);
    assert_eq!(job.extra("mark")["units"][0]["key"], Value::Null);
    assert_eq!(job.entries(), 0);

    job.repo.job.write("untracked", "x\n");
    let ran = job.run();
    assert_eq!(
        line(&ran, "gate cache: "),
        "gate cache: nothing recorded (the working tree is not clean), evicted 0"
    );
    assert_eq!(job.entries(), 0);
}

#[test]
fn without_a_selection_the_cache_only_evicts() {
    let job = Cached::new("true", "");
    fs::remove_file(job.repo.job.path().join(".mintswarm/job/inputs/vcs.json")).expect("vcs.json");
    let old = job.seed_old('c');
    let ran = job.run();
    assert_eq!(ran.code, 0);
    assert_eq!(
        line(&ran, "gate cache: "),
        "gate cache: nothing recorded (every gate ran), evicted 1"
    );
    assert!(!old.exists());
    let mark = job.extra("mark");
    assert_eq!(mark["selected"], true);
    assert_eq!(mark["units"], serde_json::json!([]));
}

#[test]
fn a_crate_gate_runs_only_its_uncached_crates() {
    let repo = workspace("workspace");
    repo.job.gates(&input(&[("rust", "echo {packages}", 60)]));
    repo.change(&["crates/alpha/src/lib.rs"]);
    let cache = TempDir::new().expect("a cache directory");
    let dir = cache.path().to_str().expect("a UTF-8 path");
    let first = repo.job.run(&["--cache", dir]);
    assert_eq!(first.code, 0, "{}\n{}", first.stdout, first.stderr);
    assert_eq!(
        repo.job.test("rust")["extra"]["mintswarm.gate"]["command"],
        "echo -p alpha"
    );

    repo.change(&["crates/beta/src/lib.rs"]);
    let second = repo.job.run(&["--cache", dir]);
    assert_eq!(second.code, 0, "{}\n{}", second.stdout, second.stderr);
    let rust = repo.job.test("rust");
    assert_eq!(rust["extra"]["mintswarm.gate"]["command"], "echo -p beta");
    assert_eq!(rust["stdout"], serde_json::json!(["-p beta"]));
    let units = rust["extra"]["mintswarm.gate"]["units"]
        .as_array()
        .expect("units")
        .clone();
    let cached: Vec<(&Value, &Value)> = units.iter().map(|u| (&u["crate"], &u["cached"])).collect();
    assert_eq!(
        cached,
        [
            (&Value::from("alpha"), &Value::from(true)),
            (&Value::from("beta"), &Value::from(false))
        ]
    );
}

/// The message the cargo sweep cases fail with when cargo-sweep is not installed.
const NEEDS_CARGO_SWEEP: &str = "this test needs cargo-sweep on PATH: install the version \
    .github/actions/cargo-sweep/action.yml pins with cargo install --locked --version <pin> cargo-sweep";

/// A scratch workspace with one dependency-free member, and a cargo wrapper that builds it in its
/// own `target` whatever target directory the test's environment names.
struct Scratch {
    dir: TempDir,
    slots: TempDir,
}

impl Scratch {
    fn new() -> Scratch {
        let found = Command::new("cargo")
            .args(["sweep", "--version"])
            .output()
            .is_ok_and(|output| output.status.success());
        assert!(found, "{NEEDS_CARGO_SWEEP}");
        let scratch = Scratch {
            dir: TempDir::new().expect("a scratch directory"),
            slots: TempDir::new().expect("a slot root"),
        };
        let wrapper = scratch.cargo();
        fs::write(
            &wrapper,
            "#!/bin/sh\nunset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR\nexec cargo \"$@\"\n",
        )
        .expect("the wrapper");
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("executable");
        let work = scratch.work();
        for (path, text) in [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"tiny\"]\nresolver = \"2\"\n",
            ),
            (
                "tiny/Cargo.toml",
                "[package]\nname = \"tiny\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("tiny/src/main.rs", "fn main() {}\n"),
        ] {
            let path = work.join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
            fs::write(path, text).expect("the file");
        }
        let build = format!("{} build --offline", wrapper.display());
        let gates =
            serde_json::json!({"gates": [{"name": "build", "command": build, "timeout": 600}]});
        let inputs = work.join(".mintswarm/job/inputs");
        fs::create_dir_all(&inputs).expect("the inputs");
        fs::write(inputs.join("gates.json"), gates.to_string()).expect("the gates");
        let built = Command::new(&wrapper)
            .args(["build", "--offline"])
            .current_dir(&work)
            // As the round runs its gates, so that the gate's build finds this one fresh.
            .env("CARGO_INCREMENTAL", "0")
            .output()
            .expect("cargo runs");
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        scratch
    }

    fn cargo(&self) -> PathBuf {
        self.dir.path().join("cargo")
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    /// A round with the cargo sweep on.
    fn round(&self) -> Ran {
        let env = |name: &str| match name {
            "MSW_GATE_SLOTS" => Some("1".into()),
            _ => None,
        };
        let cargo = self.cargo();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run_gates::run(
            &[],
            &self.work(),
            &self.work(),
            &env,
            self.slots.path(),
            Some(cargo.as_os_str()),
            &mut stdout,
            &mut stderr,
        );
        Ran {
            code,
            stdout: String::from_utf8(stdout).expect("UTF-8"),
            stderr: String::from_utf8(stderr).expect("UTF-8"),
        }
    }

    /// The `.fingerprint` unit directories of `tiny` in the debug profile.
    fn units(&self) -> Vec<PathBuf> {
        fs::read_dir(self.work().join("target/debug/.fingerprint"))
            .expect("the fingerprints")
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("tiny-"))
            })
            .collect()
    }

    /// The gate's output lines in the round's report.
    fn gate_output(&self) -> String {
        let report: Value = serde_json::from_slice(
            &fs::read(self.work().join(".mintswarm/job/outputs/gates.ctrf.json"))
                .expect("a report"),
        )
        .expect("JSON");
        report["results"]["tests"][0]["stdout"].to_string()
    }
}

/// Every `sweep.timestamp` under `dir`.
fn stamps(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).expect("a listing") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            found.extend(stamps(&path));
        } else if path
            .file_name()
            .is_some_and(|name| name == "sweep.timestamp")
        {
            found.push(path);
        }
    }
    found
}

#[test]
fn three_no_op_rounds_keep_what_they_only_read() {
    let scratch = Scratch::new();
    let units = scratch.units();
    assert!(!units.is_empty());
    let binary = scratch.work().join("target/debug/tiny");
    assert!(binary.exists());
    for round in 1..=3 {
        let ran = scratch.round();
        assert_eq!(ran.code, 0, "round {round}: {}\n{}", ran.stdout, ran.stderr);
        let target = scratch.work().join("target");
        assert!(
            ran.stdout
                .contains(&format!("\ncargo sweep: {}\n", target.display())),
            "round {round}: {}",
            ran.stdout
        );
        assert!(
            !scratch.gate_output().contains("Compiling"),
            "round {round} compiled: {}",
            scratch.gate_output()
        );
        for unit in &units {
            assert!(unit.is_dir(), "round {round} swept {}", unit.display());
        }
        assert!(binary.exists(), "round {round} swept the binary");
    }
}

#[test]
fn a_round_leaves_no_stamp_in_the_worktree() {
    let scratch = Scratch::new();
    let ran = scratch.round();
    assert_eq!(ran.code, 0, "{}\n{}", ran.stdout, ran.stderr);
    assert!(ran.stdout.contains("\ncargo sweep: "), "{}", ran.stdout);
    assert!(
        !ran.stdout.contains("cargo sweep: skipped"),
        "{}",
        ran.stdout
    );
    assert!(
        !ran.stdout.contains("cargo sweep: failed"),
        "{}",
        ran.stdout
    );
    assert_eq!(stamps(&scratch.work()), Vec::<PathBuf>::new());
}
