//! The project probe (designs #892 §9 and §10, #900 §10 and §10.1): the check of one project's
//! record and locations through the hosting reads, before work starts.
//!
//! [`probe_project`] runs every check in one run and never stops at a failure. Its phases run in
//! order, each recording its outcomes and going on:
//!
//! - **Coverage.** Every repository the record names, its code repositories, its trackers and
//!   both locations, is covered by its installation, read with the App key its role names, or
//!   with each key serve holds for an installation with no role. A source tracker that names no
//!   installation is read with its target's credential. Coverage gives each covered repository
//!   the [`Credential`] its other reads are made with.
//! - **Locations.** Each location's repository is read, then its ref, with the location's
//!   credential: a missing ref fails with the offer to create the orphan branch. Which branch
//!   holds the settings is never judged.
//! - **Documents.** Each repository file and each tracker mapping gets a presence read of its
//!   own, then one full load of the documents at the heads found; each document that does not
//!   load gives one entry. On a load that passes, every code repository's repository settings
//!   document is checked, and each App role an action names that resolves to nothing is a
//!   warning.
//! - **Trackers.** Each tracker is checked for both roles, `tracking` and `source`, into its
//!   [`ServesReport`]; a tracker that misses a capability of its record role is refused.
//!
//! A per-run memo makes each installation read once per App and repository, each repository's
//! facts and labels read once per repository, and each issue-type read once per owner.
//!
//! The hold ([`ProbeVerdicts`], [`ProbeReruns`] and [`probe_loop`]) keeps each project's latest
//! verdict, which keeps a failing or unprobed project from admission and work, and reruns the
//! probe on a location push, an installation event, or after a run that failed only on
//! transient reads.
//!
//! [`ProjectProbeHost`] is the probe's host: the pin host's reads, which the documents are read
//! through as the plane's pins read them, and the reads that take a [`Credential`].
//! [`github::GitHubProbeHost`] is the GitHub host; `crate::testing::host` has a fake one.

mod coverage;
mod documents;
pub mod github;
mod hold;
mod report;
mod trackers;

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{InstallationId, RevId};
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{IssuesReadable, RepoInstallation};

pub use hold::{ProbeReruns, ProbeRun, ProbeVerdict, ProbeVerdicts, probe_loop};
pub use report::{
    Missing, MissingCapability, NotRun, NotRunReason, OrphanBranchOffer, ProbeCheck, ProbeFailure,
    ProbeRead, ProbeReport, ProbeWarning, ServesReport,
};

use crate::pins::{HostedRepo, PinHost};

/// What a probe read is made with: the App, the installation its token is minted from, and the
/// repository the token is minted for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Credential {
    /// The App's role.
    pub app: AppRole,
    /// The installation.
    pub installation: InstallationId,
    /// The repository the token is minted for.
    pub repository: HostedRepo,
}

/// The facts of a repository the probe reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepositoryFacts {
    /// Whether its issues are enabled.
    pub has_issues: bool,
}

/// The project probe's host: the pin host's reads, and the reads each made with a
/// [`Credential`], or as one App for the installation read.
pub trait ProjectProbeHost: PinHost {
    /// The roles of the Apps whose keys serve holds, in the order they are tried.
    fn held_apps(&self) -> Vec<AppRole>;

    /// The installation of the App of role `app` on `repo`, read with its JWT: `None` when it
    /// has none there.
    fn installation(
        &self,
        app: AppRole,
        repo: &HostedRepo,
    ) -> impl Future<Output = Result<Option<RepoInstallation>, RepoReadError>> + Send;

    /// The commit at the head of `branch` of `repo`, read with `credential`.
    /// [`RepoReadError::Inaccessible`] stands for a branch the host does not show, which the
    /// probe reports as a missing ref; a credential that cannot be had is never that error.
    fn branch_head_with(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
        credential: &Credential,
    ) -> impl Future<Output = Result<RevId, RepoReadError>> + Send;

    /// The facts of `repo`, read with `credential`.
    fn repository_facts(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> impl Future<Output = Result<RepositoryFacts, RepoReadError>> + Send;

    /// Whether the issues of `repo` can be listed with `credential`.
    fn issues_readable(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> impl Future<Output = Result<IssuesReadable, RepoReadError>> + Send;

    /// The names of the issue types of the owner of `repo`, read with `credential`.
    fn issue_types(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> impl Future<Output = Result<Vec<String>, RepoReadError>> + Send;

    /// The names of the labels of `repo`, read with `credential`.
    fn labels(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> impl Future<Output = Result<Vec<String>, RepoReadError>> + Send;
}

/// The reads of one probe run, each made once: the installation reads per App and repository,
/// the facts and the labels per repository, and the issue types per owner. Repositories and
/// owners compare in ASCII lower case. It keeps the longest wait any rate-limited read asked
/// for.
struct Reads<'a, H> {
    host: &'a H,
    retry_after: Option<Duration>,
    installations: HashMap<(AppRole, String), Result<Option<RepoInstallation>, RepoReadError>>,
    facts: HashMap<String, Result<RepositoryFacts, RepoReadError>>,
    labels: HashMap<String, Result<Vec<String>, RepoReadError>>,
    issue_types: HashMap<String, Result<Vec<String>, RepoReadError>>,
}

impl<'a, H: ProjectProbeHost> Reads<'a, H> {
    fn new(host: &'a H) -> Self {
        Self {
            host,
            retry_after: None,
            installations: HashMap::new(),
            facts: HashMap::new(),
            labels: HashMap::new(),
            issue_types: HashMap::new(),
        }
    }

    /// Keeps the wait `read` asked for, when it is a rate limit asking for a longer one.
    fn note<T>(&mut self, read: &Result<T, RepoReadError>) {
        if let Err(error) = read {
            self.retry_after = self.retry_after.max(error.retry_after());
        }
    }

    async fn branch_head_with(
        &mut self,
        repo: &HostedRepo,
        branch: &BranchName,
        credential: &Credential,
    ) -> Result<RevId, RepoReadError> {
        let read = self.host.branch_head_with(repo, branch, credential).await;
        self.note(&read);
        read
    }

    async fn issues_readable(
        &mut self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<IssuesReadable, RepoReadError> {
        let read = self.host.issues_readable(repo, credential).await;
        self.note(&read);
        read
    }

    async fn installation(
        &mut self,
        app: AppRole,
        repo: &HostedRepo,
    ) -> Result<Option<RepoInstallation>, RepoReadError> {
        let key = (app, repo.repository.to_ascii_lowercase());
        if let Some(kept) = self.installations.get(&key) {
            return kept.clone();
        }
        let read = self.host.installation(app, repo).await;
        self.note(&read);
        self.installations.insert(key, read.clone());
        read
    }

    async fn repository_facts(
        &mut self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<RepositoryFacts, RepoReadError> {
        let key = repo.repository.to_ascii_lowercase();
        if let Some(kept) = self.facts.get(&key) {
            return kept.clone();
        }
        let read = self.host.repository_facts(repo, credential).await;
        self.note(&read);
        self.facts.insert(key, read.clone());
        read
    }

    async fn labels(
        &mut self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        let key = repo.repository.to_ascii_lowercase();
        if let Some(kept) = self.labels.get(&key) {
            return kept.clone();
        }
        let read = self.host.labels(repo, credential).await;
        self.note(&read);
        self.labels.insert(key, read.clone());
        read
    }

    async fn issue_types(
        &mut self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        let key = owner_of(&repo.repository).to_ascii_lowercase();
        if let Some(kept) = self.issue_types.get(&key) {
            return kept.clone();
        }
        let read = self.host.issue_types(repo, credential).await;
        self.note(&read);
        self.issue_types.insert(key, read.clone());
        read
    }
}

/// The owner part of a locator `owner/name`, the whole locator when it has no `/`.
fn owner_of(repository: &str) -> &str {
    repository
        .split_once('/')
        .map_or(repository, |(owner, _)| owner)
}

/// Probes `record` through `host`: every check in one run, in the phases the module describes,
/// keeping in the report the longest wait any rate-limited read asked for. `apps` are the plane's slug-to-role pairs, which the full load maps the App slugs of a
/// settings split from `config.yaml` through.
pub async fn probe_project<H: ProjectProbeHost>(
    record: &ProjectRecord,
    host: &H,
    apps: &[(String, AppRole)],
) -> ProbeReport {
    let mut reads = Reads::new(host);
    let mut report = ProbeReport::default();
    let coverage = coverage::coverage(record, &mut reads, &mut report.failures).await;
    let heads = documents::location_refs(record, &mut reads, &coverage, &mut report).await;
    let documents = documents::documents(record, host, &heads, apps, &mut report).await;
    trackers::trackers(record, &mut reads, &coverage, &documents, &mut report).await;
    report.note_wait(reads.retry_after);
    report
}
