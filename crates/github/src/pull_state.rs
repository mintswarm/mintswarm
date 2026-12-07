//! Closing and reopening a pull request, with a token the caller passes in.
//!
//! Both set the pull request's `state` with one PATCH, which leaves it in that state however
//! often it is repeated, so each is retried as a gated idempotent call, and each attempt takes a
//! grant of the [`ContentLimiter`] first.
//!
//! GitHub answers a reopen it refuses with a 422, for example when the head branch was
//! force-pushed or deleted while the pull request was closed, or when its fork is gone. The
//! request body is always the same fixed `{"state": "open"}`, so every 422 on reopen is GitHub
//! refusing the reopen, whatever its reason: it is told by its status alone, never by GitHub's
//! wording, and comes back as [`ReopenOutcome::Refused`].

use std::sync::Arc;

use reqwest::StatusCode;

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::rest::{ClientError, Reply, Rest, check_names};
use crate::retry::Gate;
use crate::secret::Token;
use crate::token::Permissions;

/// What a reopen came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReopenOutcome {
    /// The pull request is open again.
    Reopened,
    /// GitHub refused the reopen with a 422, for example because the head branch was
    /// force-pushed or deleted while the pull request was closed, or because its fork is gone.
    Refused,
}

/// Closes and reopens the pull requests of one repository.
#[derive(Debug)]
pub struct PullStateWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl PullStateWrites {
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

    /// The permissions a token for these writes asks for: writing pull requests, and reading the
    /// repository's metadata, as GitHub's pull request update endpoint
    /// (<https://docs.github.com/en/rest/pulls/pulls#update-a-pull-request>) asks.
    pub fn permissions() -> Permissions {
        Permissions::write(["pull_requests"]).and(Permissions::read(["metadata"]))
    }

    /// Closes pull request `pr`. A pull request already closed stays closed.
    pub async fn close(&self, token: &Token, pr: PrNumber) -> Result<(), PullWriteError> {
        let sent = self.set_state(token, pr, "closed").await;
        pull_write_success(&self.limiter, sent).map(|_| ())
    }

    /// Reopens pull request `pr`: [`ReopenOutcome::Refused`] when GitHub answers with its
    /// refusal, a 422; every other failure keeps its [`PullWriteError`] class.
    pub async fn reopen(
        &self,
        token: &Token,
        pr: PrNumber,
    ) -> Result<ReopenOutcome, PullWriteError> {
        let sent = self.set_state(token, pr, "open").await;
        if let Ok(reply) = &sent
            && reply.status == StatusCode::UNPROCESSABLE_ENTITY
        {
            return Ok(ReopenOutcome::Refused);
        }
        pull_write_success(&self.limiter, sent).map(|_| ReopenOutcome::Reopened)
    }

    /// Sends the PATCH setting `pr`'s state to `state`, each attempt taking a grant.
    async fn set_state(
        &self,
        token: &Token,
        pr: PrNumber,
        state: &str,
    ) -> Result<Reply, Exhausted> {
        let path = format!("/repos/{}/{}/pulls/{}", self.owner, self.repo, pr.0);
        let body = serde_json::json!({ "state": state });
        self.grant().await;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: setting a pull request's state leaves it in that state however often it
        // is repeated.
        self.rest.patch(&path, token, &body, gate).await
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }
}
