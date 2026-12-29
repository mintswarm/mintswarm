//! [`GitHubPinHost`]: the [`PinHost`] on GitHub, reading as the App whose installation tokens it
//! mints; the keeper's is the host a [`LocationTrustSource`](crate::watch::LocationTrustSource)
//! reads through.
//!
//! It keeps one [`GitHubReads`] per repository, built at its first read with no issue types and no
//! trusted authors, so a rate limit's pause holds for every later read of the repository. For each
//! read it mints a token for that repository with [`GitHubRepoReads::permissions`] and reads
//! through [`GitHubReads::repo_reads`]. The token client resolves the installation from the
//! repository and reuses its tokens. Each kept client caches at most [`CACHED_REPLIES`] replies,
//! since a read at a new commit adds a file's contents that no later commit asks for again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use mintswarm_domain::hosting::{Host, RepoReadError, RepoReads};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::{BranchName, Listing, RepoPath};
use mintswarm_github::{GitHubReads, GitHubRepoReads, Kinds, Token};

use super::{HostedRepo, PinHost};
use crate::tracker::github::InstallationTokens;
use crate::watch::token_read_error;

/// How many replies each repository's reads keep for revalidation.
pub const CACHED_REPLIES: usize = 256;

/// The pin host on GitHub, as the App whose installation tokens `T` mints.
#[derive(Debug)]
pub struct GitHubPinHost<T> {
    tokens: Arc<T>,
    api_base: String,
    bot: Login,
    /// The reads built so far, by the repository's `owner/name`.
    clients: Mutex<HashMap<String, Arc<GitHubReads>>>,
}

impl<T: InstallationTokens> GitHubPinHost<T> {
    /// The host on the API at `api_base`, minting tokens from `tokens`, as the App whose bot
    /// login is `bot`.
    pub fn new(api_base: &str, tokens: Arc<T>, bot: Login) -> Self {
        Self {
            tokens,
            api_base: api_base.to_owned(),
            bot,
            clients: Mutex::default(),
        }
    }

    /// The kept reads of `repository`, which is `owner/name`, built when there are none yet. A
    /// failed build is not kept.
    pub(crate) fn client(
        &self,
        repository: &str,
        owner: &str,
        name: &str,
    ) -> Result<Arc<GitHubReads>, RepoReadError> {
        // A writer only adds one entry, so a poisoned table is still consistent.
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = clients.get(repository) {
            return Ok(Arc::clone(kept));
        }
        let reads = GitHubReads::new(
            &self.api_base,
            owner,
            name,
            Kinds::issue_types([]),
            Vec::new(),
            self.bot.clone(),
        )
        .map_err(|_| RepoReadError::Inaccessible)?
        .with_cached_replies(CACHED_REPLIES);
        let reads = Arc::new(reads);
        clients.insert(repository.to_owned(), Arc::clone(&reads));
        Ok(reads)
    }

    /// The reads of `repo` and a token for them.
    async fn reads(&self, repo: &HostedRepo) -> Result<(Arc<GitHubReads>, Token), RepoReadError> {
        match repo.host {
            Host::Github => {}
        }
        let (owner, name) = repo
            .repository
            .split_once('/')
            .unwrap_or((repo.repository.as_str(), ""));
        let reads = self.client(&repo.repository, owner, name)?;
        let token = self
            .tokens
            .token(owner, name, &GitHubRepoReads::permissions())
            .await
            .map_err(|error| token_read_error(&error))?;
        Ok((reads, token))
    }
}

impl<T: InstallationTokens> PinHost for GitHubPinHost<T> {
    async fn branch_head(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
    ) -> Result<RevId, RepoReadError> {
        let (reads, token) = self.reads(repo).await?;
        reads.repo_reads(&token).branch_head(branch).await
    }

    async fn read_file(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        let (reads, token) = self.reads(repo).await?;
        reads.repo_reads(&token).read_file(rev, path).await
    }

    async fn list_files(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        dir: &str,
    ) -> Result<Listing, RepoReadError> {
        let (reads, token) = self.reads(repo).await?;
        reads.repo_reads(&token).list_files(rev, dir).await
    }
}
