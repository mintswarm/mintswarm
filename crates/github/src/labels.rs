//! Adding labels to an issue or a pull request and removing one, with a token the caller
//! passes in, design #634 §11.1 and W8.
//!
//! GitHub answers both writes with the item's labels as they then stand, and with no event id
//! (R16): the calls return those label names and nothing else. Labels are an issue resource,
//! and a pull request's number is its issue number, so one call serves both.
//!
//! Both writes are safe to repeat: adding a label the item already carries leaves it carrying
//! it once, and removing one it no longer carries leaves its labels as they are. So both are
//! retried as idempotent requests, each attempt behind a grant of the [`ContentLimiter`], the
//! first one waited for no longer than one call may take. GitHub
//! answers a remove with a 404 both when the label is not on the item and when the item does
//! not exist; a final 404 is told apart by one read of the item's labels, by status alone, and
//! GitHub's wording is never read.

use std::sync::Arc;

use serde_json::Value;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::retry::{Exhausted, RetryPolicy};

use crate::limit::ContentLimiter;
use crate::reads::{MAX_PAGES, PER_PAGE};
use crate::rest::{ClientError, Reply, Rest, check_names, path_segment};
use crate::retry::Gate;
use crate::secret::Token;
use crate::token::Permissions;
use crate::writes::{WriteError, write_success};

/// Adds and removes the labels of one repository's issues and pull requests.
#[derive(Debug)]
pub struct LabelWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl LabelWrites {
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

    /// The labels permissions: writing issues, and reading the repository's metadata (R12).
    /// GitHub's labels endpoints
    /// (<https://docs.github.com/en/rest/issues/labels>) take either issues write or pull
    /// requests write, on issues and pull requests alike, so issues write is enough for both.
    pub fn permissions() -> Permissions {
        Permissions::write(["issues"]).and(Permissions::read(["metadata"]))
    }

    /// Adds `labels` to `item`, an issue or a pull request by its number, and returns the
    /// names of the labels the item then carries, as GitHub answers. Labels already on it stay
    /// there once.
    pub async fn add(
        &self,
        token: &Token,
        item: IssueNumber,
        labels: &[&str],
    ) -> Result<Vec<String>, WriteError> {
        let path = labels_path(&self.owner, &self.repo, item.0);
        self.first_grant("POST", &path).await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let sent = post_labels(&self.rest, &path, token, labels, gate).await;
        label_names(&write_success(&self.limiter, sent)?)
    }

    /// Removes the label `label` from `item`, an issue or a pull request by its number, and
    /// returns the names of the labels the item then carries.
    ///
    /// A final 404 reads the item's labels once: a list without `label` is the removal done
    /// (the label was not there, or an earlier attempt removed it), and that list is returned;
    /// a 404 on the read is [`WriteError::NotFound`]; anything else keeps the remove's error.
    pub async fn remove(
        &self,
        token: &Token,
        item: IssueNumber,
        label: &str,
    ) -> Result<Vec<String>, WriteError> {
        let labels = labels_path(&self.owner, &self.repo, item.0);
        let path = format!("{labels}/{}", path_segment(label));
        self.first_grant("DELETE", &path).await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: removing a label the item no longer carries leaves its labels as they are.
        let sent = self.rest.delete_gated(&path, token, None, gate).await;
        match write_success(&self.limiter, sent) {
            Ok(reply) => label_names(&reply),
            Err(error @ WriteError::NotFound { .. }) => match self.read(token, &labels).await {
                Ok(names) if !names.iter().any(|name| same_label(name, label)) => Ok(names),
                Err(missing @ WriteError::NotFound { .. }) => Err(missing),
                Ok(_) | Err(_) => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    /// The names of the labels `item`, an issue or a pull request by its number, carries, read
    /// [`PER_PAGE`] a page. A list longer than [`MAX_PAGES`] pages is
    /// [`WriteError::Unexpected`], and an item GitHub does not show [`WriteError::NotFound`].
    /// The read takes no grant of the limiter.
    pub async fn labels(
        &self,
        token: &Token,
        item: IssueNumber,
    ) -> Result<Vec<String>, WriteError> {
        self.read(token, &labels_path(&self.owner, &self.repo, item.0))
            .await
    }

    /// The names of the labels at `path`, read [`PER_PAGE`] a page. A list longer than
    /// [`MAX_PAGES`] pages is [`WriteError::Unexpected`]. Reads take no grant.
    async fn read(&self, token: &Token, path: &str) -> Result<Vec<String>, WriteError> {
        let mut names = Vec::new();
        for number in 1..=MAX_PAGES {
            let page = format!("{path}?per_page={PER_PAGE}&page={number}");
            let reply = write_success(&self.limiter, self.rest.get(&page, token, None).await)?;
            let found = label_names(&reply)?;
            let last = !reply.next_page.unwrap_or(found.len() >= PER_PAGE);
            names.extend(found);
            if last {
                return Ok(names);
            }
        }
        Err(WriteError::Unexpected {
            endpoint: format!("GET {path}"),
        })
    }

    /// Waits until the limiter grants the first attempt of `method` `path`, for at most the total
    /// of one call; a longer wait ends the write unsent as [`WriteError::Exhausted`].
    async fn first_grant(&self, method: &str, path: &str) -> Result<(), WriteError> {
        let endpoint = format!("{method} {path}");
        self.limiter
            .first_grant(self.rest.total(), &endpoint)
            .await?;
        Ok(())
    }

    /// Waits until the limiter grants one request, for an attempt after the first: the call's
    /// total cuts it off.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// The path of the labels of item `number` in `owner/repo`.
pub(crate) fn labels_path(owner: &str, repo: &str, number: u64) -> String {
    format!("/repos/{owner}/{repo}/issues/{number}/labels")
}

/// Adds `labels` to the item whose labels are at `path`: one POST of `{"labels": [...]}`, each
/// attempt after the first behind `gate`.
pub(crate) async fn post_labels(
    rest: &Rest,
    path: &str,
    token: &Token,
    labels: &[&str],
    gate: Gate<'_>,
) -> Result<Reply, Exhausted> {
    let body = serde_json::json!({ "labels": labels });
    // Idempotent: adding a label the item already carries leaves it carrying it once.
    rest.post_idempotent_gated(path, token, &body, gate).await
}

/// Whether two label names name one label: GitHub matches label names without regard to case.
fn same_label(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// The label names in a reply that is a JSON array of objects with a `name`.
fn label_names(reply: &Reply) -> Result<Vec<String>, WriteError> {
    let unexpected = || WriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    };
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&reply.body) else {
        return Err(unexpected());
    };
    items
        .iter()
        .map(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(unexpected)
        })
        .collect()
}
