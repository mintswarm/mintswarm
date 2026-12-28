//! The journal writer and reader: the one append path to the fact journal, which
//! `mintswarm-runner tool fact append`, `end`, `sweep`, `request`, `decision` and `root`, `tool
//! field state set` (its `state_changed`) and `tool pr open` and `tool ship` (their `pr_opened`)
//! write through, and the reader `tool fact end`, `sweep`, `request` and `decision` read with.
//! `docs/architecture/metrics.md`, under "The journal", is the specification it follows.
//!
//! The journal is a directory: `MINTSWARM_JOURNAL` when it is set and not empty, else
//! `$HOME/mintswarm-data/journal` ([`directory`]). It holds one file per UTC day of the write,
//! `<YYYY-MM-DD>.jsonl` ([`day_file`]), each line one fact ending in `\n`, and the lock file
//! `.lock`. [`append`] writes one line under this protocol:
//!
//! 1. refuse a line that holds `\n`, and create the directory and its parents;
//! 2. open or create `<dir>/.lock` and take a blocking exclusive `flock` on it;
//! 3. only then read the clock and pick the day file, opened with `O_WRONLY | O_APPEND |
//!    O_CREAT`, mode 0644;
//! 4. read the file's length, under the lock;
//! 5. write the line and its `\n` in one `write` call; on an error or a short write, truncate the
//!    file back to that length and return the error;
//! 6. `fsync` the day file, unlock the lock file explicitly and return the day file's path. The
//!    unlock frees the lock at once, even while a child being spawned holds a copy of the
//!    descriptor; the lock is released the same way when a step fails. A failed `fsync` comes
//!    after the whole line is written, so the line may remain; a retry may then write it twice,
//!    which deduplication on read absorbs.
//!
//! [`read`] is the journal reader: a lazy iterator over the day files, newest first, each read
//! whole only when the iterator reaches it, without the lock. It decodes each line with
//! [`otlp::decode_line`], and skips and reports, without failing, a trailing partial line (bytes
//! after the last `\n`, which a torn write can leave) and a line that does not decode. A missing
//! directory reads as empty.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::facts::Fact;
use mintswarm_domain::time::civil_from_days;
use mintswarm_proto::otlp;

use crate::file_lock::FileLock;

/// The variable that overrides the journal directory.
pub const JOURNAL_ENV: &str = "MINTSWARM_JOURNAL";

/// The lock file's name within the journal directory.
pub const LOCK_FILE: &str = ".lock";

/// The journal directory under `HOME` when [`JOURNAL_ENV`] is not set.
pub const DEFAULT_UNDER_HOME: &str = "mintswarm-data/journal";

/// Why a line was not appended.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// Neither [`JOURNAL_ENV`] nor `HOME` names a directory.
    #[error("no journal directory: neither {JOURNAL_ENV} nor HOME is set")]
    NoDirectory,
    /// The line holds a newline, so it would not stay one journal line.
    #[error("a journal line holds a newline")]
    Newline,
    /// The clock reads before the Unix epoch.
    #[error("the clock reads before the Unix epoch")]
    Clock,
    /// A file operation before or during the write failed; nothing of the line is left in the
    /// journal.
    #[error("cannot {action} {}: {source}", path.display())]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file or directory it was done to.
        path: PathBuf,
        /// The error.
        source: io::Error,
    },
    /// The write failed and truncating the day file back failed too, so a partial line may end
    /// it; readers skip and report one.
    #[error(
        "cannot write {}: {source}; truncating it back to {len} bytes failed too: {truncate}",
        path.display()
    )]
    Torn {
        /// The day file.
        path: PathBuf,
        /// The length it had before the write.
        len: u64,
        /// The write's error.
        source: io::Error,
        /// The truncate's error.
        truncate: io::Error,
    },
    /// The whole line was written but syncing the day file failed, so the line may remain in the
    /// journal; a retry may write it twice, which deduplication on read absorbs.
    #[error("wrote the line to {} but cannot sync it: {source}", path.display())]
    Unsynced {
        /// The day file.
        path: PathBuf,
        /// The sync's error.
        source: io::Error,
    },
}

/// The journal directory: `journal_env`, the value of [`JOURNAL_ENV`], when it is set and not
/// empty, else [`DEFAULT_UNDER_HOME`] under `home`, the value of `HOME`, when that is set and not
/// empty.
pub fn directory(
    journal_env: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, JournalError> {
    match (journal_env, home) {
        (Some(dir), _) if !dir.is_empty() => Ok(PathBuf::from(dir)),
        (_, Some(home)) if !home.is_empty() => Ok(Path::new(home).join(DEFAULT_UNDER_HOME)),
        _ => Err(JournalError::NoDirectory),
    }
}

/// The day file in `dir` of a write at `unix_secs`: `<YYYY-MM-DD>.jsonl`, the UTC day.
pub fn day_file(dir: &Path, unix_secs: u64) -> PathBuf {
    let (year, month, day) = civil_from_days(unix_secs / 86_400);
    dir.join(format!("{year:04}-{month:02}-{day:02}.jsonl"))
}

/// Appends `line` and a `\n` to the day file in `dir` of the time `clock` gives, under the
/// module's protocol, and returns the day file. `clock` is read once, under the lock.
pub fn append(
    dir: &Path,
    line: &str,
    clock: impl FnOnce() -> SystemTime,
) -> Result<PathBuf, JournalError> {
    append_with(
        dir,
        line,
        clock,
        |mut file, buf| file.write(buf),
        File::sync_all,
    )
}

/// [`append`] with the one `write` call given as `write` and the `fsync` as `sync`.
fn append_with(
    dir: &Path,
    line: &str,
    clock: impl FnOnce() -> SystemTime,
    write: impl FnOnce(&File, &[u8]) -> io::Result<usize>,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> Result<PathBuf, JournalError> {
    if line.contains('\n') {
        return Err(JournalError::Newline);
    }
    fs::create_dir_all(dir).map_err(io_error("create", dir))?;
    let lock_path = dir.join(LOCK_FILE);
    let lock_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(&lock_path)
        .map_err(io_error("open", &lock_path))?;
    append_locking(lock_file, dir, line, clock, write, sync)
}

/// The rest of [`append_with`] once `lock_file`, the [`LOCK_FILE`] of `dir`, is open: takes the
/// lock on it, and holds the lock until the line is written and synced or a step fails.
fn append_locking(
    lock_file: File,
    dir: &Path,
    line: &str,
    clock: impl FnOnce() -> SystemTime,
    write: impl FnOnce(&File, &[u8]) -> io::Result<usize>,
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> Result<PathBuf, JournalError> {
    let lock_path = dir.join(LOCK_FILE);
    let lock = FileLock::exclusive(lock_file).map_err(io_error("lock", &lock_path))?;

    let secs = clock()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| JournalError::Clock)?
        .as_secs();
    let path = day_file(dir, secs);
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o644)
        .open(&path)
        .map_err(io_error("open", &path))?;
    let len = file.metadata().map_err(io_error("stat", &path))?.len();

    let mut buf = Vec::with_capacity(line.len() + 1);
    buf.extend_from_slice(line.as_bytes());
    buf.push(b'\n');
    let failure = match write(&file, &buf) {
        Ok(written) if written == buf.len() => None,
        Ok(written) => Some(io::Error::new(
            io::ErrorKind::WriteZero,
            format!("short write: {written} of {} bytes", buf.len()),
        )),
        Err(error) => Some(error),
    };
    if let Some(source) = failure {
        return Err(match file.set_len(len) {
            Ok(()) => JournalError::Io {
                action: "write",
                path,
                source,
            },
            Err(truncate) => JournalError::Torn {
                path,
                len,
                source,
                truncate,
            },
        });
    }
    if let Err(source) = sync(&file) {
        return Err(JournalError::Unsynced { path, source });
    }
    // Dropping the guard unlocks explicitly, whatever copies of the descriptor are open. An unlock
    // error is only logged, since the line is already synced.
    drop(lock);
    Ok(path)
}

/// Why the reader skipped part of a day file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// Bytes after the file's last `\n`.
    Partial,
    /// A whole line that [`otlp::decode_line`] refuses, by its 1-based line number.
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

/// One day file as read: its decoded lines in order, and what was skipped.
#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    /// The day file.
    pub path: PathBuf,
    /// The facts of its whole, decodable lines, in file order.
    pub facts: Vec<Fact>,
    /// What was skipped, in file order.
    pub skipped: Vec<Skipped>,
}

/// The lazy iterator [`read`] returns: one [`Day`] per day file, newest first.
#[derive(Debug)]
pub struct Days {
    /// The day files not read yet, oldest first, so the next is popped from the end.
    pending: Vec<PathBuf>,
}

impl Iterator for Days {
    type Item = Result<Day, JournalError>;

    fn next(&mut self) -> Option<Self::Item> {
        let path = self.pending.pop()?;
        Some(read_day(path))
    }
}

/// Whether `name` is a day file's: `<YYYY-MM-DD>.jsonl`.
fn is_day_file(name: &str) -> bool {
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
pub fn read(dir: &Path) -> Result<Days, JournalError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Days {
                pending: Vec::new(),
            });
        }
        Err(e) => return Err(io_error("read", dir)(e)),
    };
    let mut pending = Vec::new();
    for entry in entries {
        let entry = entry.map_err(io_error("read", dir))?;
        if entry.file_name().to_str().is_some_and(is_day_file) {
            pending.push(entry.path());
        }
    }
    pending.sort();
    Ok(Days { pending })
}

/// Reads one day file whole.
fn read_day(path: PathBuf) -> Result<Day, JournalError> {
    let bytes = fs::read(&path).map_err(io_error("read", &path))?;
    let mut day = Day {
        path,
        facts: Vec::new(),
        skipped: Vec::new(),
    };
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    // `split` yields the bytes after the last `\n` last: empty when the file ends whole.
    let tail = lines.pop().unwrap_or_default();
    for (index, line) in lines.into_iter().enumerate() {
        match std::str::from_utf8(line).ok().map(otlp::decode_line) {
            Some(Ok(fact)) => day.facts.push(fact),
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

/// Wraps an I/O error from `action` on `path`.
fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> JournalError {
    let path = path.to_path_buf();
    move |source| JournalError::Io {
        action,
        path,
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use rustix::fs::{FlockOperation, flock};

    use super::*;

    const LINE: &str = "{\"first\":1}";

    fn noon() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(20_000 * 86_400 + 12 * 3_600)
    }

    /// Appends one whole line, then a second through a write that writes half its buffer and
    /// returns what `outcome` gives; the day file must be back at the first line's length.
    fn torn_write(outcome: impl FnOnce(usize) -> io::Result<usize>) -> JournalError {
        let dir = tempfile::tempdir().unwrap();
        let path = append(dir.path(), LINE, noon).unwrap();
        let before = fs::metadata(&path).unwrap().len();
        let write = |mut file: &File, buf: &[u8]| {
            let half = buf.len() / 2;
            file.write_all(&buf[..half]).unwrap();
            assert_eq!(fs::metadata(&path).unwrap().len(), before + half as u64);
            outcome(half)
        };
        let error =
            append_with(dir.path(), "{\"second\":2}", noon, write, File::sync_all).unwrap_err();
        assert_eq!(fs::metadata(&path).unwrap().len(), before);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{LINE}\n"));
        error
    }

    /// The kind of a failed write's error.
    fn write_error_kind(error: &JournalError) -> io::ErrorKind {
        let JournalError::Io {
            action: "write",
            source,
            ..
        } = error
        else {
            panic!("not a failed write: {error:?}");
        };
        source.kind()
    }

    #[test]
    fn short_write_truncated_back() {
        let error = torn_write(Ok);
        assert_eq!(write_error_kind(&error), io::ErrorKind::WriteZero);
    }

    #[test]
    fn failed_write_truncated_back() {
        let error = torn_write(|_| Err(io::Error::other("injected")));
        assert_eq!(write_error_kind(&error), io::ErrorKind::Other);
    }

    #[test]
    fn failed_sync_leaves_the_line_and_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let error = append_with(
            dir.path(),
            LINE,
            noon,
            |mut file, buf| file.write(buf),
            |_| Err(io::Error::other("injected")),
        )
        .unwrap_err();
        let JournalError::Unsynced { path, source } = &error else {
            panic!("not a failed sync: {error:?}");
        };
        assert_eq!(source.kind(), io::ErrorKind::Other);
        assert_eq!(fs::read_to_string(path).unwrap(), format!("{LINE}\n"));
        let lock = File::open(dir.path().join(LOCK_FILE)).unwrap();
        flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
    }

    /// Whether the journal's lock in `dir` can be taken now. It opens the lock file afresh, since
    /// an attempt through a copy of the holder's descriptor always succeeds.
    fn lock_is_free(dir: &Path) -> bool {
        let file = File::open(dir.join(LOCK_FILE)).unwrap();
        FileLock::try_exclusive(file).unwrap().is_some()
    }

    /// Appends [`LINE`], synced by `sync`, while a copy of the lock file's descriptor is open. The
    /// lock must be held during the write and the sync, and free once the append has returned.
    fn append_beside_a_copy(
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> Result<PathBuf, JournalError> {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let lock_file = File::create(dir.join(LOCK_FILE)).unwrap();
        // the copy a child being spawned holds until it execs
        let copy = lock_file.try_clone().unwrap();
        let result = append_locking(
            lock_file,
            dir,
            LINE,
            noon,
            |mut file, buf| {
                assert!(!lock_is_free(dir), "the lock is free during the write");
                file.write(buf)
            },
            |file| {
                assert!(!lock_is_free(dir), "the lock is free during the sync");
                sync(file)
            },
        );
        assert!(lock_is_free(dir), "the lock is held after the append");
        drop(copy);
        result
    }

    #[test]
    fn a_successful_append_frees_the_lock_while_a_copy_is_open() {
        append_beside_a_copy(File::sync_all).unwrap();
    }

    #[test]
    fn a_failed_sync_frees_the_lock_while_a_copy_is_open() {
        let error = append_beside_a_copy(|_| Err(io::Error::other("injected"))).unwrap_err();
        assert!(
            matches!(error, JournalError::Unsynced { .. }),
            "not a failed sync: {error:?}"
        );
    }
}
