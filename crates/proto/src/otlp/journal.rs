//! The fact journal's reader, shared by the runner and the plane: [`read`] is a lazy iterator
//! over the day files, newest first, each read whole only when the iterator reaches it, without
//! the lock. It decodes each line with [`json::from_json`] and [`decode`], and skips and
//! reports, without failing, a trailing partial line (bytes after the last `\n`, which a torn
//! write can leave) and a line that does not decode. A missing directory reads as empty.
//!
//! Each decoded line comes with its [`Export`] beside its [`Fact`]. [`directory`] is where the
//! journal is, the one rule the runner's writer and `mintswarm-server facts import` resolve it by.
//! The runner's `journal` module writes the files; `docs/architecture/metrics.md`, under "The journal", is the
//! specification both follow.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use mintswarm_domain::facts::Fact;

use super::{Export, decode, json};

/// The variable that overrides the journal directory.
pub const JOURNAL_ENV: &str = "MINTSWARM_JOURNAL";

/// The journal directory under `HOME` when [`JOURNAL_ENV`] is not set.
pub const DEFAULT_UNDER_HOME: &str = "mintswarm-data/journal";

/// Neither [`JOURNAL_ENV`] nor `HOME` names a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoDirectory;

impl std::fmt::Display for NoDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no journal directory: neither {JOURNAL_ENV} nor HOME is set"
        )
    }
}

impl std::error::Error for NoDirectory {}

/// The journal directory: `journal_env`, the value of [`JOURNAL_ENV`], when it is set and not
/// empty, else [`DEFAULT_UNDER_HOME`] under `home`, the value of `HOME`, when that is set and not
/// empty.
pub fn directory(
    journal_env: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, NoDirectory> {
    match (journal_env, home) {
        (Some(dir), _) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        (_, Some(home)) if !home.is_empty() => Ok(Path::new(home).join(DEFAULT_UNDER_HOME)),
        _ => Err(NoDirectory),
    }
}

/// Why the journal could not be read: a file operation on `path` failed.
#[derive(Debug)]
pub struct ReadError {
    /// What was being done.
    pub action: &'static str,
    /// The file or directory it was done to.
    pub path: PathBuf,
    /// The error.
    pub source: io::Error,
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "cannot {} {}: {}",
            self.action,
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for ReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Why the reader skipped part of a day file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Bytes after the file's last `\n`.
    Partial,
    /// A whole line that is not UTF-8, or that [`json::from_json`] or [`decode`] refuses, by
    /// its 1-based line number.
    Undecodable(usize),
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkipReason::Partial => f.write_str("a trailing partial line"),
            SkipReason::Undecodable(line) => write!(f, "undecodable line {line}"),
        }
    }
}

/// A part of a day file the reader skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    /// The day file.
    pub path: PathBuf,
    pub reason: SkipReason,
}

/// One decoded line: the export request it reads as, and the fact that request decodes to.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// The line's export request, as [`json::from_json`] reads it.
    pub export: Export,
    /// The fact [`decode`] gives for `export`.
    pub fact: Fact,
}

/// One day file as read: its decoded lines in order, and what was skipped.
#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    /// The day file.
    pub path: PathBuf,
    /// Its whole, decodable lines, in file order.
    pub lines: Vec<Line>,
    /// What was skipped, in file order.
    pub skipped: Vec<Skipped>,
}

impl Day {
    /// The facts of the day's decoded lines, in file order.
    pub fn facts(&self) -> impl Iterator<Item = &Fact> {
        self.lines.iter().map(|line| &line.fact)
    }

    /// The facts of the day's decoded lines, in file order, without their exports.
    pub fn into_facts(self) -> Vec<Fact> {
        self.lines.into_iter().map(|line| line.fact).collect()
    }
}

/// The lazy iterator [`read`] returns: one [`Day`] per day file, newest first.
#[derive(Debug)]
pub struct Days {
    /// The day files not read yet, oldest first, so the next is popped from the end.
    pending: Vec<PathBuf>,
}

impl Iterator for Days {
    type Item = Result<Day, ReadError>;

    fn next(&mut self) -> Option<Self::Item> {
        let path = self.pending.pop()?;
        Some(read_day(path))
    }
}

/// Whether `name` is a day file's: `<YYYY-MM-DD>.jsonl`.
pub fn is_day_file(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".jsonl") else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// The journal's day files in `dir`, newest first, each read only when the iterator reaches it.
/// It takes no lock and writes nothing; a missing directory reads as empty.
pub fn read(dir: &Path) -> Result<Days, ReadError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Days {
                pending: Vec::new(),
            });
        }
        Err(e) => return Err(read_error("read", dir)(e)),
    };
    let mut pending = Vec::new();
    for entry in entries {
        let entry = entry.map_err(read_error("read", dir))?;
        if entry.file_name().to_str().is_some_and(is_day_file) {
            pending.push(entry.path());
        }
    }
    pending.sort();
    Ok(Days { pending })
}

/// Reads one day file whole.
fn read_day(path: PathBuf) -> Result<Day, ReadError> {
    let bytes = fs::read(&path).map_err(read_error("read", &path))?;
    let mut day = Day {
        path,
        lines: Vec::new(),
        skipped: Vec::new(),
    };
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    // `split` yields the bytes after the last `\n` last: empty when the file ends whole.
    let tail = lines.pop().unwrap_or_default();
    for (index, line) in lines.into_iter().enumerate() {
        match std::str::from_utf8(line).ok().map(decode_text) {
            Some(Ok(line)) => day.lines.push(line),
            _ => day.skipped.push(Skipped {
                path: day.path.clone(),
                reason: SkipReason::Undecodable(index + 1),
            }),
        }
    }
    if !tail.is_empty() {
        day.skipped.push(Skipped {
            path: day.path.clone(),
            reason: SkipReason::Partial,
        });
    }
    Ok(day)
}

/// Reads one line's text as its export request and the fact it decodes to.
fn decode_text(text: &str) -> Result<Line, super::Error> {
    let export = json::from_json(text)?;
    let fact = decode(&export)?;
    Ok(Line { export, fact })
}

/// Wraps an I/O error from `action` on `path`.
fn read_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> ReadError {
    let path = path.to_path_buf();
    move |source| ReadError {
        action,
        path,
        source,
    }
}
