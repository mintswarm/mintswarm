//! `mintswarm-runner tool metrics report --window FROM..TO --by item|stage|week --format
//! md|jsonl|csv [--journal DIR]`: prints the metrics report of a window of the fact journal.
//!
//! It reads the journal, `--journal DIR` resolved against the working directory or else the
//! journal directory of [`crate::journal::directory`], through
//! [`mintswarm_proto::otlp::journal::read`], which decodes each line with the OTLP codec of
//! `mintswarm-proto`. It reverses the reader's newest first order into write order, folds the
//! facts with [`mintswarm_rules::metrics::fold`], builds the report with
//! [`mintswarm_rules::metrics::report`] and prints it with [`mintswarm_rules::metrics::render`],
//! at the time the clock gives. Every figure's definition is the rustdoc of
//! [`mintswarm_rules::metrics`].
//!
//! It writes nothing: no journal line, no lock, no file. A line the reader skips is one
//! `metrics report: ` line on stderr, and the report is still printed, exit 0. A missing or
//! unknown argument, a flag given twice, a bad window, grouping or format, no journal directory
//! or an unreadable journal is one `metrics report: ` line on stderr, exit 2 and nothing on
//! stdout. It runs no process and makes no network call.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_proto::otlp;
use mintswarm_proto::otlp::journal::Skipped;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::metrics::render::{Format, render};
use mintswarm_rules::metrics::{By, Window, fold, report};

use crate::journal::JournalError;

/// The usage line.
pub const USAGE: &str = "usage: mintswarm-runner tool metrics report --window FROM..TO \
                         --by item|stage|week --format md|jsonl|csv [--journal DIR]";

/// The flags of `report`, the last of them optional.
const FLAGS: [&str; 4] = ["--window", "--by", "--format", "--journal"];

/// Runs the tool on `argv`, the arguments after `tool metrics` exactly as given, in the working
/// directory `cwd`, with `journal` the default journal directory and `clock` the report's time.
/// Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    journal: Result<PathBuf, JournalError>,
    clock: impl FnOnce() -> SystemTime,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match report_text(argv, cwd, journal, clock) {
        Ok((text, skipped)) => {
            for skip in skipped {
                let _ = writeln!(
                    stderr,
                    "metrics report: skipped {} of {}",
                    skip.reason,
                    skip.path.display()
                );
            }
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "metrics report: {unusable}");
            Err(unusable)
        }
    }
}

/// The report's text and the journal lines skipped.
fn report_text(
    argv: &[OsString],
    cwd: &Path,
    journal: Result<PathBuf, JournalError>,
    clock: impl FnOnce() -> SystemTime,
) -> Result<(String, Vec<Skipped>), Unusable> {
    let values = flags(argv)?;
    let [window, by, format, dir] = values;
    let missing = |name: &str| Unusable::new(format!("missing {name}; {USAGE}"));
    let window: Window = parsed(window.ok_or_else(|| missing("--window"))?)?;
    let by: By = parsed(by.ok_or_else(|| missing("--by"))?)?;
    let format: Format = parsed(format.ok_or_else(|| missing("--format"))?)?;
    let dir = match dir {
        Some(dir) => cwd.join(dir),
        None => journal.map_err(|e| Unusable::new(e.to_string()))?,
    };
    let days = otlp::journal::read(&dir).map_err(|e| Unusable::new(e.to_string()))?;
    let mut read = Vec::new();
    for day in days {
        read.push(day.map_err(|e| Unusable::new(e.to_string()))?);
    }
    read.reverse();
    let skipped = read.iter().flat_map(|day| day.skipped.clone()).collect();
    let ledger = fold(read.into_iter().flat_map(|day| day.into_facts()));
    let at = clock()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Unusable::new("the clock reads before the Unix epoch"))?
        .as_secs();
    let text = render(&report(&ledger, &window, by), format, at);
    Ok((text, skipped))
}

/// The value given to each of [`FLAGS`], after the `report` subcommand.
fn flags(argv: &[OsString]) -> Result<[Option<String>; 4], Unusable> {
    let words: Vec<&str> = argv
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<_>>()
        .ok_or_else(|| Unusable::new(format!("arguments must be UTF-8; {USAGE}")))?;
    let Some((&"report", mut rest)) = words.split_first() else {
        return Err(Unusable::new(USAGE));
    };
    let mut values: [Option<String>; 4] = Default::default();
    while let [name, tail @ ..] = rest {
        let Some(at) = FLAGS.iter().position(|flag| flag == name) else {
            return Err(Unusable::new(format!("unknown argument `{name}`; {USAGE}")));
        };
        let value = match tail.first() {
            Some(value) if !value.is_empty() && !FLAGS.contains(value) => *value,
            _ => return Err(Unusable::new(format!("{name} needs a value; {USAGE}"))),
        };
        if values[at].replace(value.to_owned()).is_some() {
            return Err(Unusable::new(format!("{name} given twice; {USAGE}")));
        }
        rest = &tail[1..];
    }
    Ok(values)
}

/// `text` read as a `T`, or why not.
fn parsed<T: std::str::FromStr<Err = mintswarm_rules::metrics::window::ParseError>>(
    text: String,
) -> Result<T, Unusable> {
    text.parse()
        .map_err(|e: T::Err| Unusable::new(e.to_string()))
}
