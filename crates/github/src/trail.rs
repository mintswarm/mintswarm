//! The fact backfill's reads of the GitHub trail, with a token the caller passes in: an issue's
//! sub-issue and blocked-by link events, the pull requests into a base branch updated since a
//! time, and a branch's commits since a time.
//!
//! - [`GitHubReads::read_link_events`] pages `issues/{n}/timeline` and keeps, in timeline order,
//!   the events on the side that holds the link: `sub_issue_added` and `sub_issue_removed`, whose
//!   `sub_issue` names the child, on the parent, and `blocked_by_added` and
//!   `blocked_by_removed`, whose `blocked_by` names the blocker, on the blocked issue. Every other
//!   entry is left out, the child's `parent_issue_*` and the blocker's `blocking_*` events among
//!   them.
//! - [`GitHubReads::list_pulls_since`] pages `pulls?state=all&base=<base>&sort=updated&
//!   direction=desc` and stops after the first page that holds an entry updated before the time.
//! - [`GitHubReads::list_branch_commits`] pages `commits?sha=<branch>&since=<time>`.

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::trail::{BranchCommit, LinkEvent, LinkEventKind, LinkedIssue};
use mintswarm_domain::vcs::BranchName;
use serde_json::Value;

use crate::pulls::{PullSummary, map_pull_summary};
use crate::reads::{GitHubReads, ReadError, str_at, u64_at, unexpected, utc_at};
use crate::rest::path_segment;
use crate::secret::Token;

impl GitHubReads {
    /// The sub-issue and blocked-by link events of `issue` on its own side of each link, in the
    /// order its timeline lists them, as the module doc describes. An event without its time or
    /// the issue it names is [`ReadError::Unexpected`], and a timeline longer than
    /// [`MAX_PAGES`](crate::MAX_PAGES) pages [`ReadError::TooManyPages`].
    pub async fn read_link_events(
        &self,
        token: &Token,
        issue: IssueNumber,
    ) -> Result<Vec<LinkEvent>, ReadError> {
        let path = format!("{}/timeline", self.issue_path(issue.0));
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .filter_map(|entry| link_event(entry, &endpoint).transpose())
            .collect()
    }

    /// The pull requests of any state whose base is `base` and that were updated at or after
    /// `since`, a `YYYY-MM-DDTHH:MM:SSZ` time, most recently updated first. Pages are read until
    /// one holds an entry updated before `since`, and no later page is asked for.
    pub async fn list_pulls_since(
        &self,
        token: &Token,
        base: &BranchName,
        since: &str,
    ) -> Result<Vec<PullSummary>, ReadError> {
        let path = format!(
            "{}/pulls?state=all&base={}&sort=updated&direction=desc",
            self.repo_path(),
            path_segment(&base.0)
        );
        let endpoint = format!("GET {path}");
        let before = |entry: &Value| {
            entry
                .get("updated_at")
                .and_then(Value::as_str)
                .is_some_and(|updated| updated < since)
        };
        let mut pulls = Vec::new();
        for entry in self.get_paged_until(token, &path, before).await? {
            let pull = map_pull_summary(&entry, &endpoint)?;
            if pull.updated_at.as_str() >= since {
                pulls.push(pull);
            }
        }
        Ok(pulls)
    }

    /// The commits of `branch` since `since`, a `YYYY-MM-DDTHH:MM:SSZ` time, in the order GitHub
    /// lists them, newest first. A commit without its id, message or committer date is
    /// [`ReadError::Unexpected`].
    pub async fn list_branch_commits(
        &self,
        token: &Token,
        branch: &BranchName,
        since: &str,
    ) -> Result<Vec<BranchCommit>, ReadError> {
        let path = format!(
            "{}/commits?sha={}&since={}",
            self.repo_path(),
            path_segment(&branch.0),
            path_segment(since)
        );
        let endpoint = format!("GET {path}");
        self.get_paged(token, &path, None)
            .await?
            .iter()
            .map(|entry| {
                let commit = entry.get("commit").ok_or_else(|| unexpected(&endpoint))?;
                let committer = commit
                    .get("committer")
                    .ok_or_else(|| unexpected(&endpoint))?;
                Ok(BranchCommit {
                    sha: str_at(entry, "sha", &endpoint)?,
                    message: str_at(commit, "message", &endpoint)?,
                    committed_at: utc_at(committer, "date", &endpoint)?,
                })
            })
            .collect()
    }
}

/// `entry` as a [`LinkEvent`]; `None` for any entry that is not one of the four kept events.
fn link_event(entry: &Value, endpoint: &str) -> Result<Option<LinkEvent>, ReadError> {
    let (kind, field) = match entry.get("event").and_then(Value::as_str) {
        Some("sub_issue_added") => (LinkEventKind::SubIssueAdded, "sub_issue"),
        Some("sub_issue_removed") => (LinkEventKind::SubIssueRemoved, "sub_issue"),
        Some("blocked_by_added") => (LinkEventKind::BlockedByAdded, "blocked_by"),
        Some("blocked_by_removed") => (LinkEventKind::BlockedByRemoved, "blocked_by"),
        _ => return Ok(None),
    };
    let other = entry.get(field).ok_or_else(|| unexpected(endpoint))?;
    let repository = other
        .get("repository")
        .ok_or_else(|| unexpected(endpoint))?;
    let actor = match entry.get("actor") {
        None | Some(Value::Null) => None,
        Some(user) => Some(Login(str_at(user, "login", endpoint)?)),
    };
    Ok(Some(LinkEvent {
        kind,
        other: LinkedIssue {
            repository: str_at(repository, "full_name", endpoint)?,
            number: IssueNumber(u64_at(other, "number", endpoint)?),
        },
        at: utc_at(entry, "created_at", endpoint)?,
        actor,
    }))
}
