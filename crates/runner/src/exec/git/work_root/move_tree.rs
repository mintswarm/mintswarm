//! The move: a writable tree taken from the commit it holds to a later one in place, by the
//! changes between the two, with renames off.
//!
//! Every check runs before the first write, so a refused move leaves the tree as it was:
//!
//! - Every path the diff names must be a safe tree path, as a snapshot's are, and no new entry
//!   may lie under another new entry.
//! - A path the move removes or replaces (the old side of a change) is refused as unsafe when
//!   any directory above it on disk is a symlink or anything but a directory, and as a local
//!   change when its type, executable bit, bytes or link target differ from the old commit's, or
//!   when it is a gitlink's directory that is not empty.
//! - A path the move adds (the new side of an addition or of a type change) is refused as unsafe
//!   when a directory above it on disk is a symlink or a file the move does not remove. Under an
//!   entry the move removes, nothing is looked up, since that entry goes first. Otherwise its own
//!   entry must be absent, removed by the move, or a directory the removals clear: one that, with
//!   each directory under it, holds at least one removed path, and whose every other entry is a
//!   removed path.
//! - An entry on disk counts as removed when it is at a removed path, or when it has the device
//!   and inode of a removed path's entry and is a directory or has one link only: what a file
//!   system that ignores case shows at `readme` when `README` is renamed by case alone. Each
//!   removed entry stands for one new name only; a second name finding it is a local change.
//!
//! The writes then remove the removed paths deepest first, remove the directories the removals
//! left empty, leaves first, and write the new entries in path order, never through a link.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{DirBuilder, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{ChangeKind, ChangeSet, DiffOpts, TreeMode, Vcs, Workspace};

use super::super::snapshot::{GITLINK, REGULAR, SYMLINK, TYPE_MASK, components, read_blobs};
use super::super::{GitError, GitStore, read};
use super::io;

/// The mode of a regular file in a work-root tree.
const FILE_MODE: u32 = 0o644;
/// The mode of an executable file and of every directory in a work-root tree.
const EXEC_MODE: u32 = 0o755;

/// A path for messages.
fn shown(path: &[u8]) -> String {
    String::from_utf8_lossy(path).into_owned()
}

/// One side of a change: its path, git mode and blob or gitlink id.
#[derive(Clone, Copy)]
struct Side<'a> {
    path: &'a [u8],
    mode: u32,
    blob: &'a RevId,
}

impl Side<'_> {
    /// Whether the side has content read from the store: a regular file or a symlink.
    fn has_blob(&self) -> bool {
        matches!(self.mode & TYPE_MASK, REGULAR | SYMLINK)
    }
}

/// Move the writable tree `tree` from the commit it holds, `tree.parent`, to the commit `to`, a
/// full id of a commit in `store`, and set `tree.parent` to it. A read-only tree is refused.
pub fn move_tree(store: &GitStore, tree: &mut Workspace, to: &RevId) -> Result<(), GitError> {
    if tree.mode != TreeMode::Writable {
        return Err(GitError::ReadOnlyTree(tree.path.clone()));
    }
    let id = read::commit(store, to)?.to_owned();
    let opts = DiffOpts {
        numstat: false,
        added: false,
        raw: true,
        patch: false,
    };
    let changes = store.diff(&tree.parent, to, opts, &[])?;
    apply(store, &tree.path, &changes)?;
    tree.parent = RevId(id);
    Ok(())
}

/// Check `changes` against the tree at `root`, then apply them; nothing is written unless every
/// check passes.
pub(crate) fn apply(store: &GitStore, root: &Path, changes: &ChangeSet) -> Result<(), GitError> {
    let mut olds = Vec::new();
    let mut news = Vec::new();
    // The old sides of changes that remove their path: deletions and type changes.
    let mut removed = BTreeSet::new();
    for change in &changes.files {
        let path = change.path.0.as_slice();
        components(path)?;
        let bad = |detail: &str| GitError::Parse {
            command: "diff".to_owned(),
            detail: format!("{detail} at {}", shown(path)),
        };
        let old = || match (change.old_mode, &change.old_blob) {
            (Some(mode), Some(blob)) => Ok(Side { path, mode, blob }),
            _ => Err(bad("no old side")),
        };
        let new = || match (change.new_mode, &change.new_blob) {
            (Some(mode), Some(blob)) => Ok(Side { path, mode, blob }),
            _ => Err(bad("no new side")),
        };
        match change.kind {
            ChangeKind::Added => news.push((new()?, false)),
            ChangeKind::Deleted => {
                olds.push(old()?);
                removed.insert(path.to_vec());
            }
            ChangeKind::Modified => {
                olds.push(old()?);
                news.push((new()?, true));
            }
            ChangeKind::TypeChanged => {
                olds.push(old()?);
                removed.insert(path.to_vec());
                news.push((new()?, false));
            }
            ChangeKind::Renamed | ChangeKind::Copied => return Err(bad("a rename or a copy")),
        }
    }

    // The unsafe paths first, before anything is read from the store. No new entry may lie
    // under another, since every new entry is a file, a symlink or a gitlink.
    let new_paths: BTreeSet<&[u8]> = news.iter().map(|(new, _)| new.path).collect();
    for (new, _) in &news {
        if ancestors(new.path).any(|ancestor| new_paths.contains(ancestor)) {
            return Err(GitError::UnsafePath(shown(new.path)));
        }
    }
    for old in &olds {
        for ancestor in ancestors(old.path) {
            match entry(root, ancestor)? {
                Some(meta) if meta.is_dir() => {}
                Some(_) => return Err(GitError::UnsafePath(shown(old.path))),
                None => break,
            }
        }
    }
    // Every directory above a removed path is a directory, so its entry is read without
    // following a link.
    let mut removed = Removed::new(removed);
    for path in removed.paths.clone() {
        if let Some(meta) = entry(root, &path)? {
            removed.record(&meta);
        }
    }
    // Whether each new entry lies under a path the removals clear, so that nothing is there.
    let mut under_removed = Vec::with_capacity(news.len());
    for (new, replaces) in &news {
        let mut under = false;
        if !*replaces {
            for ancestor in ancestors(new.path) {
                match entry(root, ancestor)? {
                    Some(meta) if meta.is_dir() => {}
                    Some(meta) if removed.claim(ancestor, &meta)? => {
                        under = true;
                        break;
                    }
                    Some(_) => return Err(GitError::UnsafePath(shown(new.path))),
                    None => break,
                }
            }
        }
        under_removed.push(under);
    }

    let ids: Vec<&RevId> = olds
        .iter()
        .chain(news.iter().map(|(new, _)| new))
        .filter(|side| side.has_blob())
        .map(|side| side.blob)
        .collect();
    let mut blobs = read_blobs(store, &ids)?.into_iter();
    let mut next_blob = || {
        blobs.next().ok_or_else(|| GitError::Parse {
            command: "cat-file".to_owned(),
            detail: "fewer blobs than asked for".to_owned(),
        })
    };

    for old in &olds {
        let data = if old.has_blob() {
            Some(next_blob()?)
        } else {
            None
        };
        if !matches_old(root, old, data.as_deref())? {
            return Err(GitError::LocalChange(shown(old.path)));
        }
    }
    let mut writes = Vec::new();
    for ((new, replaces), under) in news.iter().zip(under_removed) {
        let data = if new.has_blob() {
            Some(next_blob()?)
        } else {
            None
        };
        if new.mode & TYPE_MASK == SYMLINK
            && data
                .as_ref()
                .is_some_and(|target| target.is_empty() || target.contains(&0))
        {
            return Err(GitError::UnsafePath(shown(new.path)));
        }
        if !*replaces && !under {
            let path = root.join(OsStr::from_bytes(new.path));
            match entry(root, new.path)? {
                None => {}
                Some(meta) if removed.claim(new.path, &meta)? => {}
                Some(meta) if meta.is_dir() => {
                    if !cleared(&path, new.path, &mut removed)? {
                        return Err(GitError::LocalChange(shown(new.path)));
                    }
                }
                Some(_) => return Err(GitError::LocalChange(shown(new.path))),
            }
        }
        writes.push((*new, *replaces, data));
    }

    // Every check passed: remove, prune, then write.
    let removed = removed.paths;
    let mut removals: Vec<&Vec<u8>> = removed.iter().collect();
    removals.sort_by_key(|path| std::cmp::Reverse(depth(path)));
    for path in removals {
        let full = root.join(OsStr::from_bytes(path));
        match entry(root, path)? {
            Some(meta) if meta.is_dir() => std::fs::remove_dir(&full),
            Some(_) => std::fs::remove_file(&full),
            None => Ok(()),
        }
        .map_err(io(format!("cannot remove {}", full.display())))?;
    }
    let mut emptied: Vec<&[u8]> = removed
        .iter()
        .flat_map(|path| ancestors(path))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    emptied.sort_by_key(|path| std::cmp::Reverse(depth(path)));
    for dir in emptied {
        let full = root.join(OsStr::from_bytes(dir));
        if let Some(meta) = entry(root, dir)?
            && meta.is_dir()
            && std::fs::read_dir(&full)
                .map_err(io(format!("cannot read {}", full.display())))?
                .next()
                .is_none()
        {
            std::fs::remove_dir(&full).map_err(io(format!("cannot remove {}", full.display())))?;
        }
    }
    writes.sort_by(|a, b| a.0.path.cmp(b.0.path));
    for (new, replaces, data) in writes {
        write(root, &new, replaces, data.as_deref())?;
    }
    Ok(())
}

/// The paths the move removes, the device and inode of each one's entry on disk, and which new
/// name has claimed each entry.
///
/// A file system that ignores case finds a removed `README` at an added `readme`; the entry is
/// the removed one when its device and inode are, and it is a directory or has one link only, so
/// no other name of the tree shares it. One entry stands for one new name only: two new names
/// that find the same removed entry would be one name on disk.
struct Removed {
    paths: BTreeSet<Vec<u8>>,
    identities: BTreeSet<(u64, u64)>,
    claims: BTreeMap<(u64, u64), Vec<u8>>,
}

impl Removed {
    fn new(paths: BTreeSet<Vec<u8>>) -> Removed {
        Removed {
            paths,
            identities: BTreeSet::new(),
            claims: BTreeMap::new(),
        }
    }

    /// Record the entry of a removed path, unless another name may share it.
    fn record(&mut self, meta: &std::fs::Metadata) {
        if meta.is_dir() || meta.nlink() == 1 {
            self.identities.insert((meta.dev(), meta.ino()));
        }
    }

    /// Whether the entry `meta`, found at the tree path `path` while checking a new entry, is
    /// one the removals delete; it is then claimed for `path`. An entry another name has claimed
    /// is a local change.
    fn claim(&mut self, path: &[u8], meta: &std::fs::Metadata) -> Result<bool, GitError> {
        let identity = (meta.dev(), meta.ino());
        let removed = self.paths.contains(path)
            || ((meta.is_dir() || meta.nlink() == 1) && self.identities.contains(&identity));
        if !removed {
            return Ok(false);
        }
        match self.claims.get(&identity) {
            Some(claimant) if claimant.as_slice() != path => {
                Err(GitError::LocalChange(shown(path)))
            }
            Some(_) => Ok(true),
            None => {
                self.claims.insert(identity, path.to_vec());
                Ok(true)
            }
        }
    }
}

/// The ancestors of a tree path, shallowest first, without the root.
fn ancestors(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    path.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'/')
        .map(move |(index, _)| &path[..index])
}

/// How many components a tree path has.
fn depth(path: &[u8]) -> usize {
    path.iter().filter(|&&byte| byte == b'/').count() + 1
}

/// The metadata of the tree path `path` under `root`, never following a link; `None` when
/// nothing is there.
fn entry(root: &Path, path: &[u8]) -> Result<Option<std::fs::Metadata>, GitError> {
    let full = root.join(OsStr::from_bytes(path));
    match std::fs::symlink_metadata(&full) {
        Ok(meta) => Ok(Some(meta)),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(source) => Err(GitError::Io {
            context: format!("cannot read {}", full.display()),
            source,
        }),
    }
}

/// Whether the old side `old` is on disk as the old commit has it: `data` is its blob's bytes.
fn matches_old(root: &Path, old: &Side<'_>, data: Option<&[u8]>) -> Result<bool, GitError> {
    let Some(meta) = entry(root, old.path)? else {
        return Ok(false);
    };
    let full = root.join(OsStr::from_bytes(old.path));
    let kind = meta.file_type();
    Ok(match old.mode & TYPE_MASK {
        REGULAR => {
            kind.is_file()
                && (meta.permissions().mode() & 0o100 != 0) == (old.mode & 0o111 != 0)
                && std::fs::read(&full)
                    .map_err(io(format!("cannot read {}", full.display())))?
                    .as_slice()
                    == data.unwrap_or_default()
        }
        SYMLINK => {
            kind.is_symlink()
                && std::fs::read_link(&full)
                    .map_err(io(format!("cannot read the link {}", full.display())))?
                    .as_os_str()
                    .as_bytes()
                    == data.unwrap_or_default()
        }
        GITLINK => {
            kind.is_dir()
                && std::fs::read_dir(&full)
                    .map_err(io(format!("cannot read {}", full.display())))?
                    .next()
                    .is_none()
        }
        _ => false,
    })
}

/// Whether the removals and the pruning clear the directory `dir`, at the tree path `path`: it
/// and each directory under it hold at least one removed path, and every other entry under it is
/// a removed path. Links are never followed.
fn cleared(dir: &Path, path: &[u8], removed: &mut Removed) -> Result<bool, GitError> {
    let mut holds = false;
    let entries = std::fs::read_dir(dir).map_err(io(format!("cannot read {}", dir.display())))?;
    for child in entries {
        let child = child.map_err(io(format!("cannot read {}", dir.display())))?;
        let mut child_path = path.to_vec();
        child_path.push(b'/');
        child_path.extend_from_slice(child.file_name().as_bytes());
        let full = child.path();
        let meta = std::fs::symlink_metadata(&full)
            .map_err(io(format!("cannot read {}", full.display())))?;
        if removed.claim(&child_path, &meta)? {
            holds = true;
            continue;
        }
        if !meta.is_dir() || !cleared(&full, &child_path, removed)? {
            return Ok(false);
        }
        holds = true;
    }
    Ok(holds)
}

/// Write the new side `new` under `root`, creating its directories one component at a time and
/// replacing the old entry when `replaces`; `data` is its blob's bytes.
fn write(root: &Path, new: &Side<'_>, replaces: bool, data: Option<&[u8]>) -> Result<(), GitError> {
    let unsafe_path = || GitError::UnsafePath(shown(new.path));
    for ancestor in ancestors(new.path) {
        let full = root.join(OsStr::from_bytes(ancestor));
        match entry(root, ancestor)? {
            Some(meta) if meta.is_dir() => {}
            Some(_) => return Err(unsafe_path()),
            None => make_dir(&full)?,
        }
    }
    let full = root.join(OsStr::from_bytes(new.path));
    if replaces {
        match entry(root, new.path)? {
            Some(meta) if meta.is_dir() => std::fs::remove_dir(&full),
            Some(_) => std::fs::remove_file(&full),
            None => Ok(()),
        }
        .map_err(io(format!("cannot remove {}", full.display())))?;
    }
    match new.mode & TYPE_MASK {
        REGULAR => {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&full)
                .map_err(io(format!("cannot create {}", full.display())))?;
            file.write_all(data.unwrap_or_default())
                .map_err(io(format!("cannot write {}", full.display())))?;
            let mode = if new.mode & 0o111 != 0 {
                EXEC_MODE
            } else {
                FILE_MODE
            };
            file.set_permissions(Permissions::from_mode(mode))
                .map_err(io(format!("cannot set the mode of {}", full.display())))
        }
        SYMLINK => std::os::unix::fs::symlink(OsStr::from_bytes(data.unwrap_or_default()), &full)
            .map_err(io(format!("cannot create the link {}", full.display()))),
        GITLINK => make_dir(&full),
        _ => Err(GitError::Parse {
            command: "diff".to_owned(),
            detail: format!("mode {:o} at {}", new.mode, shown(new.path)),
        }),
    }
}

/// Create one directory with mode 0755 exactly, whatever the umask.
fn make_dir(path: &Path) -> Result<(), GitError> {
    DirBuilder::new()
        .mode(EXEC_MODE)
        .create(path)
        .map_err(io(format!("cannot create {}", path.display())))?;
    std::fs::set_permissions(path, Permissions::from_mode(EXEC_MODE))
        .map_err(io(format!("cannot set the mode of {}", path.display())))
}
