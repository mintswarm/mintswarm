//! The runner's [`LocationReader`] over the git store: it reads a location's files at a commit
//! with [`Vcs::read_blob`] and lists them with [`Vcs::list_tree`], for the in-tree locations of one
//! code repository only.
//!
//! A location is in the tree of the repository the reader serves when its host and locator are
//! that repository's, the locator compared in ASCII lower case, and its ref is the repository's
//! work branch. Any other location, in another repository or on another ref of this one, is
//! refused with [`RepoReadError::OutOfRepository`] before the store is asked: a read or a listing
//! of the store's tree for it would give the wrong files.

use std::future::{Future, ready};

use mintswarm_config::LocationReader;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{CodeRepository, Location};
use mintswarm_domain::vcs::{RepoPath, Vcs};

use super::GitStore;

/// Reads the in-tree locations of one code repository from its git store.
pub struct GitLocationReader<'a> {
    store: &'a GitStore,
    repository: &'a CodeRepository,
}

impl<'a> GitLocationReader<'a> {
    /// A reader of `repository`'s in-tree locations from `store`, which holds its commits.
    pub fn new(store: &'a GitStore, repository: &'a CodeRepository) -> Self {
        GitLocationReader { store, repository }
    }

    /// Whether `location` is in the tree of the repository this reader serves.
    fn serves(&self, location: &Location) -> bool {
        location.host == self.repository.host
            && location
                .repository
                .eq_ignore_ascii_case(&self.repository.repository)
            && location.git_ref == self.repository.setup.work_branch
    }

    fn read_now(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !self.serves(location) {
            return Err(RepoReadError::OutOfRepository);
        }
        self.store
            .read_blob(commit, path)
            .map_err(|error| RepoReadError::Transport(error.to_string()))
    }

    fn list_now(
        &self,
        location: &Location,
        commit: &RevId,
        dir: &RepoPath,
    ) -> Result<Vec<RepoPath>, RepoReadError> {
        if !self.serves(location) {
            return Err(RepoReadError::OutOfRepository);
        }
        let entries = self
            .store
            .list_tree(commit)
            .map_err(|error| RepoReadError::Transport(error.to_string()))?;
        let mut paths: Vec<RepoPath> = entries
            .into_iter()
            .filter(|entry| is_regular(entry.mode) && entry.path.is_inside(dir))
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        Ok(paths)
    }
}

/// Whether the git file mode `mode` is a regular file's, so no symbolic link's or submodule's.
fn is_regular(mode: u32) -> bool {
    mode & 0o170_000 == 0o100_000
}

impl LocationReader for GitLocationReader<'_> {
    fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        ready(self.read_now(location, commit, path))
    }

    fn list(
        &self,
        location: &Location,
        commit: &RevId,
        dir: &RepoPath,
    ) -> impl Future<Output = Result<Vec<RepoPath>, RepoReadError>> + Send {
        ready(self.list_now(location, commit, dir))
    }
}
