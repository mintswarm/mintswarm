//! The clone walk: a pinned snapshot written into a work root's `repos/<repo-key>/` as a writable
//! tree, each regular file cloned copy-on-write where the file system takes it and copied where
//! it refuses.
//!
//! The walk never follows a symlink: links are recreated from their targets, and the empty
//! directories of gitlinks are made empty. Files get 0644, or 0755 when the snapshot's is
//! executable, and directories 0755, whatever the umask.

use std::fs::{DirBuilder, File, OpenOptions, Permissions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::vcs::{TreeMode, Workspace};

use super::super::snapshot::remove_tree;
use super::super::{GitError, GitStore, Snapshots};
use super::{WorkRoot, io};

/// The mode of a regular file in a work-root tree.
const FILE_MODE: u32 = 0o644;
/// The mode of an executable file and of every directory in a work-root tree.
const EXEC_MODE: u32 = 0o755;
/// The mode of a directory while the walk writes it, and of a file it creates to clone into.
const WRITE_DIR_MODE: u32 = 0o700;
const WRITE_FILE_MODE: u32 = 0o600;

/// Whether a clone is tried for each file, or the copy is taken at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneMode {
    /// Clone each file, and copy one whose clone the file system refuses.
    Auto,
    /// Copy every file, never trying a clone.
    CopyOnly,
}

/// How the walk wrote the tree's regular files; symlinks and gitlinks are not counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloneReport {
    /// Files cloned copy-on-write.
    pub cloned: usize,
    /// Files copied.
    pub copied: usize,
}

/// Whether a clone failed because the file system or the pair of files does not take one, so
/// the file is copied instead: `ENOTSUP`, `EOPNOTSUPP`, `EXDEV`, `ENOTTY` or `EINVAL`.
pub(crate) fn clone_refused(error: &std::io::Error) -> bool {
    use rustix::io::Errno;
    if error.kind() == std::io::ErrorKind::Unsupported {
        return true;
    }
    Errno::from_io_error(error).is_some_and(|errno| {
        [
            Errno::NOTSUP,
            Errno::OPNOTSUPP,
            Errno::XDEV,
            Errno::NOTTY,
            Errno::INVAL,
        ]
        .contains(&errno)
    })
}

/// Clone the regular file `source` to `dest`, which must not exist, with `fclonefileat`; the
/// source is never followed through a symlink and the clone takes no owner of its own.
#[cfg(target_vendor = "apple")]
pub(crate) fn clone_file(source: &Path, dest: &Path) -> std::io::Result<()> {
    use rustix::fs::{CloneFlags, Mode, OFlags};
    let (Some(dir), Some(name)) = (dest.parent(), dest.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let source = rustix::fs::open(
        source,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let dir = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::fs::fclonefileat(
        &source,
        &dir,
        name,
        CloneFlags::NOFOLLOW | CloneFlags::NOOWNERCOPY,
    )?;
    Ok(())
}

/// Clone the regular file `source` to `dest`, which must not exist, with `FICLONE` into a file
/// created 0600; the source is never followed through a symlink.
#[cfg(all(
    target_os = "linux",
    not(any(target_arch = "sparc", target_arch = "sparc64"))
))]
pub(crate) fn clone_file(source: &Path, dest: &Path) -> std::io::Result<()> {
    let source = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(source)?;
    let dest = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(WRITE_FILE_MODE)
        .open(dest)?;
    rustix::fs::ioctl_ficlone(&dest, &source)?;
    Ok(())
}

/// No clone call on this platform: every file is copied.
#[cfg(not(any(
    target_vendor = "apple",
    all(
        target_os = "linux",
        not(any(target_arch = "sparc", target_arch = "sparc64"))
    )
)))]
pub(crate) fn clone_file(_source: &Path, _dest: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

impl WorkRoot {
    /// Fill `repos/<repo>/`, which must be empty, with a writable tree of the commit `rev`, from
    /// its snapshot in `snapshots`, pinned only while the walk runs. Each regular file is cloned
    /// unless `mode` is [`CloneMode::CopyOnly`], and copied where the clone is refused; any other
    /// failure empties `repos/<repo>/` again.
    pub fn clone_tree(
        &self,
        snapshots: &Snapshots,
        store: &GitStore,
        rev: &RevId,
        repo: &RepoKey,
        mode: CloneMode,
    ) -> Result<(Workspace, CloneReport), GitError> {
        self.clone_tree_with(snapshots, store, rev, repo, mode, clone_file)
    }

    /// [`WorkRoot::clone_tree`] with `clone` as the per-file clone, which takes the source and
    /// a destination that does not exist yet.
    pub(crate) fn clone_tree_with<F>(
        &self,
        snapshots: &Snapshots,
        store: &GitStore,
        rev: &RevId,
        repo: &RepoKey,
        mode: CloneMode,
        clone: F,
    ) -> Result<(Workspace, CloneReport), GitError>
    where
        F: Fn(&Path, &Path) -> std::io::Result<()>,
    {
        let dest = self.repo(repo);
        ready(&dest)?;
        let pinned = snapshots.snapshot(store, rev)?;
        let mut walk = Walk {
            clone: &clone,
            mode,
            report: CloneReport::default(),
            directories: Vec::new(),
        };
        let written = walk.dir(&pinned.path, &dest).and_then(|()| {
            walk.directories
                .sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
            for dir in &walk.directories {
                std::fs::set_permissions(dir, Permissions::from_mode(EXEC_MODE))
                    .map_err(io(format!("cannot set the mode of {}", dir.display())))?;
            }
            Ok(())
        });
        if let Err(error) = written {
            let _ = empty(&dest);
            return Err(error);
        }
        let workspace = Workspace {
            path: dest,
            parent: pinned.parent.clone(),
            mode: TreeMode::Writable,
        };
        drop(pinned);
        Ok((workspace, walk.report))
    }
}

/// Check that `dest` is an empty directory, creating it 0755 when missing.
fn ready(dest: &Path) -> Result<(), GitError> {
    match std::fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_dir() => {
            let mut entries =
                std::fs::read_dir(dest).map_err(io(format!("cannot read {}", dest.display())))?;
            if entries.next().is_some() {
                return Err(GitError::Exists(dest.to_owned()));
            }
            Ok(())
        }
        Ok(_) => Err(GitError::UnsafePath(dest.display().to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            DirBuilder::new()
                .mode(EXEC_MODE)
                .create(dest)
                .map_err(io(format!("cannot create {}", dest.display())))?;
            std::fs::set_permissions(dest, Permissions::from_mode(EXEC_MODE))
                .map_err(io(format!("cannot set the mode of {}", dest.display())))
        }
        Err(source) => Err(GitError::Io {
            context: format!("cannot read {}", dest.display()),
            source,
        }),
    }
}

/// Remove everything under `dest`, keeping `dest` itself.
fn empty(dest: &Path) -> Result<(), GitError> {
    std::fs::set_permissions(dest, Permissions::from_mode(EXEC_MODE))
        .map_err(io(format!("cannot set the mode of {}", dest.display())))?;
    let entries = std::fs::read_dir(dest).map_err(io(format!("cannot read {}", dest.display())))?;
    for entry in entries {
        let entry = entry.map_err(io(format!("cannot read {}", dest.display())))?;
        remove_tree(&entry.path())?;
    }
    Ok(())
}

/// One walk of a snapshot.
struct Walk<'a, F> {
    clone: &'a F,
    mode: CloneMode,
    report: CloneReport,
    /// The directories created, set to 0755 once the walk ends.
    directories: Vec<PathBuf>,
}

impl<F> Walk<'_, F>
where
    F: Fn(&Path, &Path) -> std::io::Result<()>,
{
    /// Write the entries of the snapshot directory `source` into the directory `dest`.
    fn dir(&mut self, source: &Path, dest: &Path) -> Result<(), GitError> {
        let entries =
            std::fs::read_dir(source).map_err(io(format!("cannot read {}", source.display())))?;
        for entry in entries {
            let entry = entry.map_err(io(format!("cannot read {}", source.display())))?;
            self.entry(&entry.path(), &dest.join(entry.file_name()))?;
        }
        Ok(())
    }

    /// Write one snapshot entry, never following it when it is a symlink.
    fn entry(&mut self, source: &Path, dest: &Path) -> Result<(), GitError> {
        let meta = std::fs::symlink_metadata(source)
            .map_err(io(format!("cannot read {}", source.display())))?;
        let kind = meta.file_type();
        if kind.is_symlink() {
            let target = std::fs::read_link(source)
                .map_err(io(format!("cannot read the link {}", source.display())))?;
            std::os::unix::fs::symlink(&target, dest)
                .map_err(io(format!("cannot create the link {}", dest.display())))
        } else if kind.is_dir() {
            DirBuilder::new()
                .mode(WRITE_DIR_MODE)
                .create(dest)
                .map_err(io(format!("cannot create {}", dest.display())))?;
            self.directories.push(dest.to_owned());
            self.dir(source, dest)
        } else if kind.is_file() {
            self.file(source, dest)?;
            let mode = if meta.permissions().mode() & 0o111 != 0 {
                EXEC_MODE
            } else {
                FILE_MODE
            };
            std::fs::set_permissions(dest, Permissions::from_mode(mode))
                .map_err(io(format!("cannot set the mode of {}", dest.display())))
        } else {
            Err(GitError::UnsafePath(source.display().to_string()))
        }
    }

    /// Clone or copy one regular file, and count it.
    fn file(&mut self, source: &Path, dest: &Path) -> Result<(), GitError> {
        if self.mode == CloneMode::Auto {
            match (self.clone)(source, dest) {
                Ok(()) => {
                    self.report.cloned += 1;
                    return Ok(());
                }
                Err(error) if clone_refused(&error) => match std::fs::symlink_metadata(dest) {
                    Ok(_) => std::fs::remove_file(dest)
                        .map_err(io(format!("cannot remove {}", dest.display())))?,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(GitError::Io {
                            context: format!("cannot read {}", dest.display()),
                            source,
                        });
                    }
                },
                Err(source) => {
                    return Err(GitError::Io {
                        context: format!("cannot clone {}", dest.display()),
                        source,
                    });
                }
            }
        }
        copy(source, dest)?;
        self.report.copied += 1;
        Ok(())
    }
}

/// Copy the regular file `source` into a new file `dest`, never following a symlink.
fn copy(source: &Path, dest: &Path) -> Result<(), GitError> {
    let mut from = OpenOptions::new()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
        .open(source)
        .map_err(io(format!("cannot read {}", source.display())))?;
    let mut to: File = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(WRITE_FILE_MODE)
        .open(dest)
        .map_err(io(format!("cannot create {}", dest.display())))?;
    std::io::copy(&mut from, &mut to).map_err(io(format!("cannot write {}", dest.display())))?;
    Ok(())
}
