//! A scripted [`PinHost`] for tests: branch heads and files set by the test, and answers that
//! fail every read with a rate limit, or as inaccessible, until the test clears them, or fail
//! the reads of one file. A missing
//! document is a file the test never put, or removed, and a listing gives the files and the
//! entries of other kinds the test put.
//!
//! It is a [`ProjectProbeHost`] too: the held Apps, the installations per App and repository,
//! the repository facts, the issues-readable answers, the issue types per owner and the labels
//! per repository are set by the test, and so are failures per probe read and repository. Every
//! probe read is logged as a [`ProbeCall`] with its credential.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use std::collections::BTreeMap;

use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{InstallationId, RevId};
use mintswarm_domain::project::AppRole;
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};
use mintswarm_github::{IssuesReadable, RepoInstallation};

use crate::pins::{HostedRepo, PinHost};
use crate::probe::{Credential, ProbeRead, ProjectProbeHost, RepositoryFacts};

/// One probe read the fake answered, failed ones included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProbeCall {
    /// The read.
    pub read: ProbeRead,
    /// The repository read, as the probe named it.
    pub repository: String,
    /// The App the read went as.
    pub app: AppRole,
    /// The credential it went with; `None` for an installation read, made with the App's JWT.
    pub credential: Option<Credential>,
}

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
    /// The roles of the Apps whose keys are held, in order.
    held_apps: Vec<AppRole>,
    /// The installations by App and repository, folded.
    installations: HashMap<(AppRole, String), RepoInstallation>,
    /// The repository facts by repository, folded.
    facts: HashMap<String, RepositoryFacts>,
    /// The issues-readable answers by repository, folded.
    issues_readable: HashMap<String, IssuesReadable>,
    /// The issue types by owner, folded.
    issue_types: HashMap<String, Vec<String>>,
    /// The labels by repository, folded.
    labels: HashMap<String, Vec<String>>,
    /// The error a probe read of one repository answers with, by read and repository, folded.
    probe_failures: HashMap<(ProbeRead, String), RepoReadError>,
    /// The probe reads answered, in order.
    probe_calls: Vec<ProbeCall>,
}

/// A [`PinHost`] whose heads, files and failures the test sets. A head that is not set reads
/// as [`RepoReadError::Inaccessible`], as a missing branch does on a real host; a file that is
/// not set reads as absent. A listing of a commit that is no head and holds no entry is
/// [`RepoReadError::Inaccessible`] too. Repositories compare in ASCII lower case.
///
/// As a [`ProjectProbeHost`], an installation that is not set reads as none, as a 404 does on a
/// real host, and the facts, the issues-readable answer, the issue types and the labels of a
/// repository that are not set read as [`RepoReadError::Inaccessible`]. A credentialed head read
/// answers from the heads [`FakeHost::set_head`] sets.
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

    /// Removes the head of `branch` of `repository`, so it reads as a missing branch does.
    pub fn remove_head(&self, repository: &str, branch: &str) {
        self.state()
            .heads
            .remove(&(repository.to_ascii_lowercase(), branch.to_owned()));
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

    /// Holds the keys of the Apps of `apps`, tried in that order.
    pub fn set_held_apps(&self, apps: &[AppRole]) {
        self.state().held_apps = apps.to_vec();
    }

    /// Installs the App of role `app` on `repository` as installation `id`, granted
    /// `permissions`, each a name and its level.
    pub fn set_installation(
        &self,
        app: AppRole,
        repository: &str,
        id: i64,
        permissions: &[(&str, &str)],
    ) {
        let permissions: BTreeMap<String, String> = permissions
            .iter()
            .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
            .collect();
        self.state().installations.insert(
            (app, repository.to_ascii_lowercase()),
            RepoInstallation {
                id: InstallationId(id),
                permissions,
            },
        );
    }

    /// Removes the installation of the App of role `app` on `repository`, so it reads as none.
    pub fn remove_installation(&self, app: AppRole, repository: &str) {
        self.state()
            .installations
            .remove(&(app, repository.to_ascii_lowercase()));
    }

    /// Sets whether `repository` has issues enabled.
    pub fn set_has_issues(&self, repository: &str, has_issues: bool) {
        self.state().facts.insert(
            repository.to_ascii_lowercase(),
            RepositoryFacts { has_issues },
        );
    }

    /// Sets whether the issues of `repository` can be listed.
    pub fn set_issues_readable(&self, repository: &str, readable: IssuesReadable) {
        self.state()
            .issues_readable
            .insert(repository.to_ascii_lowercase(), readable);
    }

    /// Sets the issue types of the account `owner`.
    pub fn set_issue_types(&self, owner: &str, names: &[&str]) {
        self.state().issue_types.insert(
            owner.to_ascii_lowercase(),
            names.iter().map(|name| (*name).to_owned()).collect(),
        );
    }

    /// Sets the labels of `repository`.
    pub fn set_labels(&self, repository: &str, names: &[&str]) {
        self.state().labels.insert(
            repository.to_ascii_lowercase(),
            names.iter().map(|name| (*name).to_owned()).collect(),
        );
    }

    /// Fails every probe read `read` of `repository` with `error`; for [`ProbeRead::IssueTypes`],
    /// the read through `repository` of its owner's types.
    pub fn fail_probe_read(&self, read: ProbeRead, repository: &str, error: RepoReadError) {
        self.state()
            .probe_failures
            .insert((read, repository.to_ascii_lowercase()), error);
    }

    /// The probe reads answered so far, in order, failed ones included.
    pub fn probe_calls(&self) -> Vec<ProbeCall> {
        self.state().probe_calls.clone()
    }
}

impl State {
    /// Logs the probe read `read` of `repo` as `app` with `credential`, and gives the error it
    /// answers with, when one is set.
    fn probe_call(
        &mut self,
        read: ProbeRead,
        repo: &HostedRepo,
        app: AppRole,
        credential: Option<&Credential>,
    ) -> Result<(), RepoReadError> {
        self.calls += 1;
        self.probe_calls.push(ProbeCall {
            read,
            repository: repo.repository.clone(),
            app,
            credential: credential.cloned(),
        });
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        let key = (read, repo.repository.to_ascii_lowercase());
        match self.probe_failures.get(&key) {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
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

impl ProjectProbeHost for FakeHost {
    fn held_apps(&self) -> Vec<AppRole> {
        self.state().held_apps.clone()
    }

    async fn installation(
        &self,
        app: AppRole,
        repo: &HostedRepo,
    ) -> Result<Option<RepoInstallation>, RepoReadError> {
        let mut state = self.state();
        state.probe_call(ProbeRead::Installation, repo, app, None)?;
        let key = (app, repo.repository.to_ascii_lowercase());
        Ok(state.installations.get(&key).cloned())
    }

    async fn branch_head_with(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
        credential: &Credential,
    ) -> Result<RevId, RepoReadError> {
        let mut state = self.state();
        state.probe_call(
            ProbeRead::BranchHead,
            repo,
            credential.app,
            Some(credential),
        )?;
        state
            .heads
            .get(&(repo.repository.to_ascii_lowercase(), branch.0.clone()))
            .cloned()
            .ok_or(RepoReadError::Inaccessible)
    }

    async fn repository_facts(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<RepositoryFacts, RepoReadError> {
        let mut state = self.state();
        state.probe_call(
            ProbeRead::RepositoryFacts,
            repo,
            credential.app,
            Some(credential),
        )?;
        state
            .facts
            .get(&repo.repository.to_ascii_lowercase())
            .copied()
            .ok_or(RepoReadError::Inaccessible)
    }

    async fn issues_readable(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<IssuesReadable, RepoReadError> {
        let mut state = self.state();
        state.probe_call(
            ProbeRead::IssuesReadable,
            repo,
            credential.app,
            Some(credential),
        )?;
        state
            .issues_readable
            .get(&repo.repository.to_ascii_lowercase())
            .copied()
            .ok_or(RepoReadError::Inaccessible)
    }

    async fn issue_types(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        let mut state = self.state();
        state.probe_call(
            ProbeRead::IssueTypes,
            repo,
            credential.app,
            Some(credential),
        )?;
        let owner = repo
            .repository
            .split_once('/')
            .map_or(repo.repository.as_str(), |(owner, _)| owner)
            .to_ascii_lowercase();
        state
            .issue_types
            .get(&owner)
            .cloned()
            .ok_or(RepoReadError::Inaccessible)
    }

    async fn labels(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        let mut state = self.state();
        state.probe_call(ProbeRead::Labels, repo, credential.app, Some(credential))?;
        state
            .labels
            .get(&repo.repository.to_ascii_lowercase())
            .cloned()
            .ok_or(RepoReadError::Inaccessible)
    }
}
