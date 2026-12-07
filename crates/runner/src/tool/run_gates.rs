//! `mintswarm-runner tool run-gates`: the gate runner, which runs a job's gates round in the
//! job's worktree, the root `--worktree` names, and records it as a CTRF report.
//!
//! ```text
//! run-gates              run the selected gates and write the report
//! run-gates --cache DIR  the same, skipping cached passes and recording new ones in DIR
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
//! says how many gates are selected and, when any is a cached pass, how many come from the cache,
//! or why every gate runs.
//!
//! **Cache.** With `--cache DIR`, `DIR` resolved against the job's worktree, the selection
//! looks every unit's gate key up in the [`gate_cache`](crate::gate_cache) under `DIR`, as
//! `tool gate-select --worktree DIR --cache` does, and is told why when it cannot ([`gate_select`]'s run-wide
//! conditions). A selected gate whose every unit has a recorded pass is a cached pass: it is not
//! run, and it is `passed` with duration 0 and message `cached pass`. Every other selected gate
//! runs its command over its uncached units. After the gates, when the working tree is clean
//! (untracked files that are not ignored count) and `HEAD` is still the selection's head, the
//! round records a pass for each uncached unit with a key of each gate that ran and passed; it
//! then evicts the old entries ([`gate_cache::evict`](crate::gate_cache::evict)) whatever
//! happened. One `gate cache: ` line says what was recorded and evicted, or why nothing was, or
//! the failure: the exit code never depends on the cache. Without `--cache`, nothing is looked
//! up, recorded or evicted.
//!
//! **The round.** It deletes the stale report, reads the input and selects. It then takes the
//! round's start and prepares the cargo sweep (`cargo_sweep`: the access-time reset and the
//! stamp), and only then, when at least one gate runs, waits for one gate slot ([`GateSlots`]),
//! which it holds while the gates run and no longer.
//! Each gate runs with `bash -c` in its own process group, with stdin closed and
//! `CARGO_INCREMENTAL=0`, its stdout and stderr on one pipe of which the last [`TAIL_LINES`] lines
//! are kept. Its timeout counts from its own spawn: at that deadline its group is killed and it
//! timed out. When its leader exits first, the rest of its group is killed at once, so a background
//! child cannot hold the pipe; the leader is reaped only after the kill, so the kill never reaches
//! a reused group id. Output still unread at the deadline (from a process that left the group) is
//! given up after [`GRACE`].
//!
//! After the gates, the round writes [`REPORT_PATH`], one [`Test`] per input gate in order, prints
//! one line per gate (`pass`, `cached`, `FAIL`, `timeout` or `skip`), runs cargo-sweep outside
//! the slot under the profiles' `.cargo-lock`s and prints its `cargo sweep: ` line, then the
//! `gate cache: ` line when `--cache` is given, then prints the tracked files that differ from
//! `HEAD` after a `modified tracked files:` line, or `modified tracked files: unknown (<reason>)`.
//!
//! **Exits.** 0 when every gate that ran passed and at least one ran, 1 otherwise, 2 when the
//! arguments, the input or the slot settings are unusable or the slot wait reached its deadline:
//! then one `run-gates: ` line goes to stderr and no report is written. `--verdict` prints
//! `gates passed` or `gates failed: <reason>` and exits with [`Verdict::exit_code`]; `--failures`
//! prints `== <name>: <message>` and the trace of each failed gate, or `no failed gates`, and
//! exits 2 when the report cannot give them.

mod cargo_sweep;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mintswarm_domain::ctrf::verdict::INPUT_PATH;
use mintswarm_domain::ctrf::{
    self, Extra, Freshness, GateExtra, InputFile, REPORT_FORMAT, REPORT_PATH, ReportFile, Results,
    SPEC_VERSION, Status, Summary, TOOL_NAME, Test, Tool, Verdict,
};
use mintswarm_domain::ids::RevId;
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
use crate::exec::git::{GitStore, remove_dropped_env};
use crate::gate_cache::{self, Entry, Recorded};

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool run-gates --worktree DIR [--cache DIR | --verdict | --failures]";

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

/// Runs the tool on `argv`, the arguments after `tool run-gates` and its `--worktree`, in the
/// job's worktree root `worktree`, with a `--cache DIR` resolved against `worktree`: slot settings
/// come from `env` and the `runner.yaml` of the work directory `work_dir`, the slot directory under
/// `slot_root`, and the cargo sweep runs only when `cargo_sweep` names the cargo program to run it
/// with. Lines go to `stdout` and `stderr`, failures to write them ignored. Returns the exit code.
#[allow(
    clippy::too_many_arguments,
    reason = "the job's worktree and the runner's work directory beside the slot inputs"
)]
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    work_dir: &Path,
    env: Env<'_>,
    slot_root: &Path,
    cargo_sweep: Option<&OsStr>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let cwd = worktree;
    let slots = Slots {
        env,
        work_dir,
        root: slot_root,
    };
    let code = match argv {
        [] => round(cwd, None, &slots, cargo_sweep, stdout, stderr),
        [flag, dir] if flag == "--cache" => {
            let dir = cwd.join(dir);
            round(cwd, Some(&dir), &slots, cargo_sweep, stdout, stderr)
        }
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
    /// Report the gate as a cached pass, without running it.
    Cached,
}

/// What the round does with one gate, and the selection's gate behind it; `None` when every
/// gate runs or the selection does not name it.
struct Chosen {
    choice: Choice,
    gate: Option<Gate>,
}

/// `command` with each placeholder replaced by `--workspace`.
pub(crate) fn every_gate_command(command: &str) -> String {
    PLACEHOLDERS
        .iter()
        .fold(command.to_owned(), |command, placeholder| {
            command.replace(placeholder, "--workspace")
        })
}

/// What the round does with each of `gates`, the `gate selection: ` line, and the head the
/// selection was made at with its `cache` value (`used` or `off: <reason>`), or why every gate
/// runs. `cache` is the gate result cache directory, when given.
fn choose(
    cwd: &Path,
    gates: &[InputGate],
    cache: Option<&Path>,
) -> (Vec<Chosen>, String, Result<(RevId, String), String>) {
    let local = base(cwd).and_then(|base| {
        gate_select::local(cwd, &base, cache).map_err(|unusable| unusable.to_string())
    });
    let local = match local {
        Ok(local) => local,
        Err(why) => {
            let chosen = gates
                .iter()
                .map(|gate| Chosen {
                    choice: Choice::Run(every_gate_command(&gate.command)),
                    gate: None,
                })
                .collect();
            let line = format!("gate selection: every gate runs ({why})");
            return (chosen, line, Err("every gate ran".to_owned()));
        }
    };
    let decided: HashMap<&str, &Gate> = local
        .selection
        .gates
        .iter()
        .map(|gate| (gate.name.as_str(), gate))
        .collect();
    let chosen: Vec<Chosen> = gates
        .iter()
        .map(|gate| {
            let decided = decided.get(gate.name.as_str()).copied();
            let choice = match decided {
                Some(decided) if !decided.run => Choice::Skip(decided.reason.clone()),
                Some(decided)
                    if !decided.units.is_empty() && decided.units.iter().all(|u| u.cached) =>
                {
                    Choice::Cached
                }
                Some(Gate {
                    command: Some(command),
                    ..
                }) => Choice::Run(command.clone()),
                _ => Choice::Run(every_gate_command(&gate.command)),
            };
            Chosen {
                choice,
                gate: decided.cloned(),
            }
        })
        .collect();
    let selected = chosen
        .iter()
        .filter(|chosen| !matches!(chosen.choice, Choice::Skip(_)))
        .count();
    let from_cache = chosen
        .iter()
        .filter(|chosen| chosen.choice == Choice::Cached)
        .count();
    let mut line = format!(
        "gate selection: {selected} of {} gates selected",
        gates.len()
    );
    if from_cache > 0 {
        line.push_str(&format!(", {from_cache} from cache"));
    }
    (chosen, line, Ok((local.head, local.cache)))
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

/// Where a round's gate slot comes from: the environment and the work directory's `runner.yaml`
/// for its settings, and the slot directory's root.
struct Slots<'a> {
    env: Env<'a>,
    work_dir: &'a Path,
    root: &'a Path,
}

/// The round; its exit code.
fn round(
    cwd: &Path,
    cache: Option<&Path>,
    slots: &Slots<'_>,
    cargo_sweep: Option<&OsStr>,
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
    let (chosen, line, made) = choose(cwd, &gates, cache);
    let _ = writeln!(stdout, "{line}");
    let _ = stdout.flush();

    let start = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let started = Instant::now();
    let prepared = match cargo_sweep {
        Some(cargo) => cargo_sweep::prepare(cwd, cargo),
        None => Err(cargo_sweep::NoSweep::Skipped("off".to_owned())),
    };

    let slot = if chosen
        .iter()
        .any(|chosen| matches!(chosen.choice, Choice::Run(_)))
    {
        let cpus = std::thread::available_parallelism().ok();
        let settings = gate_slots::resolve(slots.env, slots.work_dir, cpus)?;
        Some(GateSlots::open(slots.root, settings)?.acquire(stderr)?)
    } else {
        None
    };
    let mut tests = Vec::with_capacity(gates.len());
    for (gate, chosen) in gates.iter().zip(&chosen) {
        let decided = chosen.gate.as_ref();
        tests.push(match &chosen.choice {
            Choice::Run(command) => run_gate(gate, command, cwd, decided)?,
            Choice::Skip(reason) => skip_gate(gate, reason, decided),
            Choice::Cached => cached_gate(gate, decided),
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

    for (test, chosen) in report.results.tests.iter().zip(&chosen) {
        let state = match test.status {
            Status::Passed if chosen.choice == Choice::Cached => "cached",
            Status::Passed => "pass",
            Status::Skipped => "skip",
            _ if test.raw_status.as_deref() == Some("timeout") => "timeout",
            _ => "FAIL",
        };
        let seconds = test.duration as f64 / 1000.0;
        let _ = writeln!(stdout, "{state:7} {} ({seconds:.1}s)", test.name);
    }
    let line = match &prepared {
        Ok(prepared) => match cargo_sweep::sweep(prepared, cwd, cargo_sweep::LOCK_WAIT) {
            Ok(()) => cargo_sweep::line(Ok(&prepared.target)),
            Err(why) => cargo_sweep::line(Err(&why)),
        },
        Err(why) => cargo_sweep::line(Err(why)),
    };
    drop(prepared);
    let _ = writeln!(stdout, "{line}");
    if let Some(dir) = cache {
        let now = now_ms() / 1000;
        let recorded = match made {
            Err(why) => Err(format!("nothing recorded ({why})")),
            Ok((head, used)) if used == "used" => {
                record(cwd, dir, &head, &chosen, &report.results.tests, now)
            }
            Ok((_, off)) => Err(format!(
                "nothing recorded ({})",
                off.strip_prefix("off: ").unwrap_or(&off)
            )),
        };
        let recorded = recorded.map_or_else(|part| part, |count| format!("recorded {count}"));
        let evicted = match gate_cache::evict(dir, now) {
            Ok(count) => format!("evicted {count}"),
            Err(e) => format!("cannot evict ({e})"),
        };
        let _ = writeln!(stdout, "gate cache: {recorded}, {evicted}");
    }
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

/// Records in `dir` a pass, at `now` seconds since the epoch, for each uncached unit with a key
/// of each gate of `chosen` that ran and passed in `tests`, when the worktree at `cwd` is clean
/// and `HEAD` is still `head`, the selection's head; how many entries were written, or the
/// `gate cache: ` line's part that says why nothing, or not everything, was.
fn record(
    cwd: &Path,
    dir: &Path,
    head: &RevId,
    chosen: &[Chosen],
    tests: &[Test],
    now: u64,
) -> Result<u64, String> {
    let nothing = |why: &str| format!("nothing recorded ({why})");
    match gate_select::checkout::is_clean(cwd) {
        Ok(true) => {}
        Ok(false) => return Err(nothing("the working tree is not clean after the gates")),
        Err(unusable) => return Err(nothing(&unusable.to_string())),
    }
    let at = GitStore::open_checkout(cwd).ok().and_then(|repo| repo.head);
    if at.as_ref() != Some(head) {
        return Err(nothing("HEAD is not the selection's head"));
    }
    let recorded_at = format_utc_seconds(now);
    let mut written = 0;
    for (chosen, test) in chosen.iter().zip(tests) {
        let (Choice::Run(_), Some(gate), Status::Passed) =
            (&chosen.choice, &chosen.gate, test.status)
        else {
            continue;
        };
        for unit in gate.units.iter().filter(|unit| !unit.cached) {
            let Some(key) = &unit.key else { continue };
            let entry = Entry {
                key: key.clone(),
                gate: gate.name.clone(),
                unit: unit.krate.clone(),
                head: head.0.clone(),
                recorded_at: recorded_at.clone(),
                duration_ms: test.duration,
            };
            match gate_cache::record(dir, &entry) {
                Ok(Recorded::Written) => written += 1,
                Ok(Recorded::AlreadyRecorded) => {}
                Err(e) => return Err(format!("cannot record ({e})")),
            }
        }
    }
    Ok(written)
}

/// The test of a gate the selection left out, for `reason`; `decided` is the selection's gate.
fn skip_gate(gate: &InputGate, reason: &str, decided: Option<&Gate>) -> Test {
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
        extra: extra(Some(&gate.command), None, false, gate, decided),
    }
}

/// The test of a cached pass; `decided` is the selection's gate.
fn cached_gate(gate: &InputGate, decided: Option<&Gate>) -> Test {
    let now = now_ms();
    Test {
        name: gate.name.clone(),
        status: Status::Passed,
        duration: 0,
        start: now,
        stop: now,
        stdout: None,
        message: Some("cached pass".to_owned()),
        trace: None,
        raw_status: None,
        extra: extra(None, None, false, gate, decided),
    }
}

/// A test's `extra` for `gate`, run as `command`, and `decided`, the selection's gate: selected
/// with no units when there is none.
fn extra(
    command: Option<&str>,
    exit_code: Option<i64>,
    timed_out: bool,
    gate: &InputGate,
    decided: Option<&Gate>,
) -> Extra {
    Extra {
        gate: GateExtra {
            command: command.map(str::to_owned),
            exit_code,
            timed_out,
            timeout_seconds: gate.timeout_seconds(),
            selected: decided.is_none_or(|decided| decided.run),
            units: decided.map_or_else(Vec::new, |decided| {
                decided
                    .units
                    .iter()
                    .filter_map(|unit| serde_json::to_value(unit).ok())
                    .collect()
            }),
        },
    }
}

/// Runs `gate` as `command` in `cwd`; its test. `decided` is the selection's gate.
fn run_gate(
    gate: &InputGate,
    command: &str,
    cwd: &Path,
    decided: Option<&Gate>,
) -> Result<Test, Unusable> {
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
        extra: extra(Some(command), ran.exit_code, ran.timed_out, gate, decided),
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

    let (status, exited) = wait_in_group(&mut child, deadline)?;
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

/// Watches `child`, the leader of its own process group, until it exits or `deadline` passes,
/// then kills its whole group whatever the outcome and only then reaps it, so the kill never
/// reaches a reused group id; its exit status and whether it exited before the deadline.
pub(crate) fn wait_in_group(
    child: &mut Child,
    deadline: Instant,
) -> io::Result<(ExitStatus, bool)> {
    let leader = Pid::from_child(child);
    let exited = match watch_leader(leader, deadline) {
        Leader::Exited => true,
        Leader::Running => false,
        // The leader may be reaped already, and its group id reused: nothing is signalled.
        Leader::NotWaitable(e) => return Err(e.into()),
    };
    // The leader is still unreaped, so its pid still names its group.
    kill_group(leader);
    Ok((child.wait()?, exited))
}

/// Kills the whole process group `leader` leads with SIGKILL; a group that is gone already is
/// no error, and any other failure is logged. The caller keeps `leader` unreaped until then, so
/// its pid still names its group.
pub(crate) fn kill_group(leader: Pid) {
    match rustix::process::kill_process_group(leader, Signal::KILL) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => {}
        Err(e) => tracing::warn!(error = %e, "cannot kill a process group"),
    }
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
