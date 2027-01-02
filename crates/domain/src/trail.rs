//! The GitHub trail's link events and work-branch commits, as `crates/github` reads them for the
//! fact backfill and `mintswarm_rules::trail` turns them into facts.
//!
//! - [`LinkEvent`]: one sub-issue or blocked-by link added or removed, from the side that holds
//!   the link: the parent for a sub-issue, the blocked issue for a blocker;
//! - [`BranchCommit`]: one commit of the work branch, with its whole message.

use crate::ids::IssueNumber;
use crate::tracker::Login;

/// What a [`LinkEvent`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkEventKind {
    /// A sub-issue was added to the issue: GitHub's `sub_issue_added`.
    SubIssueAdded,
    /// A sub-issue was removed from the issue: GitHub's `sub_issue_removed`.
    SubIssueRemoved,
    /// A blocker was added to the issue: GitHub's `blocked_by_added`.
    BlockedByAdded,
    /// A blocker was removed from the issue: GitHub's `blocked_by_removed`.
    BlockedByRemoved,
}

/// The issue at the other end of a link.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct LinkedIssue {
    /// Its repository, as `owner/name`.
    pub repository: String,
    /// Its number.
    pub number: IssueNumber,
}

/// A sub-issue or blocked-by link added to or removed from an issue, read from its timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkEvent {
    /// What happened.
    pub kind: LinkEventKind,
    /// The sub-issue, or the blocker.
    pub other: LinkedIssue,
    /// When, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub at: String,
    /// Who did it; `None` when the timeline names nobody.
    pub actor: Option<Login>,
}

/// A commit of a branch, as a listing of its commits shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchCommit {
    /// Its full id.
    pub sha: String,
    /// Its whole message.
    pub message: String,
    /// When it was committed, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub committed_at: String,
}
