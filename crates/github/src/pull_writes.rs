//! Opening a pull request, labelling it, requesting its reviewers, and answering and resolving
//! its review threads, as an App installation, with a token the caller passes in.
//!
//! Opening is a create: repeating one that landed would be refused, since GitHub keeps one open
//! pull request per head and base. So it is sent as [`Retrying::create`](crate::retry) with a
//! probe that lists the open pull requests from the head into the base: one there means an
//! earlier attempt landed, and its reply is returned. Adding labels is safe to repeat, since a
//! label already on the item stays there once, and so is requesting reviewers, since a reviewer
//! already requested stays requested once.
//!
//! [`PullWrites::reply_and_resolve`] replies in a review thread and resolves it with one GraphQL
//! request of two mutations, and checks that GitHub's answer shows the thread resolved. A reply
//! repeated after it landed would post a second one, so the call reads the thread first: one
//! resolved with the reply as its last comment is done and nothing is sent, and one whose last
//! comment is the reply but that is still open, as a rerun after a refused resolve finds it, is
//! only resolved. Otherwise both mutations are sent as a create whose probe reads the thread the
//! same way: resolved with the reply last is landed, another last comment is not landed, and the
//! reply posted but the thread open cannot be told apart from a race, so the call ends there and
//! a rerun only resolves.

use std::sync::Arc;

use reqwest::StatusCode;
use serde_json::Value;

use mintswarm_domain::ids::PrNumber;
use mintswarm_domain::retry::{Exhausted, Failure, RetryPolicy};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;

use crate::labels::{labels_path, post_labels};
use crate::limit::ContentLimiter;
use crate::reads::{GraphQlReply, graphql_reply};
use crate::rest::{ClientError, GRAPHQL_PATH, Reply, Rest, check_names, path_segment};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// The mutation that replies in a review thread and then resolves it.
const REPLY_AND_RESOLVE: &str = concat!(
    "mutation($thread: ID!, $body: String!) {",
    " addPullRequestReviewThreadReply(input: {pullRequestReviewThreadId: $thread, body: $body})",
    " { comment { id } }",
    " resolveReviewThread(input: {threadId: $thread}) { thread { isResolved } } }",
);

/// The mutation that resolves a review thread whose reply is already posted.
const RESOLVE: &str = concat!(
    "mutation($thread: ID!) {",
    " resolveReviewThread(input: {threadId: $thread}) { thread { isResolved } } }",
);

/// The query a reply's probe reads the thread with: whether it is resolved, and its last
/// comment's body.
const THREAD_PROBE: &str = concat!(
    "query($thread: ID!) { node(id: $thread) { ... on PullRequestReviewThread {",
    " isResolved comments(last: 1) { nodes { body } } } } }",
);

/// Why a pull request or workflow-run call failed: opening, labelling, closing or reopening a
/// pull request, requesting its reviewers, answering a review thread, submitting or dismissing a review, or listing or
/// approving workflow runs. No variant carries a token or a body.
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
    /// The call kept failing transiently until its retries ran out; it may have landed, but not
    /// when it made no attempt, as when a rate limit's pause was too long to wait out.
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

/// Opens and labels the pull requests of one repository, and requests their reviewers.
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
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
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
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let sent = post_labels(&self.rest, &path, token, labels, gate).await;
        self.success(sent).map(|_| ())
    }

    /// Requests review of pull request `pr` from `logins`, and gives the users GitHub's answer
    /// names as requested, in its order. A login already requested stays requested once, so
    /// the call is safe to repeat. An answer without a `requested_reviewers` list of users with
    /// a `login` is [`PullWriteError::Unexpected`]; GitHub refusing a login, such as one with no
    /// access to the repository, is [`PullWriteError::Unprocessable`].
    pub async fn request_reviewers(
        &self,
        token: &Token,
        pr: PrNumber,
        logins: &[Login],
    ) -> Result<Vec<Login>, PullWriteError> {
        let path = format!(
            "/repos/{}/{}/pulls/{}/requested_reviewers",
            self.owner, self.repo, pr.0
        );
        let reviewers: Vec<&str> = logins.iter().map(|login| login.0.as_str()).collect();
        let request = serde_json::json!({ "reviewers": reviewers });
        self.limiter
            .first_grant(self.rest.total(), "POST", &path)
            .await?;
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        // Idempotent: requesting a reviewer already requested leaves them requested once.
        let sent = self
            .rest
            .post_idempotent_gated(&path, token, &request, gate)
            .await;
        let reply = self.success(sent)?;
        requested(&reply)
    }

    /// Replies `body` in the review thread `thread_id` (GraphQL's node id) and resolves the
    /// thread, in one GraphQL request, after one read of the thread: a thread already resolved
    /// with `body` as its last comment sends nothing more, and one whose last comment is `body`
    /// but that is still open is only resolved, so a rerun never posts a second reply.
    ///
    /// GitHub's answer must show the thread resolved, or the call is
    /// [`PullWriteError::Unexpected`]. A refused status is classed as every pull request write's
    /// is, a GraphQL error of type `FORBIDDEN` is [`PullWriteError::Refused`], one of type
    /// `NOT_FOUND` is [`PullWriteError::NotFound`], and any other [`PullWriteError::Unexpected`].
    pub async fn reply_and_resolve(
        &self,
        token: &Token,
        thread_id: &str,
        body: &str,
    ) -> Result<(), PullWriteError> {
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let sent = match self.thread_state(token, thread_id, body).await {
            // The reply is there and the thread resolved: an earlier run did it all.
            Some((true, true)) => return Ok(()),
            // The reply is there but the thread is open: resolve it only.
            Some((true, false)) => {
                let request = serde_json::json!({
                    "query": RESOLVE,
                    "variables": { "thread": thread_id },
                });
                self.limiter
                    .first_grant(self.rest.total(), "POST", GRAPHQL_PATH)
                    .await?;
                // Idempotent: resolving a resolved thread leaves it resolved.
                self.rest
                    .post_idempotent_gated(GRAPHQL_PATH, token, &request, gate)
                    .await
            }
            _ => {
                let request = serde_json::json!({
                    "query": REPLY_AND_RESOLVE,
                    "variables": { "thread": thread_id, "body": body },
                });
                self.limiter
                    .first_grant(self.rest.total(), "POST", GRAPHQL_PATH)
                    .await?;
                let probe: Probe<'_> =
                    Box::new(move || Box::pin(self.thread_probe(token, thread_id, body)));
                self.rest
                    .create(GRAPHQL_PATH, token, &request, probe, gate)
                    .await
            }
        };
        let reply = self.success(sent)?;
        let unexpected = || PullWriteError::Unexpected {
            endpoint: reply.endpoint.clone(),
        };
        match graphql_reply(&reply) {
            GraphQlReply::Data(data) => {
                if data.pointer("/resolveReviewThread/thread/isResolved")
                    == Some(&Value::Bool(true))
                {
                    Ok(())
                } else {
                    Err(unexpected())
                }
            }
            GraphQlReply::Errors(types) if types.iter().any(|kind| kind == "FORBIDDEN") => {
                Err(PullWriteError::Refused {
                    endpoint: reply.endpoint.clone(),
                })
            }
            GraphQlReply::Errors(types) if types.iter().any(|kind| kind == "NOT_FOUND") => {
                Err(PullWriteError::NotFound {
                    endpoint: reply.endpoint.clone(),
                })
            }
            GraphQlReply::Refused | GraphQlReply::Errors(_) | GraphQlReply::Unexpected => {
                Err(unexpected())
            }
        }
    }

    /// The thread as one read shows it: whether its last comment is `body`, and whether it is
    /// resolved; `None` when the read fails or cannot be read.
    async fn thread_state(
        &self,
        token: &Token,
        thread_id: &str,
        body: &str,
    ) -> Option<(bool, bool)> {
        let query = serde_json::json!({
            "query": THREAD_PROBE,
            "variables": { "thread": thread_id },
        });
        // A query changes nothing on GitHub.
        let reply = self
            .rest
            .post_idempotent(GRAPHQL_PATH, token, &query)
            .await
            .ok()?;
        let GraphQlReply::Data(data) = graphql_reply(&reply) else {
            return None;
        };
        let resolved = data.pointer("/node/isResolved").and_then(Value::as_bool)?;
        let last = data
            .pointer("/node/comments/nodes")
            .and_then(Value::as_array)
            .and_then(|nodes| nodes.last())
            .and_then(|node| node.get("body"))
            .and_then(Value::as_str);
        Some((
            last.is_some_and(|last| last.trim() == body.trim()),
            resolved,
        ))
    }

    /// Whether an earlier attempt of a reply landed: the thread resolved with `body` as its
    /// last comment is landed, answered as a resolved thread; a last comment that is not `body`
    /// is not landed; and anything else, a failed read included, cannot tell.
    async fn thread_probe(&self, token: &Token, thread_id: &str, body: &str) -> Landing {
        match self.thread_state(token, thread_id, body).await {
            Some((true, true)) => Landing::Landed(Reply {
                endpoint: format!("POST {GRAPHQL_PATH}"),
                status: StatusCode::OK,
                etag: None,
                rate_limited: false,
                retry_after: None,
                reset_wait: None,
                resource: crate::observe::RateResource::Graphql,
                next_page: None,
                date: None,
                body: br#"{"data":{"resolveReviewThread":{"thread":{"isResolved":true}}}}"#
                    .to_vec(),
                after_ambiguous: false,
            }),
            Some((false, _)) => Landing::NotLanded,
            Some((true, false)) | None => Landing::Unknown,
        }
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

/// The users a review request's answer names as requested.
fn requested(reply: &Reply) -> Result<Vec<Login>, PullWriteError> {
    let unexpected = || PullWriteError::Unexpected {
        endpoint: reply.endpoint.clone(),
    };
    let body = serde_json::from_slice::<Value>(&reply.body).map_err(|_| unexpected())?;
    body.get("requested_reviewers")
        .and_then(Value::as_array)
        .ok_or_else(unexpected)?
        .iter()
        .map(|user| {
            user.get("login")
                .and_then(Value::as_str)
                .map(|login| Login(login.to_owned()))
                .ok_or_else(unexpected)
        })
        .collect()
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
