//! Updating a branch's protection, with a token the caller passes in: the repository admin
//! write of the action endpoint table's `branch_protection` row, design #634 §10.2 and §12.
//!
//! [`BranchProtectionWrites::update`] sends `PUT /repos/{owner}/{repo}/branches/{branch}/protection`
//! ([update branch protection](https://docs.github.com/en/rest/branches/branch-protection#update-branch-protection)).
//! The PUT replaces the branch's whole protection, so [`BranchProtection`] always sends GitHub's
//! four required keys, `required_status_checks`, `enforce_admins`,
//! `required_pull_request_reviews` and `restrictions`, each `null` when it is unset, which
//! clears that part. Its optional flags are left out of the body when they are `None`.
//!
//! The PUT sets the protection to the body whatever it held, so it is retried as a gated
//! idempotent request, each attempt behind a grant of the [`ContentLimiter`]. GitHub's refusals
//! come back as the classes of the crate's pull request writes: a 404
//! [`PullWriteError::NotFound`], a 403 that is not a rate limit [`PullWriteError::Refused`], a
//! 422 [`PullWriteError::Unprocessable`] and any other failure [`PullWriteError::Status`].

use std::sync::Arc;

use serde::Serialize;

use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::vcs::BranchName;

use crate::admin::RepoAdmin;
use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::repo::encode_segments;
use crate::rest::{ClientError, Rest, check_names};
use crate::retry::Gate;
use crate::secret::Token;
use crate::token::Permissions;

/// A branch's whole protection, as the PUT sends it. The four required parts are always sent,
/// `null` when `None`; the flags are sent only when they are `Some`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BranchProtection {
    /// The status checks that must pass before merging; `None` turns the requirement off.
    pub required_status_checks: Option<RequiredChecks>,
    /// Whether the protection binds administrators too; `None` turns it off.
    pub enforce_admins: Option<bool>,
    /// The reviews a pull request needs before merging; `None` turns the requirement off.
    pub required_pull_request_reviews: Option<RequiredReviews>,
    /// Who may push to the branch; `None` lifts the restriction.
    pub restrictions: Option<PushRestrictions>,
    /// Whether the branch must keep a linear history.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_linear_history: Option<bool>,
    /// Whether force-pushes are allowed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_force_pushes: Option<bool>,
    /// Whether the branch may be deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_deletions: Option<bool>,
    /// Whether every conversation must be resolved before merging.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_conversation_resolution: Option<bool>,
}

/// The status checks a protected branch requires.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RequiredChecks {
    /// Whether a branch must be up to date with the protected one before merging.
    pub strict: bool,
    /// The checks that must pass.
    pub checks: Vec<ProtectionCheck>,
}

/// One check a protected branch requires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProtectionCheck {
    /// The check's name, such as `gates`.
    pub context: String,
    /// The id of the App that must post it; none accepts it from any source, and is left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_id: Option<u64>,
}

/// The reviews a pull request into a protected branch needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RequiredReviews {
    /// Whether a new push dismisses earlier approvals.
    pub dismiss_stale_reviews: bool,
    /// Whether a code owner must approve a change to the files they own.
    pub require_code_owner_reviews: bool,
    /// How many approving reviews a pull request needs.
    pub required_approving_review_count: u64,
    /// Whether someone other than the last pusher must approve.
    pub require_last_push_approval: bool,
}

/// Who may push to a protected branch, by login, team slug and App slug.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct PushRestrictions {
    /// The users' logins.
    pub users: Vec<String>,
    /// The teams' slugs.
    pub teams: Vec<String>,
    /// The Apps' slugs.
    pub apps: Vec<String>,
}

/// Why a branch protection update was not made. No variant carries a token or a body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BranchProtectionError {
    /// The branch name is not one git accepts, refused before any request.
    #[error("not a valid branch name")]
    InvalidBranch,
    /// GitHub refused or failed the update, by the classes of the crate's pull request writes.
    #[error(transparent)]
    Write(#[from] PullWriteError),
}

/// Updates the protection of one repository's branches.
#[derive(Debug)]
pub struct BranchProtectionWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl BranchProtectionWrites {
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

    /// The permissions a token for [`BranchProtectionWrites::update`] holds: the repository
    /// admin set, [`RepoAdmin::permissions`].
    pub fn permissions() -> Permissions {
        RepoAdmin::permissions()
    }

    /// Sets `branch`'s protection to `protection`, whole. A name git refuses is
    /// [`BranchProtectionError::InvalidBranch`] before any request.
    pub async fn update(
        &self,
        token: &Token,
        branch: &BranchName,
        protection: &BranchProtection,
    ) -> Result<(), BranchProtectionError> {
        if !BranchName::is_valid(&branch.0) {
            return Err(BranchProtectionError::InvalidBranch);
        }
        let path = format!(
            "/repos/{}/{}/branches/{}/protection",
            self.owner,
            self.repo,
            encode_segments(&branch.0)
        );
        let body = serde_json::to_value(protection).map_err(|_| PullWriteError::Unexpected {
            endpoint: format!("PUT {path}"),
        })?;
        self.limiter
            .first_grant(self.rest.total(), "PUT", &path)
            .await
            .map_err(PullWriteError::from)?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Safe to repeat: the PUT sets the branch's whole protection to the body, so a repeat
        // after it landed leaves GitHub as one success would.
        let sent = self.rest.put_gated(&path, token, &body, gate).await;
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
