//! `mintswarm-runner tool run-gates`: the gate runner, which runs a job's gates round in the
//! working directory, the worktree root, and records it as a CTRF report.
//!
//! ```text
//! run-gates              run the selected gates and write the report
//! run-gates --verdict    the gates verdict, read from the report; runs nothing
//! run-gates --failures   the failed gates as plain text, for the gates agent
//! ```
//!
//! **Input.** `.mintswarm/job/inputs/gates.json` ([`INPUT_PATH`]) is an object whose `gates` is a
//! non-empty list of gates, each with a non-empty string `name` and `command` and an optional
//! positive `timeout` in seconds, [`DEFAULT_TIMEOUT_S`] when absent. Anything else is unusable.
//!
//! **Selection.** The round reads `base` from `.mintswarm/job/inputs/vcs.json` and selects with
//! [`gate_select`]'s local selection on that base and `HEAD`, in-process: no
//! script runs and nothing is built. A selected gate runs the selection's command, its
//! placeholders expanded; a gate the selection leaves out is skipped with the selection's reason.
//! When there is no usable `vcs.json` or the selection fails, every gate runs, and so does a gate
//! the selection names without a command or does not name: such a gate runs the input's command
//! with `{packages}` and `{lib_packages}` replaced by `--workspace`. One `gate selection: ` line
//! says how many gates run, or why every gate does.
//!
//! **The round.** It deletes the stale report, reads the input and selects. It then takes the
//! round's start and prepares the build prune (`prune`), and only then waits for one gate slot
//! ([`GateSlots`]), which it holds while the gates run and no longer. Each gate runs with
//! `bash -c` in its own process group, with stdin closed and `CARGO_INCREMENTAL=0`, its stdout
//! and stderr on one pipe of which the last [`TAIL_LINES`] lines are kept. Its timeout counts from
//! its own spawn: at that deadline its group is killed and it timed out. When its leader exits
//! first, the rest of its group is killed at once, so a background child cannot hold the pipe; the
//! leader is reaped only after the kill, so the kill never reaches a reused group id. Output still
//! unread at the deadline (from a process that left the group) is given up after [`GRACE`].
//!
//! After the gates, the round writes [`REPORT_PATH`], one [`Test`] per input gate in order, prints
//! one line per gate (`pass`, `FAIL`, `timeout` or `skip`), prunes outside the slot and prints the
//! prune's line, then prints the tracked files that differ from `HEAD` after a
//! `modified tracked files:` line, or `modified tracked files: unknown (<reason>)`.
//!
//! **Exits.** 0 when every gate that ran passed and at least one ran, 1 otherwise, 2 when the
//! arguments, the input or the slot settings are unusable or the slot wait reached its deadline:
//! then one `run-gates: ` line goes to stderr and no report is written. `--verdict` prints
//! `gates passed` or `gates failed: <reason>` and exits with [`Verdict::exit_code`]; `--failures`
//! prints `== <name>: <message>` and the trace of each failed gate, or `no failed gates`, and
//! exits 2 when the report cannot give them.

mod prune;

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mintswarm_domain::ctrf::verdict::INPUT_PATH;
use mintswarm_domain::ctrf::{
    self, Extra, Freshness, GateExtra, InputFile, REPORT_FORMAT, REPORT_PATH, ReportFile, Results,
    SPEC_VERSION, Status, Summary, TOOL_NAME, Test, Tool, Verdict,
};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_select::Gate;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};
use serde::Deserialize;
use serde_json::Number;

use super::atomic_write;
use super::gate_select;
use super::msw_vcs::VCS_JSON;
use crate::exec::gate_slots::{self, GateSlots};
use crate::exec::git::remove_dropped_env;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool run-gates [--verdict | --failures]";

/// The report's `generatedBy`.
pub const GENERATED_BY: &str = "mintswarm-runner tool run-gates";

/// A gate's timeout when the input gives none, in seconds.
pub const DEFAULT_TIMEOUT_S: u64 = 1800;

/// How many of a gate's last output lines are kept.
pub const TAIL_LINES: usize = 200;

/// How long a gate's output is still read after its deadline.
pub const GRACE: Duration = Duration::from_secs(5);

/// The placeholders an every-gate run replaces with `--workspace`.
const PLACEHOLDERS: [&str; 2] = ["{packages}", "{lib_packages}"];

/// The first and the longest pause between two looks at a gate's leader.
const BACKOFF: (Duration, Duration) = (Duration::from_millis(5), Duration::from_millis(200));

/// The environment lookup the slot settings are read through.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// Runs the tool on `argv`, the arguments after `tool run-gates`, in the worktree root `cwd`:
/// slot settings come from `env` and `cwd`'s `runner.yaml`, the slot directory under `slot_root`,
/// and the build prune runs only when `prune` holds. Lines go to `stdout` and `stderr`, failures
/// to write them ignored. Returns the exit code.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    env: Env<'_>,
    slot_root: &Path,
    prune: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let code = match argv {
        [] => round(cwd, env, slot_root, prune, stdout, stderr),
        [flag] if flag == "--verdict" => Ok(verdict(cwd, stdout, stderr)),
        [flag] if flag == "--failures" => Ok(failures(cwd, stdout, stderr)),
        _ => Err(Unusable::new(USAGE)),
    };
    let code = code.unwrap_or_else(|unusable| {
        let _ = writeln!(stderr, "run-gates: {unusable}");
        2
    });
    let _ = stdout.flush();
    code
}

/// One gate of the input.
#[derive(Debug, Deserialize)]
pub(crate) struct InputGate {
    /// The gate's name.
    pub name: String,
    /// The gate's command.
    pub command: String,
    /// The gate's timeout in seconds, as the input gives it.
    #[serde(default)]
    pub timeout: Option<Number>,
}

impl InputGate {
    /// The timeout as the input gives it, or the default.
    fn timeout_seconds(&self) -> Number {
        self.timeout
            .clone()
            .unwrap_or_else(|| Number::from(DEFAULT_TIMEOUT_S))
    }

    /// The timeout as a duration.
    fn timeout(&self) -> Duration {
        self.timeout
            .as_ref()
            .and_then(Number::as_f64)
            .and_then(|secs| Duration::try_from_secs_f64(secs).ok())
            .unwrap_or(Duration::from_secs(DEFAULT_TIMEOUT_S))
    }
}

/// The `gates.json` input's gates, from its bytes.
pub(crate) fn parse_input(bytes: &[u8]) -> Result<Vec<InputGate>, Unusable> {
    #[derive(Deserialize)]
    struct Input {
        gates: Vec<InputGate>,
    }
    let unusable = |detail: &str| Unusable::new(format!("unusable {INPUT_PATH}: {detail}"));
    let input: Input = serde_json::from_slice(bytes).map_err(|e| unusable(&e.to_string()))?;
    if input.gates.is_empty() {
        return Err(unusable("no gates defined"));
    }
    for gate in &input.gates {
        if gate.name.is_empty() || gate.command.is_empty() {
            return Err(unusable("a gate without name or command"));
        }
        let positive = gate.timeout.as_ref().is_none_or(|timeout| {
            timeout
                .as_f64()
                .is_some_and(|secs| secs > 0.0 && Duration::try_from_secs_f64(secs).is_ok())
        });
        if !positive {
            return Err(unusable(&format!(
                "the timeout of {} is not a positive number of seconds",
                gate.name
            )));
        }
    }
    Ok(input.gates)
}

/// What the round does with one gate.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// Run this command.
    Run(String),
    /// Skip the gate, for this reason.
    Skip(String),
}

/// `command` with each placeholder replaced by `--workspace`.
pub(crate) fn every_gate_command(command: &str) -> String {
    PLACEHOLDERS
        .iter()
        .fold(command.to_owned(), |command, placeholder| {
            command.replace(placeholder, "--workspace")
        })
}

/// What the round does with each of `gates`, and the `gate selection: ` line.
fn choose(cwd: &Path, gates: &[InputGate]) -> (Vec<Choice>, String) {
    let selection = base(cwd)
        .and_then(|base| gate_select::local(cwd, &base).map_err(|unusable| unusable.to_string()));
    let decided: HashMap<String, Gate> = match selection {
        Ok(selection) => selection
            .gates
            .into_iter()
            .map(|gate| (gate.name.clone(), gate))
            .collect(),
        Err(why) => {
            let choices = gates
                .iter()
                .map(|gate| Choice::Run(every_gate_command(&gate.command)))
                .collect();
            return (choices, format!("gate selection: every gate runs ({why})"));
        }
    };
    let choices: Vec<Choice> = gates
        .iter()
        .map(|gate| match decided.get(&gate.name) {
            Some(decided) if !decided.run => Choice::Skip(decided.reason.clone()),
            Some(Gate {
                command: Some(command),
                ..
            }) => Choice::Run(command.clone()),
            _ => Choice::Run(every_gate_command(&gate.command)),
        })
        .collect();
    let running = choices
        .iter()
        .filter(|choice| matches!(choice, Choice::Run(_)))
        .count();
    let line = format!(
        "gate selection: {running} of {} gates selected",
        gates.len()
    );
    (choices, line)
}

/// The job's base from `vcs.json` in `cwd`, or why there is none.
fn base(cwd: &Path) -> Result<String, String> {
    let bytes = match fs::read(cwd.join(VCS_JSON)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(format!("no {VCS_JSON}")),
        Err(_) => return Err(format!("unusable {VCS_JSON}")),
    };
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|vcs| vcs["base"].as_str().map(str::to_owned))
        .filter(|base| !base.is_empty())
        .ok_or_else(|| format!("unusable {VCS_JSON}"))
}

/// Milliseconds since the epoch.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The round; its exit code.
fn round(
    cwd: &Path,
    env: Env<'_>,
    slot_root: &Path,
    prune: bool,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<i32, Unusable> {
    let report_path = cwd.join(REPORT_PATH);
    match fs::remove_file(&report_path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(Unusable::new(format!("cannot remove {REPORT_PATH}: {e}")));
        }
        _ => {}
    }
    let input = fs::read(cwd.join(INPUT_PATH))
        .map_err(|e| Unusable::new(format!("unusable {INPUT_PATH}: {e}")))?;
    let gates = parse_input(&input)?;
    let (choices, line) = choose(cwd, &gates);
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();

    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let started = Instant::now();
    let prepared = if prune {
        prune::prepare(cwd)
    } else {
        Err("off".to_owned())
    };

    let settings = gate_slots::resolve(env, cwd, std::thread::available_parallelism().ok())?;
    let slot = GateSlots::open(slot_root, settings)?.acquire(stderr)?;
    let mut tests = Vec::with_capacity(gates.len());
    for (gate, choice) in gates.iter().zip(&choices) {
        tests.push(match choice {
            Choice::Run(command) => run_gate(gate, command, cwd)?,
            Choice::Skip(reason) => skip_gate(gate, reason),
        });
    }
    drop(slot);

    let count = |status: Status| tests.iter().filter(|test| test.status == status).count() as u64;
    let (passed, skipped) = (count(Status::Passed), count(Status::Skipped));
    let total = tests.len() as u64;
    let report = ctrf::Report {
        report_format: REPORT_FORMAT.to_owned(),
        spec_version: SPEC_VERSION.to_owned(),
        report_id: uuid::Uuid::now_v7().to_string(),
        timestamp: format_utc_seconds(start.as_secs()),
        generated_by: GENERATED_BY.to_owned(),
        results: Results {
            tool: Tool {
                name: TOOL_NAME.to_owned(),
            },
            summary: Summary {
                tests: total,
                passed,
                failed: total - passed - skipped,
                skipped,
                pending: 0,
                other: 0,
                start: start.as_millis() as u64,
                stop: now_ms(),
                duration: started.elapsed().as_millis() as u64,
            },
            tests,
        },
    };
    let mut text = serde_json::to_string_pretty(&report)
        .map_err(|e| Unusable::new(format!("cannot serialise the report: {e}")))?;
    text.push('\n');
    atomic_write::write(&report_path, text.as_bytes())
        .map_err(|e| Unusable::new(format!("cannot write {REPORT_PATH}: {e}")))?;

    for test in &report.results.tests {
        let state = match test.status {
            Status::Passed => "pass",
            Status::Skipped => "skip",
            _ if test.raw_status.as_deref() == Some("timeout") => "timeout",
            _ => "FAIL",
        };
        let seconds = test.duration as f64 / 1000.0;
        let _ = writeln!(stdout, "{state:7} {} ({seconds:.1}s)", test.name);
    }
    let line = match &prepared {
        Ok(prepared) => {
            let floor = i128::from(start.as_secs()) * 1_000_000_000;
            let pruned = prune::prune(&prepared.target, floor, &prepared.reset, prune::LOCK_WAIT);
            prune::line(Ok((&prepared.target, &pruned)))
        }
        Err(reason) => prune::line(Err(reason)),
    };
    let _ = writeln!(stdout, "{line}");
    match modified_tracked_files(cwd) {
        Ok(paths) if paths.is_empty() => {}
        Ok(paths) => {
            let _ = writeln!(stdout, "modified tracked files:");
            for path in paths {
                let _ = writeln!(stdout, "{path}");
            }
        }
        Err(reason) => {
            let _ = writeln!(stdout, "modified tracked files: unknown ({reason})");
        }
    }
    Ok(if passed >= 1 && passed + skipped == total {
        0
    } else {
        1
    })
}

/// The test of a gate the selection left out, for `reason`.
fn skip_gate(gate: &InputGate, reason: &str) -> Test {
    let now = now_ms();
    Test {
        name: gate.name.clone(),
        status: Status::Skipped,
        duration: 0,
        start: now,
        stop: now,
        stdout: None,
        message: Some(reason.to_owned()),
        trace: None,
        raw_status: None,
        extra: extra(&gate.command, None, false, gate.timeout_seconds()),
    }
}

/// A test's `extra`.
fn extra(command: &str, exit_code: Option<i64>, timed_out: bool, timeout: Number) -> Extra {
    Extra {
        gate: GateExtra {
            command: command.to_owned(),
            exit_code,
            timed_out,
            timeout_seconds: timeout,
        },
    }
}

/// Runs `gate` as `command` in `cwd`; its test.
fn run_gate(gate: &InputGate, command: &str, cwd: &Path) -> Result<Test, Unusable> {
    let start = now_ms();
    let started = Instant::now();
    let ran = execute(command, cwd, gate.timeout())
        .map_err(|e| Unusable::new(format!("cannot run the gate {}: {e}", gate.name)))?;
    let duration = started.elapsed().as_millis() as u64;
    let passed = !ran.timed_out && ran.exit_code == Some(0);
    let lines = Some(ran.lines).filter(|lines| !lines.is_empty());
    let (message, trace, raw_status) = if passed {
        (None, None, None)
    } else if ran.timed_out {
        (
            Some(format!("timed out after {} s", gate.timeout_seconds())),
            lines.as_ref().map(|lines| lines.join("\n")),
            Some("timeout".to_owned()),
        )
    } else {
        (
            Some(format!("exit code {}", ran.exit_code.unwrap_or_default())),
            lines.as_ref().map(|lines| lines.join("\n")),
            None,
        )
    };
    Ok(Test {
        name: gate.name.clone(),
        status: if passed {
            Status::Passed
        } else {
            Status::Failed
        },
        duration,
        start,
        stop: now_ms(),
        stdout: lines,
        message,
        trace,
        raw_status,
        extra: extra(
            command,
            ran.exit_code,
            ran.timed_out,
            gate.timeout_seconds(),
        ),
    })
}

/// How a gate's command ended.
#[derive(Debug)]
pub(crate) struct Ran {
    /// The leader's exit code, or minus the signal that ended it; `None` on a timeout.
    pub exit_code: Option<i64>,
    /// Whether it timed out.
    pub timed_out: bool,
    /// The last lines of its output.
    pub lines: Vec<String>,
}

/// Runs `command` with `bash -c` in `cwd`, in its own process group, under `timeout` from its
/// spawn.
pub(crate) fn execute(command: &str, cwd: &Path, timeout: Duration) -> io::Result<Ran> {
    let (mut reader, writer) = io::pipe()?;
    let mut bash = Command::new("bash");
    bash.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .env("CARGO_INCREMENTAL", "0")
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .process_group(0);
    let mut child = bash.spawn()?;
    let deadline = Instant::now() + timeout;
    // The command holds the pipe's write end; dropping it leaves the gate's processes alone on it.
    drop(bash);

    let tail = Arc::new(Mutex::new(Tail::default()));
    let (done, finished) = mpsc::channel();
    let shared = Arc::clone(&tail);
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(&buffer[..n]),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = done.send(());
    });

    let leader = Pid::from_child(&child);
    let exited = match watch_leader(leader, deadline) {
        Leader::Exited => true,
        Leader::Running => false,
        // The leader may be reaped already, and its group id reused: nothing is signalled.
        Leader::NotWaitable(e) => return Err(e.into()),
    };
    // The leader is still unreaped, so its pid still names its group.
    match rustix::process::kill_process_group(leader, Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(e) => tracing::warn!(error = %e, "cannot kill a gate's process group"),
    }
    let status = child.wait()?;
    let left = deadline.saturating_duration_since(Instant::now());
    let _ = finished.recv_timeout(left + GRACE);
    let lines = tail
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .lines();
    let exit_code = status
        .code()
        .map(i64::from)
        .or_else(|| status.signal().map(|signal| -i64::from(signal)));
    Ok(Ran {
        exit_code: if exited { exit_code } else { None },
        timed_out: !exited,
        lines,
    })
}

/// What [`watch_leader`] saw of a gate's leader.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Leader {
    /// It exited and is still unreaped, so its pid still names its group.
    Exited,
    /// It was still running at the deadline, unreaped.
    Running,
    /// It cannot be waited for, as when it was reaped already: its group must not be signalled.
    NotWaitable(rustix::io::Errno),
}

/// Watches the child `leader` until it exits or `deadline` passes, without reaping it.
pub(crate) fn watch_leader(leader: Pid, deadline: Instant) -> Leader {
    let mut pause = BACKOFF.0;
    loop {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        match rustix::process::waitid(WaitId::Pid(leader), options) {
            Ok(Some(_)) => return Leader::Exited,
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(e) => return Leader::NotWaitable(e),
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Leader::Running;
        }
        std::thread::sleep(pause.min(left));
        pause = (pause * 2).min(BACKOFF.1);
    }
}

/// The last [`TAIL_LINES`] lines of a stream, fed in chunks.
#[derive(Debug, Default)]
pub(crate) struct Tail {
    lines: std::collections::VecDeque<Vec<u8>>,
    partial: Vec<u8>,
}

impl Tail {
    /// Adds `bytes` to the stream.
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while let Some(end) = rest.iter().position(|&b| b == b'\n') {
            self.partial.extend_from_slice(&rest[..end]);
            self.lines.push_back(std::mem::take(&mut self.partial));
            if self.lines.len() > TAIL_LINES {
                self.lines.pop_front();
            }
            rest = &rest[end + 1..];
        }
        self.partial.extend_from_slice(rest);
    }

    /// The last [`TAIL_LINES`] lines, an unterminated last line included, decoded as UTF-8 with
    /// replacement, each without a trailing carriage return.
    pub(crate) fn lines(&self) -> Vec<String> {
        let partial = Some(&self.partial).filter(|partial| !partial.is_empty());
        let all: Vec<&Vec<u8>> = self.lines.iter().chain(partial).collect();
        all[all.len().saturating_sub(TAIL_LINES)..]
            .iter()
            .map(|line| {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                String::from_utf8_lossy(line).into_owned()
            })
            .collect()
    }
}

/// The tracked files of the worktree at `cwd` that differ from `HEAD`, a rename or copy as its new
/// path and then its original; why they cannot be listed otherwise.
fn modified_tracked_files(cwd: &Path) -> Result<Vec<String>, String> {
    let mut status = Command::new("git");
    remove_dropped_env(&mut status);
    let output = status
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.fsmonitor=false"])
        .args(["status", "--porcelain", "--untracked-files=no", "-z"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git status: {e}"))?;
    if !output.status.success() {
        return Err(match output.status.code() {
            Some(code) => format!("git status exited {code}"),
            None => "git status was killed".to_owned(),
        });
    }
    let mut paths = Vec::new();
    let mut entries = output.stdout.split(|&b| b == 0);
    while let Some(entry) = entries.next() {
        if entry.len() < 4 {
            continue;
        }
        paths.push(String::from_utf8_lossy(&entry[3..]).into_owned());
        if matches!(entry[0], b'R' | b'C') {
            // -z gives a rename's or copy's original path as the next entry.
            if let Some(original) = entries.next().filter(|original| !original.is_empty()) {
                paths.push(String::from_utf8_lossy(original).into_owned());
            }
        }
    }
    Ok(paths)
}

/// The file at `path` in `cwd`: its bytes, or why it cannot be read, `None` when missing.
fn read(cwd: &Path, path: &str) -> Result<Option<Vec<u8>>, String> {
    match fs::read(cwd.join(path)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The report as the verdict and the failures take it.
fn report_file<'a>(report: &'a Result<Option<Vec<u8>>, String>) -> ReportFile<'a> {
    match report {
        Ok(Some(bytes)) => ReportFile::Bytes(bytes),
        Ok(None) => ReportFile::Missing,
        Err(reason) => ReportFile::Unreadable(reason),
    }
}

/// `--verdict`; its exit code.
fn verdict(cwd: &Path, stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let report = read(cwd, REPORT_PATH);
    let input = read(cwd, INPUT_PATH);
    let input_file = match &input {
        Ok(Some(bytes)) => InputFile::Bytes(bytes),
        Ok(None) => InputFile::Unreadable("no such file"),
        Err(reason) => InputFile::Unreadable(reason),
    };
    let modified = |path: &str| fs::metadata(cwd.join(path)).and_then(|meta| meta.modified());
    let times = modified(REPORT_PATH).and_then(|report| Ok((report, modified(INPUT_PATH)?)));
    let stat_failure = times.as_ref().err().map(ToString::to_string);
    let freshness = match (&times, &stat_failure) {
        (Ok((report, input)), _) => Freshness::Times {
            report: *report,
            input: *input,
        },
        (Err(_), reason) => Freshness::StatFailed(reason.as_deref().unwrap_or_default()),
    };
    let verdict = ctrf::verdict(report_file(&report), input_file, freshness);
    match &verdict {
        Verdict::Passed => {
            let _ = writeln!(stdout, "gates passed");
        }
        Verdict::Failed { reason, .. } => {
            let _ = writeln!(stdout, "gates failed: {reason}");
        }
        Verdict::Unusable { reason } => {
            let _ = writeln!(stderr, "run-gates: {reason}");
        }
    }
    verdict.exit_code()
}

/// `--failures`; its exit code.
fn failures(cwd: &Path, stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let report = read(cwd, REPORT_PATH);
    match ctrf::failures(report_file(&report)) {
        Err(unreadable) => {
            let _ = writeln!(stderr, "run-gates: {unreadable}");
            2
        }
        Ok(failed) if failed.is_empty() => {
            let _ = writeln!(stdout, "no failed gates");
            0
        }
        Ok(failed) => {
            for failure in failed {
                let name = failure.name.as_deref().unwrap_or("(no name)");
                let _ = writeln!(stdout, "== {name}: {}", failure.message);
                if let Some(trace) = failure.trace {
                    let _ = writeln!(stdout, "{trace}");
                }
            }
            0
        }
    }
}

#[cfg(test)]
mod tests;
