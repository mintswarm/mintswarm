//! Updating a repository's settings, with a token the caller passes in: the repository admin
//! write of the action endpoint table's `repository_settings` row, design #634 §10.2 and §12.
//!
//! [`RepositorySettingsWrites::update`] sends `PATCH /repos/{owner}/{repo}`
//! ([update a repository](https://docs.github.com/en/rest/repos/repos#update-a-repository))
//! with only the fields [`RepositorySettings`] holds: a field that is `None` is left out of the
//! body, so GitHub keeps what it holds.
//!
//! The PATCH sets each field it sends whatever the field held, so it is retried as a gated
//! request, each attempt behind a grant of the [`ContentLimiter`]. GitHub's refusals come back as
//! the classes of the crate's pull request writes: a 404 [`PullWriteError::NotFound`], a 403 that
//! is not a rate limit [`PullWriteError::Refused`], a 422 [`PullWriteError::Unprocessable`] and
//! any other failure [`PullWriteError::Status`].

use std::sync::Arc;

use serde::Serialize;

use mintswarm_domain::retry::RetryPolicy;

use crate::admin::RepoAdmin;
use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::rest::{ClientError, Rest, check_names};
use crate::retry::Gate;
use crate::secret::Token;
use crate::token::Permissions;

/// The repository settings an update sets; each field that is `None` is left as GitHub holds
/// it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RepositorySettings {
    /// The repository's description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The repository's home page URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// Whether the repository has issues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_issues: Option<bool>,
    /// Whether the repository has projects.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_projects: Option<bool>,
    /// Whether the repository has a wiki.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_wiki: Option<bool>,
    /// Whether pull requests may be squash-merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_squash_merge: Option<bool>,
    /// Whether pull requests may be merged with a merge commit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_merge_commit: Option<bool>,
    /// Whether pull requests may be rebase-merged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_rebase_merge: Option<bool>,
    /// Whether pull requests may merge automatically once their requirements are met.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_auto_merge: Option<bool>,
    /// Whether a merged pull request's head branch is deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_branch_on_merge: Option<bool>,
    /// The repository's default branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
}

/// Updates the settings of one repository.
#[derive(Debug)]
pub struct RepositorySettingsWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl RepositorySettingsWrites {
    /// Writes to `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)), budgeted by `limiter`. It retries with the default
    /// [`RetryPolicy`] and pauses every later call after a rate limit that names a wait.
    pub fn new(
        api_base: &str,
        owner: &str,
        repo: &str,
        limiter: Arc<ContentLimiter>,
    ) -> Result<Self, ClientError> {
        check_names(owner, repo)?;
        Ok(Self {
            rest: Rest::pausing(api_base, RetryPolicy::default())?,
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            limiter,
        })
    }

    /// The writes retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The permissions a token for [`RepositorySettingsWrites::update`] holds: the repository
    /// admin set, [`RepoAdmin::permissions`].
    pub fn permissions() -> Permissions {
        RepoAdmin::permissions()
    }

    /// Sets the repository's settings that `settings` holds, and leaves the others.
    pub async fn update(
        &self,
        token: &Token,
        settings: &RepositorySettings,
    ) -> Result<(), PullWriteError> {
        let path = format!("/repos/{}/{}", self.owner, self.repo);
        let body = serde_json::to_value(settings).map_err(|_| PullWriteError::Unexpected {
            endpoint: format!("PATCH {path}"),
        })?;
        self.limiter
            .first_grant(self.rest.total(), "PATCH", &path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Safe to repeat: the PATCH sets each field it sends whatever the field held, so a repeat
        // after it landed leaves GitHub as one success would.
        let sent = self.rest.patch(&path, token, &body, gate).await;
        pull_write_success(&self.limiter, sent)?;
        Ok(())
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }
}
