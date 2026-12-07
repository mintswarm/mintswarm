//! Opening a pull request and labelling it, as an App installation, with a token the caller
//! passes in.
//!
//! Opening is a create: repeating one that landed would be refused, since GitHub keeps one open
//! pull request per head and base. So it is sent as [`Retrying::create`](crate::retry) with a
//! probe that lists the open pull requests from the head into the base: one there means an
//! earlier attempt landed, and its reply is returned. Adding labels is safe to repeat, since a
//! label already on the item stays there once.

use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::{Exhausted, Failure, RetryPolicy};
use mintswarm_domain::vcs::BranchName;

use crate::labels::{labels_path, post_labels};
use crate::limit::ContentLimiter;
use crate::rest::{ClientError, Reply, Rest, check_names, path_segment};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// Why a pull request or workflow-run call failed: opening, labelling, closing or reopening a
/// pull request, submitting or dismissing a review, or listing or approving workflow runs. No
/// variant carries a token or a body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PullWriteError {
    /// A revision that is not a full commit id, refused before any request.
    #[error("not a full commit id")]
    InvalidRev,
    /// GitHub has no such repository or item, or does not show it to the token.
    #[error("{endpoint}: not found")]
    NotFound {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub refused with a 403 that is not a rate limit: the installation may not do this.
    #[error("{endpoint}: refused")]
    Refused {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub couldn't process the request, such as a head with no commits beyond the base.
    #[error("{endpoint}: unprocessable")]
    Unprocessable {
        /// The method and path.
        endpoint: String,
    },
    /// GitHub answered with another status that is not a success.
    #[error("{endpoint}: status {status}")]
    Status {
        /// The method and path.
        endpoint: String,
        /// The HTTP status.
        status: u16,
    },
    /// The call kept failing transiently until its retries ran out; it may have landed.
    #[error(transparent)]
    Exhausted(#[from] Exhausted),
    /// The answer is not JSON of the expected shape.
    #[error("{endpoint}: not the expected JSON")]
    Unexpected {
        /// The method and path.
        endpoint: String,
    },
}

/// A pull request that was opened, or found open from an earlier attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedPull {
    /// Its number.
    pub number: PrNumber,
    /// Its web address.
    pub url: String,
}

/// Opens and labels the pull requests of one repository.
#[derive(Debug)]
pub struct PullWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl PullWrites {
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

    /// The permissions a token for these writes asks for: writing pull requests and issues
    /// (labels are an issue resource), and reading the repository's metadata.
    pub fn permissions() -> Permissions {
        Permissions::write(["pull_requests", "issues"]).and(Permissions::read(["metadata"]))
    }

    /// Opens a pull request from `head`, a branch of this repository, into `base`, as a draft
    /// when `draft` is true. An earlier attempt that landed is found by the probe and returned
    /// instead of a second one.
    pub async fn open(
        &self,
        token: &Token,
        head: &BranchName,
        base: &BranchName,
        title: &str,
        body: &str,
        draft: bool,
    ) -> Result<OpenedPull, PullWriteError> {
        let path = format!("/repos/{}/{}/pulls", self.owner, self.repo);
        let request = serde_json::json!({
            "head": head.0,
            "base": base.0,
            "title": title,
            "body": body,
            "draft": draft,
        });
        self.grant().await;
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, head, base)));
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self.rest.create(&path, token, &request, probe, gate).await;
        let reply = self.success(created)?;
        opened(&reply)
    }

    /// Adds `labels` to pull request `pr`. Labels already on it stay there once.
    pub async fn add_labels(
        &self,
        token: &Token,
        pr: PrNumber,
        labels: &[&str],
    ) -> Result<(), PullWriteError> {
        let path = labels_path(&self.owner, &self.repo, pr.0);
        self.grant().await;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let sent = post_labels(&self.rest, &path, token, labels, gate).await;
        self.success(sent).map(|_| ())
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }

    /// Whether an earlier attempt to open the pull request landed: an open pull request from
    /// `head` into `base`. Any failed read is [`Landing::Unknown`].
    async fn probe(&self, token: &Token, head: &BranchName, base: &BranchName) -> Landing {
        let path = format!(
            "/repos/{}/{}/pulls?state=open&head={}&base={}",
            self.owner,
            self.repo,
            path_segment(&format!("{}:{}", self.owner, head.0)),
            path_segment(&base.0),
        );
        let Ok(reply) = self.rest.get(&path, token, None).await else {
            return Landing::Unknown;
        };
        if !reply.status.is_success() {
            return Landing::Unknown;
        }
        match serde_json::from_slice::<Value>(&reply.body) {
            Ok(Value::Array(items)) => match items.first() {
                None => Landing::NotLanded,
                Some(item) => match serde_json::to_vec(item) {
                    Ok(body) => Landing::Landed(Reply {
                        status: StatusCode::CREATED,
                        body,
                        ..reply
                    }),
                    Err(_) => Landing::Unknown,
                },
            },
            _ => Landing::Unknown,
        }
    }

    fn success(&self, sent: Result<Reply, Exhausted>) -> Result<Reply, PullWriteError> {
        pull_write_success(&self.limiter, sent)
    }
}

/// The reply when it is a success, or a pull request write's error, told by its status alone:
/// a 404 is [`PullWriteError::NotFound`], a 403 that is not a rate limit
/// [`PullWriteError::Refused`], a 422 [`PullWriteError::Unprocessable`], and any other failure
/// [`PullWriteError::Status`]. A rate limit that ended the call with a named wait pauses
/// `limiter` for that long.
pub(crate) fn pull_write_success(
    limiter: &ContentLimiter,
    sent: Result<Reply, Exhausted>,
) -> Result<Reply, PullWriteError> {
    let reply = match sent {
        Ok(reply) => reply,
        Err(exhausted) => {
            if let Failure::RateLimited { wait: Some(wait) } = exhausted.last {
                limiter.pause(wait);
            }
            return Err(exhausted.into());
        }
    };
    if reply.status.is_success() {
        return Ok(reply);
    }
    Err(match reply.status {
        StatusCode::NOT_FOUND => PullWriteError::NotFound {
            endpoint: reply.endpoint,
        },
        StatusCode::FORBIDDEN if !reply.rate_limited => PullWriteError::Refused {
            endpoint: reply.endpoint,
        },
        StatusCode::UNPROCESSABLE_ENTITY => PullWriteError::Unprocessable {
            endpoint: reply.endpoint,
        },
        status => PullWriteError::Status {
            endpoint: reply.endpoint,
            status: status.as_u16(),
        },
    })
}

/// The pull request a create's (or a probe's) reply describes.
fn opened(reply: &Reply) -> Result<OpenedPull, PullWriteError> {
    let unexpected = || PullWriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    };
    let body = serde_json::from_slice::<Value>(&reply.body).map_err(|_| unexpected())?;
    let number = body
        .get("number")
        .and_then(Value::as_u64)
        .ok_or_else(unexpected)?;
    let url = body
        .get("html_url")
        .and_then(Value::as_str)
        .ok_or_else(unexpected)?
        .to_owned();
    Ok(OpenedPull {
        number: PrNumber(number),
        url,
    })
}
