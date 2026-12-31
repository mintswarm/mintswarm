//! The keeper's merge of a factory pull request, design #548 §8: it turns
//! [`evaluate`]'s verdict on the caller's [`Facts`] into the keeper's
//! writes, the Approve hints, the merge refusal, the merge-ready record, the squash merge and
//! the release of the pull request's assignees, each made once.
//!
//! [`merge`] evaluates the facts itself, so nothing is minted unless `merge_ready` holds, and
//! works in this order:
//!
//! 1. Every Approve command comment gets the hint reply ([`pr_hint`]), pointing at the review,
//!    unless a keeper comment already answers it, on every path, a merged pull request's
//!    included. A merge never follows from a comment: only the reviews decide.
//! 2. A pull request that is merged already is the completion pass: when a keeper merge-ready
//!    record names its head, its assignees are released and it is [`Outcome::Merged`], its head
//!    branch read once, with no retry since the merge is older than this run (step 9);
//!    otherwise it is [`Outcome::NotReady`]. Nothing else is posted.
//! 3. A pull request that is not `merge_ready` gets the merge refusal ([`merge_refused`]) only
//!    when a person's approval is in play, an open pull request with an `APPROVED` review whose
//!    author is no bot, and is [`Outcome::NotReady`]. Nothing is minted.
//! 4. The loop bound, for a pipeline pull request ([`is_pipeline_pull`] over
//!    [`Request::bees`]) only: when the keeper's latest merge refusal at the head is the
//!    one-reason refusal for [`Reason::NotMergeable`] or for [`Reason::LandingCheckNotPosted`],
//!    and no person's `APPROVED` review was submitted after it, the run is
//!    [`Outcome::NotReady`] with that reason, and nothing is read, posted, minted or merged.
//!    Every keeper check-run write completes a check suite, which plans another evaluation, so
//!    without it a refused merge would post, fail and set the check back again and again. A
//!    newer approval lifts the bound for one run, and a push gives a new head whose refusals do
//!    not match. A lifted run that fails the same way posts its refusal again, so the latest
//!    refusal is dated at the last attempt and each newer approval buys exactly one attempt.
//! 5. A `merge_ready` pull request is read again, waiting as the land operation does while GitHub
//!    has not worked out whether it is mergeable. A head other than the evaluated one is
//!    [`Outcome::HeadMoved`], refused with [`Reason::HeadNotApproved`]. Otherwise every fact
//!    [`evaluate`] judges is read again: the linked issue, its `msw-state` and its intake trust, the reviews, the
//!    review threads, the requested reviewers, the approval groups (the CODEOWNERS file at the
//!    base branch's current tip over the changed files), each approver's role, and the check runs,
//!    the check suites and the statuses at the head, through the reader [`read`] shares. Only the
//!    base config is kept from the
//!    caller (the repository, the base branch, its required CI checks, `tracker.ingest` and the
//!    `approve_pr` and `merge` rows) with the caller's `same_shape`. [`evaluate`] runs again on those fresh facts; its
//!    reasons, and [`Reason::ChangedDuringChecks`] when a field of the pull request the land
//!    operation compares changed or the base branch's tip is no longer [`Request::base_rev`], are
//!    refused as [`Outcome::Refused`]. The keeper bypasses the
//!    ruleset, so GitHub does not check its merge again: no record, token or merge follows a
//!    fresh refusal.
//! 6. The merge-ready record ([`merge_ready`]) names the head, the approving reviews and the
//!    checks guard 5 judges; it is not posted again when a keeper record already names the head.
//! 7. Through the land operation's squash, in this order: one merge token; on a pipeline pull
//!    request, `mintswarm/landing` set to `success` on the head as the keeper
//!    ([`landing_success`]), unless the keeper's own run in the re-read's check runs is already
//!    `success`, with one retry; the squash merge pinned to the head and titled `TITLE (#PR)`;
//!    and the token dropped. A post refused for good is [`Outcome::Refused`]
//!    ([`Reason::LandingCheckNotPosted`]) with the merge refusal, and one that may clear is
//!    [`MergeError::LandingCheck`], tried again by the queue; neither asks for a merge. A head
//!    that moved is [`Outcome::HeadMoved`] and a merge GitHub refuses is [`Outcome::Refused`]
//!    ([`Reason::NotMergeable`]), both with the merge refusal. After a post, a merge that lands
//!    nothing sets the check back to its earlier state, or `action_required` when the head had
//!    no keeper run. A failure that may have landed is answered by the read-back, never by a
//!    second merge.
//! 8. The read-back: merged at the recorded head is [`Outcome::Merged`], and the pull request's
//!    assignees are released; merged at another head is [`Outcome::MergedAtOtherHead`], and they
//!    are not. A release that fails after this run's merge is no error, so what the merge landed
//!    ([`Report::landed`]) is kept: the outcome stays [`Outcome::Merged`], the line gets
//!    `release: failed` and `release_error`, and [`Report::retry`] asks for another attempt,
//!    whose completion pass (step 2) releases them.
//! 9. Both merged outcomes carry what became of the head branch ([`HeadBranch`]), read as the
//!    land operation's squash reads it: deleted, kept at a commit, or unknown for a read that
//!    failed. The merge stands whatever is found.
//!
//! A merge refusal is posted once per head and reason set: it is skipped only when the keeper's
//! latest merge refusal at that head, the last of [`Facts::comments`] in host order, was for the
//! same reasons and the same missing required CI checks. Both are compared by the refusal's
//! stable line ([`RefusalLine`]), which holds the reasons' names and the whole check names, so the
//! wording is never read. A refusal posted before refusals carried the line is compared with the
//! text it would have had then ([`old_merge_refusal`] of each reason's [`Reason::summary`], a
//! reader copy), with CRLF read as LF and trailing whitespace trimmed. The one exception is the
//! repeat after a lifted loop bound (step 4), posted again with the same line. For people, the
//! default templates `merge-refused.md` and `merge-reason.md` list each reason by its name, the
//! missing required CI check names after a missing required CI check, and after an untrusted
//! issue what makes it pass: a trusted actor sets its trusted label, and a label that is already
//! there is removed and set again. A default template that does not render fails the run as a
//! post that fails does ([`MergeError::Render`]), the same for the merge-ready record and the
//! pull request hint. Each posted refusal is
//! reported as the [`Report::refusal`] ([`Refusal`]), with the posted comment's id, and a skipped
//! one is not, so a caller that streams refusals streams each post once.
//!
//! The job table (`mintswarm_proto::job::table`, from the `ReviewPr` wait) takes the outcome so:
//!
//! - [`Outcome::Merged`]: `PrApproved` on `MergeReady`, then `Merged` on `MergedHeadMatches`;
//! - [`Outcome::MergedAtOtherHead`]: `PrApproved`, then `Merged` on `MergedHeadDiffers`,
//!   escalated as `MergedHeadMismatch`;
//! - [`Outcome::HeadMoved`] after the record: `PrApproved`, then `HeadMoved`, back to `ReviewPr`;
//! - [`Outcome::Refused`] after the record: `PrApproved`, then `MergeRefused`, escalated;
//! - a refusal before the record, and [`Outcome::NotReady`]: no event; the job stays in
//!   `ReviewPr`, and the next evaluation decides.
//!
//! Only step 8's merge at the recorded head reports what it landed ([`Report::landed`],
//! [`Landed`]): the pull request, its read-back `merged_at` and body, the linked issue with its
//! kind, labels and creation time, and the latest `APPROVED` review of the re-read by
//! `submitted_at`, which the plane's merge facts are built from. The completion pass, a merge at
//! another head and every refusal report none.
//!
//! Each run also gives one JSON line ([`Report::line`]), whose `head_branch` is the head branch's
//! fact for a merged outcome (`deleted`, `kept` or `unknown`) and `null` for any other, and whose
//! `landing_check` says what became of `mintswarm/landing` on the head: `kept`, `posted`,
//! `restored`, `restore_failed`, `left` (someone else changed the check meanwhile, and it was not
//! set back), `not_posted`, or `null` when the success post did not run. On an exit with
//! an error, a restore that fails shows only in the `landing_check_restore_failed` log event, and
//! a check left as it is only in `landing_check_left`.

use std::time::Duration;

use std::collections::BTreeMap;

use mintswarm_config::ActionTrust;
use mintswarm_domain::approval::{self, ApprovalGroup};
use mintswarm_domain::codeowners;
use mintswarm_domain::field::{FieldError, FieldRead, FieldRef};
use mintswarm_domain::hosting::{RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    Assignments, CheckRun, CheckState, CheckSuite, CodeOwners, Collaborators, CombinedStatus,
    Comment, Comments, Fields, Issue, IssueType, Issues, LabelHistory, Login, Merges, PullDetail,
    RepoRole, RequestedReviewers, Review, ReviewRequests, ReviewThread, ReviewTimeline, Reviews,
    is_bot, skips_keeper_check,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_rules::render::decision::{
    Marker, RefusalLine, answer_of, merge_ready, merge_ready_head, merge_refused,
    old_merge_refusal, pr_hint, read as read_marker, refusal_line,
};
use mintswarm_rules::render::message::Messages;
use serde_json::{Value, json};

use super::checks::{self, Facts, LinkedIssue, Reason, evaluate};
use super::land::{
    HeadBranch, LandError, MergeTokens, Squashed, head_branch, settled, snapshot, squash,
};
use super::landing_success::{self, LandingCheck, OnWait};
use super::pipeline_pull::is_pipeline_pull;
use crate::tracker::{CheckRunPosts, PullConversations, is_eligible};
use crate::trust_permissions::TrustRule;

/// What [`merge`] is asked to do.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// The facts the caller read, the keeper's own earlier comments among
    /// [`Facts::comments`], and the heads the approved shape joins to the head as `same_shape`.
    /// A login whose review the caller just requested again
    /// ([`rerequest`](super::rerequest)) counts among [`Facts::requested`].
    pub facts: Facts<'a>,
    /// The keeper's bot login: the comments it wrote are its own.
    pub keeper: &'a Login,
    /// The `msw-state` role's field, read again on the linked issue before the merge.
    pub state: &'a FieldRef,
    /// Intake trust, which the linked issue must pass again before the merge.
    pub trust: &'a TrustRule,
    /// The base branch's tip the caller read [`Facts::groups`]' CODEOWNERS file at; a tip that
    /// moved since refuses [`Reason::ChangedDuringChecks`].
    pub base_rev: &'a RevId,
    /// The wait between reads of a pull request whose mergeability is not known yet.
    pub retry_delay: Duration,
    /// The bee's logins, which the pipeline pull request rule ([`is_pipeline_pull`]) compares the
    /// author with: only a pipeline pull request gets the success post and the loop bound, so
    /// with none nothing is posted and nothing bounded.
    pub bees: &'a [Login],
    /// What is told of each wait before `mintswarm/landing` is set back.
    pub on_wait: OnWait<'a>,
}

/// The capabilities the keeper's evaluation reads and writes through: [`merge`], and the repeated
/// review request ([`rerequest`](super::rerequest)) before it.
pub trait MergeTracker:
    Reviews
    + Issues
    + LabelHistory
    + Fields
    + Collaborators
    + CodeOwners
    + RepoReads
    + Comments
    + Assignments
    + Merges
    + ReviewRequests
    + ReviewTimeline
    + PullConversations
{
}

impl<T> MergeTracker for T where
    T: Reviews
        + Issues
        + LabelHistory
        + Fields
        + Collaborators
        + CodeOwners
        + RepoReads
        + Comments
        + Assignments
        + Merges
        + ReviewRequests
        + ReviewTimeline
        + PullConversations
{
}

/// How a merge ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The pull request is merged at the recorded head, and its assignees were released, or their
    /// release failed after this run's merge ([`Report::retry`]).
    Merged {
        /// The head.
        head: RevId,
        /// The merge commit, as it reads back.
        merge_commit: Option<RevId>,
        /// What became of the head branch.
        head_branch: HeadBranch,
    },
    /// The pull request reads merged, but at another head than the recorded one; its assignees
    /// were not released.
    MergedAtOtherHead {
        /// The recorded head.
        head: RevId,
        /// The head it was merged at.
        merged: RevId,
        /// What became of the head branch.
        head_branch: HeadBranch,
    },
    /// The head moved away from the evaluated one; nothing was merged.
    HeadMoved {
        /// The evaluated head.
        head: RevId,
        /// Whether the merge-ready record was posted: the move was found by the merge call.
        recorded: bool,
    },
    /// A guard refused at the re-read, or GitHub refused the merge; nothing was merged.
    Refused {
        /// The evaluated head.
        head: RevId,
        /// Every reason, in guard order.
        reasons: Vec<Reason>,
        /// Whether the merge-ready record was posted: the merge call refused.
        recorded: bool,
    },
    /// The pull request is not ready to merge on the caller's facts, or merged without a
    /// keeper record at its head; nothing was minted.
    NotReady {
        /// Every reason, in guard order; empty for a merged pull request.
        reasons: Vec<Reason>,
        /// Whether a merge refusal was posted.
        refused: bool,
    },
}

impl Outcome {
    /// The outcome's name in the JSON line.
    fn name(&self) -> &'static str {
        match self {
            Outcome::Merged { .. } => "merged",
            Outcome::MergedAtOtherHead { .. } => "merged_at_other_head",
            Outcome::HeadMoved { .. } => "head_moved",
            Outcome::Refused { .. } => "refused",
            Outcome::NotReady { .. } => "not_ready",
        }
    }

    /// Whether the merge-ready record was posted before the outcome.
    fn recorded(&self) -> bool {
        match self {
            Outcome::Merged { .. } | Outcome::MergedAtOtherHead { .. } => true,
            Outcome::HeadMoved { recorded, .. } | Outcome::Refused { recorded, .. } => *recorded,
            Outcome::NotReady { .. } => false,
        }
    }

    /// What became of the head branch, for a merged outcome.
    fn head_branch(&self) -> Option<&HeadBranch> {
        match self {
            Outcome::Merged { head_branch, .. }
            | Outcome::MergedAtOtherHead { head_branch, .. } => Some(head_branch),
            _ => None,
        }
    }

    /// The reasons the outcome carries.
    fn reasons(&self) -> &[Reason] {
        match self {
            Outcome::HeadMoved { .. } => &[Reason::HeadNotApproved],
            Outcome::Refused { reasons, .. } | Outcome::NotReady { reasons, .. } => reasons,
            Outcome::Merged { .. } | Outcome::MergedAtOtherHead { .. } => &[],
        }
    }
}

/// A comment [`merge`] posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Posted {
    /// The hint reply to the Approve comment of this id.
    Hint(u64),
    /// A merge refusal.
    Refusal,
    /// The merge-ready record.
    Record,
}

impl Posted {
    /// The comment's name in the JSON line.
    fn name(self) -> &'static str {
        match self {
            Posted::Hint(_) => "hint",
            Posted::Refusal => "merge_refused",
            Posted::Record => "merge_ready",
        }
    }
}

/// A merge refusal [`merge`] posted: what the keeper refused, and the comment it posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The pull request.
    pub pr: PrNumber,
    /// The pull request's web address.
    pub url: String,
    /// The refused head.
    pub head: RevId,
    /// Every reason, in guard order.
    pub reasons: Vec<Reason>,
    /// The issue the pull request is linked to; `None` when it has none.
    pub issue: Option<IssueNumber>,
    /// The pull request's head branch.
    pub branch: BranchName,
    /// The id of the refusal comment.
    pub comment: u64,
}

/// What a merge at the recorded head landed, which the plane's merge facts are built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    /// The pull request.
    pub pr: PrNumber,
    /// When it was merged, as the read-back gives it; `None` when it gives none.
    pub merged_at: Option<String>,
    /// Its body, as the read-back gives it.
    pub body: String,
    /// The linked issue, the one its head branch names.
    pub issue: IssueNumber,
    /// The linked issue's kind; `None` when `tracker.kinds` maps it to none.
    pub kind: Option<IssueType>,
    /// The linked issue's labels.
    pub labels: Vec<String>,
    /// When the linked issue was created; `None` when the read gives none.
    pub created_at: Option<String>,
    /// The latest `APPROVED` review of the re-read by `submitted_at`, the first of equals, whose
    /// author has a login; `None` when there is none.
    pub review: Option<Review>,
}

/// The latest `APPROVED` review of `reviews` by `submitted_at`, a missing time reading as the
/// earliest and the first of equals winning, whose author has a login: the approver `land.sh`
/// recorded.
pub fn latest_approval(reviews: &[Review]) -> Option<&Review> {
    let mut best: Option<&Review> = None;
    for review in reviews.iter().filter(|review| review.state == "APPROVED") {
        let at = review.submitted_at.as_deref().unwrap_or_default();
        if best.is_none_or(|best| at > best.submitted_at.as_deref().unwrap_or_default()) {
            best = Some(review);
        }
    }
    best.filter(|review| !review.author.0.is_empty())
}

/// What [`merge`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// How it ended.
    pub outcome: Outcome,
    /// Whether the evaluation is tried again: the release failed after this run's merge, which
    /// landed ([`Report::landed`] is kept); the next attempt's completion pass releases.
    pub retry: bool,
    /// What the merge landed: set only for a merge at the recorded head made by this run.
    pub landed: Option<Landed>,
    /// The comments it posted, in order.
    pub posted: Vec<Posted>,
    /// The merge refusal it posted; `None` when it posted none, a refusal skipped as a repeat
    /// included.
    pub refusal: Option<Refusal>,
    /// `evaluator` (`keeper-merge`), `pr`, `head`, `merge_ready` (on the caller's facts),
    /// `reasons` (the outcome's), `outcome`, `recorded`, `posted` (each comment's kind), `hints`
    /// (the Approve comments answered), `head_branch` (the head branch's fact for a merged
    /// outcome, else `null`) and `landing_check` (what became of `mintswarm/landing` on the
    /// head: `kept`, `posted`, `restored`, `restore_failed`, `left` or `not_posted`, and `null`
    /// when the success post did not run).
    pub line: Value,
}

/// Why [`merge`] could not finish.
#[derive(Debug, thiserror::Error)]
pub enum MergeError<E: std::error::Error + 'static> {
    /// A tracker read or write failed, or the merge token could not be had.
    #[error(transparent)]
    Tracker(E),
    /// The linked issue's `msw-state` could not be read again; nothing was posted or merged.
    #[error("the linked issue's msw-state cannot be read: {0}")]
    Field(#[source] FieldError),
    /// The base branch's tip could not be read; nothing was posted or merged.
    #[error("the base branch's tip cannot be read: {0}")]
    Repo(#[source] RepoReadError),
    /// The merge failed in a way that is no refusal and did not land; nothing was merged.
    #[error("the merge failed; nothing was merged: {0}")]
    Merge(#[source] E),
    /// The merge answered, or may have landed, but the pull request does not read merged.
    #[error("the merge call answered, but #{pr} is not merged")]
    NotMerged {
        /// The pull request.
        pr: u64,
    },
    /// The head is not 40 or 64 lowercase hexadecimal characters, so no merge-ready record can
    /// name it; nothing was posted or merged.
    #[error("the head {} cannot be recorded", head.0)]
    UnrecordableHead {
        /// The head.
        head: RevId,
    },
    /// The success post on a pipeline pull request's head failed after its retry in a way that
    /// may clear; nothing was merged.
    #[error("mintswarm/landing could not be set to success; nothing was merged: {0}")]
    LandingCheck(String),
    /// A message's default template did not render, so it was not posted; what it would have
    /// come before was not done.
    #[error("the {message} cannot be rendered: {fault}")]
    Render {
        /// The message.
        message: &'static str,
        /// The render's fault.
        fault: String,
    },
}

impl<E: std::error::Error + 'static> From<LandError<E>> for MergeError<E> {
    fn from(error: LandError<E>) -> Self {
        match error {
            LandError::Tracker(error) => MergeError::Tracker(error),
            LandError::Merge(error) => MergeError::Merge(error),
            LandError::NotMerged { pr } => MergeError::NotMerged { pr },
        }
    }
}

/// `body` as two bodies are compared: CRLF read as LF, and trailing whitespace trimmed.
fn normalised(body: &str) -> String {
    body.replace("\r\n", "\n").trim_end().to_owned()
}

/// The keeper's latest merge refusal at `head` among `own`.
fn latest_refusal<'c>(own: &[&'c Comment], head: &RevId) -> Option<&'c Comment> {
    own.iter()
        .rev()
        .copied()
        .find(|comment| read_marker(&comment.body) == Some(Marker::MergeRefused(head.clone())))
}

/// The stable line of a refusal for `reasons`, with the missing required CI checks `missing_ci`.
/// The names are the ones the `plane.merge_refused` event gives.
fn line_of(reasons: &[Reason], missing_ci: &[String]) -> RefusalLine {
    RefusalLine {
        reasons: reasons.iter().map(|reason| format!("{reason:?}")).collect(),
        missing: missing_ci.to_vec(),
    }
}

/// The texts a refusal of `reasons` had before refusals carried a stable line, which such a
/// refusal is compared with: each one's [`Reason::summary`], with the names `missing_ci` after
/// that of [`Reason::NoRequiredCiCheck`].
fn texts_of(reasons: &[Reason], missing_ci: &[String]) -> Vec<String> {
    reasons
        .iter()
        .map(|reason| match reason {
            Reason::NoRequiredCiCheck if !missing_ci.is_empty() => {
                format!("{}: {}", reason.summary(), missing_ci.join(", "))
            }
            _ => reason.summary().to_owned(),
        })
        .collect()
}

/// Whether the merge refusal `body` at `head` was posted for `reasons` and `missing_ci`: by its
/// stable line or, when it has none, by the text such a refusal had before refusals carried one.
fn refused_for(body: &str, head: &RevId, reasons: &[Reason], missing_ci: &[String]) -> bool {
    if let Some(line) = refusal_line(body) {
        return line == line_of(reasons, missing_ci);
    }
    let texts = texts_of(reasons, missing_ci);
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    old_merge_refusal(head, &texts).is_some_and(|old| normalised(&old) == normalised(body))
}

/// The writes of one run: the tracker, the pull request, its issue number and linked issue,
/// what was posted and the refusal posted, if any.
struct Writer<'t, T> {
    tracker: &'t T,
    pull: &'t PullDetail,
    issue: IssueNumber,
    linked: Option<IssueNumber>,
    posted: Vec<Posted>,
    refusal: Option<Refusal>,
    /// The release's error, when it failed after this run's merge.
    release_error: Option<String>,
}

impl<T: MergeTracker> Writer<'_, T> {
    /// Posts `body` as `kind`; the posted comment's id.
    async fn post(&mut self, body: String, kind: Posted) -> Result<u64, MergeError<T::Error>> {
        let comment = self
            .tracker
            .post_comment(self.issue.clone(), body)
            .await
            .map_err(MergeError::Tracker)?;
        self.posted.push(kind);
        Ok(comment.id)
    }

    /// Posts the merge refusal at `head` for `reasons`, the missing required CI check names
    /// `missing_ci` among them, unless `own`'s latest refusal at that head was already for the same
    /// reasons and names ([`refused_for`]) and `force` does not hold; whether it was posted.
    /// A posted refusal is kept as the run's [`Refusal`].
    async fn refuse(
        &mut self,
        own: &[&Comment],
        head: &RevId,
        reasons: &[Reason],
        missing_ci: &[String],
        force: bool,
    ) -> Result<bool, MergeError<T::Error>> {
        let Some(body) = merge_refused(&Messages::builtin(), head, &line_of(reasons, missing_ci))
        else {
            return Ok(false);
        };
        let body = body
            .map_err(|fault| MergeError::Render {
                message: "merge refusal",
                fault: fault.to_string(),
            })?
            .text;
        let repeat = latest_refusal(own, head)
            .is_some_and(|latest| refused_for(&latest.body, head, reasons, missing_ci));
        if repeat && !force {
            return Ok(false);
        }
        let comment = self.post(body, Posted::Refusal).await?;
        self.refusal = Some(Refusal {
            pr: self.pull.number.clone(),
            url: self.pull.url.clone(),
            head: head.clone(),
            reasons: reasons.to_vec(),
            issue: self.linked.clone(),
            branch: self.pull.branch.clone(),
            comment,
        });
        Ok(true)
    }
}

/// The base config a [`Read`] is judged against: the repository, the base branch, the
/// repository's required CI checks, and the `approve_pr` and `merge` rows of
/// `tracker.actions`.
#[derive(Clone, Copy, Debug)]
pub struct Config<'a> {
    /// The repository the plane serves, in `owner/name` form.
    pub repo: &'a str,
    /// The branch factory pull requests merge into.
    pub base: &'a BranchName,
    /// The repository's required CI check names, which guard 5 requires from `github-actions`.
    pub required_ci: &'a [String],
    /// The `approve_pr` row of `tracker.actions`.
    pub approve_pr: &'a ActionTrust,
    /// The `merge` row of `tracker.actions`.
    pub merge: &'a ActionTrust,
}

impl<'a> Config<'a> {
    /// The base config of `facts`.
    fn of(facts: &Facts<'a>) -> Self {
        Self {
            repo: facts.repo,
            base: facts.base,
            required_ci: facts.required_ci,
            approve_pr: facts.approve_pr,
            merge: facts.merge,
        }
    }
}

/// The linked issue as [`read`] found it.
#[derive(Clone, Debug)]
pub struct Linked {
    /// The issue.
    pub issue: Issue,
    /// Its `msw-state` value; `None` when it is unset or in conflict.
    pub state: Option<String>,
    /// Whether it passes intake trust.
    pub trusted: bool,
    /// When it was created, as the issue read gives it; `None` when it gives none.
    pub created_at: Option<String>,
}

/// Every fact [`evaluate`] judges, read from the tracker by [`read`] and owned.
#[derive(Clone, Debug)]
pub struct Read {
    /// The pull request's own fields.
    pub pull: PullDetail,
    /// The pull request's conversation comments, in host order.
    pub comments: Vec<Comment>,
    /// Every review, in host order.
    pub reviews: Vec<Review>,
    /// Every review thread.
    pub threads: Vec<ReviewThread>,
    /// The people and teams a review is requested from.
    pub requested: RequestedReviewers,
    /// The latest check runs at the head.
    pub runs: Vec<CheckRun>,
    /// The check suites at the head.
    pub suites: Vec<CheckSuite>,
    /// The commit statuses at the head.
    pub statuses: CombinedStatus,
    /// The linked issue; `None` when no issue was asked for.
    pub linked: Option<Linked>,
    /// The base branch's tip the CODEOWNERS file was read at.
    pub base_rev: RevId,
    /// The approval groups of the changed paths at `base_rev`.
    pub groups: Vec<ApprovalGroup>,
    /// The role of each person who reviewed, bots left out.
    pub roles: BTreeMap<Login, RepoRole>,
}

impl Read {
    /// The facts this read lends, judged against `config`, with the checks read at the head and
    /// `same_shape`, the heads whose approvals count as the head's.
    pub fn facts<'a>(&'a self, config: Config<'a>, same_shape: &'a [RevId]) -> Facts<'a> {
        Facts {
            repo: config.repo,
            base: config.base,
            required_ci: config.required_ci,
            pull: &self.pull,
            linked: self.linked.as_ref().map(|linked| LinkedIssue {
                issue: &linked.issue,
                state: linked.state.as_deref(),
                trusted: linked.trusted,
            }),
            approve_pr: config.approve_pr,
            merge: config.merge,
            reviews: &self.reviews,
            comments: &self.comments,
            threads: &self.threads,
            requested: &self.requested,
            checks_at: &self.pull.head,
            runs: &self.runs,
            suites: &self.suites,
            statuses: &self.statuses,
            groups: &self.groups,
            roles: &self.roles,
            same_shape,
        }
    }
}

/// Reads every fact [`evaluate`] judges for `pull`, which the caller has read: its
/// conversation comments, then what [`merge`]'s re-read reads, `linked`'s issue and its
/// `msw-state` in `state` among them, with whether the issue passes `trust`, and the CODEOWNERS file at `base`'s current tip.
///
/// # Errors
///
/// [`MergeError::Tracker`] when a read fails, [`MergeError::Field`] when the `msw-state` cannot
/// be read and [`MergeError::Repo`] when the base branch's tip cannot.
pub async fn read<T: MergeTracker>(
    tracker: &T,
    pull: PullDetail,
    linked: Option<IssueNumber>,
    state: &FieldRef,
    trust: &TrustRule,
    base: &BranchName,
) -> Result<Read, MergeError<T::Error>> {
    let comments = tracker
        .read_pull_conversation(pull.number.clone())
        .await
        .map_err(MergeError::Tracker)?
        .comments;
    let mut read = reread(tracker, pull, linked, state, trust, base).await?;
    read.comments = comments;
    Ok(read)
}

/// [`read`] without the conversation comments, which [`merge`] keeps from the caller.
async fn reread<T: MergeTracker>(
    tracker: &T,
    pull: PullDetail,
    linked: Option<IssueNumber>,
    state: &FieldRef,
    trust: &TrustRule,
    base: &BranchName,
) -> Result<Read, MergeError<T::Error>> {
    let tracker_error = MergeError::Tracker;
    let pr = &pull.number;
    let head = &pull.head;
    let reviews = tracker
        .read_reviews(pr.clone())
        .await
        .map_err(tracker_error)?;
    let threads = tracker
        .read_review_threads(pr.clone())
        .await
        .map_err(tracker_error)?;
    let requested = tracker
        .read_requested_reviewers(pr.clone())
        .await
        .map_err(tracker_error)?;
    let runs = tracker
        .read_check_runs(head.clone())
        .await
        .map_err(tracker_error)?;
    let suites = tracker
        .read_check_suites(head.clone())
        .await
        .map_err(tracker_error)?;
    let statuses = tracker
        .read_statuses(head.clone())
        .await
        .map_err(tracker_error)?;
    let linked = match linked {
        Some(number) => {
            let read = tracker
                .read_issue(number.clone(), None)
                .await
                .map_err(tracker_error)?;
            let (issue, created_at) = (read.issue, read.created_at);
            let trusted = is_eligible(tracker, trust, &issue)
                .await
                .map_err(tracker_error)?;
            let state = match tracker
                .read_field(number, state)
                .await
                .map_err(MergeError::Field)?
            {
                FieldRead::Value(value) => Some(value.name),
                FieldRead::Unset | FieldRead::Conflict(_) => None,
            };
            Some(Linked {
                issue,
                state,
                trusted,
                created_at,
            })
        }
        None => None,
    };
    let base_rev = tracker.branch_head(base).await.map_err(MergeError::Repo)?;
    let owners = tracker
        .read_codeowners(base_rev.clone())
        .await
        .map_err(tracker_error)?
        .map(|file| codeowners::parse(&file.text).rules)
        .unwrap_or_default();
    let files = tracker
        .read_changed_files(pr.clone())
        .await
        .map_err(tracker_error)?;
    let groups = approval::groups(&owners, files.iter().flat_map(|file| file.paths()));
    let mut roles = BTreeMap::new();
    for review in &reviews {
        if review.author_is_bot
            || is_bot(&review.author.0, None)
            || roles.contains_key(&review.author)
        {
            continue;
        }
        let role = tracker
            .read_permission(review.author.clone())
            .await
            .map_err(tracker_error)?;
        roles.insert(review.author.clone(), role);
    }
    Ok(Read {
        pull,
        comments: Vec::new(),
        reviews,
        threads,
        requested,
        runs,
        suites,
        statuses,
        linked,
        base_rev,
        groups,
        roles,
    })
}

/// Merges the pull request of `request.facts` as the module doc describes, with a token from
/// `tokens` minted for the one merge call.
///
/// # Errors
///
/// [`MergeError::Tracker`] when a read, a comment, the completion pass's release or the merge
/// token fails (a release after this run's merge is [`Report::retry`] instead),
/// [`MergeError::Merge`] when the merge fails and cannot have landed, [`MergeError::NotMerged`]
/// when the pull request does not read merged after a merge that answered or may have landed,
/// and [`MergeError::UnrecordableHead`] for a head no record can name. A refusal is no error.
pub async fn merge<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
) -> Result<Report, MergeError<T::Error>>
where
    T: MergeTracker + CheckRunPosts,
    M: MergeTokens<T>,
{
    let facts = &request.facts;
    let pull = facts.pull;
    let own: Vec<&Comment> = facts
        .comments
        .iter()
        .filter(|comment| comment.author.0.eq_ignore_ascii_case(&request.keeper.0))
        .collect();
    let first = evaluate(facts);
    let mut writer = Writer {
        tracker,
        pull,
        issue: IssueNumber(pull.number.0),
        linked: facts.linked.map(|linked| linked.issue.number.clone()),
        posted: Vec::new(),
        refusal: None,
        release_error: None,
    };
    let mut hints = Vec::new();
    for hint in &first.hints {
        if own
            .iter()
            .any(|comment| answer_of(&comment.body) == Some(hint.comment))
        {
            continue;
        }
        let body = pr_hint(&Messages::builtin(), hint.comment, &hint.review_url)
            .map_err(|fault| MergeError::Render {
                message: "pull request hint",
                fault: fault.to_string(),
            })?
            .text;
        writer.post(body, Posted::Hint(hint.comment)).await?;
        hints.push(hint.comment);
    }
    let mut landing = None;
    let mut landed = None;
    let outcome = decide(
        tracker,
        tokens,
        request,
        &own,
        &first,
        &mut writer,
        &mut landing,
        &mut landed,
    )
    .await?;
    let mut line = json!({
        "evaluator": "keeper-merge",
        "pr": pull.number.0,
        "head": first.head.0,
        "merge_ready": first.merge_ready,
        "reasons": outcome.reasons().iter().map(|reason| format!("{reason:?}")).collect::<Vec<_>>(),
        "outcome": outcome.name(),
        "recorded": outcome.recorded(),
        "posted": writer.posted.iter().map(|posted| posted.name()).collect::<Vec<_>>(),
        "hints": hints,
        "head_branch": outcome.head_branch().map(HeadBranch::name),
        "landing_check": landing,
    });
    let retry = writer.release_error.is_some();
    if let Some(error) = writer.release_error.take() {
        line["release"] = "failed".into();
        line["release_error"] = error.into();
    }
    Ok(Report {
        outcome,
        retry,
        landed,
        posted: writer.posted,
        refusal: writer.refusal,
        line,
    })
}

/// The reason of the keeper's latest merge refusal at `head` among `own`, and when it was
/// posted, when it is the one-reason refusal for [`Reason::NotMergeable`] or for
/// [`Reason::LandingCheckNotPosted`]: the refusals that bound a pipeline pull request's merge.
fn bounding_refusal<'c>(own: &[&'c Comment], head: &RevId) -> Option<(Reason, &'c str)> {
    let latest = latest_refusal(own, head)?;
    [Reason::NotMergeable, Reason::LandingCheckNotPosted]
        .into_iter()
        .find(|reason| refused_for(&latest.body, head, &[*reason], &[]))
        .map(|reason| (reason, latest.created_at.as_str()))
}

/// Steps 2 to 9 of [`merge`], after the hints, with what became of `mintswarm/landing` on the
/// head set in `landing` for the JSON line, and what a merge at the recorded head landed in
/// `landed`.
#[expect(
    clippy::too_many_arguments,
    reason = "the run's inputs and the two things it reports beside the outcome"
)]
async fn decide<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
    own: &[&Comment],
    first: &checks::Outcome,
    writer: &mut Writer<'_, T>,
    landing: &mut Option<&'static str>,
    landed: &mut Option<Landed>,
) -> Result<Outcome, MergeError<T::Error>>
where
    T: MergeTracker + CheckRunPosts,
    M: MergeTokens<T>,
{
    let facts = &request.facts;
    let pull = facts.pull;
    let head = &first.head;
    if pull.merged {
        if own
            .iter()
            .any(|comment| merge_ready_head(&comment.body).as_ref() == Some(head))
        {
            tracker
                .release(writer.issue.clone())
                .await
                .map_err(MergeError::Tracker)?;
            let head_branch = head_branch(tracker, pull, 0, request.retry_delay).await;
            return Ok(Outcome::Merged {
                head: head.clone(),
                merge_commit: pull.merge_commit.clone(),
                head_branch,
            });
        }
        return Ok(Outcome::NotReady {
            reasons: Vec::new(),
            refused: false,
        });
    }
    if !first.merge_ready {
        let in_play = pull.state == "open"
            && facts.reviews.iter().any(|review| {
                review.state == "APPROVED"
                    && !(review.author_is_bot || is_bot(&review.author.0, None))
            });
        let refused = in_play
            && writer
                .refuse(own, head, &first.reasons, &first.missing_ci, false)
                .await?;
        return Ok(Outcome::NotReady {
            reasons: first.reasons.clone(),
            refused,
        });
    }
    if merge_ready(&Messages::builtin(), head, &[], &[]).is_none() {
        return Err(MergeError::UnrecordableHead { head: head.clone() });
    }

    // The loop bound: a pipeline pull request's head whose last attempt GitHub refused, or whose
    // success post was refused for good, waits for a person's newer approval or a push.
    let mut lifted = false;
    if is_pipeline_pull(pull, request.bees)
        && let Some((reason, at)) = bounding_refusal(own, head)
    {
        let newer = facts.reviews.iter().any(|review| {
            review.state == "APPROVED"
                && !(review.author_is_bot || is_bot(&review.author.0, None))
                && review
                    .submitted_at
                    .as_deref()
                    .is_some_and(|submitted| submitted > at)
        });
        if !newer {
            return Ok(Outcome::NotReady {
                reasons: vec![reason],
                refused: false,
            });
        }
        lifted = true;
    }

    // The re-read: the PR, then every fact evaluate judges, at the evaluated head.
    let tracker_error = MergeError::Tracker;
    let fresh = settled(tracker, &pull.number, request.retry_delay)
        .await
        .map_err(tracker_error)?;
    if &fresh.head != head {
        writer
            .refuse(own, head, &[Reason::HeadNotApproved], &[], false)
            .await?;
        return Ok(Outcome::HeadMoved {
            head: head.clone(),
            recorded: false,
        });
    }
    let pr = &pull.number;
    let linked = facts.linked.map(|linked| linked.issue.number.clone());
    let fresh = reread(
        tracker,
        fresh,
        linked,
        request.state,
        request.trust,
        facts.base,
    )
    .await?;
    let again = evaluate(&Facts {
        comments: facts.comments,
        same_shape: facts.same_shape,
        checks_at: head,
        ..fresh.facts(Config::of(facts), facts.same_shape)
    });
    let mut reasons = again.reasons.clone();
    let changed = snapshot(pull) != snapshot(&fresh.pull) || &fresh.base_rev != request.base_rev;
    if changed && !reasons.contains(&Reason::ChangedDuringChecks) {
        reasons.push(Reason::ChangedDuringChecks);
    }
    if !reasons.is_empty() {
        writer
            .refuse(own, head, &reasons, &again.missing_ci, false)
            .await?;
        return Ok(Outcome::Refused {
            head: head.clone(),
            reasons,
            recorded: false,
        });
    }

    // The record, once per head.
    if !own
        .iter()
        .any(|comment| merge_ready_head(&comment.body).as_ref() == Some(head))
    {
        let judged: Vec<CheckState> = fresh
            .runs
            .iter()
            .filter(|run| {
                !skips_keeper_check(
                    run.app.as_deref(),
                    &run.name,
                    &facts.merge.apps,
                    &facts.merge.required_checks,
                )
            })
            .map(|run| CheckState {
                name: run.name.clone(),
                conclusion: run.conclusion.clone(),
                source: "check-run".to_owned(),
                app: run.app.clone(),
            })
            .collect();
        let record = merge_ready(&Messages::builtin(), head, &again.approvals, &judged)
            .ok_or_else(|| MergeError::UnrecordableHead { head: head.clone() })?
            .map_err(|fault| MergeError::Render {
                message: "merge-ready record",
                fault: fault.to_string(),
            })?
            .text;
        writer.post(record, Posted::Record).await?;
    }

    // The merge with its own token, the success post before it, and the read-back.
    let before = is_pipeline_pull(&fresh.pull, request.bees)
        .then(|| landing_success::before(&fresh.runs, request.keeper));
    let (squashed, check) = squash(
        tracker,
        tokens,
        pr,
        head,
        &fresh.pull.title,
        request.retry_delay,
        before,
        request.on_wait,
    )
    .await?;
    *landing = check.map(LandingCheck::name);
    match squashed {
        Squashed::LandingNotPosted {
            for_good: false,
            detail,
        } => Err(MergeError::LandingCheck(detail)),
        Squashed::LandingNotPosted { for_good: true, .. } => {
            *landing = Some("not_posted");
            let reasons = vec![Reason::LandingCheckNotPosted];
            writer.refuse(own, head, &reasons, &[], lifted).await?;
            Ok(Outcome::Refused {
                head: head.clone(),
                reasons,
                recorded: true,
            })
        }
        Squashed::HeadMoved => {
            writer
                .refuse(own, head, &[Reason::HeadNotApproved], &[], false)
                .await?;
            Ok(Outcome::HeadMoved {
                head: head.clone(),
                recorded: true,
            })
        }
        Squashed::NotMergeable => {
            let reasons = vec![Reason::NotMergeable];
            writer.refuse(own, head, &reasons, &[], lifted).await?;
            Ok(Outcome::Refused {
                head: head.clone(),
                reasons,
                recorded: true,
            })
        }
        Squashed::Merged { pull, head_branch } if &pull.head == head => {
            *landed = fresh.linked.as_ref().map(|linked| Landed {
                pr: pull.number.clone(),
                merged_at: pull.merged_at.clone(),
                body: pull.body.clone(),
                issue: linked.issue.number.clone(),
                kind: linked.issue.issue_type,
                labels: linked.issue.labels.clone(),
                created_at: linked.created_at.clone(),
                review: latest_approval(&fresh.reviews).cloned(),
            });
            if let Err(error) = tracker.release(writer.issue.clone()).await {
                writer.release_error = Some(error.to_string());
            }
            Ok(Outcome::Merged {
                head: head.clone(),
                merge_commit: pull.merge_commit,
                head_branch,
            })
        }
        Squashed::Merged { pull, head_branch } => Ok(Outcome::MergedAtOtherHead {
            head: head.clone(),
            merged: pull.head,
            head_branch,
        }),
    }
}
