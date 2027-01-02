//! Work roots, design #152 §12: `worktrees/<work>/` in the runner directory holds everything one
//! work item makes, a writable tree per repository under `repos/<repo-key>/`, the item's pinned
//! factory definitions read-only under `definitions/`, beside `repos/`, and `inputs/`,
//! `outputs/`, `scratch/`, `harness/` and `tools/`. Removing the root removes all of it.
//!
//! `definitions/` holds the files of the definitions location at the definitions commit, relative
//! to the location's path, read through the location's store as a [`DefinitionsSource`] names
//! it: the shared code store when the location is on a code repository, and the location store
//! otherwise. [`WorkRoot::stage`] writes it in the root's temporary sibling, so no root is ever
//! without it.
//!
//! Which repositories get a tree is chosen by the item's kind and components ([`item_repos`]):
//! every repository whose repository file declares one of a design or plan item's components,
//! and the one repository of an implementation item. [`WorkRoot::create_for_item`] fills each of
//! those trees in the root's temporary sibling and renames the root into place only when all are
//! full.
//!
//! A tree is filled from a pinned snapshot by [`WorkRoot::clone_tree`], file by file with a
//! copy-on-write clone where the file system takes one and a copy where it refuses, and moved to
//! a later commit in place by [`move_tree`], which checks every path it touches before its first
//! write. [`WorkRoot::empty_tree`] empties a tree again, so that each attempt gets a fresh clone.

pub(super) mod clone;
pub(super) mod item;
pub(super) mod move_tree;

use std::ffi::OsStr;
use std::fs::{DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::Location;

use super::snapshot::{remove_tree, write_location_tree};
use super::{GitError, GitStore, RepoStoreError, RepoStores};

pub use clone::{CloneMode, CloneReport};
pub use item::{ItemReposError, ItemRootError, RepoSource, item_repos};
pub use move_tree::move_tree;

/// The mode of `worktrees/` and of each work root.
const PRIVATE_MODE: u32 = 0o700;
/// The mode of every directory inside a work root.
const DIR_MODE: u32 = 0o755;
/// The prefix of a work root's temporary directory.
const TEMPORARY: &str = ".tmp-";
/// The directories of a work root, besides `repos/`.
const PARTS: [&str; 5] = [INPUTS, OUTPUTS, SCRATCH, HARNESS, TOOLS];
const REPOS: &str = "repos";
const DEFINITIONS: &str = "definitions";
const INPUTS: &str = "inputs";
const OUTPUTS: &str = "outputs";
const SCRATCH: &str = "scratch";
const HARNESS: &str = "harness";
const TOOLS: &str = "tools";

/// Temporaries made by this process, so two never share a name.
static TEMPORARIES: AtomicU64 = AtomicU64::new(0);

/// An I/O failure, in our own words.
fn io(context: String) -> impl FnOnce(std::io::Error) -> GitError {
    move |source| GitError::Io { context, source }
}

/// The name of a work root, given by the caller, such as a job id: one path component, never
/// empty, never starting with `.`, and with no `/` or NUL, as a repo key is. The field is
/// private, so every name held has been checked.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkName(String);

impl WorkName {
    /// The name `name`; one that is not a single path component is rejected.
    pub fn new(name: impl Into<String>) -> Result<Self, WorkNameError> {
        let name = name.into();
        let problem = if name.is_empty() {
            Some("the name is empty")
        } else if name.starts_with('.') {
            Some("the name starts with `.`")
        } else if name.contains('/') {
            Some("the name holds `/`")
        } else if name.contains('\0') {
            Some("the name holds NUL")
        } else {
            None
        };
        match problem {
            None => Ok(WorkName(name)),
            Some(message) => Err(WorkNameError {
                name,
                message: message.to_owned(),
            }),
        }
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A string that is not a work name.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{name:?} is not a work name: {message}")]
pub struct WorkNameError {
    /// The string as given.
    pub name: String,
    /// What is wrong.
    pub message: String,
}

/// Where a work root's `definitions/` is read from: the definitions location's store, the
/// pinned definitions commit and the location's path in that commit's tree.
#[derive(Clone, Debug)]
pub struct DefinitionsSource<'a> {
    /// The store that holds the location's commits.
    pub store: &'a GitStore,
    /// The definitions commit, `StageJob.instructions`.
    pub rev: RevId,
    /// The location's directory in the tree: empty for its root.
    pub path: String,
}

impl<'a> DefinitionsSource<'a> {
    /// The definitions at `rev` of `location`, read through the store [`RepoStores::store_for`]
    /// gives for it: a code repository's store when the location is on one, and the location
    /// store otherwise.
    ///
    /// # Errors
    ///
    /// The errors of [`RepoStores::store_for`] for a location with no store.
    pub fn through_stores(
        stores: &'a RepoStores,
        location: &Location,
        rev: RevId,
    ) -> Result<DefinitionsSource<'a>, RepoStoreError> {
        Ok(DefinitionsSource {
            store: stores.store_for(location)?,
            rev,
            path: location.path.clone(),
        })
    }
}

/// One work root, `worktrees/<work>/` in the runner directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkRoot {
    path: PathBuf,
}

impl WorkRoot {
    /// The path of the work root `name` under `runner_dir`: `<runner>/worktrees/<work>`.
    pub fn path_in(runner_dir: &Path, name: &WorkName) -> PathBuf {
        runner_dir
            .join(crate::exec::store::WORKTREES_DIR)
            .join(name.as_str())
    }

    /// Create the work root `name` under `runner_dir`, with an empty `repos/<repo-key>/` for each
    /// of `repos`, `definitions/` written read-only from `definitions` by
    /// [`write_location_tree`], and empty `inputs/`, `outputs/`, `scratch/`, `harness/` and
    /// `tools/`. `worktrees/` is created with mode 0700 when missing, and an existing root is
    /// refused. The root is built in a temporary sibling that is renamed into place, so a failed
    /// create, a refused `definitions/` included, leaves nothing.
    pub fn create(
        runner_dir: &Path,
        name: &WorkName,
        repos: &[RepoKey],
        definitions: &DefinitionsSource<'_>,
    ) -> Result<WorkRoot, GitError> {
        let staged = WorkRoot::stage(runner_dir, name, repos, definitions)?;
        staged.finish().inspect_err(|_| {
            let _ = remove_tree(staged.root.path());
        })
    }

    /// Build the work root `name` under `runner_dir` as [`WorkRoot::create`] does, but leave it in
    /// its temporary sibling, `definitions/` included: `worktrees/` is created with mode 0700
    /// when missing, an existing root is refused, and a failed build removes the temporary.
    /// [`Staged::finish`] renames it into place.
    pub(crate) fn stage(
        runner_dir: &Path,
        name: &WorkName,
        repos: &[RepoKey],
        definitions: &DefinitionsSource<'_>,
    ) -> Result<Staged, GitError> {
        let parent = runner_dir.join(crate::exec::store::WORKTREES_DIR);
        match DirBuilder::new().mode(PRIVATE_MODE).create(&parent) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = std::fs::symlink_metadata(&parent)
                    .map_err(io(format!("cannot read {}", parent.display())))?;
                if !meta.is_dir() {
                    return Err(GitError::UnsafePath(parent.display().to_string()));
                }
            }
            Err(source) => {
                return Err(GitError::Io {
                    context: format!("cannot create {}", parent.display()),
                    source,
                });
            }
        }
        let path = parent.join(name.as_str());
        match std::fs::symlink_metadata(&path) {
            Ok(_) => return Err(GitError::Exists(path)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(GitError::Io {
                    context: format!("cannot read {}", path.display()),
                    source,
                });
            }
        }
        let mut temporary = OsStr::new(TEMPORARY).to_owned();
        temporary.push(name.as_str());
        temporary.push(format!(
            "-{}-{}",
            std::process::id(),
            TEMPORARIES.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = parent.join(temporary);
        DirBuilder::new()
            .mode(PRIVATE_MODE)
            .create(&temporary)
            .map_err(io(format!("cannot create {}", temporary.display())))?;
        let built = build(&temporary, repos).and_then(|()| {
            write_location_tree(
                definitions.store,
                &definitions.rev,
                &definitions.path,
                &temporary.join(DEFINITIONS),
            )
            .map(drop)
        });
        if let Err(error) = built {
            let _ = remove_tree(&temporary);
            return Err(error);
        }
        Ok(Staged {
            root: WorkRoot { path: temporary },
            path,
        })
    }

    /// Remove the work root `name` under `runner_dir` and everything in it, making each directory
    /// writable first and never following a symlink. A missing root is not an error.
    pub fn remove(runner_dir: &Path, name: &WorkName) -> Result<(), GitError> {
        remove_tree(&WorkRoot::path_in(runner_dir, name))
    }

    /// Empty the tree of `repo`, so that [`WorkRoot::clone_tree`] can fill it afresh: remove
    /// `repos/<repo-key>/` and everything in it, never following a symlink, and make it again,
    /// empty, with mode 0755.
    pub fn empty_tree(&self, repo: &RepoKey) -> Result<(), GitError> {
        let tree = self.repo(repo);
        remove_tree(&tree)?;
        make_dir(&tree)
    }

    /// The root's directory.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The tree of `repo`: `repos/<repo-key>/`.
    pub fn repo(&self, repo: &RepoKey) -> PathBuf {
        self.path.join(REPOS).join(repo.as_str())
    }

    /// `definitions/`: the pinned definitions, read-only.
    pub fn definitions(&self) -> PathBuf {
        self.path.join(DEFINITIONS)
    }

    /// `inputs/`.
    pub fn inputs(&self) -> PathBuf {
        self.path.join(INPUTS)
    }

    /// `outputs/`.
    pub fn outputs(&self) -> PathBuf {
        self.path.join(OUTPUTS)
    }

    /// `scratch/`.
    pub fn scratch(&self) -> PathBuf {
        self.path.join(SCRATCH)
    }

    /// `harness/`.
    pub fn harness(&self) -> PathBuf {
        self.path.join(HARNESS)
    }

    /// `tools/`.
    pub fn tools(&self) -> PathBuf {
        self.path.join(TOOLS)
    }
}

/// A work root built in its temporary sibling by [`WorkRoot::stage`], not yet in place.
#[derive(Debug)]
pub(crate) struct Staged {
    /// The root at its temporary path, whose trees can be filled before it is renamed.
    pub(crate) root: WorkRoot,
    /// The root's final path, `worktrees/<work>`.
    pub(crate) path: PathBuf,
}

impl Staged {
    /// Rename the temporary directory to the root's final path and return the root there. A
    /// failed rename leaves the temporary for the caller to remove.
    pub(crate) fn finish(&self) -> Result<WorkRoot, GitError> {
        let temporary = self.root.path();
        std::fs::rename(temporary, &self.path).map_err(io(format!(
            "cannot rename {} to {}",
            temporary.display(),
            self.path.display()
        )))?;
        Ok(WorkRoot {
            path: self.path.clone(),
        })
    }
}

/// Make the root's directories under `root`.
fn build(root: &Path, repos: &[RepoKey]) -> Result<(), GitError> {
    let repos_dir = root.join(REPOS);
    make_dir(&repos_dir)?;
    for repo in repos {
        make_dir(&repos_dir.join(repo.as_str()))?;
    }
    for part in PARTS {
        make_dir(&root.join(part))?;
    }
    Ok(())
}

/// Create one directory with mode 0755 exactly, whatever the umask; an existing entry is refused.
fn make_dir(path: &Path) -> Result<(), GitError> {
    DirBuilder::new()
        .mode(DIR_MODE)
        .create(path)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists {
                GitError::Exists(path.to_owned())
            } else {
                GitError::Io {
                    context: format!("cannot create {}", path.display()),
                    source: error,
                }
            }
        })?;
    std::fs::set_permissions(path, Permissions::from_mode(DIR_MODE))
        .map_err(io(format!("cannot set the mode of {}", path.display())))
}
