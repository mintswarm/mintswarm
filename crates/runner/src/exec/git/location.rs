//! The runner's [`LocationReader`] over git stores: it reads a location's files at a commit
//! with [`Vcs::read_blob`] and lists them with [`Vcs::list_tree`]. It has two modes.
//!
//! - [`GitLocationReader::new`] reads the in-tree locations of one code repository from its
//!   store or checkout, as the tools do. A location is in the tree of the repository the reader
//!   serves when its host and locator are that repository's, the locator compared in ASCII lower
//!   case, and its ref is the repository's work branch. Any other location, in another
//!   repository or on another ref of this one, is refused with [`RepoReadError::OutOfRepository`]
//!   before the store is asked: a read or a listing of the store's tree for it would give the
//!   wrong files.
//! - [`GitLocationReader::through_stores`] reads any location, in tree or not, through the
//!   store of its repository in the runner's [`RepoStores`], at the location's own commit. A
//!   location whose store clashes with a code repository's, or whose remote does not name a
//!   repository on the git host, is [`RepoReadError::Transport`] with a text naming why, and a
//!   location no answer names is [`RepoReadError::OutOfRepository`].

use std::future::{Future, ready};

use mintswarm_config::LocationReader;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::{CodeRepository, Location};
use mintswarm_domain::vcs::{Entry, EntryKind, Listing, RepoPath, Vcs};

use super::{GitStore, RepoStoreError, RepoStores};

/// Where a reader finds a location's store.
enum Source<'a> {
    /// One code repository's store, for its in-tree locations only.
    Checkout {
        store: &'a GitStore,
        repository: &'a CodeRepository,
    },
    /// The runner's stores, for any location of the answer.
    Stores(&'a RepoStores),
}

/// Reads locations from git stores; see the module.
pub struct GitLocationReader<'a> {
    source: Source<'a>,
}

impl<'a> GitLocationReader<'a> {
    /// A reader of `repository`'s in-tree locations from `store`, which holds its commits.
    pub fn new(store: &'a GitStore, repository: &'a CodeRepository) -> Self {
        GitLocationReader {
            source: Source::Checkout { store, repository },
        }
    }

    /// A reader of any location through the store of its repository in `stores`.
    pub fn through_stores(stores: &'a RepoStores) -> Self {
        GitLocationReader {
            source: Source::Stores(stores),
        }
    }

    /// The store that holds `location`, or why there is none.
    fn store(&self, location: &Location) -> Result<&'a GitStore, RepoReadError> {
        match self.source {
            Source::Checkout { store, repository } => {
                let serves = location.host == repository.host
                    && location
                        .repository
                        .eq_ignore_ascii_case(&repository.repository)
                    && location.git_ref == repository.setup.work_branch;
                if serves {
                    Ok(store)
                } else {
                    Err(RepoReadError::OutOfRepository)
                }
            }
            Source::Stores(stores) => stores.store_for(location).map_err(|error| match error {
                RepoStoreError::NoLocation(_) => RepoReadError::OutOfRepository,
                other => RepoReadError::Transport(other.to_string()),
            }),
        }
    }

    fn read_now(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        self.store(location)?
            .read_blob(commit, path)
            .map_err(|error| RepoReadError::Transport(error.to_string()))
    }

    fn list_now(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Listing, RepoReadError> {
        let entries = self
            .store(location)?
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
