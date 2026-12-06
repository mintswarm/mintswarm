//! `mintswarm-runner tool report-gates`: writes a gates round's results in the further report
//! formats the repository asks for, each converted from the round's CTRF report. It runs no gate.
//!
//! ```text
//! report-gates --config PATH          convert gates.ctrf.json into every configured format
//! report-gates --check --config PATH  print the configured formats; converts nothing
//! report-gates --clean                delete the reports of an earlier round; reads no config
//! ```
//!
//! Paths are relative to the job's worktree, the root `--worktree` names, and `--config` is
//! resolved against it. Outputs are under `.mintswarm/job/outputs/` ([`OUTPUTS`]).
//!
//! **Trust.** The config named by `--config` decides which converter commands run, so it is
//! required for a plain run and `--check`. The caller names the config whose converters may run:
//! the composites pass the base config, the work branch's copy of the project config's source
//! document, never the job worktree's own config, which the job branch could change.
//!
//! **Formats.** The config is loaded and validated whole with [`load_repo_config`]; a config that
//! does not read or validate exits 2. `pipeline.gates.report.formats` lists the formats, `[ctrf]`
//! when absent; `ctrf` is always the gate runner's own report. Every other format names a
//! converter: `pipeline.gates.report.converters.<format>` first, each with `command` (argv, no
//! shell), `extension` and `timeout` in seconds ([`DEFAULT_TIMEOUT_S`] when absent), then the
//! built-in `junit`, extension `xml`, which [`junit::render`] writes in-process.
//!
//! **A plain run.** Without `gates.ctrf.json` it exits 2. Otherwise it converts each format in
//! order into `.mintswarm/job/outputs/gates.<format>.<extension>`, first deleting that file and
//! its `.tmp`, so a format that fails leaves no report of an earlier round. The tool never writes
//! `gates.ctrf.json`, so no conversion can change the gates verdict. Each written report prints
//! `wrote <path>`; each failure prints `warning: report <format>: <reason>` to stderr, and the
//! next format still runs.
//!
//! **A configured converter** runs from the job's worktree as its `command` followed by two
//! absolute paths, `CTRF_IN OUT_PATH`: a read-only copy of `gates.ctrf.json` in a temporary
//! directory outside the repository, and the final file's `.tmp`. Its stdin is null, its
//! environment inherited, and its stdout and stderr go to the caller's output sink (the binary's
//! stderr). It runs in its own process group, which is killed when it exits or reaches its timeout,
//! whichever comes first, and only then is it reaped, so no process left in the group can write the
//! `.tmp` afterwards. The `.tmp` is renamed onto the final file only after exit 0 within the
//! timeout, and only when it is a non-empty regular file (a symlink is not); otherwise it is
//! deleted. The reasons a warning gives: `cannot delete <path>: <error>`, `cannot copy the CTRF
//! report: <error>`, `could not start <argv0>: <error>`, `cannot wait for <argv0>: <error>`, `timed
//! out after N s`, `killed by signal N`, `exit code N`, `exit code unknown` (a status with neither
//! a code nor a signal), `no output written`, `the output is not a regular file`, `empty output`
//! and `cannot rename the output: <error>`; for `junit`, also `cannot read the CTRF report:
//! <error>` and `cannot write <path>: <error>`. A timeout too large for the clock is shortened
//! until it fits, which leaves no practical limit.
//!
//! **`--clean`** deletes every entry of `.mintswarm/job/outputs/` named `gates.` + a format name
//! (`[a-z0-9][a-z0-9-]*`) + `.` + an extension (`[a-z0-9]+`), optionally followed by `.tmp`, a
//! directory with all it holds, whatever the config says; `gates.ctrf.json` is one of them. It
//! prints `deleted <path>` for each, in name order.
//!
//! **Exits.** 0 when every format was written, or none was asked for, or with `--clean` when the
//! old reports are gone (also when there is no outputs directory); 1 when any format failed, or
//! with `--clean` when the outputs directory cannot be read or an entry could not be deleted; 2 on
//! bad arguments, a config that does not load, or a missing CTRF report, with one `report-gates: `
//! line on stderr.

pub mod junit;

use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mintswarm_config::load_repo_config;
use mintswarm_domain::ctrf::{REPORT_PATH, Report};
use mintswarm_rules::exit::Unusable;
use serde_json::Value;

use super::atomic_write;
use super::run_gates::wait_in_group;

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool report-gates --worktree DIR --config PATH [--check] | --clean";

/// The outputs directory, relative to the worktree root.
pub const OUTPUTS: &str = ".mintswarm/job/outputs";

/// A configured converter's timeout when the config gives none, in seconds.
pub const DEFAULT_TIMEOUT_S: u64 = 300;

/// The sink a configured converter's stdout and stderr go to, opened once for each.
pub type ConverterOutput<'a> = &'a dyn Fn() -> Stdio;

/// Runs the tool on `argv`, the arguments after `tool report-gates`, in the job's worktree
/// `worktree`.
/// A configured converter's output goes to `converter_output`; the tool's own lines go to `stdout`
/// and `stderr`, failures to write them ignored. Returns the exit code.
pub fn run(
    argv: &[OsString],
    worktree: &Path,
    converter_output: ConverterOutput<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> i32 {
    let code = match parse(argv, worktree) {
        Ok(Mode::Clean) => Ok(clean(worktree, stdout, stderr)),
        Ok(Mode::Check(config)) => formats(&config).map(|formats| {
            let names: Vec<&str> = std::iter::once("ctrf")
                .chain(formats.iter().map(|format| format.name.as_str()))
                .collect();
            let _ = writeln!(stdout, "report formats: {}", names.join(", "));
            0
        }),
        Ok(Mode::Convert(config)) => formats(&config)
            .and_then(|formats| convert_all(worktree, &formats, converter_output, stdout, stderr)),
        Err(unusable) => Err(unusable),
    };
    let code = code.unwrap_or_else(|unusable| {
        let _ = writeln!(stderr, "report-gates: {unusable}");
        2
    });
    let _ = stdout.flush();
    let _ = stderr.flush();
    code
}

/// What the command line asks for.
enum Mode {
    /// `--clean`.
    Clean,
    /// `--check --config PATH`.
    Check(PathBuf),
    /// `--config PATH`.
    Convert(PathBuf),
}

/// The mode `argv` asks for, with `--config` resolved against `cwd`.
fn parse(argv: &[OsString], cwd: &Path) -> Result<Mode, Unusable> {
    let usage = || Unusable::new(USAGE);
    let (mut check, mut clean, mut config) = (false, false, None);
    let mut args = argv.iter();
    while let Some(arg) = args.next() {
        if arg == "--check" && !check {
            check = true;
        } else if arg == "--clean" && !clean {
            clean = true;
        } else if arg == "--config" && config.is_none() {
            let value = args
                .next()
                .filter(|value| !value.is_empty())
                .ok_or_else(usage)?;
            config = Some(cwd.join(value));
        } else {
            return Err(usage());
        }
    }
    match (check, clean, config) {
        (false, true, None) => Ok(Mode::Clean),
        (true, false, Some(config)) => Ok(Mode::Check(config)),
        (false, false, Some(config)) => Ok(Mode::Convert(config)),
        _ => Err(usage()),
    }
}

/// How one format is written.
#[derive(Debug)]
enum Converter {
    /// The built-in `junit`, in-process.
    Junit,
    /// A configured command, with its timeout.
    Command { argv: Vec<String>, timeout: u64 },
}

/// One requested format other than `ctrf`.
#[derive(Debug)]
struct Format {
    name: String,
    extension: String,
    converter: Converter,
}

/// The formats other than `ctrf` that the config at `path` asks for, in order.
fn formats(path: &Path) -> Result<Vec<Format>, Unusable> {
    let shown = path.display();
    let text =
        fs::read_to_string(path).map_err(|e| Unusable::new(format!("cannot read {shown}: {e}")))?;
    let config = load_repo_config(&text).map_err(|e| Unusable::new(format!("{shown}: {e}")))?;
    let report = &config.value()["pipeline"]["gates"]["report"];
    let names: Vec<&str> = match report.get("formats").and_then(Value::as_array) {
        Some(names) => names.iter().filter_map(Value::as_str).collect(),
        None => vec!["ctrf"],
    };
    let declared = &report["converters"];
    let mut formats = Vec::new();
    for name in names.into_iter().filter(|name| *name != "ctrf") {
        let format = match declared.get(name) {
            Some(spec) => Format {
                name: name.to_owned(),
                extension: spec["extension"].as_str().unwrap_or_default().to_owned(),
                converter: Converter::Command {
                    argv: spec["command"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                    timeout: spec["timeout"].as_u64().unwrap_or(DEFAULT_TIMEOUT_S),
                },
            },
            None if name == "junit" => Format {
                name: name.to_owned(),
                extension: "xml".to_owned(),
                converter: Converter::Junit,
            },
            None => {
                return Err(Unusable::new(format!(
                    "{shown}: pipeline.gates.report.formats: no converter for {name}"
                )));
            }
        };
        formats.push(format);
    }
    Ok(formats)
}

/// Whether `name` is a report file's name: `gates.<format>.<extension>`, optionally `.tmp`.
fn is_report_name(name: &str) -> bool {
    let core = |name: &str| {
        let Some(rest) = name.strip_prefix("gates.") else {
            return false;
        };
        let Some((format, extension)) = rest.split_once('.') else {
            return false;
        };
        let mut first = format.bytes();
        first
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && first.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !extension.is_empty()
            && extension
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    core(name) || name.strip_suffix(".tmp").is_some_and(core)
}

/// Deletes `path`, a directory with all it holds; a missing `path` is gone already.
fn remove(path: &Path) -> io::Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// `--clean`; its exit code.
fn clean(cwd: &Path, stdout: &mut impl Write, stderr: &mut impl Write) -> i32 {
    let entries = match fs::read_dir(cwd.join(OUTPUTS)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return 0,
        Err(e) => {
            let _ = writeln!(stderr, "report-gates: cannot read {OUTPUTS}: {e}");
            return 1;
        }
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| is_report_name(name))
        .collect();
    names.sort();
    let mut code = 0;
    for name in names {
        let shown = format!("{OUTPUTS}/{name}");
        match remove(&cwd.join(&shown)) {
            Ok(()) => {
                let _ = writeln!(stdout, "deleted {shown}");
            }
            Err(e) => {
                let _ = writeln!(stderr, "report-gates: cannot delete {shown}: {e}");
                code = 1;
            }
        }
    }
    code
}

/// A plain run over `formats`; its exit code, or why it cannot run.
fn convert_all(
    cwd: &Path,
    formats: &[Format],
    converter_output: ConverterOutput<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<i32, Unusable> {
    let report = cwd.join(REPORT_PATH);
    if !report.is_file() {
        return Err(Unusable::new(format!("no CTRF report at {REPORT_PATH}")));
    }
    let mut code = 0;
    for format in formats {
        let shown = format!("{OUTPUTS}/gates.{}.{}", format.name, format.extension);
        match convert(
            cwd,
            &report,
            format,
            &shown,
            converter_output,
            stdout,
            stderr,
        ) {
            Ok(()) => {
                let _ = writeln!(stdout, "wrote {shown}");
            }
            Err(reason) => {
                let _ = writeln!(stderr, "warning: report {}: {reason}", format.name);
                code = 1;
            }
        }
    }
    Ok(code)
}

/// Writes `format` into `shown`, relative to `cwd`, from the CTRF report at `report`; why not.
fn convert(
    cwd: &Path,
    report: &Path,
    format: &Format,
    shown: &str,
    converter_output: ConverterOutput<'_>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Result<(), String> {
    let final_path = cwd.join(shown);
    let temporary = cwd.join(format!("{shown}.tmp"));
    for path in [&final_path, &temporary] {
        remove(path).map_err(|e| {
            let rel = path.strip_prefix(cwd).unwrap_or(path);
            format!("cannot delete {}: {e}", rel.display())
        })?;
    }
    match &format.converter {
        Converter::Junit => {
            let bytes =
                fs::read(report).map_err(|e| format!("cannot read the CTRF report: {e}"))?;
            let parsed: Report = serde_json::from_slice(&bytes)
                .map_err(|e| format!("cannot read the CTRF report: {e}"))?;
            atomic_write::write(&final_path, junit::render(&parsed).as_bytes())
                .map_err(|e| format!("cannot write {shown}: {e}"))
        }
        Converter::Command { argv, timeout } => {
            let _ = stdout.flush();
            let _ = stderr.flush();
            let outcome = run_converter(cwd, report, argv, *timeout, &temporary, converter_output)
                .and_then(|()| accept(&temporary, &final_path));
            if outcome.is_err() {
                let _ = remove(&temporary);
            }
            outcome
        }
    }
}

/// Runs the converter `argv` on a read-only copy of `report`, writing `temporary`, under
/// `timeout` seconds; why it did not succeed.
fn run_converter(
    cwd: &Path,
    report: &Path,
    argv: &[String],
    timeout: u64,
    temporary: &Path,
    converter_output: ConverterOutput<'_>,
) -> Result<(), String> {
    let copy_failed = |e: io::Error| format!("cannot copy the CTRF report: {e}");
    let scratch = tempfile::Builder::new()
        .prefix("report-gates-")
        .tempdir()
        .map_err(copy_failed)?;
    let ctrf_in = scratch.path().join("gates.ctrf.json");
    fs::copy(report, &ctrf_in).map_err(copy_failed)?;
    fs::set_permissions(&ctrf_in, fs::Permissions::from_mode(0o444)).map_err(copy_failed)?;
    let out_path = std::path::absolute(temporary).map_err(copy_failed)?;

    let Some((program, args)) = argv.split_first() else {
        return Err("could not start the converter: no command".to_owned());
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .arg(&ctrf_in)
        .arg(&out_path)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(converter_output())
        .stderr(converter_output())
        .process_group(0);
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start {program}: {e}"))?;
    drop(command);
    let (status, exited) = wait_in_group(&mut child, deadline(Instant::now(), timeout))
        .map_err(|e| format!("cannot wait for {program}: {e}"))?;
    drop(scratch);
    if !exited {
        return Err(format!("timed out after {timeout} s"));
    }
    if let Some(signal) = status.signal() {
        return Err(format!("killed by signal {signal}"));
    }
    match status.code() {
        Some(0) => Ok(()),
        Some(code) => Err(format!("exit code {code}")),
        None => Err("exit code unknown".to_owned()),
    }
}

/// `timeout` seconds after `now`; a timeout too large for the clock is halved until it fits, which
/// leaves no practical limit.
fn deadline(now: Instant, timeout: u64) -> Instant {
    let mut wait = Duration::from_secs(timeout);
    loop {
        if let Some(deadline) = now.checked_add(wait) {
            return deadline;
        }
        wait /= 2;
    }
}

/// Renames `temporary` onto `final_path` when it is a non-empty regular file; why not.
fn accept(temporary: &Path, final_path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(temporary).map_err(|_| "no output written".to_owned())?;
    if !meta.file_type().is_file() {
        return Err("the output is not a regular file".to_owned());
    }
    if meta.len() == 0 {
        return Err("empty output".to_owned());
    }
    fs::rename(temporary, final_path).map_err(|e| format!("cannot rename the output: {e}"))
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{deadline, is_report_name};

    #[test]
    fn a_deadline_never_overflows() {
        let now = Instant::now();
        assert_eq!(deadline(now, 5), now + Duration::from_secs(5));
        let far = deadline(now, u64::MAX);
        assert!(far > now + Duration::from_secs(365 * 24 * 3600), "{far:?}");
    }

    #[test]
    fn report_names_follow_the_clean_rule() {
        for name in [
            "gates.ctrf.json",
            "gates.junit.xml",
            "gates.junit.xml.tmp",
            "gates.my-fmt.sarif",
            "gates.junit.tmp",
            "gates.0.x",
        ] {
            assert!(is_report_name(name), "{name}");
        }
        for name in [
            "gates.md",
            "gates.Junit.xml",
            "gates.a.b.c",
            "gates.-a.xml",
            "gates.a.",
            "gates.a.xml.tmp.tmp",
            "analysis.md",
        ] {
            assert!(!is_report_name(name), "{name}");
        }
    }
}
