//! The journal writer: the one append path to the fact journal, which `mintswarm-runner tool fact
//! append` writes through. `docs/architecture/metrics.md`, under "The journal", is the
//! specification it follows.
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
//! 6. `fsync` the day file, release the lock and return the day file's path.

use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_domain::time::civil_from_days;
use rustix::fs::{FlockOperation, flock};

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
    /// A file operation failed; nothing of the line is left in the journal.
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
    append_with(dir, line, clock, |mut file, buf| file.write(buf))
}

/// [`append`] with the one `write` call given as `write`.
fn append_with(
    dir: &Path,
    line: &str,
    clock: impl FnOnce() -> SystemTime,
    write: impl FnOnce(&File, &[u8]) -> io::Result<usize>,
) -> Result<PathBuf, JournalError> {
    if line.contains('\n') {
        return Err(JournalError::Newline);
    }
    fs::create_dir_all(dir).map_err(io_error("create", dir))?;
    let lock_path = dir.join(LOCK_FILE);
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(&lock_path)
        .map_err(io_error("open", &lock_path))?;
    flock(&lock, FlockOperation::LockExclusive)
        .map_err(|e| io_error("lock", &lock_path)(e.into()))?;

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
    file.sync_all().map_err(io_error("sync", &path))?;
    flock(&lock, FlockOperation::Unlock).map_err(|e| io_error("unlock", &lock_path)(e.into()))?;
    Ok(path)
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
        let error = append_with(dir.path(), "{\"second\":2}", noon, |mut file, buf| {
            let half = buf.len() / 2;
            file.write_all(&buf[..half]).unwrap();
            assert_eq!(fs::metadata(&path).unwrap().len(), before + half as u64);
            outcome(half)
        })
        .unwrap_err();
        assert_eq!(fs::metadata(&path).unwrap().len(), before);
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{LINE}\n"));
        error
    }

    #[test]
    fn short_write_truncated_back() {
        let error = torn_write(Ok);
        assert!(
            matches!(&error, JournalError::Io { action: "write", source, .. } if source.kind() == io::ErrorKind::WriteZero),
            "{error:?}"
        );
    }

    #[test]
    fn failed_write_truncated_back() {
        let error = torn_write(|_| Err(io::Error::other("injected")));
        assert!(
            matches!(&error, JournalError::Io { action: "write", source, .. } if source.kind() == io::ErrorKind::Other),
            "{error:?}"
        );
    }
}
