//! The keeper's issue close: it closes an open work issue that a merged pull request delivered
//! without a closing reference, as completed, or that another issue replaced, as not planned,
//! once the session has recorded that decision as a keeper steer.
//!
//! [`close_issue`] reads and checks, in this order, and writes nothing until every check holds:
//!
//! 1. The issue. One already closed is left alone: [`Outcome::AlreadyClosed`] gives its reason.
//! 2. The record, the comment [`Request::record_id`] of the repository: it must be at
//!    [`Request::record_url`], by the keeper, and carry the steer marker on a line of its own.
//! 3. For [`Closing::Delivered`], the pull request: merged, with the work branch as its base. For
//!    [`Closing::Superseded`], the replacing issue: another issue, which must exist.
//!
//! It then posts the closing note, a keeper note keyed by [`KEY`] that cites the record and the
//! pull request or issue, and closes the issue with
//! [`Issues::set_issue_state`]: as [`CloseReason::Completed`] for a delivered close and
//! [`CloseReason::NotPlanned`] for a superseded one. That not-planned close is a work issue's,
//! not a decision's superseded state, which closes as a duplicate. A note the keeper already
//! posted on the issue with the same body, left by a run whose close failed, is reused rather
//! than posted again.

use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::tracker::{
    CloseReason, Comment, CommentReads, Comments, IssueState, Issues, Login, Reviews,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{NOTE_MARKER, STEER_MARKER};

use super::checks::steers::{body_lines, same_login};
use crate::tracker::{ReadFailure, ReadFailureKind};

/// The key line of the closing note, its second line after [`NOTE_MARKER`].
pub const KEY: &str = "<!-- mintswarm: issue closed -->";

/// How the issue is closed, and what it cites.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closing {
    /// A merged pull request delivered the issue's work: closed as completed.
    Delivered {
        /// The pull request.
        pr: PrNumber,
    },
    /// Another issue replaced it: closed as not planned.
    Superseded {
        /// The replacing issue.
        by: IssueNumber,
    },
}

/// What [`close_issue`] is asked to do.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The issue to close.
    pub issue: &'a IssueNumber,
    /// The repository, as `OWNER/NAME`.
    pub repository: &'a str,
    /// The record's URL, as the session gave it.
    pub record_url: &'a str,
    /// The record's comment id, as [`record_comment`] reads it from the URL.
    pub record_id: u64,
    /// How the issue is closed.
    pub closing: &'a Closing,
    /// The work branch a delivering pull request must be merged into.
    pub work_branch: &'a BranchName,
    /// The keeper's bot login, the record's author.
    pub keeper: &'a Login,
}

/// What [`close_issue`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The note is on the issue and the issue is closed.
    Closed {
        /// The reason it was closed for.
        reason: CloseReason,
        /// The closing note.
        comment: Comment,
    },
    /// The issue was closed already; nothing was written.
    AlreadyClosed {
        /// Its state reason, as the tracker gives it.
        state_reason: Option<String>,
    },
}

/// Why [`close_issue`] refused, having written nothing.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The record's comment is not in the repository.
    #[error("{repository} has no comment {id}, the record")]
    NoComment {
        /// The repository.
        repository: String,
        /// The comment id.
        id: u64,
    },
    /// The comment with the record's id is at another URL.
    #[error("comment {id} is at {found}, not at the record URL {expected}")]
    OtherUrl {
        /// The comment id.
        id: u64,
        /// The comment's URL.
        found: String,
        /// The record URL given.
        expected: String,
    },
    /// The record is not the keeper's.
    #[error("the record {url} is by {author}, not by the keeper {keeper}")]
    NotKeeper {
        /// The record URL.
        url: String,
        /// Its author.
        author: String,
        /// The keeper's login.
        keeper: String,
    },
    /// The record has no steer marker line.
    #[error("the record {url} carries no steer marker line")]
    NoSteerMarker {
        /// The record URL.
        url: String,
    },
    /// The delivering pull request is not merged.
    #[error("pull request #{pr} is not merged")]
    NotMerged {
        /// The pull request.
        pr: u64,
    },
    /// The delivering pull request's base is another branch.
    #[error("pull request #{pr} has the base {base}, not the work branch {work_branch}")]
    OtherBase {
        /// The pull request.
        pr: u64,
        /// Its base branch.
        base: String,
        /// The work branch.
        work_branch: String,
    },
    /// The replacing issue does not exist.
    #[error("there is no issue #{by} to close #{issue} as replaced by")]
    NoSupersedingIssue {
        /// The issue being closed.
        issue: u64,
        /// The replacing issue.
        by: u64,
    },
    /// The replacing issue is the issue being closed.
    #[error("#{issue} cannot be replaced by itself")]
    SupersedesItself {
        /// The issue.
        issue: u64,
    },
}

/// Why [`close_issue`] did not close the issue.
#[derive(Debug, thiserror::Error)]
pub enum CloseError<E: std::error::Error + 'static> {
    /// A check refused; nothing was written.
    #[error("refused: {0}")]
    Refused(Refusal),
    /// A read or a write failed. One after the note leaves the note posted and the issue open;
    /// running again reuses the note and closes the issue.
    #[error(transparent)]
    Tracker(E),
}

/// The issue number and comment id of `url` when it is
/// `https://github.com/<repo>/issues/M#issuecomment-ID` or
/// `https://github.com/<repo>/pull/M#issuecomment-ID`, the repository compared ASCII
/// case-insensitively; `None` otherwise. Whether the comment is the one the URL names is left to
/// [`close_issue`]'s URL check.
pub fn record_comment(url: &str, repo: &str) -> Option<(u64, u64)> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (path, fragment) = rest.split_once('#')?;
    let (named, number) = path
        .split_once("/issues/")
        .or_else(|| path.split_once("/pull/"))?;
    if !named.eq_ignore_ascii_case(repo) {
        return None;
    }
    let id = fragment.strip_prefix("issuecomment-")?;
    Some((positive(number)?, positive(id)?))
}

/// `text` as a number of 1 or more, when it is all ASCII digits.
fn positive(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|n| *n > 0)
}

/// Closes `request.issue` on `tracker` as the module doc says.
///
/// # Errors
///
/// [`CloseError::Refused`] when a check refuses, with nothing written, and
/// [`CloseError::Tracker`] when a read or a write fails.
pub async fn close_issue<T>(
    tracker: &T,
    request: &Request<'_>,
) -> Result<Outcome, CloseError<T::Error>>
where
    T: Issues + CommentReads + Comments + Reviews,
    T::Error: ReadFailure,
{
    let read = tracker
        .read_issue(request.issue.clone(), None)
        .await
        .map_err(CloseError::Tracker)?;
    if !read.issue.state.eq_ignore_ascii_case("open") {
        return Ok(Outcome::AlreadyClosed {
            state_reason: read.issue.state_reason,
        });
    }
    check_record(
        tracker,
        &RecordRef {
            repository: request.repository,
            record_url: request.record_url,
            record_id: request.record_id,
            keeper: request.keeper,
        },
    )
    .await?;
    let (reason, line) = match request.closing {
        Closing::Delivered { pr } => (
            CloseReason::Completed,
            delivered(tracker, request, pr).await?,
        ),
        Closing::Superseded { by } => (
            CloseReason::NotPlanned,
            superseded(tracker, request, by).await?,
        ),
    };
    let body = format!(
        "{NOTE_MARKER}\n{KEY}\n\n{line}\n\nThe decision: {}\n",
        request.record_url
    );
    let posted = read
        .comments
        .iter()
        .rev()
        .find(|comment| {
            same_login(&comment.author, request.keeper)
                && comment.body.trim_end() == body.trim_end()
        })
        .cloned();
    let comment = match posted {
        Some(comment) => comment,
        None => tracker
            .post_comment(request.issue.clone(), body)
            .await
            .map_err(CloseError::Tracker)?,
    };
    tracker
        .set_issue_state(request.issue.clone(), IssueState::Closed(reason))
        .await
        .map_err(CloseError::Tracker)?;
    Ok(Outcome::Closed { reason, comment })
}

/// The keeper's Q&A record a keeper action is asked on, as [`check_record`] checks it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RecordRef<'a> {
    /// The repository, as `OWNER/NAME`.
    pub(crate) repository: &'a str,
    /// The record's URL, as the session gave it.
    pub(crate) record_url: &'a str,
    /// The record's comment id, as [`record_comment`] reads it from the URL.
    pub(crate) record_id: u64,
    /// The keeper's bot login, the record's author.
    pub(crate) keeper: &'a Login,
}

/// Checks the record: the comment of its id is at its URL, by the keeper, with the steer marker.
pub(crate) async fn check_record<T>(
    tracker: &T,
    request: &RecordRef<'_>,
) -> Result<(), CloseError<T::Error>>
where
    T: CommentReads,
{
    let refuse = |refusal| Err(CloseError::Refused(refusal));
    let Some(record) = tracker
        .read_comment(request.record_id)
        .await
        .map_err(CloseError::Tracker)?
    else {
        return refuse(Refusal::NoComment {
            repository: request.repository.to_owned(),
            id: request.record_id,
        });
    };
    if !record.url.eq_ignore_ascii_case(request.record_url) {
        return refuse(Refusal::OtherUrl {
            id: request.record_id,
            found: record.url,
            expected: request.record_url.to_owned(),
        });
    }
    if !same_login(&record.author, request.keeper) {
        return refuse(Refusal::NotKeeper {
            url: request.record_url.to_owned(),
            author: record.author.0,
            keeper: request.keeper.0.clone(),
        });
    }
    if !body_lines(&record.body)
        .iter()
        .any(|line| line.trim() == STEER_MARKER)
    {
        return refuse(Refusal::NoSteerMarker {
            url: request.record_url.to_owned(),
        });
    }
    Ok(())
}

/// Checks the delivering pull request and gives the note's line.
async fn delivered<T>(
    tracker: &T,
    request: &Request<'_>,
    pr: &PrNumber,
) -> Result<String, CloseError<T::Error>>
where
    T: Reviews,
{
    let pull = tracker
        .read_pull(pr.clone())
        .await
        .map_err(CloseError::Tracker)?;
    if !pull.merged {
        return Err(CloseError::Refused(Refusal::NotMerged { pr: pr.0 }));
    }
    if pull.base != *request.work_branch {
        return Err(CloseError::Refused(Refusal::OtherBase {
            pr: pr.0,
            base: pull.base.0,
            work_branch: request.work_branch.0.clone(),
        }));
    }
    let commit = pull
        .merge_commit
        .map_or(String::new(), |sha| format!(" as {}", sha.0));
    Ok(format!(
        "Closed as completed: delivered by #{} ({}), merged into {}{commit}.",
        pr.0, pull.url, request.work_branch.0
    ))
}

/// Checks the replacing issue and gives the note's line.
async fn superseded<T>(
    tracker: &T,
    request: &Request<'_>,
    by: &IssueNumber,
) -> Result<String, CloseError<T::Error>>
where
    T: Issues,
    T::Error: ReadFailure,
{
    if by == request.issue {
        return Err(CloseError::Refused(Refusal::SupersedesItself {
            issue: by.0,
        }));
    }
    let replacing = match tracker.read_issue(by.clone(), None).await {
        Ok(read) => read.issue,
        Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
            return Err(CloseError::Refused(Refusal::NoSupersedingIssue {
                issue: request.issue.0,
                by: by.0,
            }));
        }
        Err(error) => return Err(CloseError::Tracker(error)),
    };
    Ok(format!(
        "Closed as not planned: replaced by #{} ({}).",
        by.0, replacing.url
    ))
}
