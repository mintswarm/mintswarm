//! The review requests, reviews and dismissals of a pull request, read from its timeline with a
//! token the caller passes in.
//!
//! [`GitHubReads::read_review_timeline`] pages the REST `issues/{n}/timeline` and keeps the
//! `review_requested` events of a login, the `reviewed` events and the `review_dismissed` events,
//! in timeline order. A timeline longer than [`MAX_PAGES`](crate::MAX_PAGES) pages is
//! [`ReadError::TooManyPages`].

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{Login, ReviewTimelineEvent};
use serde_json::Value;

use crate::reads::{GitHubReads, ReadError, opt_str_at, str_at, u64_at, unexpected};
use crate::secret::Token;

impl GitHubReads {
    /// The review requests, reviews and dismissals of `pr`, in the order the timeline lists them.
    /// A request of a team, a review whose `user` is `null` and every other timeline entry are
    /// left out. A review without its state, and a dismissal without its review's id or earlier
    /// state, is [`ReadError::Unexpected`]; a dismissal without a commit, as of a review
    /// dismissed by hand, is read with none.
    pub async fn read_review_timeline(
        &self,
        token: &Token,
        pr: PrNumber,
    ) -> Result<Vec<ReviewTimelineEvent>, ReadError> {
        let path = format!("{}/timeline", self.issue_path(pr.0));
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .filter_map(|entry| review_event(entry, &endpoint).transpose())
            .collect()
    }
}

/// `entry` as a [`ReviewTimelineEvent`]; `None` for a request of a team, a review without a user
/// and any other timeline entry.
fn review_event(entry: &Value, endpoint: &str) -> Result<Option<ReviewTimelineEvent>, ReadError> {
    match entry.get("event").and_then(Value::as_str) {
        Some("review_requested") => match entry.get("requested_reviewer") {
            None | Some(Value::Null) => Ok(None),
            Some(reviewer) => Ok(Some(ReviewTimelineEvent::Requested {
                login: Login(str_at(reviewer, "login", endpoint)?),
            })),
        },
        Some("reviewed") => match entry.get("user") {
            None | Some(Value::Null) => Ok(None),
            Some(user) => Ok(Some(ReviewTimelineEvent::Reviewed {
                login: Login(str_at(user, "login", endpoint)?),
                state: str_at(entry, "state", endpoint)?,
            })),
        },
        Some("review_dismissed") => {
            let dismissed = entry
                .get("dismissed_review")
                .ok_or_else(|| unexpected(endpoint))?;
            Ok(Some(ReviewTimelineEvent::Dismissed {
                review: u64_at(dismissed, "review_id", endpoint)?,
                was: str_at(dismissed, "state", endpoint)?,
                commit: opt_str_at(dismissed, "dismissal_commit_id", endpoint)?.map(RevId),
            }))
        }
        _ => Ok(None),
    }
}
