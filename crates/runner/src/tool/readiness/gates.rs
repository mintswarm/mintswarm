//! `--run-gates`: each gate gates-run accepts (the first of each name), in order, run as
//! `bash -c <command>` in a fresh detached worktree of the commit.
//!
//! The worktree is added under a new temporary directory with
//! [`GitStore::add_detached_worktree`], with hooks off and the rest of the neutral git
//! environment, except that the commit's `.gitattributes` apply: the repository's configured
//! filters (smudge and process), eol conversions and encodings run on the checkout, as they do on
//! a plain checkout, which the static signals never do. It is removed right after the gate: owner
//! write permission is restored on the tree, then `git worktree remove --force --force` runs,
//! then the directory is removed. The gate runs in its own process group, with its standard
//! streams on the null device and the environment the tool was started with, minus git's
//! repository-local variables, so its git commands work on its own worktree. The timeout is the
//! gate's `timeout` when it is a positive integer, otherwise [`DEFAULT_TIMEOUT_S`].
//!
//! Whether the gate exits, times out or a signal arrives, its whole process group is killed with
//! the gate runner's `kill_group` before its leader is reaped, so nothing it started in the
//! background outlives it; a process that starts its own session escapes this.
//!
//! Signal `gates gate:<name>` passes on exit 0 and otherwise gives `exit code N` or
//! `timed out after N s`. With no config, or no gate gates-run accepts, one signal
//! `gates gate-run` fails.
//!
//! SIGTERM, SIGINT and SIGHUP are caught from the first gate on, through [`Terminate`]: one that
//! arrives while a gate runs ends the gate's process group, and after its worktree is removed the
//! run stops as unusable input, `terminated by <SIGNAL> while running the gates`. The flags stay
//! registered, and the caller checks them again before it writes the verdict.

use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mintswarm_domain::ids::RevId;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::io_phrase::write_phrase;
use mintswarm_rules::readiness::{GATES, RunnableGate, Signal, no_config, runnable_gates};
use rustix::process::Pid;
use serde_json::Value;
use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

use crate::exec::git::GitStore;
use crate::tool::run_gates::{DEFAULT_TIMEOUT_S, Leader, kill_group, watch_leader};

/// git's repository-local variables (`git rev-parse --local-env-vars`, and `GIT_NAMESPACE`),
/// kept from the gates.
pub const GIT_LOCAL_ENV: [&str; 16] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// The prefixes of further repository-local variables kept from the gates.
pub const GIT_LOCAL_PREFIXES: [&str; 2] = ["GIT_CONFIG_KEY_", "GIT_CONFIG_VALUE_"];

/// How long the gate's leader is watched before the signal flags are looked at again.
const SLICE: Duration = Duration::from_millis(50);

/// The signals caught while the gates run, with their names.
const CAUGHT: [(i32, &str); 3] = [(SIGTERM, "SIGTERM"), (SIGINT, "SIGINT"), (SIGHUP, "SIGHUP")];

/// The flags set by SIGTERM, SIGINT and SIGHUP once the gate phase starts.
#[derive(Debug, Default)]
pub struct Terminate {
    flags: Vec<(&'static str, Arc<AtomicBool>)>,
}

impl Terminate {
    /// Registers a flag for each caught signal; the flags stay registered until the process
    /// exits.
    fn register() -> Result<Self, Unusable> {
        let mut flags = Vec::new();
        for (signal, name) in CAUGHT {
            let flag = Arc::new(AtomicBool::new(false));
            signal_hook::flag::register(signal, Arc::clone(&flag)).map_err(|error| {
                Unusable::new(format!(
                    "cannot catch {name} while running the gates: {}",
                    write_phrase(error.kind())
                ))
            })?;
            flags.push((name, flag));
        }
        Ok(Terminate { flags })
    }

    /// The name of the first caught signal that has arrived.
    fn arrived(&self) -> Option<&'static str> {
        self.flags
            .iter()
            .find(|(_, flag)| flag.load(Ordering::SeqCst))
            .map(|(name, _)| *name)
    }

    /// Unusable input when a caught signal has arrived.
    pub fn check(&self) -> Result<(), Unusable> {
        match self.arrived() {
            Some(name) => Err(terminated(name)),
            None => Ok(()),
        }
    }
}

fn terminated(name: &str) -> Unusable {
    Unusable::new(format!("terminated by {name} while running the gates"))
}

/// The gate signals, and the flags the caller checks again before it writes the verdict.
#[derive(Debug)]
pub struct Ran {
    /// One signal per gate run, or the one failing `gate-run` signal.
    pub signals: Vec<Signal>,
    /// The caught signals' flags, empty when no gate ran.
    pub terminate: Terminate,
}

/// Runs the gates of `config`, the config at `config_path`, at `commit`; `config` is `None` when
/// the commit has none.
pub fn run(
    store: &GitStore,
    commit: &RevId,
    config_path: &str,
    config: Option<&Value>,
) -> Result<Ran, Unusable> {
    let failed = |reason: String| Ran {
        signals: vec![Signal::from_reasons(GATES, "gate-run", vec![reason])],
        terminate: Terminate::default(),
    };
    let Some(config) = config else {
        return Ok(failed(no_config(config_path, &commit.0)));
    };
    let gates = runnable_gates(config);
    if gates.is_empty() {
        return Ok(failed(
            "pipeline.gates.run has no gate that can run".to_owned(),
        ));
    }
    let terminate = Terminate::register()?;
    let mut signals = Vec::with_capacity(gates.len());
    for gate in &gates {
        signals.push(run_gate(store, commit, gate, &terminate)?);
    }
    Ok(Ran { signals, terminate })
}

/// How a gate's command ended.
enum Ended {
    Exited(i64),
    TimedOut,
    Terminated(&'static str),
    CannotStart(String),
}

fn run_gate(
    store: &GitStore,
    commit: &RevId,
    gate: &RunnableGate,
    terminate: &Terminate,
) -> Result<Signal, Unusable> {
    let name = &gate.name;
    let timeout = gate.timeout.unwrap_or(DEFAULT_TIMEOUT_S);
    let parent = tempfile::Builder::new()
        .prefix("msw-readiness-gate-")
        .tempdir()
        .map_err(|error| {
            Unusable::new(format!(
                "gate {name}: cannot make a temporary directory: {}",
                write_phrase(error.kind())
            ))
        })?;
    let worktree = parent.path().join("wt");
    let ended = match store.add_detached_worktree(&worktree, commit) {
        Ok(()) => execute(&gate.command, &worktree, timeout, terminate),
        Err(error) => {
            let mut problems = vec![format!("cannot add a worktree: {error}")];
            problems.extend(clean_up(store, parent, &worktree));
            return Err(Unusable::new(format!(
                "gate {name}: {}",
                problems.join("; ")
            )));
        }
    };
    let problems = clean_up(store, parent, &worktree);
    if !problems.is_empty() {
        return Err(Unusable::new(format!(
            "gate {name}: cannot clean up its worktree: {}",
            problems.join("; ")
        )));
    }
    let signal = format!("gate:{name}");
    let reasons = match ended {
        Ended::Exited(0) => Vec::new(),
        Ended::Exited(code) => vec![format!("exit code {code}")],
        Ended::TimedOut => vec![format!("timed out after {timeout} s")],
        Ended::Terminated(name) => return Err(terminated(name)),
        Ended::CannotStart(phrase) => vec![format!("bash cannot start: {phrase}")],
    };
    Ok(Signal::from_reasons(GATES, &signal, reasons))
}

/// Runs `command` with `bash -c` in `cwd`, in its own process group, until it exits, `timeout`
/// seconds pass or a caught signal arrives, then kills its whole group and reaps its leader.
fn execute(command: &str, cwd: &Path, timeout: u64, terminate: &Terminate) -> Ended {
    let mut bash = Command::new("bash");
    bash.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    for (key, _) in std::env::vars_os() {
        let text = key.to_string_lossy();
        if GIT_LOCAL_ENV.contains(&text.as_ref())
            || GIT_LOCAL_PREFIXES
                .iter()
                .any(|prefix| text.starts_with(prefix))
        {
            bash.env_remove(&key);
        }
    }
    let mut child = match bash.spawn() {
        Ok(child) => child,
        Err(error) => return Ended::CannotStart(write_phrase(error.kind()).to_owned()),
    };
    let leader = Pid::from_child(&child);
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut ended = None;
    loop {
        if let Some(name) = terminate.arrived() {
            ended = Some(Ended::Terminated(name));
            break;
        }
        let now = Instant::now();
        if now >= deadline {
            ended = Some(Ended::TimedOut);
            break;
        }
        match watch_leader(leader, deadline.min(now + SLICE)) {
            Leader::Exited => break,
            Leader::Running => {}
            // Reaped already, so its group id may be reused: nothing is signalled.
            Leader::NotWaitable(_) => {
                return match child.wait() {
                    Ok(status) => Ended::Exited(exit_code(status)),
                    Err(error) => Ended::CannotStart(write_phrase(error.kind()).to_owned()),
                };
            }
        }
    }
    // The leader is unreaped, so its pid still names its group.
    kill_group(leader);
    let status = child.wait();
    match ended {
        Some(ended) => ended,
        None => match status {
            Ok(status) => Ended::Exited(exit_code(status)),
            Err(error) => Ended::CannotStart(write_phrase(error.kind()).to_owned()),
        },
    }
}

/// The leader's exit code, or minus the signal that ended it.
fn exit_code(status: std::process::ExitStatus) -> i64 {
    status
        .code()
        .map(i64::from)
        .or_else(|| status.signal().map(|signal| -i64::from(signal)))
        .unwrap_or(-1)
}

/// Removes the gate's worktree and its temporary directory: owner write permission restored on
/// the tree, then `git worktree remove --force --force`, then the directory; what went wrong.
fn clean_up(store: &GitStore, parent: tempfile::TempDir, worktree: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    restore_writable(parent.path());
    if worktree.symlink_metadata().is_ok()
        && let Err(error) = store.remove_worktree(worktree)
    {
        problems.push(format!("{error}"));
    }
    if let Err(error) = parent.close() {
        problems.push(format!(
            "cannot remove its temporary directory: {}",
            write_phrase(error.kind())
        ));
    }
    problems
}

/// Gives the owner read, write and search permission on every directory under `path`, symbolic
/// links not followed.
fn restore_writable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = path.symlink_metadata() else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode() | 0o700;
    if std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).is_err() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        restore_writable(&entry.path());
    }
}
