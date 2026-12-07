//! The round's internals and the cargo sweep: the access-time reset on fixture target
//! directories with explicit times, and the sweep's order, arguments and skips with a stub cargo
//! that logs its calls.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::cargo_sweep::{self, NoSweep};
use super::*;

/// One second in nanoseconds.
const NS: i128 = 1_000_000_000;
/// A time well in the past.
const OLD: i128 = 1_700_000_000 * NS;

/// A file at `path` with access and modification times `at`.
fn file(path: &Path, at: i128) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
    fs::write(path, b"0123456789").expect("the file");
    cargo_sweep::set_times(path, at, at).expect("the times");
}

#[test]
fn the_reset_puts_fingerprint_access_times_below_modification_times() {
    let dir = TempDir::new().expect("a temporary directory");
    let target = dir.path();
    let units = [
        target.join("debug/.fingerprint/alpha-aaaa/lib-alpha"),
        target.join("debug/.fingerprint/alpha-aaaa/lib-alpha.json"),
        target.join("x86_64-unknown-linux-gnu/release/.fingerprint/beta-bbbb/bin-beta"),
    ];
    for path in &units {
        file(path, OLD);
    }
    let deps = target.join("debug/deps/libalpha-aaaa.rlib");
    file(&deps, OLD);
    let top = target.join("debug/alpha.d");
    file(&top, OLD);

    cargo_sweep::reset_access_times(target).expect("the reset");
    for path in &units {
        let meta = fs::symlink_metadata(path).expect("metadata");
        assert_eq!(
            cargo_sweep::atime(&meta),
            cargo_sweep::mtime(&meta) - cargo_sweep::RESET_MARGIN_NS,
            "{}",
            path.display()
        );
    }
    for path in [&deps, &top] {
        let meta = fs::symlink_metadata(path).expect("metadata");
        assert_eq!(
            cargo_sweep::atime(&meta),
            OLD,
            "{} is not reset",
            path.display()
        );
    }
}

#[test]
fn the_reset_of_a_missing_target_or_profile_resets_nothing() {
    let dir = TempDir::new().expect("a temporary directory");
    cargo_sweep::reset_access_times(&dir.path().join("missing")).expect("no target");
    fs::create_dir_all(dir.path().join("debug/deps")).expect("a profile without fingerprints");
    cargo_sweep::reset_access_times(dir.path()).expect("no profile");
}

#[test]
fn the_access_time_probe_leaves_nothing_behind() {
    let dir = TempDir::new().expect("a temporary directory");
    cargo_sweep::atime_works(dir.path()).expect("the probe runs");
    assert_eq!(fs::read_dir(dir.path()).expect("a listing").count(), 0);
}

#[test]
fn the_cargo_sweep_line_has_three_forms() {
    assert_eq!(cargo_sweep::line(Ok(Path::new("/t"))), "cargo sweep: /t");
    assert_eq!(
        cargo_sweep::line(Err(&NoSweep::Skipped("off".to_owned()))),
        "cargo sweep: skipped (off)"
    );
    assert_eq!(
        cargo_sweep::line(Err(&NoSweep::Failed("cargo sweep exited 1".to_owned()))),
        "cargo sweep: failed (cargo sweep exited 1)"
    );
}

#[test]
fn the_project_is_the_smallest_member_other_than_the_root() {
    let dir = TempDir::new().expect("a temporary directory");
    let root = dir.path().to_owned();
    let big = root.join("big");
    let small = root.join("small");
    for path in [
        "big/Cargo.toml",
        "big/src/a.rs",
        "big/src/b.rs",
        "small/Cargo.toml",
        "small/src/lib.rs",
    ] {
        file(&root.join(path), OLD);
    }
    let members = [root.clone(), big.clone(), small.clone()];
    assert_eq!(cargo_sweep::project_dir(&root, &members), small);
    assert_eq!(
        cargo_sweep::project_dir(&root, std::slice::from_ref(&root)),
        root
    );
}

/// A workspace with a stub cargo program that logs each call to `log`.
struct Stub {
    dir: TempDir,
}

impl Stub {
    /// A stub whose `sweep --version` exits `version` and whose `sweep --recursive` exits `run`,
    /// and whose `metadata` exits `metadata`.
    fn new(metadata: i32, version: i32, run: i32) -> Stub {
        let stub = Stub {
            dir: TempDir::new().expect("a temporary directory"),
        };
        let root = stub.root();
        for path in [
            "Cargo.toml",
            "small/Cargo.toml",
            "big/Cargo.toml",
            "big/src/lib.rs",
        ] {
            file(&root.join(path), OLD);
        }
        file(&stub.unit_file(), OLD);
        let meta = serde_json::json!({
            "target_directory": stub.target(),
            "workspace_root": root,
            "packages": [
                {"manifest_path": root.join("Cargo.toml")},
                {"manifest_path": root.join("big/Cargo.toml")},
                {"manifest_path": root.join("small/Cargo.toml")},
            ],
        });
        fs::write(stub.path().join("metadata.json"), meta.to_string()).expect("the metadata");
        let log = stub.log_path();
        let unit = stub.unit_file();
        let script = format!(
            "#!/bin/sh\n\
             echo \"cargo $*\" >>'{log}'\n\
             case \"$1 $2\" in\n\
             'metadata '*) cat '{meta}'; exit {metadata} ;;\n\
             'sweep --version') exit {version} ;;\n\
             'sweep --stamp')\n\
               set -- $(stat -c '%X %Y' '{unit}' 2>/dev/null || stat -f '%a %m' '{unit}')\n\
               if [ \"$1\" -lt \"$2\" ]; then echo reset >>'{log}'; else echo not-reset >>'{log}'; fi\n\
               exit 0 ;;\n\
             'sweep --recursive') echo 'stub sweep failed' >&2; exit {run} ;;\n\
             esac\n\
             exit 99\n",
            log = log.display(),
            meta = stub.path().join("metadata.json").display(),
            unit = unit.display(),
        );
        let cargo = stub.cargo();
        fs::write(&cargo, script).expect("the stub");
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("executable");
        fs::create_dir_all(root.join(".mintswarm/job/inputs")).expect("the inputs");
        let gates = serde_json::json!({"gates": [{
            "name": "a",
            "command": format!("echo gate >>'{}'", log.display()),
            "timeout": 60,
        }]});
        fs::write(
            root.join(".mintswarm/job/inputs/gates.json"),
            gates.to_string(),
        )
        .expect("the gates");
        stub
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn root(&self) -> PathBuf {
        self.path().join("ws")
    }

    fn target(&self) -> PathBuf {
        self.path().join("target")
    }

    fn unit_file(&self) -> PathBuf {
        self.target().join("debug/.fingerprint/u-1/lib-u")
    }

    fn cargo(&self) -> PathBuf {
        self.path().join("cargo")
    }

    fn log_path(&self) -> PathBuf {
        self.path().join("log")
    }

    /// The round with the stub as the cargo program, or with the sweep off; its exit code and
    /// the lines of the log and of stdout.
    fn round(&self, sweep: bool) -> (i32, Vec<String>, String) {
        let slots = TempDir::new().expect("a slot root");
        let env = |name: &str| match name {
            "MSW_GATE_SLOTS" => Some("1".into()),
            _ => None,
        };
        let cargo = self.cargo();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = run(
            &[],
            &self.root(),
            &self.root(),
            &env,
            slots.path(),
            sweep.then_some(cargo.as_os_str()),
            &mut stdout,
            &mut stderr,
        );
        let log = fs::read_to_string(self.log_path()).unwrap_or_default();
        let stdout = String::from_utf8(stdout).expect("UTF-8");
        (code, log.lines().map(str::to_owned).collect(), stdout)
    }

    fn stamp_dir(log: &[String]) -> String {
        log.iter()
            .find_map(|line| line.strip_prefix("cargo sweep --stamp "))
            .expect("a stamp")
            .to_owned()
    }
}

/// The `cargo sweep: ` line of `stdout`.
fn sweep_line(stdout: &str) -> &str {
    stdout
        .lines()
        .find(|line| line.starts_with("cargo sweep: "))
        .unwrap_or_else(|| panic!("no cargo sweep line: {stdout}"))
}

#[test]
fn the_round_resets_and_stamps_before_the_gates_and_sweeps_after_them() {
    let stub = Stub::new(0, 0, 0);
    let (code, log, stdout) = stub.round(true);
    assert_eq!(code, 0, "{stdout}");
    let stamp = Stub::stamp_dir(&log);
    let root = stub.root();
    assert_eq!(
        log,
        [
            format!(
                "cargo metadata --format-version 1 --no-deps --offline --manifest-path {}",
                root.join("Cargo.toml").display()
            ),
            "cargo sweep --version".to_owned(),
            format!("cargo sweep --stamp {stamp}"),
            "reset".to_owned(),
            "gate".to_owned(),
            format!(
                "cargo sweep --recursive --file {stamp} {}",
                root.join("small").display()
            ),
        ]
    );
    assert!(!Path::new(&stamp).starts_with(&root), "{stamp}");
    assert!(
        !Path::new(&stamp).exists(),
        "the stamp directory is removed"
    );
    assert_eq!(
        sweep_line(&stdout),
        format!("cargo sweep: {}", stub.target().display())
    );
}

#[test]
fn the_round_skips_the_sweep_when_off() {
    let stub = Stub::new(0, 0, 0);
    let (code, log, stdout) = stub.round(false);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(log, ["gate"]);
    assert_eq!(sweep_line(&stdout), "cargo sweep: skipped (off)");
}

#[test]
fn the_round_skips_the_sweep_without_a_workspace() {
    let stub = Stub::new(1, 0, 0);
    let (code, log, stdout) = stub.round(true);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(log.last().map(String::as_str), Some("gate"));
    assert_eq!(
        sweep_line(&stdout),
        "cargo sweep: skipped (no Cargo workspace: cargo metadata failed)"
    );
}

#[test]
fn the_round_skips_the_sweep_without_cargo_sweep() {
    let stub = Stub::new(0, 101, 0);
    let (code, log, stdout) = stub.round(true);
    assert_eq!(code, 0, "{stdout}");
    assert!(!log.iter().any(|line| line.contains("--stamp")), "{log:?}");
    assert_eq!(log.last().map(String::as_str), Some("gate"));
    assert_eq!(
        sweep_line(&stdout),
        "cargo sweep: skipped (no cargo-sweep: cargo sweep exited 101)"
    );
}

#[test]
fn the_round_skips_the_sweep_without_a_target_directory() {
    let stub = Stub::new(0, 0, 0);
    fs::remove_dir_all(stub.target()).expect("the target goes");
    let (code, _, stdout) = stub.round(true);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(
        sweep_line(&stdout),
        format!(
            "cargo sweep: skipped (no target directory {} at the round's start)",
            stub.target().display()
        )
    );
}

#[test]
fn a_failing_cargo_sweep_leaves_the_exit_code_alone() {
    let stub = Stub::new(0, 0, 3);
    let (code, _, stdout) = stub.round(true);
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(
        sweep_line(&stdout),
        "cargo sweep: failed (cargo sweep exited 3: stub sweep failed)"
    );
}

#[test]
fn the_input_is_refused_unless_it_names_gates_with_commands() {
    for bad in [
        &b"not json"[..],
        br#"{"other": []}"#,
        br#"{"gates": []}"#,
        br#"{"gates": [{"name": "", "command": "true"}]}"#,
        br#"{"gates": [{"name": "a"}]}"#,
        br#"{"gates": [{"name": "a", "command": "true", "timeout": 0}]}"#,
        br#"{"gates": [{"name": "a", "command": "true", "timeout": -1}]}"#,
        br#"{"gates": [{"name": "a", "command": "true", "timeout": "5"}]}"#,
        br#"{"gates": [{"name": 1, "command": "true"}]}"#,
    ] {
        let refused = parse_input(bad).expect_err("refused");
        assert!(
            refused
                .to_string()
                .starts_with("unusable .mintswarm/job/inputs/gates.json: "),
            "{refused}"
        );
    }
    let gates = parse_input(
        br#"{"gates": [{"name": "a", "command": "true", "timeout": 1.5, "run": true}]}"#,
    )
    .expect("usable");
    assert_eq!(gates[0].timeout(), Duration::from_millis(1500));
    assert_eq!(gates[0].timeout_seconds().to_string(), "1.5");
}

#[test]
fn the_tail_keeps_the_last_lines() {
    let mut tail = Tail::default();
    for n in 0..250 {
        tail.push(format!("line {n}\r\n").as_bytes());
    }
    tail.push(b"unterminated");
    let lines = tail.lines();
    assert_eq!(lines.len(), TAIL_LINES);
    assert_eq!(lines[0], "line 51");
    assert_eq!(lines[TAIL_LINES - 1], "unterminated");

    let mut split = Tail::default();
    split.push(b"one\ntw");
    split.push(b"o\n");
    assert_eq!(split.lines(), ["one", "two"]);
}

#[test]
fn every_gate_runs_the_workspace() {
    assert_eq!(
        every_gate_command("cargo nextest run {packages} && cargo test --doc {lib_packages}"),
        "cargo nextest run --workspace && cargo test --doc --workspace"
    );
}

#[test]
fn a_leader_exit_is_seen_without_reaping_it() {
    let mut child = Command::new("true").spawn().expect("true runs");
    let leader = Pid::from_child(&child);
    assert_eq!(
        watch_leader(leader, Instant::now() + Duration::from_secs(10)),
        Leader::Exited
    );
    assert!(
        child.try_wait().expect("a status").is_some(),
        "the leader was still there to reap"
    );
}

#[test]
fn a_running_leader_is_seen_running_at_the_deadline() {
    let mut child = Command::new("sleep").arg("10").spawn().expect("sleep runs");
    let leader = Pid::from_child(&child);
    assert_eq!(
        watch_leader(leader, Instant::now() + Duration::from_millis(50)),
        Leader::Running
    );
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn a_reaped_leader_is_not_waitable() {
    let mut child = Command::new("true").spawn().expect("true runs");
    let leader = Pid::from_child(&child);
    child.wait().expect("the leader is reaped");
    assert!(matches!(
        watch_leader(leader, Instant::now() + Duration::from_secs(10)),
        Leader::NotWaitable(_)
    ));
}

#[test]
fn a_held_cargo_lock_skips_the_sweep_and_a_free_one_is_taken() {
    let stub = Stub::new(0, 0, 0);
    let prepared = cargo_sweep::prepare(&stub.root(), stub.cargo().as_os_str()).expect("prepared");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(stub.target().join("debug/.cargo-lock"))
        .expect("the lock file");
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).expect("the lock");
    assert_eq!(
        cargo_sweep::sweep(&prepared, &stub.root(), Duration::from_millis(200)),
        Err(NoSweep::Skipped(
            "debug .cargo-lock held for 0.2 s".to_owned()
        ))
    );
    let log = fs::read_to_string(stub.log_path()).expect("the log");
    assert!(!log.contains("--recursive"), "{log}");
    drop(lock);
    assert_eq!(
        cargo_sweep::sweep(&prepared, &stub.root(), Duration::from_millis(200)),
        Ok(())
    );
    let log = fs::read_to_string(stub.log_path()).expect("the log");
    assert!(log.contains("cargo sweep --recursive --file "), "{log}");
}
