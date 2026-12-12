//! [`GitHubPinHost`]: the [`PinHost`] on GitHub, reading as the App whose installation tokens it
//! mints, as [`GitHubTrustSource`](crate::watch::GitHubTrustSource) reads.
//!
//! For each read it builds the repository's [`GitHubReads`], with no issue types and no trusted
//! authors, mints a token for that repository with [`GitHubRepoReads::permissions`] and reads
//! through [`GitHubReads::repo_reads`]. The token client resolves the installation from the
//! repository and reuses its tokens.

use std::sync::Arc;

use mintswarm_domain::hosting::{Host, RepoReadError, RepoReads};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{GitHubReads, GitHubRepoReads, Kinds, Token, TokenError};

use super::{HostedRepo, PinHost};
use crate::tracker::github::InstallationTokens;
use crate::watch::{TrustError, token_error};

/// The pin host on GitHub, as the App whose installation tokens `T` mints.
#[derive(Debug)]
pub struct GitHubPinHost<T> {
    tokens: Arc<T>,
    api_base: String,
    bot: Login,
}

impl<T: InstallationTokens> GitHubPinHost<T> {
    /// The host on the API at `api_base`, minting tokens from `tokens`, as the App whose bot
    /// login is `bot`.
    pub fn new(api_base: &str, tokens: Arc<T>, bot: Login) -> Self {
        Self {
            tokens,
            api_base: api_base.to_owned(),
            bot,
        }
    }

    /// The reads of `repo` and a token for them.
    async fn reads(&self, repo: &HostedRepo) -> Result<(GitHubReads, Token), RepoReadError> {
        match repo.host {
            Host::Github => {}
        }
        let (owner, name) = repo
            .repository
            .split_once('/')
            .unwrap_or((repo.repository.as_str(), ""));
        let reads = GitHubReads::new(
            &self.api_base,
            owner,
            name,
            Kinds::issue_types([]),
            Vec::new(),
            self.bot.clone(),
        )
        .map_err(|_| RepoReadError::Inaccessible)?;
        let token = self
            .tokens
            .token(owner, name, &GitHubRepoReads::permissions())
            .await
            .map_err(|error| token_read_error(&error))?;
        Ok((reads, token))
    }
}

/// A token error as a read error: [`RepoReadError::Transport`] when [`token_error`] classes it
/// as transient, so it is retried, and [`RepoReadError::Inaccessible`] otherwise.
pub(crate) fn token_read_error(error: &TokenError) -> RepoReadError {
    match token_error(error) {
        TrustError::Transient { class, .. } => RepoReadError::Transport(class.to_owned()),
        TrustError::Permanent { .. } => RepoReadError::Inaccessible,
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
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_github::{Exhausted, Failure, TokenError};

    use super::token_read_error;

    #[test]
    fn a_transient_token_error_is_a_transport_error() {
        let exhausted = TokenError::Exhausted(Exhausted {
            endpoint: "POST /app/installations/1/access_tokens".to_owned(),
            attempts: 3,
            last: Failure::Timeout,
        });
        assert!(matches!(
            token_read_error(&exhausted),
            RepoReadError::Transport(_)
        ));
    }

    #[test]
    fn a_permanent_token_error_is_inaccessible() {
        for error in [
            TokenError::NoPermissions,
            TokenError::Client,
            TokenError::InvalidName {
                what: "owner",
                value: "a b".to_owned(),
            },
        ] {
            assert_eq!(
                token_read_error(&error),
                RepoReadError::Inaccessible,
                "{error:?}"
            );
        }
    }
}
