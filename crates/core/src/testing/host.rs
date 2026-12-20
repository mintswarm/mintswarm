//! A scripted [`PinHost`] for tests: branch heads and files set by the test, and answers that
//! fail every read with a rate limit, or as inaccessible, until the test clears them, or fail
//! the reads of one file. A missing
//! document is a file the test never put, or removed, and a listing gives the files and the
//! entries of other kinds the test put.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};

use crate::pins::{HostedRepo, PinHost};

/// What the fake holds.
#[derive(Debug, Default)]
struct State {
    /// Heads by repository, folded to ASCII lower case, and branch.
    heads: HashMap<(String, String), RevId>,
    /// Files by repository, folded, commit and path.
    files: HashMap<(String, String, Vec<u8>), Vec<u8>>,
    /// The kinds of the entries that are no regular files, by repository, folded, commit and path.
    entries: HashMap<(String, String, Vec<u8>), EntryKind>,
    /// The error every read answers with, when set.
    failure: Option<RepoReadError>,
    /// The error reads of one file answer with, by repository, folded, commit and path.
    file_failures: HashMap<(String, String, Vec<u8>), RepoReadError>,
    /// The reads answered, failed ones included.
    calls: usize,
}

/// A [`PinHost`] whose heads, files and failures the test sets. A head that is not set reads
/// as [`RepoReadError::Inaccessible`], as a missing branch does on a real host; a file that is
/// not set reads as absent. A listing of a commit that is no head and holds no entry is
/// [`RepoReadError::Inaccessible`] too. Repositories compare in ASCII lower case.
#[derive(Debug, Default)]
pub struct FakeHost {
    state: Mutex<State>,
}

impl FakeHost {
    /// A host with no heads, no files and no failure.
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets the head of `branch` of `repository` (`owner/name`) to `commit`.
    pub fn set_head(&self, repository: &str, branch: &str, commit: &str) {
        self.state().heads.insert(
            (repository.to_ascii_lowercase(), branch.to_owned()),
            RevId(commit.to_owned()),
        );
    }

    /// Puts `text` at `path` in `commit` of `repository`.
    pub fn put_file(&self, repository: &str, commit: &str, path: &str, text: &str) {
        self.state().files.insert(
            (
                repository.to_ascii_lowercase(),
                commit.to_owned(),
                path.as_bytes().to_vec(),
            ),
            text.as_bytes().to_vec(),
        );
    }

    /// Removes the file at `path` in `commit` of `repository`, so it reads as absent.
    pub fn remove_file(&self, repository: &str, commit: &str, path: &str) {
        self.state().files.remove(&(
            repository.to_ascii_lowercase(),
            commit.to_owned(),
            path.as_bytes().to_vec(),
        ));
    }

    /// Puts an entry of `kind`, such as a symbolic link or a submodule, at `path` in `commit` of
    /// `repository`, as a listing gives it. A read of the path still gives the file put there, as
    /// a host gives the target's bytes for a link it resolves, or nothing.
    pub fn put_entry(&self, repository: &str, commit: &str, path: &str, kind: EntryKind) {
        self.state().entries.insert(
            (
                repository.to_ascii_lowercase(),
                commit.to_owned(),
                path.as_bytes().to_vec(),
            ),
            kind,
        );
    }

    /// Fails every read with a rate limit that asks for `retry_after`, until cleared.
    pub fn rate_limit(&self, retry_after: Option<Duration>) {
        self.state().failure = Some(RepoReadError::RateLimited { retry_after });
    }

    /// Fails every read as inaccessible, until cleared.
    pub fn inaccessible(&self) {
        self.state().failure = Some(RepoReadError::Inaccessible);
    }

    /// Fails every read with `error`, until cleared.
    pub fn fail_with(&self, error: RepoReadError) {
        self.state().failure = Some(error);
    }

    /// Fails every read of the file at `path` in `commit` of `repository` with `error`. The
    /// file stays listed when it was put.
    pub fn fail_file(&self, repository: &str, commit: &str, path: &str, error: RepoReadError) {
        self.state().file_failures.insert(
            (
                repository.to_ascii_lowercase(),
                commit.to_owned(),
                path.as_bytes().to_vec(),
            ),
            error,
        );
    }

    /// Answers reads again.
    pub fn clear_failure(&self) {
        self.state().failure = None;
    }

    /// The reads answered so far, failed ones included.
    pub fn calls(&self) -> usize {
        self.state().calls
    }
}

impl PinHost for FakeHost {
    async fn branch_head(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
    ) -> Result<RevId, RepoReadError> {
        let mut state = self.state();
        state.calls += 1;
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        state
            .heads
            .get(&(repo.repository.to_ascii_lowercase(), branch.0.clone()))
            .cloned()
            .ok_or(RepoReadError::Inaccessible)
    }

    async fn read_file(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        let mut state = self.state();
        state.calls += 1;
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        let key = (
            repo.repository.to_ascii_lowercase(),
            rev.0.clone(),
            path.0.clone(),
        );
        if let Some(error) = state.file_failures.get(&key) {
            return Err(error.clone());
        }
        Ok(state.files.get(&key).cloned())
    }

    async fn list_files(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        dir: &str,
    ) -> Result<Listing, RepoReadError> {
        let mut state = self.state();
        state.calls += 1;
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        let repository = repo.repository.to_ascii_lowercase();
        let served = |held: &str, commit: &str| *held == *repository && *commit == *rev.0;
        let files = state.files.keys();
        let files = files.filter(|key| !state.entries.contains_key(*key));
        let entries: Vec<Entry> = files
            .map(|key| (key, EntryKind::File))
            .chain(state.entries.iter().map(|(key, kind)| (key, *kind)))
            .filter(|((held, commit, _), _)| served(held, commit))
            .map(|((_, _, path), kind)| Entry {
                path: RepoPath(path.clone()),
                kind,
            })
            .collect();
        let mut heads = state.heads.iter();
        if entries.is_empty() && !heads.any(|((held, _), head)| served(held, &head.0)) {
            return Err(RepoReadError::Inaccessible);
        }
        let dir = RepoPath(dir.as_bytes().to_vec());
        Ok(Listing::of_entries(&dir, entries))
    }
}
