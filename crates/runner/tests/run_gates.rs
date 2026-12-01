//! `mintswarm-runner tool run-gates`, called in-process with a temporary worktree, a temporary
//! slot root, its own environment and the prune off, so that no test touches the live slots, the
//! process environment or a Cargo target; the binary itself only for a mode that exits before the
//! slot. Failures are checked by exit class and the tool's own wording only.
//!
//! The selection cases write small git repositories; the crate case writes a tiny Cargo
//! workspace and runs the real `cargo metadata` from `PATH` there.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use mintswarm_runner::exec::gate_slots::{GateSlotSettings, GateSlots};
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

/// A job worktree and its slot root.
struct Job {
    dir: TempDir,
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
        let argv: Vec<_> = args.iter().map(Into::into).collect();
        let env = |name: &str| match name {
            "MSW_GATE_SLOTS" => Some("1".into()),
            "MSW_GATE_WAIT_SECS" => Some(wait.into()),
            _ => None,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run_gates::run(
            &argv,
            self.path(),
            &env,
            self.slots.path(),
            false,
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
    assert_eq!(lines[3], "build prune: skipped (off)");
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
        .args(["tool", "run-gates", "--bogus"])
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
    // The slot files exist before the race: concurrent first creations of the queue file can
    // fail on macOS, which is the slot module's concern and not this test's.
    drop(Job::sharing(Arc::clone(&slots)).hold_slot());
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
           landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             run:\n      \
               - name: whitespace\n        command: \"true\"\n      \
               - name: alpha\n        command: \"echo alpha\"\n        paths: [\"a/**\"]\n      \
               - name: beta\n        command: \"echo beta\"\n        paths: [\"b/**\"]\n\
         {extra}"
    )
}

/// A job in a git repository whose first commit holds `files`.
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
