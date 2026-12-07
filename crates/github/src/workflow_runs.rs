//! Listing a commit's workflow runs that wait for approval, and approving one, with a token the
//! caller passes in.
//!
//! A pull request from a fork may need a maintainer's approval before its workflows run; GitHub
//! then shows its runs with `action_required` as their `status` or their `conclusion`. The
//! listing asks GitHub for those runs of one head commit and keeps a run only when either field
//! says so, read [`PER_PAGE`] a page; it takes no grant. The head must be a full commit id, or
//! the listing is [`PullWriteError::InvalidRev`] before any request.
//!
//! Approving a run leaves it approved however often it is repeated, so it is retried as a gated
//! idempotent call, each attempt taking a grant of the [`ContentLimiter`] first. A repeat after
//! an attempt that may have landed can be refused because the run no longer waits, so a final
//! failure after such an attempt reads the run once: a run that no longer waits is the approval
//! done, and anything else keeps the approve's error.

use std::sync::Arc;

use serde_json::Value;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::retry::RetryPolicy;

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::reads::{MAX_PAGES, PER_PAGE};
use crate::repo::is_commit_id;
use crate::rest::{ClientError, Reply, Rest, check_names};
use crate::retry::Gate;
use crate::secret::Token;
use crate::token::Permissions;

/// The `status` or `conclusion` of a run that waits for approval.
const ACTION_REQUIRED: &str = "action_required";

/// A workflow run that waits for approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingRun {
    /// The run's id, which [`WorkflowRuns::approve`] takes.
    pub id: u64,
    /// The run's name; `None` when GitHub gives none.
    pub name: Option<String>,
    /// The run's web address, its `html_url`.
    pub url: String,
}

/// Lists and approves the workflow runs of one repository.
#[derive(Debug)]
pub struct WorkflowRuns {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl WorkflowRuns {
    /// Calls on `owner/repo` on the API at `api_base` (normally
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

    /// The calls retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.rest = self.rest.with_policy(policy);
        self
    }

    /// The permissions a token for these calls asks for: writing actions, and reading the
    /// repository's metadata, as GitHub's workflow runs endpoints
    /// (<https://docs.github.com/en/rest/actions/workflow-runs>) ask.
    pub fn permissions() -> Permissions {
        Permissions::write(["actions"]).and(Permissions::read(["metadata"]))
    }

    /// The workflow runs of commit `head` that wait for approval, read [`PER_PAGE`] a page.
    ///
    /// `head` must be a full commit id, or the call is [`PullWriteError::InvalidRev`] before any
    /// request. A run without an `id` or an `html_url`, a reply of another shape, or a listing
    /// longer than [`MAX_PAGES`] pages is [`PullWriteError::Unexpected`].
    pub async fn waiting(
        &self,
        token: &Token,
        head: &RevId,
    ) -> Result<Vec<WaitingRun>, PullWriteError> {
        if !is_commit_id(&head.0) {
            return Err(PullWriteError::InvalidRev);
        }
        let path = format!(
            "{}?head_sha={}&status={ACTION_REQUIRED}",
            self.runs_path(),
            head.0
        );
        let mut runs = Vec::new();
        for number in 1..=MAX_PAGES {
            let page = format!("{path}&per_page={PER_PAGE}&page={number}");
            let reply = pull_write_success(&self.limiter, self.rest.get(&page, token, None).await)?;
            let items = listed_runs(&reply)?;
            let last = !reply.next_page.unwrap_or(items.len() >= PER_PAGE);
            for item in items.iter().filter(|item| waits(item)) {
                runs.push(waiting_run(item, &reply)?);
            }
            if last {
                return Ok(runs);
            }
        }
        Err(PullWriteError::Unexpected {
            endpoint: format!("GET {path}"),
        })
    }

    /// Approves the workflow run `run_id`, which waits for approval.
    ///
    /// A final failure after an attempt that may have landed reads the run once: a run whose
    /// `status` and `conclusion` both say it no longer waits is the approval done; anything else
    /// keeps the approve's error.
    pub async fn approve(&self, token: &Token, run_id: u64) -> Result<(), PullWriteError> {
        let run = format!("{}/{run_id}", self.runs_path());
        let path = format!("{run}/approve");
        let body = serde_json::json!({});
        self.grant().await;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: approving a run leaves it approved however often it is repeated.
        let sent = self
            .rest
            .post_idempotent_gated(&path, token, &body, gate)
            .await;
        let settled =
            matches!(&sent, Ok(reply) if !reply.status.is_success() && reply.after_ambiguous);
        match pull_write_success(&self.limiter, sent) {
            Ok(_) => Ok(()),
            Err(error) => {
                if settled && self.approved(token, &run).await {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
    }

    /// Whether the run at `path` no longer waits for approval: a readable run whose `status` and
    /// `conclusion` both differ from `action_required`. A failed or unreadable read is `false`.
    async fn approved(&self, token: &Token, path: &str) -> bool {
        let Ok(reply) = self.rest.get(path, token, None).await else {
            return false;
        };
        if !reply.status.is_success() {
            return false;
        }
        match serde_json::from_slice::<Value>(&reply.body) {
            Ok(run @ Value::Object(_)) => run.get("id").is_some() && !waits(&run),
            _ => false,
        }
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }

    fn runs_path(&self) -> String {
        format!("/repos/{}/{}/actions/runs", self.owner, self.repo)
    }
}

/// Whether `run` waits for approval: its `status` or its `conclusion` is `action_required`.
fn waits(run: &Value) -> bool {
    ["status", "conclusion"]
        .iter()
        .any(|key| run.get(key).and_then(Value::as_str) == Some(ACTION_REQUIRED))
}

/// The `workflow_runs` array of a listing reply.
fn listed_runs(reply: &Reply) -> Result<Vec<Value>, PullWriteError> {
    let unexpected = || PullWriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    };
    let Ok(Value::Object(mut body)) = serde_json::from_slice::<Value>(&reply.body) else {
        return Err(unexpected());
    };
    match body.remove("workflow_runs") {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(unexpected()),
    }
}

/// The [`WaitingRun`] a listed run describes.
fn waiting_run(item: &Value, reply: &Reply) -> Result<WaitingRun, PullWriteError> {
    let unexpected = || PullWriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    };
    let id = item
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(unexpected)?;
    let name = match item.get("name") {
        None | Some(Value::Null) => None,
        Some(name) => Some(name.as_str().ok_or_else(unexpected)?.to_owned()),
    };
    let url = item
        .get("html_url")
        .and_then(Value::as_str)
        .ok_or_else(unexpected)?
        .to_owned();
    Ok(WaitingRun { id, name, url })
}
