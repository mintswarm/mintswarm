//! The git exclude file of the work tree a harness file is rendered into, which lists the file so
//! that `git status` never reports it and no commit from the tree holds it.
//!
//! The work tree and its exclude file are the ones git finds from the directory the file is
//! rendered under: `git rev-parse --is-inside-work-tree --show-prefix` and `--git-path
//! info/exclude`, run there with the variables that name another repository removed
//! ([`remove_dropped_env`]). In a linked worktree the file is the common directory's, shared by
//! every worktree. A directory outside a git work tree has no exclude file, and nothing is done.
//!
//! Each path is one line, `/` followed by the directory's prefix in the work tree and the path,
//! anchored at the top of the work tree, with every `\`, `*`, `?` and `[` and each trailing space
//! escaped by a backslash, so the line matches that one path literally ([`line_for`]). A path that
//! holds a line end cannot be a line, and is refused.
//!
//! [`exclude`] adds the lines the file lacks, once each, appending them in place so that the
//! file keeps its mode and inode, and creating the file and its directory when they are missing.
//! [`unexclude`] drops exactly those lines and renames the rest into place, keeping the file's
//! mode. Both hold an exclusive lock on the file while they read and change it, and check after
//! taking it that the path still names the locked file, so a removal that renames a new file into
//! place never loses an addition made meanwhile. Every other line is kept, and committed files are
//! left alone: git ignores an exclude line for a tracked path.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mintswarm_rules::io_phrase::write_phrase;

use crate::exec::git::remove_dropped_env;
use crate::file_lock::FileLock;
use crate::tool::atomic_write;

/// Why the exclude file could not be updated.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExcludeError {
    /// git could not be run in the directory.
    Git {
        /// The directory git was run in.
        dir: PathBuf,
    },
    /// A path, the directory's prefix included, holds a line end.
    LineEnd {
        /// The path relative to the top of the work tree.
        path: PathBuf,
    },
    /// The exclude file could not be read or written.
    File {
        /// The exclude file.
        file: PathBuf,
        /// What went wrong.
        kind: ErrorKind,
    },
}

impl fmt::Display for ExcludeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExcludeError::Git { dir } => write!(f, "cannot run git in {}", dir.display()),
            ExcludeError::LineEnd { path } => write!(
                f,
                "{} holds a line end, which an exclude line cannot hold",
                path.display()
            ),
            ExcludeError::File { file, kind } => {
                write!(
                    f,
                    "cannot update {}: {}",
                    file.display(),
                    write_phrase(*kind)
                )
            }
        }
    }
}

impl std::error::Error for ExcludeError {}

/// Lists each of `paths`, relative to `dir`, in the exclude file of the git work tree `dir` is
/// in, adding only the lines the file lacks. The exclude file used, or `None` when `dir` is not
/// in a git work tree.
pub(crate) fn exclude(dir: &Path, paths: &[&Path]) -> Result<Option<PathBuf>, ExcludeError> {
    update(dir, paths, true, with_lines)
}

/// Drops the line of each of `paths`, relative to `dir`, from the exclude file of the git work
/// tree `dir` is in, keeping every other line. The exclude file used, or `None` when `dir` is not
/// in a git work tree.
pub(crate) fn unexclude(dir: &Path, paths: &[&Path]) -> Result<Option<PathBuf>, ExcludeError> {
    update(dir, paths, false, without_lines)
}

/// The exclude line of `path` under `prefix`, the directory's prefix in the work tree as `git
/// rev-parse --show-prefix` gives it: anchored, with the pattern characters and trailing spaces
/// escaped. `None` when either holds a line end.
pub(crate) fn line_for(prefix: &[u8], path: &[u8]) -> Option<Vec<u8>> {
    let mut full = prefix.to_vec();
    full.extend_from_slice(path);
    if full.iter().any(|byte| matches!(byte, b'\n' | b'\r')) {
        return None;
    }
    let trailing = full.len() - full.iter().rev().take_while(|byte| **byte == b' ').count();
    let mut line = vec![b'/'];
    for (at, byte) in full.into_iter().enumerate() {
        if matches!(byte, b'\\' | b'*' | b'?' | b'[') || at >= trailing {
            line.push(b'\\');
        }
        line.push(byte);
    }
    Some(line)
}

/// `text` with each of `lines` it lacks appended once, after a newline when its last line has
/// none. The result always starts with `text`.
pub(crate) fn with_lines(text: &[u8], lines: &[Vec<u8>]) -> Vec<u8> {
    let mut present: BTreeSet<&[u8]> = text.split(|byte| *byte == b'\n').collect();
    let mut out = text.to_vec();
    for line in lines {
        if present.insert(line.as_slice()) {
            if !out.is_empty() && !out.ends_with(b"\n") {
                out.push(b'\n');
            }
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    out
}

/// `text` without the lines that equal one of `lines`, every other line kept as it was.
pub(crate) fn without_lines(text: &[u8], lines: &[Vec<u8>]) -> Vec<u8> {
    text.split_inclusive(|byte| *byte == b'\n')
        .filter(|piece| {
            let line = piece.strip_suffix(b"\n").unwrap_or(piece);
            !lines.iter().any(|drop| drop == line)
        })
        .flatten()
        .copied()
        .collect()
}

/// Changes the exclude file of the work tree `dir` is in with `change`, for the lines of
/// `paths`; `create` when it adds lines, in place, rather than dropping them.
fn update(
    dir: &Path,
    paths: &[&Path],
    create: bool,
    change: fn(&[u8], &[Vec<u8>]) -> Vec<u8>,
) -> Result<Option<PathBuf>, ExcludeError> {
    let Some(prefix) = prefix(dir)? else {
        return Ok(None);
    };
    let lines = paths
        .iter()
        .map(|path| {
            line_for(&prefix, path.as_os_str().as_bytes()).ok_or_else(|| ExcludeError::LineEnd {
                path: Path::new(OsStr::from_bytes(&prefix)).join(path),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let file = dir.join(OsStr::from_bytes(&git_line(
        dir,
        &["rev-parse", "--git-path", "info/exclude"],
    )?));
    let failed = |error: io::Error| ExcludeError::File {
        file: file.clone(),
        kind: error.kind(),
    };
    if create {
        let parent = file.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent).map_err(failed)?;
    }
    let Some(lock) = locked(&file, create).map_err(failed)? else {
        return Ok(Some(file));
    };
    let mut text = Vec::new();
    lock.file().read_to_end(&mut text).map_err(failed)?;
    let changed = change(&text, &lines);
    if changed == text {
        return Ok(Some(file));
    }
    if create {
        // `with_lines` only appends, and the file is open for appending
        lock.file()
            .write_all(&changed[text.len()..])
            .map_err(failed)?;
    } else {
        let permissions = lock.file().metadata().map_err(failed)?.permissions();
        let staged = atomic_write::stage(&file, &changed).map_err(failed)?;
        staged.set_permissions(permissions).map_err(failed)?;
        staged.persist().map_err(failed)?;
    }
    Ok(Some(file))
}

/// The prefix of `dir` in its git work tree, or `None` when it is not in one.
fn prefix(dir: &Path) -> Result<Option<Vec<u8>>, ExcludeError> {
    let output = git(
        dir,
        &["rev-parse", "--is-inside-work-tree", "--show-prefix"],
    )?;
    if !output.status.success() {
        return Ok(None);
    }
    // the prefix is what follows `true` to the last newline, so a newline in it stays in it
    let Some(rest) = output.stdout.strip_prefix(b"true\n") else {
        return Ok(None);
    };
    Ok(Some(rest.strip_suffix(b"\n").unwrap_or(rest).to_vec()))
}

/// The one line git prints for `args` in `dir`, without its newline; [`ExcludeError::Git`] when
/// git fails or prints nothing.
fn git_line(dir: &Path, args: &[&str]) -> Result<Vec<u8>, ExcludeError> {
    let output = git(dir, args)?;
    let out = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    if !output.status.success() || out.is_empty() {
        return Err(ExcludeError::Git {
            dir: dir.to_owned(),
        });
    }
    Ok(out.to_vec())
}

/// Runs git with `args` in `dir`, discovering the repository from `dir` alone.
fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, ExcludeError> {
    let mut command = Command::new("git");
    remove_dropped_env(&mut command);
    command
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|_| ExcludeError::Git {
            dir: dir.to_owned(),
        })
}

/// `file` open and locked, once the path still names the locked file; `None` when it does not
/// exist and `create` is not set. With `create`, it is opened for appending and created when
/// missing.
fn locked(file: &Path, create: bool) -> io::Result<Option<FileLock>> {
    loop {
        let opened: io::Result<File> = OpenOptions::new()
            .read(true)
            .append(create)
            .create(create)
            .open(file);
        let opened = match opened {
            Ok(opened) => opened,
            Err(error) if !create && error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let lock = FileLock::exclusive(opened)?;
        let held = lock.file().metadata()?;
        match fs::metadata(file) {
            Ok(now) if now.dev() == held.dev() && now.ino() == held.ino() => return Ok(Some(lock)),
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound && !create => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
}
