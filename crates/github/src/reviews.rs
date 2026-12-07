//! Submitting a review on a pull request, pinned to a commit, with a token the caller passes
//! in, design #634 §11.1 and W8.
//!
//! GitHub answers a submission with the review it made, so the call returns that review with
//! its `id` (R16). A submission repeated after it landed would make a second review, so it is
//! sent as [`Retrying::create`](crate::retry) with a probe that lists the pull request's
//! reviews: one by the same author, on the same commit, with the same body and state, means an
//! earlier attempt landed, and it is returned instead of a second one. Two deliberately
//! identical reviews by one author on one commit are therefore taken as one. Each attempt
//! takes a grant of the [`ContentLimiter`] first.

use std::sync::Arc;

use serde_json::Value;

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::tracker::{Login, Review};

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::pulls::map_review;
use crate::reads::{MAX_PAGES, PER_PAGE};
use crate::rest::{ClientError, Reply, Rest, check_names};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// What a review says of the pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewEvent {
    /// Approves the changes.
    Approve,
    /// Asks for changes.
    RequestChanges,
    /// Comments without approving or asking for changes.
    Comment,
}

impl ReviewEvent {
    /// The `event` a submission sends.
    fn sent(self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::RequestChanges => "REQUEST_CHANGES",
            Self::Comment => "COMMENT",
        }
    }

    /// The `state` GitHub then shows on the review.
    fn state(self) -> &'static str {
        match self {
            Self::Approve => "APPROVED",
            Self::RequestChanges => "CHANGES_REQUESTED",
            Self::Comment => "COMMENTED",
        }
    }
}

/// One review submission: what the probe compares a listed review with.
struct Submission<'a> {
    pr: PrNumber,
    commit: &'a RevId,
    event: ReviewEvent,
    body: &'a str,
    author: &'a Login,
}

/// Submits reviews on the pull requests of one repository.
#[derive(Debug)]
pub struct ReviewWrites {
    rest: Rest,
    owner: String,
    repo: String,
    limiter: Arc<ContentLimiter>,
}

impl ReviewWrites {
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

    /// The reviews permissions: writing pull requests, and reading the repository's metadata
    /// (R12), as GitHub's reviews endpoints
    /// (<https://docs.github.com/en/rest/pulls/reviews>) ask.
    pub fn permissions() -> Permissions {
        Permissions::write(["pull_requests"]).and(Permissions::read(["metadata"]))
    }

    /// Submits a review of pull request `pr` on `commit`, saying `event` with `body`, and
    /// returns the review GitHub made, with its id.
    ///
    /// `author` is the login the token acts as: the bot login for an installation token, the
    /// user's for a user token. The probe matches on it, so a wrong one makes an ambiguous
    /// attempt look unlanded and send again. GitHub refuses approving or asking for changes on
    /// one's own pull request with a 422, which is [`PullWriteError::Unprocessable`].
    pub async fn submit(
        &self,
        token: &Token,
        pr: PrNumber,
        commit: &RevId,
        event: ReviewEvent,
        body: &str,
        author: &Login,
    ) -> Result<Review, PullWriteError> {
        let path = self.reviews_path(&pr);
        let request = serde_json::json!({
            "commit_id": commit.0,
            "body": body,
            "event": event.sent(),
        });
        let submission = Submission {
            pr,
            commit,
            event,
            body,
            author,
        };
        let submission = &submission;
        self.grant().await;
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, submission)));
        // Every attempt is a content-creating request, so each takes a grant of its own.
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self.rest.create(&path, token, &request, probe, gate).await;
        let reply = pull_write_success(&self.limiter, created)?;
        let unexpected = || PullWriteError::Unexpected {
            endpoint: reply.endpoint.clone(),
        };
        let value = serde_json::from_slice::<Value>(&reply.body).map_err(|_| unexpected())?;
        map_review(&value, &reply.endpoint).map_err(|_| unexpected())
    }

    /// Whether an earlier attempt of `submission` landed: the last review in the pull
    /// request's list, read [`PER_PAGE`] a page, by the author, on the commit, with the body
    /// and the state, is landed and is the reply; none is not landed; and a failed or
    /// unreadable read, or a list longer than [`MAX_PAGES`] pages, cannot tell.
    async fn probe(&self, token: &Token, submission: &Submission<'_>) -> Landing {
        let path = self.reviews_path(&submission.pr);
        let mut found: Option<(Reply, Value)> = None;
        for number in 1..=MAX_PAGES {
            let page = format!("{path}?per_page={PER_PAGE}&page={number}");
            let Ok(reply) = self.rest.get(&page, token, None).await else {
                return Landing::Unknown;
            };
            if !reply.status.is_success() {
                return Landing::Unknown;
            }
            let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&reply.body) else {
                return Landing::Unknown;
            };
            let last = !reply.next_page.unwrap_or(items.len() >= PER_PAGE);
            if let Some(entry) = items
                .into_iter()
                .rev()
                .find(|item| matches(item, submission))
            {
                found = Some((reply.clone(), entry));
            }
            if last {
                return match found {
                    None => Landing::NotLanded,
                    Some((reply, entry)) => match serde_json::to_vec(&entry) {
                        Ok(body) => Landing::Landed(Reply { body, ..reply }),
                        Err(_) => Landing::Unknown,
                    },
                };
            }
        }
        Landing::Unknown
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }

    fn reviews_path(&self, pr: &PrNumber) -> String {
        format!("/repos/{}/{}/pulls/{}/reviews", self.owner, self.repo, pr.0)
    }
}

/// Whether the listed review `item` is `submission`: the same author login, ignoring case, and
/// the same commit, body and state. A review listed without a body has an empty one.
fn matches(item: &Value, submission: &Submission<'_>) -> bool {
    let text = |key: &str| item.get(key).and_then(Value::as_str);
    let login = item
        .get("user")
        .and_then(|user| user.get("login"))
        .and_then(Value::as_str);
    login.is_some_and(|login| login.eq_ignore_ascii_case(&submission.author.0))
        && text("commit_id") == Some(submission.commit.0.as_str())
        && text("body").unwrap_or_default() == submission.body
        && text("state") == Some(submission.event.state())
}
