//! A commit's merged pull request, its opener and merger, and its reviews as they stood at the
//! merge, for the ownership rule (R20), with a token the caller passes in.
//!
//! [`GitHubReads::read_commit_pulls`] pages the REST `commits/{sha}/pulls`,
//! [`GitHubReads::read_review_states`] pages `issues/{n}/timeline` for its reviews and
//! dismissals with their ids and times, and [`GitHubReads::read_merged_change`] composes them
//! with [`GitHubReads::read_pull`] into the commit's
//! [`MergedChange`](mintswarm_domain::auth::MergedChange). Each needs only the pull requests read
//! that [`GitHubReads::permissions`] holds.

use mintswarm_domain::auth::{MergedChange, TimedReviewEvent, reviews_at_merge};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use serde_json::Value;

use crate::reads::{GitHubReads, ReadError, opt_utc_at, str_at, u64_at, unexpected, utc_at};
use crate::rest::path_segment;
use crate::secret::Token;

/// A pull request GitHub lists for a commit: the merged one that introduced it, or one that
/// holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitPull {
    pub number: PrNumber,
    /// The branch it merges into.
    pub base: BranchName,
    /// When it was merged, as `YYYY-MM-DDTHH:MM:SSZ`; `None` unless it was.
    pub merged_at: Option<String>,
}

impl GitHubReads {
    /// The pull requests GitHub lists for `commit`, in its order.
    pub async fn read_commit_pulls(
        &self,
        token: &Token,
        commit: &RevId,
    ) -> Result<Vec<CommitPull>, ReadError> {
        let path = format!(
            "{}/commits/{}/pulls",
            self.repo_path(),
            path_segment(&commit.0)
        );
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .map(|pull| {
                let base = pull.get("base").ok_or_else(|| unexpected(&endpoint))?;
                Ok(CommitPull {
                    number: PrNumber(u64_at(pull, "number", &endpoint)?),
                    base: BranchName(str_at(base, "ref", &endpoint)?),
                    merged_at: opt_utc_at(pull, "merged_at", &endpoint)?,
                })
            })
            .collect()
    }

    /// The reviews and dismissals of `pr`, in timeline order, each with its review's id and its
    /// time. A review whose `user` is `null` and every other timeline entry are left out; a
    /// review without its id, state or submission time, and a dismissal without its review's
    /// id, earlier state or time, is [`ReadError::Unexpected`].
    pub async fn read_review_states(
        &self,
        token: &Token,
        pr: PrNumber,
    ) -> Result<Vec<TimedReviewEvent>, ReadError> {
        let path = format!("{}/timeline", self.issue_path(pr.0));
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .filter_map(|entry| timed_review_event(entry, &endpoint).transpose())
            .collect()
    }

    /// The merged pull request whose merge commit `commit` is, with its opener, its merger and
    /// its reviews at the merge; `None` when GitHub lists none, as for a direct push, and when
    /// none of those listed has `commit` as its merge commit, as for any but the last commit of
    /// a rebase merge, which the ownership rule then does not count. Of the
    /// pull requests listed with a merge time, in GitHub's order, the first that is merged with
    /// `commit` as its merge commit is taken. One that is merged without a merge time is
    /// [`ReadError::Unexpected`].
    pub async fn read_merged_change(
        &self,
        token: &Token,
        commit: &RevId,
    ) -> Result<Option<MergedChange>, ReadError> {
        for listed in self.read_commit_pulls(token, commit).await? {
            if listed.merged_at.is_none() {
                continue;
            }
            let pull = self.read_pull(token, listed.number).await?;
            if !pull.merged || pull.merge_commit.as_ref() != Some(commit) {
                continue;
            }
            let merged_at = pull.merged_at.ok_or_else(|| {
                unexpected(&format!("GET {}/pulls/{}", self.repo_path(), pull.number.0))
            })?;
            let events = self.read_review_states(token, pull.number.clone()).await?;
            return Ok(Some(MergedChange {
                pull: pull.number,
                author: pull.author,
                merged_by: pull.merged_by,
                reviews: reviews_at_merge(&events, &merged_at),
            }));
        }
        Ok(None)
    }
}

/// `entry` as a [`TimedReviewEvent`]; `None` for a review without a user and any other timeline
/// entry.
fn timed_review_event(
    entry: &Value,
    endpoint: &str,
) -> Result<Option<TimedReviewEvent>, ReadError> {
    match entry.get("event").and_then(Value::as_str) {
        Some("reviewed") => match entry.get("user") {
            None | Some(Value::Null) => Ok(None),
            Some(user) => Ok(Some(TimedReviewEvent::Reviewed {
                review: u64_at(entry, "id", endpoint)?,
                reviewer: Login(str_at(user, "login", endpoint)?),
                state: str_at(entry, "state", endpoint)?,
                submitted_at: utc_at(entry, "submitted_at", endpoint)?,
            })),
        },
        Some("review_dismissed") => {
            let dismissed = entry
                .get("dismissed_review")
                .ok_or_else(|| unexpected(endpoint))?;
            Ok(Some(TimedReviewEvent::Dismissed {
                review: u64_at(dismissed, "review_id", endpoint)?,
                was: str_at(dismissed, "state", endpoint)?,
                at: utc_at(entry, "created_at", endpoint)?,
            }))
        }
        _ => Ok(None),
    }
}
