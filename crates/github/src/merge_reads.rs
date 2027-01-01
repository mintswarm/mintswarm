//! [`MergeReads`] for one GitHub repository: the merge commit of a merged pull request, from
//! `GET /repos/{owner}/{repo}/pulls/{n}`, and whether one commit descends from another, from
//! `GET /repos/{owner}/{repo}/compare/{base}...{head}`.
//!
//! The reader owns its [`GitHubReads`] and an optional token. Without a token its requests carry
//! no `Authorization` header, so a public repository is read within GitHub's unauthenticated
//! budget; with one, they carry it as a bearer token. Both reads fail closed: a 404, a refused
//! credential, a status or shape the reader does not expect, and a rate limit are each an error,
//! never [`MergeCommit::NotMerged`] or [`Ancestry::Descends`].

use std::fmt;
use std::future::Future;

use mintswarm_domain::hosting::{Ancestry, MergeCommit, MergeReads, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::retry::RetryPolicy;

use crate::pulls::CompareStatus;
use crate::reads::GitHubReads;
use crate::repo::{is_commit_id, read_error};
use crate::rest::ClientError;
use crate::secret::Token;

/// Merge commit and ancestry reads of one GitHub repository, sent with a token of its own when
/// one is given and without a credential otherwise. Its `Debug` shows the repository and
/// whether a token is held, never the token.
pub struct GitHubMergeReads {
    reads: GitHubReads,
    token: Option<Token>,
}

impl fmt::Debug for GitHubMergeReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubMergeReads")
            .field("owner", &self.reads.owner())
            .field("repo", &self.reads.repo())
            .field("token", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

impl GitHubMergeReads {
    /// The reads of `repository`, `owner/name`, on the API at `api_base`, with `token` when one
    /// is given. A `repository` without a `/`, or whose owner or name GitHub would not accept,
    /// is [`ClientError::InvalidName`]. Like every plane client, it waits out a rate limit's
    /// named wait before its next request.
    pub fn new(
        api_base: &str,
        repository: &str,
        token: Option<Token>,
    ) -> Result<Self, ClientError> {
        let (owner, repo) =
            repository
                .split_once('/')
                .ok_or_else(|| ClientError::InvalidName {
                    what: "repository",
                    value: repository.to_owned(),
                })?;
        Ok(Self {
            reads: GitHubReads::plain(api_base, owner, repo)?,
            token,
        })
    }

    /// The reads retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self
    }

    async fn read_merge_commit(&self, change: PrNumber) -> Result<MergeCommit, RepoReadError> {
        let pull = self
            .reads
            .read_pull_as(self.token.as_ref(), change)
            .await
            .map_err(read_error)?;
        if !pull.merged {
            return Ok(MergeCommit::NotMerged);
        }
        match pull.merge_commit {
            Some(commit) if is_commit_id(&commit.0) => Ok(MergeCommit::Merged(commit)),
            _ => Err(RepoReadError::Unexpected),
        }
    }

    async fn read_ancestry(&self, head: &RevId, base: &RevId) -> Result<Ancestry, RepoReadError> {
        if !is_commit_id(&head.0) || !is_commit_id(&base.0) {
            return Err(RepoReadError::InvalidRev);
        }
        let comparison = self
            .reads
            .compare_as(self.token.as_ref(), &base.0, head)
            .await
            .map_err(read_error)?;
        Ok(match comparison.status {
            CompareStatus::Identical | CompareStatus::Ahead => Ancestry::Descends,
            CompareStatus::Behind | CompareStatus::Diverged => Ancestry::DoesNotDescend,
        })
    }
}

impl MergeReads for GitHubMergeReads {
    /// The merge commit of pull request `change`, decided on GitHub's `merged` flag alone: an
    /// open pull request carries a test merge commit, which is never read as a merge. A merged
    /// one without a full merge commit id is [`RepoReadError::Unexpected`].
    fn merge_commit(
        &self,
        change: PrNumber,
    ) -> impl Future<Output = Result<MergeCommit, RepoReadError>> + Send {
        self.read_merge_commit(change)
    }

    /// `identical` and `ahead` descend, while `behind` and `diverged` do not; an unknown base
    /// or head, GitHub's 404 or 422, is an error.
    fn ancestry(
        &self,
        head: &RevId,
        base: &RevId,
    ) -> impl Future<Output = Result<Ancestry, RepoReadError>> + Send {
        self.read_ancestry(head, base)
    }
}
