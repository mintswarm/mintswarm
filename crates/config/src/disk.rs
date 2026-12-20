//! The listing of a path on disk, [`list_disk`], with every entry's kind read from the disk
//! itself: a symbolic link is never followed and never skipped, and neither is a nested
//! repository.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use mintswarm_domain::vcs::{Entry, EntryKind, Listing, RepoPath};

/// The name of a git directory or file, whose holder is a nested repository or a worktree.
const GIT: &str = ".git";

/// Why a path on disk cannot be listed.
#[derive(Debug, thiserror::Error)]
pub enum DiskError {
    /// The path has an empty, `.` or `..` segment.
    #[error("{} is no path below a directory", String::from_utf8_lossy(&.0.0))]
    InvalidPath(RepoPath),
    /// An entry could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        /// The entry.
        path: PathBuf,
        /// Why.
        #[source]
        source: io::Error,
    },
}

fn io(path: &Path) -> impl FnOnce(io::Error) -> DiskError + '_ {
    move |source| DiskError::Io {
        path: path.to_owned(),
        source,
    }
}

/// What is at `path` under the directory `base` on disk, and below it, as [`Listing`] describes
/// it, with paths from `base`; an empty `path` is `base` itself.
///
/// Every entry is checked from the first segment below `base` on, and no link is followed:
///
/// - a symbolic link is a [`Link`](EntryKind::Link), and a file that is no regular one, such as a
///   socket, is [`Other`](EntryKind::Other);
/// - a directory that holds a `.git` entry is a [`NestedRepository`](EntryKind::NestedRepository),
///   and nothing in it is listed;
/// - a directory that holds nothing is an [`EmptyDirectory`](EntryKind::EmptyDirectory): git does
///   not track one, but a submodule that is not checked out leaves one.
///
/// `base` is never judged: a `.git` entry in it and links above it are accepted, and a `base`
/// that is itself a link is followed, so a caller that must refuse one checks it first. A `base`
/// that is not there is an error.
///
/// # Errors
///
/// A `path` with an empty, `.` or `..` segment, and an entry that cannot be read.
pub fn list_disk(base: &Path, path: &RepoPath) -> Result<Listing, DiskError> {
    let mut directory = base.to_owned();
    let mut at = RepoPath(Vec::new());
    fs::metadata(base).map_err(io(base))?;
    if !path.0.is_empty() {
        let segments: Vec<&[u8]> = path.0.split(|byte| *byte == b'/').collect();
        if segments
            .iter()
            .any(|segment| matches!(*segment, b"" | b"." | b".."))
        {
            return Err(DiskError::InvalidPath(path.clone()));
        }
        for segment in segments {
            directory.push(OsStr::from_bytes(segment));
            at = join(&at, segment);
            let Some(kind) = kind_of(&directory)? else {
                return Ok(Listing::default());
            };
            if kind != EntryKind::Directory {
                return Ok(Listing {
                    found: Some(Entry { path: at, kind }),
                    ..Listing::default()
                });
            }
        }
    }
    let mut listing = Listing {
        found: Some(Entry {
            path: at.clone(),
            kind: EntryKind::Directory,
        }),
        ..Listing::default()
    };
    let mut pending = vec![(directory, at)];
    while let Some((directory, shown)) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(io(&directory))? {
            let entry = entry.map_err(io(&directory))?;
            let name = entry.file_name();
            // Only the base can hold one here: any other holder is a nested repository.
            if name == GIT {
                continue;
            }
            let inner = entry.path();
            let path = join(&shown, name.as_bytes());
            match kind_of(&inner)? {
                // Removed since the directory was read.
                None => {}
                Some(EntryKind::Directory) => pending.push((inner, path)),
                Some(kind) => listing.add(Entry { path, kind }),
            }
        }
    }
    listing.sort();
    Ok(listing)
}

/// What the entry at `path` is, or `None` when there is none.
fn kind_of(path: &Path) -> Result<Option<EntryKind>, DiskError> {
    let Some(kind) = file_type(path)? else {
        return Ok(None);
    };
    Ok(Some(if kind.is_symlink() {
        EntryKind::Link
    } else if kind.is_file() {
        EntryKind::File
    } else if !kind.is_dir() {
        EntryKind::Other
    } else if file_type(&path.join(GIT))?.is_some() {
        EntryKind::NestedRepository
    } else if fs::read_dir(path).map_err(io(path))?.next().is_none() {
        EntryKind::EmptyDirectory
    } else {
        EntryKind::Directory
    }))
}

/// The file type of the entry at `path`, a symbolic link not followed, or `None` when there is
/// none.
fn file_type(path: &Path) -> Result<Option<fs::FileType>, DiskError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata.file_type())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(path)(error)),
    }
}

/// `name` in the directory `dir`.
fn join(dir: &RepoPath, name: &[u8]) -> RepoPath {
    let mut path = dir.0.clone();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
    RepoPath(path)
}
