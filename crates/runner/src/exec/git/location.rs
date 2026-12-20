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
use mintswarm_domain::vcs::{Entry, EntryKind, Listing, RepoPath, Vcs};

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
        path: &RepoPath,
    ) -> Result<Listing, RepoReadError> {
        if !self.serves(location) {
            return Err(RepoReadError::OutOfRepository);
        }
        let entries = self
            .store
            .list_tree(commit)
            .map_err(|error| RepoReadError::Transport(error.to_string()))?;
        let entries = entries.into_iter().map(|entry| Entry {
            path: entry.path,
            kind: EntryKind::from_git_mode(entry.mode),
        });
        Ok(Listing::of_entries(path, entries))
    }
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
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send {
        ready(self.list_now(location, commit, path))
    }
}
