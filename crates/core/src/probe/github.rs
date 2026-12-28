//! [`GitHubProbeHost`]: the [`ProjectProbeHost`] on GitHub.
//!
//! It wraps a [`GitHubPinHost`], whose reads the documents go through as the plane's pins read
//! them, and the token client of each App whose key serve holds, by its role.
//!
//! - **The installation read** is `GET /repos/{owner}/{repo}/installation` with the App's JWT
//!   ([`TokenClient::installation_permissions`]): a 404 is no installation, a rate limit that ran
//!   out is [`RepoReadError::RateLimited`], and any other error is classed as the trust reads
//!   class a token error.
//! - **Every credentialed read** mints a token from the credential's App for its installation
//!   and repository ([`TokenClient::token_for_installation`]) and reads through the pin host's
//!   kept client of the repository read: the head with [`GitHubRepoReads::permissions`], the
//!   repository's facts with [`FACTS_PERMISSIONS`], `metadata: read` alone, so a location
//!   repository needs no issues permission, the issue types with
//!   [`GitHubReads::issue_type_permissions`], and the issues and labels with
//!   [`GitHubReads::project_permissions`]. A read error is classed as the repository reads class
//!   theirs. A token that cannot be minted is never [`RepoReadError::Inaccessible`], which a head
//!   read gives for a missing branch: a rate limit stays one, another transient failure is
//!   [`RepoReadError::Transport`], and any other failure [`RepoReadError::Unexpected`].

use std::sync::Arc;

use mintswarm_domain::hosting::{Host, RepoReadError, RepoReads};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::project::AppRole;
use mintswarm_domain::retry::{Exhausted, Failure};
use mintswarm_domain::vcs::{BranchName, Listing, RepoPath};
use mintswarm_github::{
    GitHubReads, GitHubRepoReads, IssuesReadable, Permissions, ReadError, RepoInstallation, Token,
    TokenClient, TokenError,
};

use super::{Credential, ProjectProbeHost, RepositoryFacts};
use crate::pins::github::GitHubPinHost;
use crate::pins::{HostedRepo, PinHost};
use crate::tracker::github::InstallationTokens;
use crate::watch::token_read_error;

/// The project probe host on GitHub: the pin host's reads, and the reads made as each App whose
/// token client it holds.
#[derive(Debug)]
pub struct GitHubProbeHost<T> {
    pins: GitHubPinHost<T>,
    apps: Vec<(AppRole, Arc<TokenClient>)>,
}

impl<T: InstallationTokens> GitHubProbeHost<T> {
    /// The host reading documents through `pins`, and as the Apps of `apps`, each by its role,
    /// tried in that order.
    pub fn new(pins: GitHubPinHost<T>, apps: Vec<(AppRole, Arc<TokenClient>)>) -> Self {
        Self { pins, apps }
    }

    /// The token client of the App of role `app`.
    fn app(&self, app: AppRole) -> Result<&TokenClient, RepoReadError> {
        self.apps
            .iter()
            .find(|(role, _)| *role == app)
            .map(|(_, client)| client.as_ref())
            .ok_or(RepoReadError::Inaccessible)
    }

    /// The pin host's kept reads of `repo`, and a token from `credential` with `permissions`.
    async fn reads(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
        permissions: &Permissions,
    ) -> Result<(Arc<GitHubReads>, Token), RepoReadError> {
        match repo.host {
            Host::Github => {}
        }
        let (owner, name) = split(&repo.repository);
        let reads = self.pins.client(&repo.repository, owner, name)?;
        let (minted_owner, minted_name) = split(&credential.repository.repository);
        let token = self
            .app(credential.app)?
            .token_for_installation(
                &credential.installation,
                minted_owner,
                minted_name,
                permissions,
            )
            .await
            .map_err(|error| credential_mint_error(&error))?;
        Ok((reads, token))
    }
}

/// The permissions a token for a repository's facts asks for: `GET /repos/{owner}/{repo}`
/// needs `metadata: read` alone.
pub const FACTS_PERMISSIONS: [&str; 1] = ["metadata"];

/// The owner and the name of a locator `owner/name`.
fn split(repository: &str) -> (&str, &str) {
    repository.split_once('/').unwrap_or((repository, ""))
}

/// A token error, classed: a rate limit that ran out is [`RepoReadError::RateLimited`] with the
/// host's wait, and any other error as [`token_read_error`] classes it.
fn mint_error(error: &TokenError) -> RepoReadError {
    match error {
        TokenError::Exhausted(Exhausted {
            last: Failure::RateLimited { wait },
            ..
        }) => RepoReadError::RateLimited { retry_after: *wait },
        _ => token_read_error(error),
    }
}

/// A credentialed read's token error, classed apart from a missing branch: as [`mint_error`]
/// classes it, but [`RepoReadError::Unexpected`] in place of [`RepoReadError::Inaccessible`].
fn credential_mint_error(error: &TokenError) -> RepoReadError {
    match mint_error(error) {
        RepoReadError::Inaccessible => RepoReadError::Unexpected,
        other => other,
    }
}

/// A read error, classed as the repository reads class theirs: a rate limit that ran out is
/// [`RepoReadError::RateLimited`], any other exhausted retry and a transport error
/// [`RepoReadError::Transport`], a 404, 401 or 403 [`RepoReadError::Inaccessible`], and the rest
/// [`RepoReadError::Unexpected`].
fn read_error(error: ReadError) -> RepoReadError {
    match error {
        ReadError::Exhausted(Exhausted {
            last: Failure::RateLimited { wait },
            ..
        }) => RepoReadError::RateLimited { retry_after: wait },
        // Our own text, with the attempt count and the last failure's class.
        ReadError::Exhausted(exhausted) => RepoReadError::Transport(exhausted.to_string()),
        ReadError::Transport(detail) => RepoReadError::Transport(detail),
        ReadError::NotFound { .. }
        | ReadError::Status {
            status: 401 | 403, ..
        } => RepoReadError::Inaccessible,
        ReadError::Status { .. }
        | ReadError::Unexpected { .. }
        | ReadError::TooManyPages { .. }
        | ReadError::GraphQl { .. }
        | ReadError::CommaInLabel { .. } => RepoReadError::Unexpected,
    }
}

impl<T: InstallationTokens> PinHost for GitHubProbeHost<T> {
    async fn branch_head(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
    ) -> Result<RevId, RepoReadError> {
        self.pins.branch_head(repo, branch).await
    }

    async fn read_file(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        self.pins.read_file(repo, rev, path).await
    }

    async fn list_files(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        dir: &str,
    ) -> Result<Listing, RepoReadError> {
        self.pins.list_files(repo, rev, dir).await
    }
}

impl<T: InstallationTokens> ProjectProbeHost for GitHubProbeHost<T> {
    fn held_apps(&self) -> Vec<AppRole> {
        self.apps.iter().map(|(role, _)| *role).collect()
    }

    async fn installation(
        &self,
        app: AppRole,
        repo: &HostedRepo,
    ) -> Result<Option<RepoInstallation>, RepoReadError> {
        match repo.host {
            Host::Github => {}
        }
        let (owner, name) = split(&repo.repository);
        match self.app(app)?.installation_permissions(owner, name).await {
            Ok(installation) => Ok(Some(installation)),
            Err(TokenError::Status { status, .. }) if status.as_u16() == 404 => Ok(None),
            Err(error) => Err(mint_error(&error)),
        }
    }

    async fn branch_head_with(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
        credential: &Credential,
    ) -> Result<RevId, RepoReadError> {
        let (reads, token) = self
            .reads(repo, credential, &GitHubRepoReads::permissions())
            .await?;
        reads.repo_reads(&token).branch_head(branch).await
    }

    async fn repository_facts(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<RepositoryFacts, RepoReadError> {
        let (reads, token) = self
            .reads(repo, credential, &Permissions::read(FACTS_PERMISSIONS))
            .await?;
        let has_issues = reads.read_has_issues(&token).await.map_err(read_error)?;
        Ok(RepositoryFacts { has_issues })
    }

    async fn issues_readable(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<IssuesReadable, RepoReadError> {
        let (reads, token) = self
            .reads(repo, credential, &GitHubReads::project_permissions())
            .await?;
        reads.read_issues_readable(&token).await.map_err(read_error)
    }

    async fn issue_types(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        let (reads, token) = self
            .reads(repo, credential, &GitHubReads::issue_type_permissions())
            .await?;
        reads.read_issue_types(&token).await.map_err(read_error)
    }

    async fn labels(
        &self,
        repo: &HostedRepo,
        credential: &Credential,
    ) -> Result<Vec<String>, RepoReadError> {
        let (reads, token) = self
            .reads(repo, credential, &GitHubReads::project_permissions())
            .await?;
        reads.read_labels(&token).await.map_err(read_error)
    }
}
