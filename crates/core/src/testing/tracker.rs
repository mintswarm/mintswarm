//! An in-memory tracker for tests: issues with their comments, links, dependencies, role field
//! values and statuses, seeded by the test, with every accepted write recorded in order.
//!
//! [`FakeTracker`] implements the capability traits the GitHub tracker does ([`Issues`], [`Links`],
//! [`Fields`], [`Statuses`], [`Comments`], [`Assignments`], [`Reactions`], [`CommentEdits`],
//! [`ArtifactReads`], [`Collaborators`], [`Reviews`], [`CodeOwners`], [`CommentReads`],
//! [`ThreadWrites`], [`ReviewApprovals`], [`ReviewRequests`], [`ReviewTimeline`], [`FieldHistory`],
//! [`LabelHistory`] and [`Merges`]),
//! and refuses what it does: an option the role's map does not list, a status the repository does not have, a
//! comment without a key line (whatever its mark; the note marker is not needed), a CODEOWNERS read
//! at a revision that is not a full commit id, and `fetch_ready`, which it does not support.
//! [`Issues::set_issue_type`] sets the stored issue's type and its type name, the name GitHub
//! shows for that kind under this repository's `tracker.kinds`: `Design`, `Plan`, or `Task` for
//! an implementation. Assignments are released by
//! [`releasable`], as on GitHub, with the own logins [`FakeTracker::with_own_logins`] gives; none by default. A test may also make it refuse a
//! comment's reactions and edits, or an artifact's updates, as GitHub refuses a change the
//! installation may not make. Artifact reads are counted per artifact, and a test may make one
//! artifact's reads fail with [`FakeTracker::fail_artifact_reads`], as a transient fault would.
//! It models no label write but [`TicketFiler::add_labels`], and a test may make a role read as
//! a labels conflict with [`FakeTracker::put_conflict`]; any [`Fields::set_field`] on that role
//! clears it, as the labels write leaves one label. A test may script a role's value to change
//! between reads with [`FakeTracker::script_field_changes`], as a session writing between the
//! plane's read and write would. A role's field history is what
//! [`FakeTracker::put_field_history`] seeds, none by default, and not kept in step with the
//! field's value; a test may make an issue's history reads fail with
//! [`FakeTracker::fail_field_history`], and [`FakeTracker::field_history_reads`] counts them.
//!
//! Pull requests carry their reviews, review threads, requested reviewers and changed files, and
//! commits their checks, statuses and files, all seeded by the test. Each pull request has a
//! current head, which [`FakeTracker::move_head`] moves, so a test can move it between a check
//! and a merge. A merge is answered from the pull request's state, or from a script the test
//! queued with [`FakeTracker::script_merge`], and every merge call is recorded with its token.
//! A test may script a pull request's reads to change from one read to the next with
//! [`FakeTracker::script_reads`]: each scripted read answers what is seeded, then applies the
//! next queued change, as a host changing between the plane's reads would. A thread's reply and
//! resolution is recorded, and resolves the seeded thread, unless the test made it refuse that
//! thread with [`FakeTracker::refuse_thread`]. An approving review is recorded and added to the
//! pull request's reviews, by the bot at the fake's current time. A review request is recorded
//! on every call that succeeds, and adds each login not yet requested to the pull request's
//! requested reviewers and, as [`ReviewTimelineEvent::Requested`], to its review timeline, which
//! [`FakeTracker::add_review_timeline`] seeds and [`FakeTracker::review_timeline_reads`] counts
//! the reads of. [`FakeTracker::fail_next_call`] fails the next review request, review timeline
//! read or comment post once, and the calls after it succeed; a failed request records nothing.
//! A test may make one login's
//! permission read fail with [`FakeTracker::fail_permission`]. Pull request reads are counted
//! ([`FakeTracker::pull_reads`]), and a test may make a commit's check run reads fail with
//! [`FakeTracker::fail_check_reads`]. A team's members are seeded with
//! [`FakeTracker::set_team_members`], their reads counted ([`FakeTracker::team_member_reads`]),
//! and a team never seeded is not found; [`FakeTracker::fail_team_members`] makes a team's reads
//! fail as not found or otherwise.
//!
//! It implements the keeper's [`PullConversations`]: each read is counted
//! ([`FakeTracker::pull_conversation_reads`]) and then answered as [`Issues::read_issue`] answers
//! the pull request's number from its start, so it counts as an issue read too and takes the
//! failures a test scripts for one.
//!
//! It implements the keeper's [`CheckRunPosts`]: each post is recorded
//! ([`FakeTracker::posted_check_runs`]) with the number of writes accepted before it
//! ([`PostedCheckRun::writes_before`]), so a test can order it against a merge, and not seen by
//! later check run reads. A test may queue the answers of the next posts with
//! [`FakeTracker::script_check_posts`], answered first to last, and make every post after them
//! fail, transiently or for good, with [`FakeTracker::fail_check_posts`], or unsent for a
//! while with [`FakeTracker::pause_check_posts`]. [`CheckRunPosts::replace_check_run`] answers
//! the same way, and compares its expected state, title, summary and external id, where the content
//! sets one, with the newest recorded post of the name on the commit, never with the seeded check runs; [`FakeTracker::put_check_run`]
//! records a post by someone else.
//!
//! It implements [`RepoReads`] over the seeded files and the branch tips
//! [`FakeTracker::set_branch_head`] sets, so a test can move the base branch. A test may script a
//! branch's reads with [`FakeTracker::script_branch_reads`], answered first to last before the
//! seeded tip, as a branch GitHub deletes between reads would, and each branch's reads are
//! counted ([`FakeTracker::branch_reads`]).
//!
//! It also implements the sweep's [`Listing`]: each listing is recorded, and answered with the
//! seeded issues that match its state, labels and creator, dated with the fake's current time,
//! and lists the seeded open pull requests.
//! An [`Issue`] carries no update time, so `since` leaves out only the issues the fake knows an
//! update time for: those it filed, stamped with its current time, and those
//! [`FakeTracker::set_updated`] dates; it keeps every other seeded issue. A test may make the following
//! listings fail with [`FakeTracker::fail_listings`], and the pull request listing alone with
//! [`FakeTracker::fail_pull_listings`]. The blockers listing fails with
//! [`FakeTracker::fail_blockers`], and leaves out what [`FakeTracker::hide_blockers`] names.
//!
//! An issue's author set each of its labels, unless [`FakeTracker::put_label_setter`] names
//! another setter. The blockers listing gives the setter of the label it lists by, unless
//! [`FakeTracker::hide_label_setters`] puts it outside what that listing shows.
//!
//! [`FakePulls`] is the sweep's [`PullListing`] of the code repositories: it answers each
//! repository's seeded open or closed pull requests, records every call's repository, state and
//! page bound, and fails a repository's listings on request.
//!
//! It files and links issues as the keeper does a decomposition's children:
//! [`Issues::create_sub_item`] files an issue under the next free number, authored by the filer
//! [`FakeTracker::with_filer`] names (the bot by default), and links it under its parent;
//! [`Links::link_sub_item`] and [`Links::link_dependency`] link existing issues. Links are kept
//! in both directions, so [`Links::read_links`], [`Links::read_dependencies`] and
//! [`Collaborators::read_parent`] see them, and a link that is already there succeeds with no
//! write recorded. A test may make the n-th filing write fail with [`FakeTracker::fail_write`],
//! after the writes before it landed (a create counts as a create and then a link), and keep each
//! filed issue out of the next listings with [`FakeTracker::lag_listings`], as GitHub's listing
//! lags behind a create while reads of the issue see it at once.
//!
//! It is a [`TicketFiler`]: [`TicketFiler::create_item`] files an issue with no parent, as
//! `create_sub_item` files one, and counts one filing write. [`FakeTracker::refuse_create`]
//! makes the next create, with or without a parent, refused outright, with nothing filed, no
//! write recorded and no filing write counted. [`FakeTracker::refuse_link`] makes the next
//! [`Links::link_sub_item`] refused outright, as GitHub refuses a sub-issue add, with nothing
//! linked. [`TicketFiler::add_labels`] adds the labels an issue lacks and keeps its others, as
//! one filing write, so a test can make a label add fail after a create landed. It and
//! [`Issues::set_issue_type`] date the issue's last update. Its filer login is the filer
//! [`FakeTracker::with_filer`] names, else its bot. [`FakeTracker::delete_issue`] deletes an
//! issue, as an admin can on GitHub, so a write to it finds it gone.
//!
//! [`Links::read_sub_issues`] lists the seeded issues an issue's sub-issue links name, each with
//! its state and reason; a linked child that was not seeded is left out, as a child the listing
//! does not show. [`Issues::set_issue_state`] closes or reopens an issue: it sets its `state`,
//! `state_reason` and `closed_at`, and the `open` flag of every dependency that names it, and
//! records [`FakeWrite::SetIssueState`]. [`FakeTracker::fail_next_field_write`] fails the next
//! [`Fields::set_field`] of an issue once, and no read.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use mintswarm_domain::cla::PrCommit;
use mintswarm_domain::field::{
    FieldChange, FieldError, FieldFinding, FieldRead, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::hosting::{CODEOWNERS_PATHS, CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::source_ref::{Neutralised, RepoLocator, SourceRefs, Surface, neutralise};
use mintswarm_domain::tracker::{
    Artifact, ChangedFile, CheckRun, CheckSuite, CodeOwners, Collaborators, CombinedStatus,
    Comment, CommentEdits, Comments, Cursor, Dependency, Direction, Fields, Issue, IssueBodies,
    IssueRead, IssueState, IssueType, Issues, LabelSetter, LabelSetters, Link, LinkKind, Links,
    Login, MergeOutcome, Merged, Merges, ParentIssue, PullDetail, Reactions, RepoRole,
    RequestedReviewers, Review, ReviewComment, ReviewThread, Reviews, SetBy, Statuses, SubIssue,
    SubItem, TrackerBase, is_bot,
};
use mintswarm_domain::tracker::{
    ArtifactReads, Assignee, AssignmentReason, Assignments, CloseReason,
};
use mintswarm_domain::tracker::{
    CommentReads, FieldHistory, LabelHistory, ReviewApprovals, ReviewRequests, ReviewTimeline,
    ReviewTimelineEvent, Teams, ThreadWrites,
};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{
    AssignedEvent, CheckRunContent, CheckRunState, IssueDetails, IssueFilter, IssueList,
    IssueQuery, OpenIssues, PullState, PullSummary, Token, is_commit_id, releasable,
};

use crate::executor::reconcile::NamedFieldReads;
use crate::intake::TicketFiler;
use crate::item_dag::sweep::PullListing;
use crate::keeper::land::MergeTokens;
use crate::tracker::github::comment_key;
use crate::tracker::{
    BlockersListing, CheckRunPosts, Listing, PullConversations, ReadFailure, ReadFailureKind,
};
use crate::watch::AdmissionSettings;

/// The repository the fake's dependencies name, in `owner/name` form.
pub const FAKE_REPOSITORY: &str = "o/r";

/// The time a new fake stamps on comments until [`FakeTracker::set_now`] changes it.
const START: &str = "2026-01-01T00:00:00Z";

/// A write the fake accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeWrite {
    /// [`Fields::set_field`]; `option` is `None` for a clear.
    SetField {
        issue: IssueNumber,
        field: FieldSource,
        option: Option<String>,
    },
    /// [`Statuses::set_status`].
    SetStatus { issue: IssueNumber, status: String },
    /// [`Comments::post_comment`].
    PostComment { issue: IssueNumber, body: String },
    /// [`Assignments::assign`], with the logins it added; not recorded when it added none.
    Assign {
        issue: IssueNumber,
        logins: Vec<Login>,
        reason: AssignmentReason,
    },
    /// [`Assignments::release`] or [`Assignments::release_named`], with the logins it removed; not
    /// recorded when it removed none.
    Release {
        issue: IssueNumber,
        logins: Vec<Login>,
    },
    /// [`Reactions::react_plus_one`], recorded on every call, a repeated one included.
    React { comment: u64 },
    /// [`CommentEdits::edit_comment`].
    EditComment { comment: u64, body: String },
    /// [`CommentEdits::update_artifact`].
    UpdateArtifact {
        issue: IssueNumber,
        number: u64,
        body: String,
    },
    /// [`ThreadWrites::reply_and_resolve`].
    ResolveThread { thread: String, body: String },
    /// [`ReviewApprovals::approve`].
    ApproveReview {
        pr: PrNumber,
        sha: RevId,
        body: String,
    },
    /// [`ReviewRequests::request_reviewers`], recorded on every call that succeeds, a repeated one
    /// included; a failed one records nothing.
    RequestReview { pr: PrNumber, logins: Vec<Login> },
    /// The issue [`Issues::create_sub_item`] filed, with what it was filed with.
    CreateIssue {
        parent: IssueNumber,
        issue: IssueNumber,
        title: String,
        body: String,
        labels: Vec<String>,
        issue_type: Option<IssueType>,
    },
    /// The issue [`TicketFiler::create_item`] filed with no parent, with what it was filed with.
    CreateItem {
        issue: IssueNumber,
        title: String,
        body: String,
        labels: Vec<String>,
        issue_type: Option<IssueType>,
    },
    /// [`TicketFiler::add_labels`], with the labels it was given.
    AddLabels {
        issue: IssueNumber,
        labels: Vec<String>,
    },
    /// [`Issues::set_issue_type`].
    SetIssueType { issue: IssueNumber, kind: IssueType },
    /// A sub-issue link, by [`Issues::create_sub_item`] or [`Links::link_sub_item`].
    LinkSubItem {
        parent: IssueNumber,
        child: IssueNumber,
    },
    /// [`Issues::set_issue_state`].
    SetIssueState {
        issue: IssueNumber,
        state: IssueState,
    },
    /// [`IssueBodies::rewrite_issue_body`], with the body as the fake then holds it.
    RewriteIssueBody { issue: IssueNumber, body: String },
    /// [`Links::link_dependency`]: `issue` is blocked by `blocker`.
    LinkBlockedBy {
        issue: IssueNumber,
        blocker: IssueNumber,
    },
    /// [`Merges::merge`], recorded on every call whatever its outcome, with the title, message
    /// and token it was given. The token's `Debug` is redacted.
    Merge {
        pr: PrNumber,
        sha: RevId,
        title: String,
        message: String,
        token: Token,
    },
}

/// A check run post the fake accepted, as [`CheckRunPosts::post_check_run`] or
/// [`CheckRunPosts::replace_check_run`] was given it, or the test's own with
/// [`FakeTracker::put_check_run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostedCheckRun {
    /// The commit.
    pub sha: RevId,
    /// The run's name.
    pub name: String,
    /// Its state.
    pub state: CheckRunState,
    /// Its content.
    pub content: CheckRunContent,
    /// How many [`FakeTracker::writes`] entries there were when the post was accepted.
    pub writes_before: usize,
}

/// A scripted answer to the next merge of a pull request, in place of the one its state gives.
///
/// Each carries its effect on the pull request's state, so a read-back after the merge agrees
/// with its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeMerge {
    /// The merge answers [`MergeOutcome::Merged`] with this merge commit, and the pull request
    /// is merged and closed with it.
    Merged(Merged),
    /// The merge answers [`MergeOutcome::HeadMoved`], and the pull request's head moves to
    /// `head`, as a push racing the merge would.
    HeadMoved { head: RevId },
    /// The merge answers [`MergeOutcome::NotMergeable`]; the pull request is left as it is.
    NotMergeable,
    /// The merge fails with [`FakeTrackerError::MergeLost`]: its fate is unknown, `landed` is
    /// what [`Merges::may_have_landed`] says of it, and the pull request is left as it is.
    Lost { landed: bool },
    /// The merge fails with [`FakeTrackerError::MergeLost`], may have landed, and did: the pull
    /// request is merged and closed with this merge commit.
    LostButMerged(Merged),
}

/// A change a scripted read applies after it answers: the seeded value it replaces, for the
/// pull request the script was queued on, or the commit for runs, suites and statuses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeChange {
    /// The pull request's own fields, after [`Reviews::read_pull`].
    Pull(Box<PullDetail>),
    /// The pull request's conversation comments, after [`Issues::read_issue`] of its number.
    Comments(Vec<Comment>),
    /// Its review comments, after [`Reviews::read_review_comments`].
    ReviewComments(Vec<ReviewComment>),
    /// Its reviews, after [`Reviews::read_reviews`].
    Reviews(Vec<Review>),
    /// Its review threads, after [`Reviews::read_review_threads`].
    Threads(Vec<ReviewThread>),
    /// The check runs on a commit, after [`Reviews::read_check_runs`] of it.
    Runs(RevId, Vec<CheckRun>),
    /// The check suites on a commit, after [`Reviews::read_check_suites`] of it.
    Suites(RevId, Vec<CheckSuite>),
    /// The statuses on a commit, after [`Reviews::read_statuses`] of it.
    Statuses(RevId, CombinedStatus),
}

/// Which read a [`FakeChange`] waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ReadKind {
    Pull,
    Comments,
    ReviewComments,
    Reviews,
    Threads,
    Runs,
    Suites,
    Statuses,
}

impl FakeChange {
    fn kind(&self) -> ReadKind {
        match self {
            Self::Pull(_) => ReadKind::Pull,
            Self::Comments(_) => ReadKind::Comments,
            Self::ReviewComments(_) => ReadKind::ReviewComments,
            Self::Reviews(_) => ReadKind::Reviews,
            Self::Threads(_) => ReadKind::Threads,
            Self::Runs(..) => ReadKind::Runs,
            Self::Suites(..) => ReadKind::Suites,
            Self::Statuses(..) => ReadKind::Statuses,
        }
    }
}

/// A tracker call a test can make fail once with [`FakeTracker::fail_next_call`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FakeCall {
    /// [`Issues::read_issue`].
    ReadIssue,
    /// [`LabelHistory::read_label_setters`].
    ReadLabelSetters,
    /// [`Collaborators::read_parent`].
    ReadParent,
    /// [`Collaborators::read_permission`].
    ReadPermission,
    /// [`Statuses::read_status`].
    ReadStatus,
    /// [`Statuses::set_status`].
    SetStatus,
    /// [`Comments::post_comment`].
    PostComment,
    /// [`Assignments::assign`].
    Assign,
    /// [`Assignments::release`].
    Release,
    /// [`Assignments::own_assignees`].
    OwnAssignees,
    /// [`Assignments::release_named`].
    ReleaseNamed,
    /// [`Reactions::react_plus_one`].
    React,
    /// [`CommentEdits::edit_comment`].
    EditComment,
    /// [`CommentEdits::update_artifact`].
    UpdateArtifact,
    /// [`IssueBodies::read_issue_body`].
    ReadIssueBody,
    /// [`IssueBodies::rewrite_issue_body`].
    RewriteIssueBody,
    /// [`ReviewRequests::request_reviewers`].
    RequestReviewers,
    /// [`ReviewTimeline::read_review_timeline`].
    ReadReviewTimeline,
    /// [`Merges::read_pull_commits`].
    ReadPullCommits,
}

/// Why a fake tracker call failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FakeTrackerError {
    /// No issue of this number was seeded.
    #[error("no issue #{0}", issue.0)]
    NoSuchIssue { issue: IssueNumber },
    /// The test made the issue unreadable.
    #[error("issue #{0} cannot be read", issue.0)]
    Unreadable { issue: IssueNumber },
    /// The repository has no status of this name; nothing was written.
    #[error("the repository has no issue status {name:?}")]
    UnknownStatus { name: String },
    /// The comment carries no key line, whatever its mark; nothing was written.
    #[error("the body does not carry its key line")]
    Unmarked,
    /// No seeded or posted comment has this id; nothing was written.
    #[error("no comment {comment}")]
    NoSuchComment { comment: u64 },
    /// No artifact of this number was seeded on the issue; nothing was written.
    #[error("no artifact {number} on issue #{0}", issue.0)]
    NoSuchArtifact { issue: IssueNumber, number: u64 },
    /// The test made the comment or artifact refuse changes; nothing was written.
    #[error("the change was refused")]
    Refused,
    /// No pull request of this number was seeded.
    #[error("no pull request #{0}", pr.0)]
    NoSuchPull { pr: PrNumber },
    /// No team of this slug was seeded, or the test made its members' reads fail as not found
    /// with [`FakeTracker::fail_team_members`].
    #[error("no team {slug}")]
    NoSuchTeam { slug: String },
    /// The test made the team's members' reads fail with [`FakeTracker::fail_team_members`].
    #[error("the members of team {slug} cannot be read")]
    TeamMembersFailed { slug: String },
    /// The test made the team's members' reads hit a rate limit, with the host's wait, with
    /// [`FakeTracker::fail_team_members`].
    #[error("the members of team {slug} are rate limited")]
    TeamRateLimited {
        slug: String,
        wait: Option<Duration>,
    },
    /// The revision is not a full commit id; nothing was read.
    #[error("{rev:?} is not a full commit id", rev = rev.0)]
    InvalidRev { rev: RevId },
    /// A scripted merge whose fate is unknown; `landed` says whether it may have landed.
    #[error("the merge's fate is unknown")]
    MergeLost { landed: bool },
    /// The GitHub tracker does not support the operation yet, so neither does the fake.
    #[error("the fake tracker does not support {operation}")]
    Unsupported { operation: &'static str },
    /// The test made this call fail with [`FakeTracker::fail_next_call`]; nothing was written.
    #[error("the call failed: {0:?}")]
    CallFailed(FakeCall),
    /// The test made listings fail.
    #[error("the listing failed")]
    ListingFailed,
    /// The test made this filing write fail with [`FakeTracker::fail_write`]; nothing of it was
    /// written.
    #[error("filing write {0} failed")]
    WriteFailed(usize),
    /// The child already has another parent; nothing was written.
    #[error("#{0} already has another parent", child.0)]
    OtherParent { child: IssueNumber },
    /// The test made the artifact's reads fail with [`FakeTracker::fail_artifact_reads`].
    #[error("artifact {number} on issue #{0} cannot be read", issue.0)]
    ArtifactReadFailed { issue: IssueNumber, number: u64 },
    /// The test made the login's permission read fail with [`FakeTracker::fail_permission`].
    #[error("the permission of {0} cannot be read", login.0)]
    PermissionFailed { login: Login },
    /// No seeded review thread has this id; nothing was written.
    #[error("no review thread {thread}")]
    NoSuchThread { thread: String },
    /// The test made the issue's reads hit a rate limit, with the host's wait.
    #[error("issue #{0} is rate limited", issue.0)]
    RateLimited {
        issue: IssueNumber,
        wait: Option<Duration>,
    },
    /// The test made the commit's check run reads fail with [`FakeTracker::fail_check_reads`].
    #[error("the check runs of {rev:?} cannot be read", rev = sha.0)]
    CheckReadFailed { sha: RevId },
    /// The test made the create refused outright with [`FakeTracker::refuse_create`]; nothing
    /// was filed.
    #[error("the create was refused")]
    CreateRefused,
    /// The test made the sub-issue link refused outright with [`FakeTracker::refuse_link`];
    /// nothing was linked.
    #[error("the sub-issue link was refused")]
    LinkRefused,
    /// The test made check run posts fail with [`FakeTracker::fail_check_posts`]; `for_good`
    /// is what [`CheckRunPosts::refused_for_good`] says of it. Nothing was posted.
    #[error("the check run post failed")]
    CheckPostFailed { for_good: bool },
    /// The test paused check run posts with [`FakeTracker::pause_check_posts`]; `wait` is what
    /// is left of the pause. Nothing was posted.
    #[error("check run posts are paused")]
    CheckPostPaused { wait: Duration },
    /// A repository read failed, as [`RepoReads`] says why.
    #[error("the repository read failed: {0}")]
    RepoRead(#[from] RepoReadError),
}

impl ReadFailure for FakeTrackerError {
    /// [`FakeTrackerError::NoSuchIssue`], [`FakeTrackerError::NoSuchPull`],
    /// [`FakeTrackerError::NoSuchArtifact`] and [`FakeTrackerError::NoSuchTeam`] are `NotFound`, as GitHub's 404 is, [`FakeTrackerError::RateLimited`] is `RateLimited` with its wait, and
    /// anything else, [`FakeTrackerError::ArtifactReadFailed`] included, is `Other`.
    fn read_failure(&self) -> ReadFailureKind {
        match self {
            Self::NoSuchIssue { .. }
            | Self::NoSuchPull { .. }
            | Self::NoSuchArtifact { .. }
            | Self::NoSuchTeam { .. } => ReadFailureKind::NotFound,
            Self::RateLimited { wait, .. } | Self::TeamRateLimited { wait, .. } => {
                ReadFailureKind::RateLimited { retry_after: *wait }
            }
            _ => ReadFailureKind::Other,
        }
    }

    /// The failures a test scripts as passing faults may clear; a refusal, an unknown item and a
    /// call the fake does not support are lasting, as GitHub's are.
    fn may_clear(&self) -> bool {
        match self {
            Self::CheckPostFailed { for_good } => !for_good,
            Self::RepoRead(error) => error.may_clear(),
            Self::Unreadable { .. }
            | Self::MergeLost { .. }
            | Self::CallFailed(_)
            | Self::ListingFailed
            | Self::WriteFailed(_)
            | Self::ArtifactReadFailed { .. }
            | Self::PermissionFailed { .. }
            | Self::RateLimited { .. }
            | Self::CheckReadFailed { .. }
            | Self::TeamMembersFailed { .. }
            | Self::TeamRateLimited { .. }
            | Self::CheckPostPaused { .. } => true,
            _ => false,
        }
    }
}

#[derive(Debug)]
struct State {
    issues: HashMap<IssueNumber, (Issue, Vec<Comment>)>,
    links: HashMap<IssueNumber, Vec<Link>>,
    blocked_by: HashMap<IssueNumber, Vec<Dependency>>,
    blocking: HashMap<IssueNumber, Vec<Dependency>>,
    fields: HashMap<(IssueNumber, FieldSource), String>,
    statuses: HashMap<IssueNumber, String>,
    known_statuses: Option<Vec<String>>,
    unreadable: HashSet<IssueNumber>,
    /// The issues whose reads hit a rate limit, with the host's wait.
    rate_limited: HashMap<IssueNumber, Option<Duration>>,
    field_errors: HashMap<IssueNumber, FieldError>,
    /// The calls that fail the next time they are made, once.
    failing_calls: HashMap<FakeCall, FakeTrackerError>,
    /// The issues whose next field write fails, once, with the error it fails with.
    failing_field_writes: HashMap<IssueNumber, FieldError>,
    /// The labels conflicts a role's field reads as, until it is written.
    conflicts: HashMap<(IssueNumber, FieldSource), Vec<String>>,
    /// The scripted value changes, applied one after each read of the field; `None` clears.
    field_changes: HashMap<(IssueNumber, FieldSource), VecDeque<Option<String>>>,
    /// The seeded field histories, by issue and role source.
    field_histories: HashMap<(IssueNumber, FieldSource), Vec<FieldChange>>,
    /// The issues whose field history reads fail, with the error they fail with.
    failing_histories: HashMap<IssueNumber, FakeTrackerError>,
    /// How many times [`FieldHistory::read_field_history`] was called, failed reads included.
    field_history_reads: usize,
    /// The comments carrying the bot's `+1`.
    reacted: HashSet<u64>,
    artifacts: HashMap<(IssueNumber, u64), Artifact>,
    /// Each issue's assignees, in the order they were seeded or assigned.
    assignees: HashMap<IssueNumber, Vec<Login>>,
    /// Each issue's `assigned` events, in the order they were seeded or made.
    assigned_events: HashMap<IssueNumber, Vec<AssignedEvent>>,
    /// The id the next `assigned` event the fake makes gets.
    next_event: u64,
    /// The logins' roles; an unset login is [`RepoRole::NoAccess`].
    roles: HashMap<Login, RepoRole>,
    refused_comments: HashSet<u64>,
    refused_artifacts: HashSet<(IssueNumber, u64)>,
    /// How many times [`ArtifactReads::read_artifact`] was called for each artifact, failed
    /// reads included.
    artifact_reads: HashMap<(IssueNumber, u64), usize>,
    /// The artifacts whose reads fail with [`FakeTrackerError::ArtifactReadFailed`].
    failing_artifacts: HashSet<(IssueNumber, u64)>,
    /// The pull requests; each one's `head` is its current head.
    pulls: HashMap<PrNumber, PullDetail>,
    reviews: HashMap<PrNumber, Vec<Review>>,
    review_comments: HashMap<PrNumber, Vec<ReviewComment>>,
    review_threads: HashMap<PrNumber, Vec<ReviewThread>>,
    requested_reviewers: HashMap<PrNumber, RequestedReviewers>,
    /// Each pull request's review requests and dismissals, in timeline order.
    review_timelines: HashMap<PrNumber, Vec<ReviewTimelineEvent>>,
    /// How many times [`ReviewTimeline::read_review_timeline`] was called, failed reads included.
    review_timeline_reads: usize,
    /// Each team's members, by slug.
    team_members: HashMap<String, Vec<Login>>,
    /// The teams whose members' reads fail, with how.
    failing_teams: HashMap<String, ReadFailureKind>,
    /// How many times [`Teams::read_team_members`] was called, failed reads included.
    team_member_reads: usize,
    changed_files: HashMap<PrNumber, Vec<ChangedFile>>,
    /// Each pull request's commits, oldest first, as [`FakeTracker::set_pull_commits`] seeded
    /// them.
    pull_commits: HashMap<PrNumber, Vec<PrCommit>>,
    check_runs: HashMap<RevId, Vec<CheckRun>>,
    /// The commits whose check run reads fail.
    failing_check_reads: HashSet<RevId>,
    /// The accepted check run posts, in order.
    posted_check_runs: Vec<PostedCheckRun>,
    /// Whether check run posts fail, and if so whether for good.
    failing_check_posts: Option<bool>,
    /// The scripted answers of the next check run posts, first to last: `None` accepts a post,
    /// `Some(for_good)` fails it.
    check_post_script: VecDeque<Option<bool>>,
    /// When the pause of the check run posts ends.
    check_posts_paused_until: Option<tokio::time::Instant>,
    /// How many times [`Reviews::read_pull`] was called, failed reads included.
    pull_reads: usize,
    check_suites: HashMap<RevId, Vec<CheckSuite>>,
    commit_statuses: HashMap<RevId, CombinedStatus>,
    /// The repository's file texts, by commit and path.
    files: HashMap<(RevId, String), String>,
    /// The tip of each branch, as [`RepoReads::branch_head`] answers it.
    branch_heads: HashMap<BranchName, RevId>,
    /// The scripted answers of each branch's reads, answered first to last before the seeded tip.
    branch_scripts: HashMap<BranchName, VecDeque<Result<RevId, RepoReadError>>>,
    /// How many times each branch was read.
    branch_reads: HashMap<BranchName, usize>,
    /// The scripted merges of each pull request, answered first to last.
    merges: HashMap<PrNumber, Vec<FakeMerge>>,
    /// The scripted read changes, by the read that applies them and the pull request they
    /// were queued on; runs, suites and statuses are keyed by the pull request too.
    changes: HashMap<(ReadKind, PrNumber), VecDeque<FakeChange>>,
    /// The logins whose permission reads fail.
    failing_permissions: HashSet<Login>,
    /// The review threads whose reply and resolution GitHub refuses.
    refused_threads: HashSet<String>,
    now: String,
    next_comment: u64,
    writes: Vec<FakeWrite>,
    /// How many times [`Collaborators::read_permission`] was called.
    permission_reads: usize,
    /// How many times [`Collaborators::read_parent`] was called.
    parent_reads: usize,
    /// How many times [`Issues::read_issue`] was called.
    issue_reads: usize,
    /// How many times [`PullConversations::read_pull_conversation`] was called.
    pull_conversation_reads: usize,
    /// How many times [`NamedFieldReads::read_named_fields`] was called.
    named_field_reads: usize,
    /// How many times [`Fields::read_field`] was called.
    field_reads: usize,
    /// How many times [`Links::read_dependencies`] was called.
    dependency_reads: usize,
    /// Every listing asked for, in order.
    listings: Vec<IssueQuery>,
    /// Whether listings fail.
    fail_listings: bool,
    fail_pull_listings: bool,
    /// Every blockers listing asked for, in order.
    blocker_listings: Vec<IssueFilter>,
    /// Whether blockers listings fail.
    fail_blockers: bool,
    /// How many more `read_dependencies(issue, Direction::BlockedBy)` calls fail, by issue.
    failing_blocked_by: HashMap<IssueNumber, usize>,
    /// How many blockers the blockers listing shows of an issue; `None` leaves the issue out.
    shown_blockers: HashMap<IssueNumber, Option<usize>>,
    /// Who set an issue's label, where it is not the issue's author.
    label_setters: HashMap<IssueNumber, LabelSetters>,
    /// The issues whose labels' setters the blockers listings do not show.
    hidden_setters: HashSet<IssueNumber>,
    /// The issues [`LabelHistory::read_label_setters`] was called for, in order.
    setter_reads: Vec<IssueNumber>,
    /// The login the issues the fake files are authored by; the bot when unset.
    filer: Option<Login>,
    /// The repository a dependency names, in `owner/name` form.
    repository: String,
    /// How many filing writes were tried, failed ones included.
    filing_writes: usize,
    /// The filing write that fails, counted from 1.
    fail_write: Option<usize>,
    /// Whether the next create is refused outright.
    refuse_create: bool,
    /// Whether the next sub-issue link is refused outright.
    refuse_link: bool,
    /// The highest number of an issue [`FakeTracker::delete_issue`] deleted, which a create
    /// never takes again.
    deleted: u64,
    /// How many listings leave out each issue the fake files.
    lag: usize,
    /// The filed issues listings still leave out, each with the listings left.
    lagging: HashMap<IssueNumber, usize>,
    /// The update time of the issues the fake filed or a test dated, RFC 3339.
    updated: HashMap<IssueNumber, String>,
    /// The creation time a test gave each issue, RFC 3339, which its reads carry.
    created: HashMap<IssueNumber, String>,
}

impl State {
    /// Answers the next check run post on `sha`: the next scripted answer, or, with none queued,
    /// the pause or the failure the test set. A `sha` that is not a full commit id is
    /// [`FakeTrackerError::InvalidRev`].
    fn answer_check_post(&mut self, sha: &RevId) -> Result<(), FakeTrackerError> {
        let failing = match self.check_post_script.pop_front() {
            Some(answer) => answer,
            None => {
                let now = tokio::time::Instant::now();
                if let Some(until) = self.check_posts_paused_until.filter(|until| *until > now) {
                    return Err(FakeTrackerError::CheckPostPaused { wait: until - now });
                }
                self.failing_check_posts
            }
        };
        if let Some(for_good) = failing {
            return Err(FakeTrackerError::CheckPostFailed { for_good });
        }
        if !is_commit_id(&sha.0) {
            return Err(FakeTrackerError::InvalidRev { rev: sha.clone() });
        }
        Ok(())
    }

    /// Records a check run post.
    fn record_check_run(
        &mut self,
        sha: &RevId,
        name: &str,
        state: CheckRunState,
        content: CheckRunContent,
    ) {
        let writes_before = self.writes.len();
        self.posted_check_runs.push(PostedCheckRun {
            sha: sha.clone(),
            name: name.to_owned(),
            state,
            content,
            writes_before,
        });
    }

    /// Fails `call` when the test made it fail; the failure is used up.
    fn call(&mut self, call: FakeCall) -> Result<(), FakeTrackerError> {
        match self.failing_calls.remove(&call) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Who set `label` on `issue`: what [`FakeTracker::put_label_setter`] gave, else the
    /// issue's author.
    fn label_setter(&self, issue: &Issue, label: &str) -> SetBy {
        self.label_setters
            .get(&issue.number)
            .and_then(|setters| setters.get(label))
            .cloned()
            .unwrap_or_else(|| {
                SetBy::Known(LabelSetter {
                    login: issue.author.clone(),
                    bot: issue.author_is_bot,
                })
            })
    }

    /// The issue, unless it is rate limited, unknown or unreadable.
    fn issue(&self, issue: &IssueNumber) -> Result<&(Issue, Vec<Comment>), FakeTrackerError> {
        if let Some(wait) = self.rate_limited.get(issue) {
            return Err(FakeTrackerError::RateLimited {
                issue: issue.clone(),
                wait: *wait,
            });
        }
        if self.unreadable.contains(issue) {
            return Err(FakeTrackerError::Unreadable {
                issue: issue.clone(),
            });
        }
        self.issues
            .get(issue)
            .ok_or_else(|| FakeTrackerError::NoSuchIssue {
                issue: issue.clone(),
            })
    }

    /// The assignees of `issue` that [`releasable`] names with the plane's logins `own`.
    fn releasable(&self, issue: &IssueNumber, own: &[Login]) -> Vec<Login> {
        let current = self.assignees.get(issue).map_or(&[][..], Vec::as_slice);
        let events = self
            .assigned_events
            .get(issue)
            .map_or(&[][..], Vec::as_slice);
        releasable(current, events, own)
    }

    /// Removes `released` from `issue`'s assignees and records it, unless there is nobody.
    fn release(&mut self, issue: IssueNumber, released: Vec<Login>) {
        if released.is_empty() {
            return;
        }
        if let Some(assignees) = self.assignees.get_mut(&issue) {
            assignees.retain(|login| !released.contains(login));
        }
        self.writes.push(FakeWrite::Release {
            issue,
            logins: released,
        });
    }

    /// `issue` with its assignees from the fake's assignee state, sorted by login and each
    /// once, with the bot flags [`is_bot`] gives the logins alone, as `map_issue` maps them.
    fn with_assignees(&self, mut issue: Issue) -> Issue {
        let mut assignees: Vec<Assignee> = self
            .assignees
            .get(&issue.number)
            .into_iter()
            .flatten()
            .map(|login| Assignee {
                bot: is_bot(&login.0, None),
                login: login.clone(),
            })
            .collect();
        assignees.sort();
        assignees.dedup_by(|later, earlier| later.login == earlier.login);
        issue.assignees = assignees;
        issue
    }

    /// What a listing's entry says of the seeded `issue` beside its fields: its status, its
    /// field-mode roles' values, the parent its links name, and how many of its linked
    /// sub-issues are closed.
    fn details(&self, issue: &IssueNumber) -> IssueDetails {
        let closed = self
            .links
            .get(issue)
            .into_iter()
            .flatten()
            .filter(|link| link.kind == LinkKind::SubItem)
            .filter_map(|link| self.issues.get(&IssueNumber(link.number)))
            .filter(|(child, _)| !child.state.eq_ignore_ascii_case("open"))
            .count();
        IssueDetails {
            status: self.statuses.get(issue).cloned(),
            fields: self
                .fields
                .iter()
                .filter(|((at, _), _)| at == issue)
                .filter_map(|((_, source), value)| match source {
                    FieldSource::Field { name } => Some((name.clone(), value.clone())),
                    FieldSource::Labels { .. } => None,
                })
                .collect(),
            parent: self.parent_of(issue),
            sub_issues_completed: u64::try_from(closed).unwrap_or(u64::MAX),
        }
    }

    /// The issue's field checks: it must be readable and seeded, and carry no injected error.
    fn field_check(&self, issue: &IssueNumber) -> Result<(), FieldError> {
        self.issue(issue)
            .map_err(|error| FieldError::Transport(error.to_string()))?;
        match self.field_errors.get(issue) {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// The comment `id` on any issue, unless it is unknown or refuses changes.
    fn comment_mut(&mut self, id: u64) -> Result<&mut Comment, FakeTrackerError> {
        let refused = self.refused_comments.contains(&id);
        let comment = self
            .issues
            .values_mut()
            .flat_map(|(_, comments)| comments.iter_mut())
            .find(|comment| comment.id == id)
            .ok_or(FakeTrackerError::NoSuchComment { comment: id })?;
        if refused {
            return Err(FakeTrackerError::Refused);
        }
        Ok(comment)
    }

    /// The pull request, unless it is unknown.
    fn pull(&self, pr: &PrNumber) -> Result<&PullDetail, FakeTrackerError> {
        self.pulls
            .get(pr)
            .ok_or_else(|| FakeTrackerError::NoSuchPull { pr: pr.clone() })
    }

    /// A seeded per-PR list, after checking that the pull request is known.
    fn pr_list<V: Clone>(
        &self,
        pr: &PrNumber,
        lists: &HashMap<PrNumber, Vec<V>>,
    ) -> Result<Vec<V>, FakeTrackerError> {
        self.pull(pr)?;
        Ok(lists.get(pr).cloned().unwrap_or_default())
    }

    /// The answer to a merge of `pr` at `sha`: its script if one is queued, and otherwise its
    /// state, not mergeable first, then head moved, else merged at the fake's current time.
    fn merge(&mut self, pr: &PrNumber, sha: &RevId) -> Result<MergeOutcome, FakeTrackerError> {
        let script = self
            .merges
            .get_mut(pr)
            .filter(|queue| !queue.is_empty())
            .map(|queue| queue.remove(0));
        let now = self.now.clone();
        let pull = self
            .pulls
            .get_mut(pr)
            .ok_or_else(|| FakeTrackerError::NoSuchPull { pr: pr.clone() })?;
        match script {
            Some(FakeMerge::Merged(merged)) => {
                mark_merged(pull, &merged.sha, &now);
                Ok(MergeOutcome::Merged(merged))
            }
            Some(FakeMerge::HeadMoved { head }) => {
                pull.head = head;
                Ok(MergeOutcome::HeadMoved)
            }
            Some(FakeMerge::NotMergeable) => Ok(MergeOutcome::NotMergeable),
            Some(FakeMerge::Lost { landed }) => Err(FakeTrackerError::MergeLost { landed }),
            Some(FakeMerge::LostButMerged(merged)) => {
                mark_merged(pull, &merged.sha, &now);
                Err(FakeTrackerError::MergeLost { landed: true })
            }
            None => {
                if pull.merged || pull.state != "open" || pull.mergeable == Some(false) {
                    return Ok(MergeOutcome::NotMergeable);
                }
                if pull.head != *sha {
                    return Ok(MergeOutcome::HeadMoved);
                }
                let commit = RevId(format!("{:040x}", pr.0));
                mark_merged(pull, &commit, &now);
                Ok(MergeOutcome::Merged(Merged { sha: commit }))
            }
        }
    }

    /// Applies the next change queued for `kind`'s read: of `pr`, or for a commit read, of
    /// whichever pull request queued a change for that commit.
    fn apply_next(&mut self, kind: ReadKind, pr: Option<&PrNumber>, sha: Option<&RevId>) {
        let key = match pr {
            Some(pr) => Some((kind, pr.clone())),
            None => self
                .changes
                .iter()
                .find(|((queued, _), queue)| {
                    *queued == kind
                        && queue.front().is_some_and(|change| match change {
                            FakeChange::Runs(at, _)
                            | FakeChange::Suites(at, _)
                            | FakeChange::Statuses(at, _) => Some(at) == sha,
                            _ => false,
                        })
                })
                .map(|(key, _)| key.clone()),
        };
        let Some(key) = key else { return };
        let Some(change) = self.changes.get_mut(&key).and_then(VecDeque::pop_front) else {
            return;
        };
        let pr = key.1;
        match change {
            FakeChange::Pull(pull) => {
                self.pulls.insert(pr, *pull);
            }
            FakeChange::Comments(comments) => {
                let issue = IssueNumber(pr.0);
                if let Some((_, seeded)) = self.issues.get_mut(&issue) {
                    *seeded = comments;
                }
            }
            FakeChange::ReviewComments(comments) => {
                self.review_comments.insert(pr, comments);
            }
            FakeChange::Reviews(reviews) => {
                self.reviews.insert(pr, reviews);
            }
            FakeChange::Threads(threads) => {
                self.review_threads.insert(pr, threads);
            }
            FakeChange::Runs(sha, runs) => {
                self.check_runs.insert(sha, runs);
            }
            FakeChange::Suites(sha, suites) => {
                self.check_suites.insert(sha, suites);
            }
            FakeChange::Statuses(sha, status) => {
                self.commit_statuses.insert(sha, status);
            }
        }
    }

    /// Counts one filing write, failing it when it is the one the test made fail.
    fn filing_write(&mut self) -> Result<(), FakeTrackerError> {
        self.filing_writes += 1;
        if self.fail_write == Some(self.filing_writes) {
            return Err(FakeTrackerError::WriteFailed(self.filing_writes));
        }
        Ok(())
    }

    /// Fails the create with [`FakeTrackerError::CreateRefused`], counting no filing write,
    /// when the test made it refused; the refusal is used up.
    fn refused_create(&mut self) -> Result<(), FakeTrackerError> {
        if std::mem::take(&mut self.refuse_create) {
            return Err(FakeTrackerError::CreateRefused);
        }
        Ok(())
    }

    /// Files `item` under the next free number, past any deleted, authored by `author`, stamped
    /// with the fake's current time and kept out of the next listings the lag names.
    fn file(&mut self, item: &SubItem, author: Login) -> Issue {
        let highest = self.issues.keys().map(|n| n.0).max().unwrap_or(0);
        let number = IssueNumber(highest.max(self.deleted) + 1);
        let issue = Issue {
            number: number.clone(),
            title: item.title.clone(),
            body: item.body.clone(),
            state: "open".to_owned(),
            labels: item.labels.clone(),
            issue_type: item.issue_type,
            type_name: None,
            author_is_bot: is_bot(&author.0, None),
            author,
            url: format!("fake://issues/{}", number.0),
            state_reason: None,
            sub_issues: 0,
            blocked_by: 0,
            assignees: Vec::new(),
            updated_at: None,
            closed_at: None,
        };
        self.issues
            .insert(number.clone(), (issue.clone(), Vec::new()));
        let now = self.now.clone();
        self.updated.insert(number.clone(), now);
        if self.lag > 0 {
            self.lagging.insert(number, self.lag);
        }
        issue
    }

    /// The parent `child`'s links name, if any.
    fn parent_of(&self, child: &IssueNumber) -> Option<IssueNumber> {
        self.links.get(child).and_then(|links| {
            links
                .iter()
                .find(|link| link.kind == LinkKind::Parent)
                .map(|link| IssueNumber(link.number))
        })
    }

    /// Links `child` under `parent` in both directions and records the write.
    fn link_sub_item(&mut self, parent: &IssueNumber, child: &IssueNumber) {
        self.links.entry(parent.clone()).or_default().push(Link {
            kind: LinkKind::SubItem,
            number: child.0,
        });
        self.links.entry(child.clone()).or_default().push(Link {
            kind: LinkKind::Parent,
            number: parent.0,
        });
        self.writes.push(FakeWrite::LinkSubItem {
            parent: parent.clone(),
            child: child.clone(),
        });
    }

    fn dependencies(&mut self, direction: Direction) -> &mut HashMap<IssueNumber, Vec<Dependency>> {
        match direction {
            Direction::BlockedBy => &mut self.blocked_by,
            Direction::Blocking => &mut self.blocking,
        }
    }
}

/// An in-memory tracker that posts as `bot` and records every accepted write.
#[derive(Debug)]
pub struct FakeTracker {
    bot: Login,
    /// The plane's own logins, whose assignments [`Assignments::release`] releases.
    own_logins: Vec<Login>,
    state: Mutex<State>,
}

impl FakeTracker {
    /// An empty tracker whose comments are posted as `bot`, accepting any status.
    pub fn new(bot: Login) -> Self {
        Self {
            bot,
            own_logins: Vec::new(),
            state: Mutex::new(State {
                issues: HashMap::new(),
                links: HashMap::new(),
                blocked_by: HashMap::new(),
                blocking: HashMap::new(),
                fields: HashMap::new(),
                statuses: HashMap::new(),
                known_statuses: None,
                unreadable: HashSet::new(),
                rate_limited: HashMap::new(),
                field_errors: HashMap::new(),
                failing_calls: HashMap::new(),
                failing_field_writes: HashMap::new(),
                conflicts: HashMap::new(),
                field_changes: HashMap::new(),
                field_histories: HashMap::new(),
                failing_histories: HashMap::new(),
                field_history_reads: 0,
                reacted: HashSet::new(),
                artifacts: HashMap::new(),
                assignees: HashMap::new(),
                assigned_events: HashMap::new(),
                next_event: 1,
                roles: HashMap::new(),
                refused_comments: HashSet::new(),
                refused_artifacts: HashSet::new(),
                artifact_reads: HashMap::new(),
                failing_artifacts: HashSet::new(),
                pulls: HashMap::new(),
                reviews: HashMap::new(),
                review_comments: HashMap::new(),
                review_threads: HashMap::new(),
                requested_reviewers: HashMap::new(),
                review_timelines: HashMap::new(),
                review_timeline_reads: 0,
                team_members: HashMap::new(),
                failing_teams: HashMap::new(),
                team_member_reads: 0,
                changed_files: HashMap::new(),
                pull_commits: HashMap::new(),
                check_runs: HashMap::new(),
                failing_check_reads: HashSet::new(),
                posted_check_runs: Vec::new(),
                failing_check_posts: None,
                check_post_script: VecDeque::new(),
                check_posts_paused_until: None,
                pull_reads: 0,
                check_suites: HashMap::new(),
                commit_statuses: HashMap::new(),
                files: HashMap::new(),
                branch_heads: HashMap::new(),
                branch_scripts: HashMap::new(),
                branch_reads: HashMap::new(),
                merges: HashMap::new(),
                changes: HashMap::new(),
                failing_permissions: HashSet::new(),
                refused_threads: HashSet::new(),
                now: START.to_owned(),
                next_comment: 1,
                writes: Vec::new(),
                permission_reads: 0,
                parent_reads: 0,
                issue_reads: 0,
                pull_conversation_reads: 0,
                field_reads: 0,
                named_field_reads: 0,
                dependency_reads: 0,
                listings: Vec::new(),
                fail_listings: false,
                fail_pull_listings: false,
                blocker_listings: Vec::new(),
                fail_blockers: false,
                failing_blocked_by: HashMap::new(),
                shown_blockers: HashMap::new(),
                label_setters: HashMap::new(),
                hidden_setters: HashSet::new(),
                setter_reads: Vec::new(),
                filer: None,
                repository: FAKE_REPOSITORY.to_owned(),
                filing_writes: 0,
                fail_write: None,
                refuse_create: false,
                refuse_link: false,
                deleted: 0,
                lag: 0,
                lagging: HashMap::new(),
                updated: HashMap::new(),
                created: HashMap::new(),
            }),
        }
    }

    /// The tracker accepting only the statuses named in `names`.
    #[must_use]
    pub fn with_statuses<'a>(self, names: impl IntoIterator<Item = &'a str>) -> Self {
        self.state().known_statuses = Some(names.into_iter().map(str::to_owned).collect());
        self
    }

    /// The tracker naming `repository` (`owner/name`) as its own, in place of
    /// [`FAKE_REPOSITORY`]: the repository of the dependencies it links and of the sub-issues it
    /// lists, and the one whose dependencies a close or reopen updates.
    #[must_use]
    pub fn with_repository(self, repository: &str) -> Self {
        self.state().repository = repository.to_owned();
        self
    }

    /// The tracker trusting `logins` as the plane's own, as
    /// [`GitHubTracker::with_own_logins`](crate::tracker::github::GitHubTracker::with_own_logins)
    /// does. None by default, and `bot` is not added, so a fake built without them releases
    /// nothing.
    #[must_use]
    pub fn with_own_logins(mut self, logins: Vec<Login>) -> Self {
        self.own_logins = logins;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panicking test leaves nothing another test shares.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Seeds `issue`, replacing any issue of its number and keeping that issue's comments.
    pub fn add_issue(&self, issue: Issue) {
        let mut state = self.state();
        let comments = state
            .issues
            .remove(&issue.number)
            .map(|(_, comments)| comments)
            .unwrap_or_default();
        state.issues.insert(issue.number.clone(), (issue, comments));
    }

    /// Seeds a comment on a seeded issue, without recording a write.
    ///
    /// # Panics
    ///
    /// When `issue` was not seeded.
    pub fn add_comment(&self, issue: &IssueNumber, comment: Comment) {
        let mut state = self.state();
        let Some((_, comments)) = state.issues.get_mut(issue) else {
            panic!("no issue #{} was seeded", issue.0);
        };
        comments.push(comment);
    }

    /// Seeds `issue`'s links, replacing any.
    pub fn set_links(&self, issue: &IssueNumber, links: Vec<Link>) {
        self.state().links.insert(issue.clone(), links);
    }

    /// Seeds the issues that block `issue`, or that it blocks, replacing any.
    pub fn set_dependencies(
        &self,
        issue: &IssueNumber,
        direction: Direction,
        dependencies: Vec<Dependency>,
    ) {
        self.state()
            .dependencies(direction)
            .insert(issue.clone(), dependencies);
    }

    /// Seeds the raw option name a role's field holds on `issue`, mapped or not.
    pub fn put_field(&self, issue: &IssueNumber, field: FieldSource, option: &str) {
        self.state()
            .fields
            .insert((issue.clone(), field), option.to_owned());
    }

    /// Makes every read of a role's field on `issue` a labels conflict of `names`, until any
    /// [`Fields::set_field`] on that role clears it.
    pub fn put_conflict(&self, issue: &IssueNumber, field: FieldSource, names: &[&str]) {
        self.state().conflicts.insert(
            (issue.clone(), field),
            names.iter().map(|name| (*name).to_owned()).collect(),
        );
    }

    /// Seeds `issue`'s status.
    pub fn put_status(&self, issue: &IssueNumber, status: &str) {
        self.state()
            .statuses
            .insert(issue.clone(), status.to_owned());
    }

    /// Makes every read of `issue` fail.
    pub fn unreadable(&self, issue: &IssueNumber) {
        self.state().unreadable.insert(issue.clone());
    }

    /// Makes every read of `issue` hit a rate limit, with the host's `wait`.
    pub fn rate_limited(&self, issue: &IssueNumber, wait: Duration) {
        self.state().rate_limited.insert(issue.clone(), Some(wait));
    }

    /// Makes the next `call` on any item fail with [`FakeTrackerError::CallFailed`], once, as a
    /// transient fault would.
    pub fn fail_next_call(&self, call: FakeCall) {
        self.fail_next_call_with(call, FakeTrackerError::CallFailed(call));
    }

    /// Makes the next `call` on any item fail with `error`, once; nothing is written.
    pub fn fail_next_call_with(&self, call: FakeCall, error: FakeTrackerError) {
        self.state().failing_calls.insert(call, error);
    }

    /// Makes the next [`Fields::set_field`] of `issue` fail with `error`, once; reads and later
    /// writes are served.
    pub fn fail_next_field_write(&self, issue: &IssueNumber, error: FieldError) {
        self.state()
            .failing_field_writes
            .insert(issue.clone(), error);
    }

    /// Makes every field read and write of `issue` fail with `error`.
    pub fn fail_fields(&self, issue: &IssueNumber, error: FieldError) {
        self.state().field_errors.insert(issue.clone(), error);
    }

    /// Queues `changes` to a role's field on `issue`: each later read of the field answers from
    /// the value it holds, then applies the next queued change, `None` clearing the field. The
    /// changes are not recorded as writes.
    pub fn script_field_changes(
        &self,
        issue: &IssueNumber,
        field: FieldSource,
        changes: Vec<Option<String>>,
    ) {
        self.state()
            .field_changes
            .entry((issue.clone(), field))
            .or_default()
            .extend(changes);
    }

    /// Seeds the history of a role's field on `issue`, its changes in timeline order, replacing
    /// any.
    pub fn put_field_history(
        &self,
        issue: &IssueNumber,
        field: FieldSource,
        changes: Vec<FieldChange>,
    ) {
        self.state()
            .field_histories
            .insert((issue.clone(), field), changes);
    }

    /// Makes every field history read of `issue` fail with `error`.
    pub fn fail_field_history(&self, issue: &IssueNumber, error: FakeTrackerError) {
        self.state().failing_histories.insert(issue.clone(), error);
    }

    /// How many times [`FieldHistory::read_field_history`] was called, failed reads included.
    pub fn field_history_reads(&self) -> usize {
        self.state().field_history_reads
    }

    /// Seeds the artifact numbered `number` on `issue`, replacing any.
    pub fn add_artifact(&self, issue: &IssueNumber, number: u64, artifact: Artifact) {
        self.state()
            .artifacts
            .insert((issue.clone(), number), artifact);
    }

    /// Seeds an assignee of `issue` with the `assigned` event that made it, without recording a
    /// write; the assignee is added once, whatever the events.
    pub fn seed_assignment(&self, issue: &IssueNumber, event: AssignedEvent) {
        let mut state = self.state();
        let assignees = state.assignees.entry(issue.clone()).or_default();
        if !assignees.contains(&event.assignee) {
            assignees.push(event.assignee.clone());
        }
        state
            .assigned_events
            .entry(issue.clone())
            .or_default()
            .push(event);
    }

    /// Seeds an assignee of `issue` without any `assigned` event, without recording a write.
    pub fn seed_assignee(&self, issue: &IssueNumber, login: Login) {
        let mut state = self.state();
        let assignees = state.assignees.entry(issue.clone()).or_default();
        if !assignees.contains(&login) {
            assignees.push(login);
        }
    }

    /// Removes `login` from `issue`'s assignees, as a person unassigning it would, without
    /// recording a write.
    pub fn remove_assignee(&self, issue: &IssueNumber, login: &Login) {
        if let Some(assignees) = self.state().assignees.get_mut(issue) {
            assignees.retain(|assigned| assigned != login);
        }
    }

    /// `issue`'s assignees, seeded and assigned and not released, in order.
    pub fn assignees(&self, issue: &IssueNumber) -> Vec<Login> {
        self.state()
            .assignees
            .get(issue)
            .cloned()
            .unwrap_or_default()
    }

    /// Seeds `login`'s role on the repository.
    pub fn set_role(&self, login: Login, role: RepoRole) {
        self.state().roles.insert(login, role);
    }

    /// Makes every reaction to and edit of the comment `id` fail with
    /// [`FakeTrackerError::Refused`].
    pub fn refuse_comment(&self, id: u64) {
        self.state().refused_comments.insert(id);
    }

    /// Makes every update of the artifact numbered `number` on `issue` fail with
    /// [`FakeTrackerError::Refused`].
    pub fn refuse_artifact(&self, issue: &IssueNumber, number: u64) {
        self.state()
            .refused_artifacts
            .insert((issue.clone(), number));
    }

    /// Makes every read of the artifact numbered `number` on `issue` fail with
    /// [`FakeTrackerError::ArtifactReadFailed`], until [`FakeTracker::serve_artifact_reads`].
    pub fn fail_artifact_reads(&self, issue: &IssueNumber, number: u64) {
        self.state()
            .failing_artifacts
            .insert((issue.clone(), number));
    }

    /// Makes the reads of the artifact numbered `number` on `issue` succeed again.
    pub fn serve_artifact_reads(&self, issue: &IssueNumber, number: u64) {
        self.state()
            .failing_artifacts
            .remove(&(issue.clone(), number));
    }

    /// How many times [`ArtifactReads::read_artifact`] was called for the artifact numbered
    /// `number` on `issue`, failed reads included.
    pub fn artifact_reads(&self, issue: &IssueNumber, number: u64) -> usize {
        self.state()
            .artifact_reads
            .get(&(issue.clone(), number))
            .copied()
            .unwrap_or(0)
    }

    /// Seeds `pull`, replacing any pull request of its number; its `head` becomes the pull
    /// request's current head.
    pub fn add_pull(&self, pull: PullDetail) {
        self.state().pulls.insert(pull.number.clone(), pull);
    }

    /// Seeds `pr`'s reviews, replacing any.
    pub fn set_reviews(&self, pr: &PrNumber, reviews: Vec<Review>) {
        self.state().reviews.insert(pr.clone(), reviews);
    }

    /// Seeds `pr`'s review comments, replacing any.
    pub fn set_review_comments(&self, pr: &PrNumber, comments: Vec<ReviewComment>) {
        self.state().review_comments.insert(pr.clone(), comments);
    }

    /// Seeds `pr`'s review threads, replacing any.
    pub fn set_review_threads(&self, pr: &PrNumber, threads: Vec<ReviewThread>) {
        self.state().review_threads.insert(pr.clone(), threads);
    }

    /// Seeds the reviewers `pr`'s review is still requested from, replacing any.
    pub fn set_requested_reviewers(&self, pr: &PrNumber, requested: RequestedReviewers) {
        self.state()
            .requested_reviewers
            .insert(pr.clone(), requested);
    }

    /// Adds `events` at the end of `pr`'s review timeline.
    pub fn add_review_timeline(&self, pr: &PrNumber, events: Vec<ReviewTimelineEvent>) {
        self.state()
            .review_timelines
            .entry(pr.clone())
            .or_default()
            .extend(events);
    }

    /// How many times [`ReviewTimeline::read_review_timeline`] was called, failed reads included.
    pub fn review_timeline_reads(&self) -> usize {
        self.state().review_timeline_reads
    }

    /// Seeds the members of the team `slug`, replacing any, and serves their reads again.
    pub fn set_team_members(&self, slug: &str, members: Vec<Login>) {
        let mut state = self.state();
        state.failing_teams.remove(slug);
        state.team_members.insert(slug.to_owned(), members);
    }

    /// Makes every read of the team `slug`'s members fail: as
    /// [`FakeTrackerError::NoSuchTeam`] for [`ReadFailureKind::NotFound`], as
    /// [`FakeTrackerError::TeamRateLimited`] with its wait for [`ReadFailureKind::RateLimited`],
    /// and as [`FakeTrackerError::TeamMembersFailed`] for [`ReadFailureKind::Other`].
    pub fn fail_team_members(&self, slug: &str, kind: ReadFailureKind) {
        self.state().failing_teams.insert(slug.to_owned(), kind);
    }

    /// How many times [`Teams::read_team_members`] was called, failed reads included.
    pub fn team_member_reads(&self) -> usize {
        self.state().team_member_reads
    }

    /// Seeds the files `pr` changes, replacing any.
    pub fn set_changed_files(&self, pr: &PrNumber, files: Vec<ChangedFile>) {
        self.state().changed_files.insert(pr.clone(), files);
    }

    /// Seeds the commits of `pr`, oldest first, replacing any, for [`Merges::read_pull_commits`].
    pub fn set_pull_commits(&self, pr: &PrNumber, commits: Vec<PrCommit>) {
        self.state().pull_commits.insert(pr.clone(), commits);
    }

    /// Seeds the check runs on commit `sha`, replacing any.
    pub fn set_check_runs(&self, sha: &RevId, runs: Vec<CheckRun>) {
        self.state().check_runs.insert(sha.clone(), runs);
    }

    /// Seeds the check suites on commit `sha`, replacing any.
    pub fn set_check_suites(&self, sha: &RevId, suites: Vec<CheckSuite>) {
        self.state().check_suites.insert(sha.clone(), suites);
    }

    /// Seeds the combined statuses on commit `sha`, replacing any.
    pub fn set_statuses(&self, sha: &RevId, status: CombinedStatus) {
        self.state().commit_statuses.insert(sha.clone(), status);
    }

    /// Seeds the text of the file at `path` in commit `rev`, replacing any.
    pub fn put_file(&self, rev: &RevId, path: &str, text: &str) {
        self.state()
            .files
            .insert((rev.clone(), path.to_owned()), text.to_owned());
    }

    /// Sets the tip of `branch` to `rev`, as a push to it would.
    pub fn set_branch_head(&self, branch: &BranchName, rev: RevId) {
        self.state().branch_heads.insert(branch.clone(), rev);
    }

    /// Queues the answers of `branch`'s next reads, first to last, after any already queued;
    /// once they are used up, the seeded tip answers again.
    pub fn script_branch_reads(
        &self,
        branch: &BranchName,
        answers: Vec<Result<RevId, RepoReadError>>,
    ) {
        self.state()
            .branch_scripts
            .entry(branch.clone())
            .or_default()
            .extend(answers);
    }

    /// How many times `branch` was read through [`RepoReads::branch_head`].
    pub fn branch_reads(&self, branch: &BranchName) -> usize {
        self.state().branch_reads.get(branch).copied().unwrap_or(0)
    }

    /// Moves `pr`'s current head to `head`, as a push to its branch would.
    ///
    /// # Panics
    ///
    /// When `pr` was not seeded.
    pub fn move_head(&self, pr: &PrNumber, head: RevId) {
        let mut state = self.state();
        let Some(pull) = state.pulls.get_mut(pr) else {
            panic!("no pull request #{} was seeded", pr.0);
        };
        pull.head = head;
    }

    /// Queues `merge` as the answer to `pr`'s next unscripted merge call; scripts are answered
    /// first to last.
    pub fn script_merge(&self, pr: &PrNumber, merge: FakeMerge) {
        self.state()
            .merges
            .entry(pr.clone())
            .or_default()
            .push(merge);
    }

    /// Queues `changes` to `pr`'s reads: each change waits for the read of its kind, which
    /// answers what is seeded and then applies it, replacing the seeded value. Changes of one
    /// kind apply one per read, first to last; the changes are not recorded as writes.
    pub fn script_reads(&self, pr: &PrNumber, changes: Vec<FakeChange>) {
        let mut state = self.state();
        for change in changes {
            state
                .changes
                .entry((change.kind(), pr.clone()))
                .or_default()
                .push_back(change);
        }
    }

    /// Makes every permission read of `login` fail with [`FakeTrackerError::PermissionFailed`].
    pub fn fail_permission(&self, login: Login) {
        self.state().failing_permissions.insert(login);
    }

    /// Makes every reply and resolution of the review thread `thread_id` fail with
    /// [`FakeTrackerError::Refused`], writing nothing, as GitHub refuses a token that may not
    /// resolve it.
    pub fn refuse_thread(&self, thread_id: &str) {
        self.state().refused_threads.insert(thread_id.to_owned());
    }

    /// `pr`'s review threads, as seeded, scripted and resolved.
    pub fn threads(&self, pr: &PrNumber) -> Vec<ReviewThread> {
        self.state()
            .review_threads
            .get(pr)
            .cloned()
            .unwrap_or_default()
    }

    /// Makes every check run read of `sha` fail with [`FakeTrackerError::CheckReadFailed`].
    pub fn fail_check_reads(&self, sha: &RevId) {
        self.state().failing_check_reads.insert(sha.clone());
    }

    /// Makes every following check run post fail with [`FakeTrackerError::CheckPostFailed`],
    /// refused for good when `for_good` holds and transiently otherwise.
    pub fn fail_check_posts(&self, for_good: bool) {
        self.state().failing_check_posts = Some(for_good);
    }

    /// Queues `answers` to the next check run posts, answered first to last before
    /// [`FakeTracker::fail_check_posts`] applies: `None` accepts a post, and `Some(for_good)`
    /// fails it with [`FakeTrackerError::CheckPostFailed`].
    pub fn script_check_posts(&self, answers: Vec<Option<bool>>) {
        self.state().check_post_script.extend(answers);
    }

    /// Makes every check run post in the next `wait`, after the scripted answers, fail unsent
    /// with [`FakeTrackerError::CheckPostPaused`], as a rate limit's long pause does.
    pub fn pause_check_posts(&self, wait: Duration) {
        self.state().check_posts_paused_until = Some(tokio::time::Instant::now() + wait);
    }

    /// Records a check run post by someone else, past any scripted answer, failure or pause.
    pub fn put_check_run(
        &self,
        sha: &RevId,
        name: &str,
        state: CheckRunState,
        content: CheckRunContent,
    ) {
        self.state().record_check_run(sha, name, state, content);
    }

    /// Every accepted check run post, in order.
    pub fn posted_check_runs(&self) -> Vec<PostedCheckRun> {
        self.state().posted_check_runs.clone()
    }

    /// How many times [`Reviews::read_pull`] was called, failed reads included.
    pub fn pull_reads(&self) -> usize {
        self.state().pull_reads
    }

    /// The pull request `pr` as seeded, moved or merged.
    pub fn pull(&self, pr: &PrNumber) -> Option<PullDetail> {
        self.state().pulls.get(pr).cloned()
    }

    /// The RFC 3339 time stamped on comments posted or edited from now on, and the date of
    /// every listing.
    pub fn set_now(&self, now: &str) {
        self.state().now = now.to_owned();
    }

    /// Every accepted write, in order.
    pub fn writes(&self) -> Vec<FakeWrite> {
        self.state().writes.clone()
    }

    /// How many times [`Collaborators::read_permission`] was called.
    pub fn permission_reads(&self) -> usize {
        self.state().permission_reads
    }

    /// How many times [`Collaborators::read_parent`] was called.
    pub fn parent_reads(&self) -> usize {
        self.state().parent_reads
    }

    /// How many times [`Issues::read_issue`] was called.
    pub fn issue_reads(&self) -> usize {
        self.state().issue_reads
    }

    /// How many times [`PullConversations::read_pull_conversation`] was called.
    pub fn pull_conversation_reads(&self) -> usize {
        self.state().pull_conversation_reads
    }

    /// How many times [`Fields::read_field`] was called, failed calls included.
    pub fn field_reads(&self) -> usize {
        self.state().field_reads
    }

    /// How many times [`NamedFieldReads::read_named_fields`] was called.
    pub fn named_field_reads(&self) -> usize {
        self.state().named_field_reads
    }

    /// How many times [`Links::read_dependencies`] was called.
    pub fn dependency_reads(&self) -> usize {
        self.state().dependency_reads
    }

    /// Every listing asked for, in order, the failed ones included.
    pub fn listings(&self) -> Vec<IssueQuery> {
        self.state().listings.clone()
    }

    /// Makes every following listing fail with [`FakeTrackerError::ListingFailed`].
    pub fn fail_listings(&self) {
        self.state().fail_listings = true;
    }

    /// Makes every following pull request listing fail with [`FakeTrackerError::ListingFailed`],
    /// and only those.
    pub fn fail_pull_listings(&self) {
        self.state().fail_pull_listings = true;
    }

    /// Every blockers listing asked for, in order, the failed ones included.
    pub fn blocker_listings(&self) -> Vec<IssueFilter> {
        self.state().blocker_listings.clone()
    }

    /// Makes every following blockers listing fail with [`FakeTrackerError::ListingFailed`], or
    /// answer again.
    pub fn fail_blockers(&self, fail: bool) {
        self.state().fail_blockers = fail;
    }

    /// Makes the next `n` reads of the issues that block `issue`
    /// (`read_dependencies(issue, Direction::BlockedBy)`) fail with
    /// [`FakeTrackerError::Unreadable`]; reads in the other direction are left alone.
    pub fn fail_blocked_by_reads(&self, issue: &IssueNumber, n: usize) {
        self.state().failing_blocked_by.insert(issue.clone(), n);
    }

    /// Makes every following blockers listing show only the first `shown` blockers of `issue`,
    /// or leave the issue out with `None`, as a refused read would.
    pub fn hide_blockers(&self, issue: &IssueNumber, shown: Option<usize>) {
        self.state().shown_blockers.insert(issue.clone(), shown);
    }

    /// Sets who set `label` on `issue`, in place of the issue's author and of any setter an
    /// earlier call gave.
    pub fn put_label_setter(&self, issue: &IssueNumber, label: &str, set_by: SetBy) {
        let mut state = self.state();
        let kept = state.label_setters.entry(issue.clone()).or_default();
        let mut setters = LabelSetters::default();
        setters.insert(label, set_by);
        setters.merge(std::mem::take(kept));
        *kept = setters;
    }

    /// The issues whose labels' setters were read alone, in order, failed reads included.
    pub fn setter_reads(&self) -> Vec<IssueNumber> {
        self.state().setter_reads.clone()
    }

    /// Makes every following blockers listing leave out who set `issue`'s label, as when its
    /// label events lie outside what the listing reads, or show it again.
    pub fn hide_label_setters(&self, issue: &IssueNumber, hide: bool) {
        let mut state = self.state();
        if hide {
            state.hidden_setters.insert(issue.clone());
        } else {
            state.hidden_setters.remove(issue);
        }
    }

    /// The tracker filing issues authored by `login`, as the keeper's bot files them.
    #[must_use]
    pub fn with_filer(self, login: Login) -> Self {
        self.state().filer = Some(login);
        self
    }

    /// Makes the `n`-th filing write from now on, counted from 1 over creates, sub-issue links,
    /// dependency links and label adds, fail with [`FakeTrackerError::WriteFailed`], after the writes before
    /// it landed. A create counts as a create and then a link, so its link can fail and leave the
    /// issue filed but unlinked.
    pub fn fail_write(&self, n: usize) {
        let mut state = self.state();
        state.fail_write = Some(state.filing_writes + n);
    }

    /// Makes the next create, with or without a parent, refused outright with
    /// [`FakeTrackerError::CreateRefused`]: it files nothing, records no write and counts no
    /// filing write. The create after it files as usual.
    pub fn refuse_create(&self) {
        self.state().refuse_create = true;
    }

    /// Makes the next [`Links::link_sub_item`] refused outright with
    /// [`FakeTrackerError::LinkRefused`]: it links nothing, records no write and counts no
    /// filing write. The link after it links as usual.
    pub fn refuse_link(&self) {
        self.state().refuse_link = true;
    }

    /// Deletes `issue`, as an admin deletes an issue on GitHub: every later call on it fails
    /// with [`FakeTrackerError::NoSuchIssue`], listings leave it out, and no later create takes
    /// its number. Records no write.
    pub fn delete_issue(&self, issue: &IssueNumber) {
        let mut state = self.state();
        state.issues.remove(issue);
        state.deleted = state.deleted.max(issue.0);
    }

    /// Dates `issue`'s last update at `time`, RFC 3339, so a listing with a later `since` leaves
    /// it out.
    pub fn set_updated(&self, issue: &IssueNumber, time: &str) {
        self.state().updated.insert(issue.clone(), time.to_owned());
    }

    /// Dates `issue`'s creation at `time`, RFC 3339, which [`Issues::read_issue`] gives as the
    /// read's `created_at`; an issue without one reads `None`.
    pub fn set_created_at(&self, issue: &IssueNumber, time: &str) {
        self.state().created.insert(issue.clone(), time.to_owned());
    }

    /// Keeps each issue the fake files from now on out of the next `n` listings, while reads of
    /// the issue and its links see it at once.
    pub fn lag_listings(&self, n: usize) {
        self.state().lag = n;
    }

    /// The raw option name a role's field holds on `issue`.
    pub fn field(&self, issue: &IssueNumber, field: &FieldSource) -> Option<String> {
        self.state()
            .fields
            .get(&(issue.clone(), field.clone()))
            .cloned()
    }

    /// `issue`'s status.
    pub fn status(&self, issue: &IssueNumber) -> Option<String> {
        self.state().statuses.get(issue).cloned()
    }

    /// The artifact numbered `number` on `issue`, as seeded or last updated.
    pub fn artifact(&self, issue: &IssueNumber, number: u64) -> Option<Artifact> {
        self.state()
            .artifacts
            .get(&(issue.clone(), number))
            .cloned()
    }

    /// Whether the comment `id` carries the bot's `+1`.
    pub fn reacted(&self, id: u64) -> bool {
        self.state().reacted.contains(&id)
    }

    /// `issue`'s comments, seeded and posted, in order.
    pub fn comments(&self, issue: &IssueNumber) -> Vec<Comment> {
        self.state()
            .issues
            .get(issue)
            .map(|(_, comments)| comments.clone())
            .unwrap_or_default()
    }
}

impl TrackerBase for FakeTracker {
    type Error = FakeTrackerError;
}

impl Listing for FakeTracker {
    type Error = FakeTrackerError;

    /// The seeded issues open, or of any state, carrying every one of the query's labels
    /// (compared ASCII case-insensitively) and opened by its creator, by number. With `since`, an
    /// issue whose update time the fake knows is listed only when it is at or after `since`.
    async fn list_issues(&self, query: &IssueQuery) -> Result<IssueList, Self::Error> {
        let mut state = self.state();
        state.listings.push(query.clone());
        if state.fail_listings {
            return Err(FakeTrackerError::ListingFailed);
        }
        let hidden: HashSet<IssueNumber> = state.lagging.keys().cloned().collect();
        state.lagging.retain(|_, left| {
            *left -= 1;
            *left > 0
        });
        let issues: Vec<Issue> = state
            .issues
            .values()
            .map(|(issue, _)| issue)
            .filter(|issue| !hidden.contains(&issue.number))
            .filter(|issue| {
                let updated = state.updated.get(&issue.number);
                query
                    .since
                    .as_ref()
                    .zip(updated)
                    .is_none_or(|(since, updated)| updated >= since)
            })
            .filter(|issue| {
                query.state == mintswarm_github::IssueState::All
                    || issue.state.eq_ignore_ascii_case("open")
            })
            .filter(|issue| {
                query.labels.iter().all(|wanted| {
                    issue
                        .labels
                        .iter()
                        .any(|label| label.eq_ignore_ascii_case(wanted))
                })
            })
            .filter(|issue| {
                query
                    .creator
                    .as_ref()
                    .is_none_or(|creator| creator.0.eq_ignore_ascii_case(&issue.author.0))
            })
            .cloned()
            .collect();
        let mut issues: Vec<Issue> = issues
            .into_iter()
            .map(|issue| state.with_assignees(issue))
            .collect();
        issues.sort_by_key(|issue| issue.number.0);
        let details = issues
            .iter()
            .map(|issue| (issue.number.clone(), state.details(&issue.number)))
            .collect();
        Ok(IssueList {
            issues,
            details,
            date: state.now.clone(),
        })
    }

    /// The seeded pull requests whose state is `open`, by number, each with its creation time
    /// as its update time.
    async fn list_open_pulls(&self) -> Result<Vec<PullSummary>, Self::Error> {
        let state = self.state();
        if state.fail_listings || state.fail_pull_listings {
            return Err(FakeTrackerError::ListingFailed);
        }
        let mut pulls: Vec<PullSummary> = state
            .pulls
            .values()
            .filter(|pull| pull.state.eq_ignore_ascii_case("open"))
            .map(|pull| PullSummary {
                number: pull.number.clone(),
                head: pull.branch.clone(),
                head_sha: pull.head.0.clone(),
                state: PullState::Open,
                draft: pull.draft,
                merged_at: None,
                closed_at: None,
                updated_at: pull.created_at.clone(),
            })
            .collect();
        pulls.sort_by_key(|pull| pull.number.0);
        Ok(pulls)
    }
}

impl BlockersListing for FakeTracker {
    /// The seeded blockers of each open issue carrying the filter's label, compared as
    /// [`Listing::list_issues`] compares labels, as far as
    /// [`FakeTracker::hide_blockers`] shows them, and who set the filter's label on each, unless
    /// [`FakeTracker::hide_label_setters`] hides it.
    async fn list_issue_blockers(
        &self,
        filter: &IssueFilter,
    ) -> Result<OpenIssues, FakeTrackerError> {
        let mut state = self.state();
        state.blocker_listings.push(filter.clone());
        let IssueFilter::Label(label) = filter;
        if state.fail_blockers {
            return Err(FakeTrackerError::ListingFailed);
        }
        let state = &*state;
        let open: Vec<&Issue> = state
            .issues
            .values()
            .map(|(issue, _)| issue)
            .filter(|issue| issue.state.eq_ignore_ascii_case("open"))
            .filter(|issue| {
                issue
                    .labels
                    .iter()
                    .any(|carried| carried.eq_ignore_ascii_case(label))
            })
            .collect();
        let blockers = open
            .iter()
            .filter_map(|issue| {
                let mut blockers = state
                    .blocked_by
                    .get(&issue.number)
                    .cloned()
                    .unwrap_or_default();
                if let Some(shown) = state.shown_blockers.get(&issue.number) {
                    blockers.truncate((*shown)?);
                }
                Some((issue.number.clone(), blockers))
            })
            .collect();
        let setters = open
            .iter()
            .filter(|issue| !state.hidden_setters.contains(&issue.number))
            .map(|issue| {
                let mut setters = LabelSetters::default();
                setters.insert(label, state.label_setter(issue, label));
                (issue.number.clone(), setters)
            })
            .collect();
        Ok(OpenIssues { blockers, setters })
    }
}

impl Issues for FakeTracker {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        Err(FakeTrackerError::Unsupported {
            operation: "fetch_ready",
        })
    }

    /// The issue and its comments updated at or after `since`; the cursor is the latest
    /// `updated_at` among them, else `since`, else the fake's current time.
    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReadIssue)?;
        state.issue_reads += 1;
        let (read, comments) = state.issue(&issue)?.clone();
        let read = state.with_assignees(read);
        state.apply_next(ReadKind::Comments, Some(&PrNumber(issue.0)), None);
        let comments: Vec<Comment> = comments
            .iter()
            .filter(|comment| {
                since
                    .as_ref()
                    .is_none_or(|Cursor(since)| comment.updated_at.as_str() >= since.as_str())
            })
            .cloned()
            .collect();
        let cursor = comments
            .iter()
            .map(|comment| comment.updated_at.as_str())
            .max()
            .map(|latest| Cursor(latest.to_owned()))
            .or(since)
            .unwrap_or_else(|| Cursor(state.now.clone()));
        Ok(IssueRead {
            issue: read,
            comments,
            cursor,
            created_at: state.created.get(&issue).cloned(),
        })
    }

    /// Files `item` under the next free number, authored by the filer, then links it under
    /// `parent`: two filing writes.
    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, Self::Error> {
        let mut state = self.state();
        state.issue(&parent)?;
        state.refused_create()?;
        state.filing_write()?;
        let author = state.filer.clone().unwrap_or_else(|| self.bot.clone());
        let issue = state.file(&item, author);
        let number = issue.number.clone();
        state.writes.push(FakeWrite::CreateIssue {
            parent: parent.clone(),
            issue: number.clone(),
            title: item.title,
            body: item.body,
            labels: item.labels,
            issue_type: item.issue_type,
        });
        state.filing_write()?;
        state.link_sub_item(&parent, &number);
        Ok(issue)
    }

    /// Sets the stored issue's type, dates its last update at the fake's current time, as
    /// [`Issues::set_issue_state`] does, and records the write.
    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        let mut state = self.state();
        let (held, _) =
            state
                .issues
                .get_mut(&issue)
                .ok_or_else(|| FakeTrackerError::NoSuchIssue {
                    issue: issue.clone(),
                })?;
        held.issue_type = Some(kind);
        held.type_name = Some(
            match kind {
                IssueType::Design => "Design",
                IssueType::Plan => "Plan",
                IssueType::Implementation => "Task",
            }
            .to_owned(),
        );
        let now = state.now.clone();
        state.updated.insert(issue.clone(), now);
        state.writes.push(FakeWrite::SetIssueType { issue, kind });
        Ok(())
    }

    /// Closes or reopens `issue`: its `state`, its `state_reason` (`reopened` on a reopen, as
    /// GitHub gives it) and its `closed_at`, and the `open` flag of every dependency that names
    /// it; records the write even when the issue was already in the state.
    async fn set_issue_state(&self, issue: IssueNumber, to: IssueState) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.issue(&issue)?;
        let now = state.now.clone();
        let (open, reason) = match to {
            IssueState::Open => (true, "reopened"),
            IssueState::Closed(CloseReason::Completed) => (false, "completed"),
            IssueState::Closed(CloseReason::NotPlanned) => (false, "not_planned"),
            IssueState::Closed(CloseReason::Duplicate) => (false, "duplicate"),
        };
        if let Some((held, _)) = state.issues.get_mut(&issue) {
            held.state = if open { "open" } else { "closed" }.to_owned();
            held.state_reason = Some(reason.to_owned());
            held.closed_at = (!open).then(|| now.clone());
        }
        let repository = state.repository.clone();
        let held = &mut *state;
        for dependency in held
            .blocked_by
            .values_mut()
            .chain(held.blocking.values_mut())
            .flatten()
            .filter(|d| d.number == issue && d.repository.eq_ignore_ascii_case(&repository))
        {
            dependency.open = open;
        }
        state.updated.insert(issue.clone(), now);
        state
            .writes
            .push(FakeWrite::SetIssueState { issue, state: to });
        Ok(())
    }
}

impl TicketFiler for FakeTracker {
    /// Files `item` under the next free number, authored by the filer, with no parent: one
    /// filing write. After [`FakeTracker::refuse_create`] it is refused outright instead.
    async fn create_item(&self, item: SubItem) -> Result<Issue, FakeTrackerError> {
        let mut state = self.state();
        state.refused_create()?;
        state.filing_write()?;
        let author = state.filer.clone().unwrap_or_else(|| self.bot.clone());
        let issue = state.file(&item, author);
        state.writes.push(FakeWrite::CreateItem {
            issue: issue.number.clone(),
            title: item.title,
            body: item.body,
            labels: item.labels,
            issue_type: item.issue_type,
        });
        Ok(issue)
    }

    /// Adds each of `labels` the issue lacks, compared ASCII case-insensitively, keeping its
    /// others: one filing write. It dates the issue's last update at the fake's current time, as
    /// [`Issues::set_issue_state`] does, and records the write.
    async fn add_labels(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<Vec<String>, FakeTrackerError> {
        let mut state = self.state();
        state.issue(&issue)?;
        state.filing_write()?;
        let (held, _) =
            state
                .issues
                .get_mut(&issue)
                .ok_or_else(|| FakeTrackerError::NoSuchIssue {
                    issue: issue.clone(),
                })?;
        for label in labels {
            if !held.labels.iter().any(|l| l.eq_ignore_ascii_case(label)) {
                held.labels.push(label.clone());
            }
        }
        let carried = held.labels.clone();
        let now = state.now.clone();
        state.updated.insert(issue.clone(), now);
        state.writes.push(FakeWrite::AddLabels {
            issue,
            labels: labels.to_vec(),
        });
        Ok(carried)
    }

    /// True for [`FakeTrackerError::CreateRefused`] and [`FakeTrackerError::LinkRefused`] only.
    fn refused_outright(error: &FakeTrackerError) -> bool {
        matches!(
            error,
            FakeTrackerError::CreateRefused | FakeTrackerError::LinkRefused
        )
    }

    /// The filer [`FakeTracker::with_filer`] names, else the bot.
    fn filer_login(&self) -> Login {
        self.state()
            .filer
            .clone()
            .unwrap_or_else(|| self.bot.clone())
    }

    /// True for [`FakeTrackerError::CreateRefused`], [`FakeTrackerError::LinkRefused`],
    /// [`FakeTrackerError::Refused`] and [`FakeTrackerError::Unsupported`].
    fn fails_for_good(error: &FakeTrackerError) -> bool {
        matches!(
            error,
            FakeTrackerError::CreateRefused
                | FakeTrackerError::LinkRefused
                | FakeTrackerError::Refused
                | FakeTrackerError::Unsupported { .. }
        )
    }

    /// True for [`FakeTrackerError::NoSuchIssue`]: the issue was never seeded or filed, or
    /// [`FakeTracker::delete_issue`] deleted it.
    fn gone(error: &FakeTrackerError) -> bool {
        matches!(error, FakeTrackerError::NoSuchIssue { .. })
    }
}

impl Links for FakeTracker {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, Self::Error> {
        let state = self.state();
        state.issue(&issue)?;
        Ok(state.links.get(&issue).cloned().unwrap_or_default())
    }

    /// Links `child` under `parent`; one already there succeeds with no write, and a child with
    /// another parent is refused.
    async fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.issue(&parent)?;
        state.issue(&child)?;
        match state.parent_of(&child) {
            Some(found) if found == parent => return Ok(()),
            Some(_) => return Err(FakeTrackerError::OtherParent { child }),
            None => {}
        }
        if std::mem::take(&mut state.refuse_link) {
            return Err(FakeTrackerError::LinkRefused);
        }
        state.filing_write()?;
        state.link_sub_item(&parent, &child);
        Ok(())
    }

    /// Records that `issue` is blocked by `blocker`, in both directions; one already there
    /// succeeds with no write.
    async fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.issue(&issue)?;
        let open = state.issue(&blocker)?.0.state.eq_ignore_ascii_case("open");
        let repository = state.repository.clone();
        let listed = state.blocked_by.get(&issue).is_some_and(|found| {
            found
                .iter()
                .any(|d| d.number == blocker && d.repository.eq_ignore_ascii_case(&repository))
        });
        if listed {
            return Ok(());
        }
        state.filing_write()?;
        let issue_open = state.issue(&issue)?.0.state.eq_ignore_ascii_case("open");
        state
            .blocked_by
            .entry(issue.clone())
            .or_default()
            .push(Dependency {
                repository: repository.clone(),
                number: blocker.clone(),
                open,
            });
        state
            .blocking
            .entry(blocker.clone())
            .or_default()
            .push(Dependency {
                repository,
                number: issue.clone(),
                open: issue_open,
            });
        state
            .writes
            .push(FakeWrite::LinkBlockedBy { issue, blocker });
        Ok(())
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, Self::Error> {
        let mut state = self.state();
        state.dependency_reads += 1;
        state.issue(&issue)?;
        if direction == Direction::BlockedBy
            && let Some(left) = state.failing_blocked_by.get_mut(&issue)
            && *left > 0
        {
            *left -= 1;
            return Err(FakeTrackerError::Unreadable { issue });
        }
        Ok(state
            .dependencies(direction)
            .get(&issue)
            .cloned()
            .unwrap_or_default())
    }

    /// The seeded issues `issue`'s sub-issue links name, in link order, each in the fake's
    /// repository; a linked child that was not seeded is left out.
    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, Self::Error> {
        let state = self.state();
        state.issue(&issue)?;
        Ok(state
            .links
            .get(&issue)
            .into_iter()
            .flatten()
            .filter(|link| link.kind == LinkKind::SubItem)
            .filter_map(|link| state.issues.get(&IssueNumber(link.number)))
            .map(|(child, _)| SubIssue {
                repository: state.repository.clone(),
                number: child.number.clone(),
                open: child.state.eq_ignore_ascii_case("open"),
                state_reason: child.state_reason.clone(),
            })
            .collect())
    }
}

impl Statuses for FakeTracker {
    async fn read_status(&self, issue: IssueNumber) -> Result<Option<String>, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReadStatus)?;
        state.issue(&issue)?;
        Ok(state.statuses.get(&issue).cloned())
    }

    async fn set_status(&self, issue: IssueNumber, status: String) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::SetStatus)?;
        state.issue(&issue)?;
        if let Some(known) = &state.known_statuses
            && !known.contains(&status)
        {
            return Err(FakeTrackerError::UnknownStatus { name: status });
        }
        state.statuses.insert(issue.clone(), status.clone());
        state.writes.push(FakeWrite::SetStatus { issue, status });
        Ok(())
    }
}

impl Comments for FakeTracker {
    /// Posts `body` as the bot's comment; it must hold a key line, as the GitHub tracker's
    /// [`comment_key`] finds one, whatever its mark.
    async fn post_comment(&self, issue: IssueNumber, body: String) -> Result<Comment, Self::Error> {
        if comment_key(&body).is_none() {
            return Err(FakeTrackerError::Unmarked);
        }
        let mut state = self.state();
        state.call(FakeCall::PostComment)?;
        state.issue(&issue)?;
        let id = state.next_comment;
        state.next_comment += 1;
        let comment = Comment {
            id,
            author: self.bot.clone(),
            author_is_bot: is_bot(&self.bot.0, None),
            body: body.clone(),
            created_at: state.now.clone(),
            updated_at: state.now.clone(),
            url: format!("fake://issues/{}#comment-{id}", issue.0),
        };
        if let Some((_, comments)) = state.issues.get_mut(&issue) {
            comments.push(comment.clone());
        }
        state.writes.push(FakeWrite::PostComment { issue, body });
        Ok(comment)
    }
}

impl Assignments for FakeTracker {
    /// Assigns the logins of `who` that `issue` is not assigned to yet, compared ASCII
    /// case-insensitively, each with an `assigned` event by `bot` at the fake's current time.
    async fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        reason: AssignmentReason,
    ) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::Assign)?;
        state.issue(&issue)?;
        let mut added: Vec<Login> = Vec::new();
        for login in who {
            let current = state.assignees.get(&issue).map_or(&[][..], Vec::as_slice);
            let known = |logins: &[Login]| {
                logins
                    .iter()
                    .any(|other| other.0.eq_ignore_ascii_case(&login.0))
            };
            if known(current) || known(&added) {
                continue;
            }
            let id = state.next_event;
            state.next_event += 1;
            let event = AssignedEvent {
                assignee: login.clone(),
                actor: Some(self.bot.clone()),
                assigner: Some(self.bot.clone()),
                app: None,
                created_at: Some(state.now.clone()),
                id: Some(id),
            };
            state
                .assigned_events
                .entry(issue.clone())
                .or_default()
                .push(event);
            state
                .assignees
                .entry(issue.clone())
                .or_default()
                .push(login.clone());
            added.push(login);
        }
        if !added.is_empty() {
            state.writes.push(FakeWrite::Assign {
                issue,
                logins: added,
                reason,
            });
        }
        Ok(())
    }

    /// Removes the assignees [`releasable`] names with the fake's own logins.
    async fn release(&self, issue: IssueNumber) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::Release)?;
        state.issue(&issue)?;
        let released = state.releasable(&issue, &self.own_logins);
        state.release(issue, released);
        Ok(())
    }

    /// The assignees [`releasable`] names with the fake's own logins.
    async fn own_assignees(&self, issue: IssueNumber) -> Result<Vec<Login>, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::OwnAssignees)?;
        state.issue(&issue)?;
        Ok(state.releasable(&issue, &self.own_logins))
    }

    /// Removes those of the assignees [`releasable`] names with the fake's own logins that are in
    /// `who`, compared ASCII case-insensitively.
    async fn release_named(&self, issue: IssueNumber, who: Vec<Login>) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReleaseNamed)?;
        state.issue(&issue)?;
        let mut released = state.releasable(&issue, &self.own_logins);
        released.retain(|login| {
            who.iter()
                .any(|named| named.0.eq_ignore_ascii_case(&login.0))
        });
        state.release(issue, released);
        Ok(())
    }
}

impl ArtifactReads for FakeTracker {
    /// The seeded or last updated artifact numbered `number` on `issue`; counted, and failing
    /// while the test makes it fail.
    async fn read_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
    ) -> Result<Artifact, Self::Error> {
        let mut state = self.state();
        let key = (issue.clone(), number);
        *state.artifact_reads.entry(key.clone()).or_default() += 1;
        if state.failing_artifacts.contains(&key) {
            return Err(FakeTrackerError::ArtifactReadFailed { issue, number });
        }
        state
            .artifacts
            .get(&key)
            .cloned()
            .ok_or(FakeTrackerError::NoSuchArtifact { issue, number })
    }
}

impl Reactions for FakeTracker {
    /// Records the reaction on every call; the comment keeps one `+1` however often it is made.
    async fn react_plus_one(&self, comment_id: u64) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::React)?;
        state.comment_mut(comment_id)?;
        state.reacted.insert(comment_id);
        state.writes.push(FakeWrite::React {
            comment: comment_id,
        });
        Ok(())
    }
}

impl CommentEdits for FakeTracker {
    /// Sets the comment's body and stamps its `updated_at` with the fake's current time.
    async fn edit_comment(&self, comment_id: u64, body: String) -> Result<Comment, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::EditComment)?;
        let now = state.now.clone();
        let comment = state.comment_mut(comment_id)?;
        comment.body.clone_from(&body);
        comment.updated_at = now;
        let edited = comment.clone();
        state.writes.push(FakeWrite::EditComment {
            comment: comment_id,
            body,
        });
        Ok(edited)
    }

    async fn update_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
        body: String,
    ) -> Result<Artifact, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::UpdateArtifact)?;
        let key = (issue.clone(), number);
        let refused = state.refused_artifacts.contains(&key);
        let Some(artifact) = state.artifacts.get_mut(&key) else {
            return Err(FakeTrackerError::NoSuchArtifact { issue, number });
        };
        if refused {
            return Err(FakeTrackerError::Refused);
        }
        artifact.body.clone_from(&body);
        let updated = artifact.clone();
        state.writes.push(FakeWrite::UpdateArtifact {
            issue,
            number,
            body,
        });
        Ok(updated)
    }
}

impl IssueBodies for FakeTracker {
    /// The held issue's body; an issue the fake does not hold is
    /// [`FakeTrackerError::NoSuchIssue`].
    async fn read_issue_body(&self, issue: IssueNumber) -> Result<String, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReadIssueBody)?;
        Ok(state.issue(&issue)?.0.body.clone())
    }

    /// Sets the held issue's body to `body` as [`Merges::neutralise`] gives it for
    /// [`Surface::IssueText`], the identity since the fake reads from no source, dates its last
    /// update at the fake's current time, and records the write.
    async fn rewrite_issue_body(
        &self,
        issue: IssueNumber,
        body: String,
    ) -> Result<String, Self::Error> {
        let body = self.neutralise(&body, Surface::IssueText).into_string();
        let mut state = self.state();
        state.call(FakeCall::RewriteIssueBody)?;
        state.issue(&issue)?;
        if let Some((held, _)) = state.issues.get_mut(&issue) {
            held.body.clone_from(&body);
        }
        let now = state.now.clone();
        state.updated.insert(issue.clone(), now);
        state.writes.push(FakeWrite::RewriteIssueBody {
            issue,
            body: body.clone(),
        });
        Ok(body)
    }
}

impl Collaborators for FakeTracker {
    async fn read_permission(&self, login: Login) -> Result<RepoRole, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReadPermission)?;
        state.permission_reads += 1;
        if state.failing_permissions.contains(&login) {
            return Err(FakeTrackerError::PermissionFailed { login });
        }
        Ok(state
            .roles
            .get(&login)
            .copied()
            .unwrap_or(RepoRole::NoAccess))
    }

    /// The issue's seeded [`LinkKind::Parent`] link, so it agrees with [`Links::read_links`],
    /// with the seeded parent issue's author and bot flag. A parent link to an issue that is
    /// not seeded is [`FakeTrackerError::NoSuchIssue`].
    async fn read_parent(&self, issue: IssueNumber) -> Result<Option<ParentIssue>, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReadParent)?;
        state.parent_reads += 1;
        state.issue(&issue)?;
        let Some(number) = state.links.get(&issue).and_then(|links| {
            links
                .iter()
                .find(|link| link.kind == LinkKind::Parent)
                .map(|link| IssueNumber(link.number))
        }) else {
            return Ok(None);
        };
        let (parent, _) = state.issue(&number)?;
        Ok(Some(ParentIssue {
            number,
            author: Some(parent.author.clone()),
            author_is_bot: parent.author_is_bot,
        }))
    }
}

impl NamedFieldReads for FakeTracker {
    /// The seeded value of each field-mode role named in `names`, `None` when unset, with no
    /// option check, as `read_named` reads them on GitHub; the issue's field checks and an
    /// injected field error come first.
    async fn read_named_fields(
        &self,
        issue: IssueNumber,
        names: &[String],
    ) -> Result<Vec<Option<String>>, FieldError> {
        let mut state = self.state();
        state.named_field_reads += 1;
        state.field_check(&issue)?;
        Ok(names
            .iter()
            .map(|name| {
                let source = FieldSource::Field { name: name.clone() };
                state.fields.get(&(issue.clone(), source)).cloned()
            })
            .collect())
    }
}

impl Fields for FakeTracker {
    async fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        let mut state = self.state();
        state.field_reads += 1;
        state.field_check(&issue)?;
        let key = (issue, field.source.clone());
        if let Some(names) = state.conflicts.get(&key) {
            return Ok(FieldRead::Conflict(
                names
                    .iter()
                    .map(|name| FieldValue {
                        field_id: None,
                        option_id: None,
                        name: name.clone(),
                    })
                    .collect(),
            ));
        }
        let read = match state.fields.get(&key) {
            None => Ok(FieldRead::Unset),
            Some(name) if !field.options.contains(name) => {
                Err(FieldError::Field(FieldFinding::OptionUnmapped))
            }
            Some(name) => Ok(FieldRead::Value(FieldValue {
                field_id: None,
                option_id: None,
                name: name.clone(),
            })),
        };
        if let Some(change) = state
            .field_changes
            .get_mut(&key)
            .and_then(VecDeque::pop_front)
        {
            match change {
                Some(name) => state.fields.insert(key, name),
                None => state.fields.remove(&key),
            };
        }
        read
    }

    async fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        let mut state = self.state();
        state.field_check(&issue)?;
        if let Some(error) = state.failing_field_writes.remove(&issue) {
            return Err(error);
        }
        if let Some(name) = option
            && !field.options.iter().any(|known| known == name)
        {
            return Err(FieldError::Field(FieldFinding::OptionUnmapped));
        }
        let key = (issue.clone(), field.source.clone());
        state.conflicts.remove(&key);
        match option {
            Some(name) => state.fields.insert(key, name.to_owned()),
            None => state.fields.remove(&key),
        };
        state.writes.push(FakeWrite::SetField {
            issue,
            field: field.source.clone(),
            option: option.map(str::to_owned),
        });
        Ok(())
    }
}

impl Reviews for FakeTracker {
    async fn read_pull(&self, pr: PrNumber) -> Result<PullDetail, Self::Error> {
        let mut state = self.state();
        state.pull_reads += 1;
        let pull = state.pull(&pr).cloned()?;
        state.apply_next(ReadKind::Pull, Some(&pr), None);
        Ok(pull)
    }

    async fn read_reviews(&self, pr: PrNumber) -> Result<Vec<Review>, Self::Error> {
        let mut state = self.state();
        let reviews = state.pr_list(&pr, &state.reviews)?;
        state.apply_next(ReadKind::Reviews, Some(&pr), None);
        Ok(reviews)
    }

    async fn read_review_comments(&self, pr: PrNumber) -> Result<Vec<ReviewComment>, Self::Error> {
        let mut state = self.state();
        let comments = state.pr_list(&pr, &state.review_comments)?;
        state.apply_next(ReadKind::ReviewComments, Some(&pr), None);
        Ok(comments)
    }

    async fn read_review_threads(&self, pr: PrNumber) -> Result<Vec<ReviewThread>, Self::Error> {
        let mut state = self.state();
        let threads = state.pr_list(&pr, &state.review_threads)?;
        state.apply_next(ReadKind::Threads, Some(&pr), None);
        Ok(threads)
    }

    async fn read_requested_reviewers(
        &self,
        pr: PrNumber,
    ) -> Result<RequestedReviewers, Self::Error> {
        let state = self.state();
        state.pull(&pr)?;
        Ok(state
            .requested_reviewers
            .get(&pr)
            .cloned()
            .unwrap_or_default())
    }

    async fn read_check_runs(&self, sha: RevId) -> Result<Vec<CheckRun>, Self::Error> {
        let mut state = self.state();
        if state.failing_check_reads.contains(&sha) {
            return Err(FakeTrackerError::CheckReadFailed { sha });
        }
        let runs = state.check_runs.get(&sha).cloned().unwrap_or_default();
        state.apply_next(ReadKind::Runs, None, Some(&sha));
        Ok(runs)
    }

    async fn read_check_suites(&self, sha: RevId) -> Result<Vec<CheckSuite>, Self::Error> {
        let mut state = self.state();
        let suites = state.check_suites.get(&sha).cloned().unwrap_or_default();
        state.apply_next(ReadKind::Suites, None, Some(&sha));
        Ok(suites)
    }

    /// The seeded statuses; a commit with none seeded is `pending` with no entries.
    async fn read_statuses(&self, sha: RevId) -> Result<CombinedStatus, Self::Error> {
        let mut state = self.state();
        let status = state
            .commit_statuses
            .get(&sha)
            .cloned()
            .unwrap_or_else(|| CombinedStatus {
                state: "pending".into(),
                total_count: 0,
                statuses: Vec::new(),
            });
        state.apply_next(ReadKind::Statuses, None, Some(&sha));
        Ok(status)
    }
}

/// The scripted branch reads, then the seeded branch tips, and the file texts. A branch with no
/// script left and no tip seeded, and the default branch, which the fake does not model, are
/// [`RepoReadError::Inaccessible`]; a `rev` that is not a full commit id is
/// [`RepoReadError::InvalidRev`].
impl RepoReads for FakeTracker {
    async fn branch_head(&self, branch: &BranchName) -> Result<RevId, RepoReadError> {
        let mut state = self.state();
        *state.branch_reads.entry(branch.clone()).or_default() += 1;
        if let Some(answer) = state
            .branch_scripts
            .get_mut(branch)
            .and_then(VecDeque::pop_front)
        {
            return answer;
        }
        state
            .branch_heads
            .get(branch)
            .cloned()
            .ok_or(RepoReadError::Inaccessible)
    }

    async fn default_branch(&self) -> Result<BranchName, RepoReadError> {
        Err(RepoReadError::Inaccessible)
    }

    async fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev);
        }
        let path = String::from_utf8_lossy(&path.0).into_owned();
        Ok(self
            .state()
            .files
            .get(&(rev.clone(), path))
            .map(|text| text.clone().into_bytes()))
    }
}

impl CodeOwners for FakeTracker {
    /// The first of [`CODEOWNERS_PATHS`] seeded at `rev`, as the GitHub tracker reads them; a
    /// `rev` that is not a full commit id, by [`is_commit_id`] as the GitHub tracker checks it,
    /// is [`FakeTrackerError::InvalidRev`].
    async fn read_codeowners(&self, rev: RevId) -> Result<Option<CodeOwnersFile>, Self::Error> {
        if !is_commit_id(&rev.0) {
            return Err(FakeTrackerError::InvalidRev { rev });
        }
        let state = self.state();
        Ok(CODEOWNERS_PATHS.iter().find_map(|path| {
            state
                .files
                .get(&(rev.clone(), (*path).to_owned()))
                .map(|text| CodeOwnersFile {
                    path: RepoPath(path.as_bytes().to_vec()),
                    text: text.clone(),
                })
        }))
    }

    async fn read_changed_files(&self, pr: PrNumber) -> Result<Vec<ChangedFile>, Self::Error> {
        let state = self.state();
        state.pr_list(&pr, &state.changed_files)
    }
}

impl CommentReads for FakeTracker {
    /// The seeded or posted comment `id` on any issue; `None` when there is none.
    async fn read_comment(&self, id: u64) -> Result<Option<Comment>, Self::Error> {
        Ok(self
            .state()
            .issues
            .values()
            .flat_map(|(_, comments)| comments.iter())
            .find(|comment| comment.id == id)
            .cloned())
    }
}

impl LabelHistory for FakeTracker {
    /// The setter of each of `labels` on the seeded issue, whether or not it carries the label.
    async fn read_label_setters(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, Self::Error> {
        let mut state = self.state();
        state.setter_reads.push(issue.clone());
        state.call(FakeCall::ReadLabelSetters)?;
        let (read, _) = state.issue(&issue)?;
        let mut setters = LabelSetters::default();
        for label in labels {
            setters.insert(label, state.label_setter(read, label));
        }
        Ok(setters)
    }
}

impl FieldHistory for FakeTracker {
    /// The seeded history of the role's field on `issue`, none when unseeded, or the injected
    /// error.
    async fn read_field_history(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<Vec<FieldChange>, Self::Error> {
        let mut state = self.state();
        state.field_history_reads += 1;
        if let Some(error) = state.failing_histories.get(&issue) {
            return Err(error.clone());
        }
        Ok(state
            .field_histories
            .get(&(issue, field.source.clone()))
            .cloned()
            .unwrap_or_default())
    }
}

impl ThreadWrites for FakeTracker {
    /// Resolves the seeded thread `thread_id` of any pull request and records the write; a
    /// thread that was not seeded is [`FakeTrackerError::NoSuchThread`].
    async fn reply_and_resolve(&self, thread_id: String, body: String) -> Result<(), Self::Error> {
        let mut state = self.state();
        if state.refused_threads.contains(&thread_id) {
            return Err(FakeTrackerError::Refused);
        }
        let thread = state
            .review_threads
            .values_mut()
            .flat_map(|threads| threads.iter_mut())
            .find(|thread| thread.id == thread_id)
            .ok_or_else(|| FakeTrackerError::NoSuchThread {
                thread: thread_id.clone(),
            })?;
        thread.resolved = true;
        state.writes.push(FakeWrite::ResolveThread {
            thread: thread_id,
            body,
        });
        Ok(())
    }
}

impl ReviewApprovals for FakeTracker {
    /// Adds an `APPROVED` review by the bot at `sha` to the seeded pull request `pr`'s reviews,
    /// at the fake's current time, and records the write; a pull request that was not seeded is
    /// [`FakeTrackerError::NoSuchPull`].
    async fn approve(&self, pr: PrNumber, sha: RevId, body: String) -> Result<Review, Self::Error> {
        let mut state = self.state();
        state.pull(&pr)?;
        let count = state.reviews.get(&pr).map_or(0, Vec::len);
        let id = 900_000_u64.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
        let review = Review {
            id,
            author: self.bot.clone(),
            state: "APPROVED".to_owned(),
            submitted_at: Some(state.now.clone()),
            commit: Some(sha.clone()),
            url: format!("fake://pulls/{}#review-{id}", pr.0),
            author_is_bot: is_bot(&self.bot.0, None),
            body: body.clone(),
        };
        state
            .reviews
            .entry(pr.clone())
            .or_default()
            .push(review.clone());
        state
            .writes
            .push(FakeWrite::ApproveReview { pr, sha, body });
        Ok(review)
    }
}

impl ReviewRequests for FakeTracker {
    /// Adds each of `logins` not yet among the seeded pull request `pr`'s requested users,
    /// compared without regard to ASCII case, there and at the end of its review timeline, and
    /// records the write. A failed request records nothing; a pull request that was not seeded is
    /// [`FakeTrackerError::NoSuchPull`].
    async fn request_reviewers(&self, pr: PrNumber, logins: Vec<Login>) -> Result<(), Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::RequestReviewers)?;
        state.pull(&pr)?;
        let state = &mut *state;
        let requested = state.requested_reviewers.entry(pr.clone()).or_default();
        let timeline = state.review_timelines.entry(pr.clone()).or_default();
        for login in &logins {
            if !requested
                .users
                .iter()
                .any(|user| user.0.eq_ignore_ascii_case(&login.0))
            {
                requested.users.push(login.clone());
                timeline.push(ReviewTimelineEvent::Requested {
                    login: login.clone(),
                });
            }
        }
        state.writes.push(FakeWrite::RequestReview { pr, logins });
        Ok(())
    }
}

impl ReviewTimeline for FakeTracker {
    /// The seeded pull request `pr`'s review timeline, empty when none was added; a pull request
    /// that was not seeded is [`FakeTrackerError::NoSuchPull`].
    async fn read_review_timeline(
        &self,
        pr: PrNumber,
    ) -> Result<Vec<ReviewTimelineEvent>, Self::Error> {
        let mut state = self.state();
        state.review_timeline_reads += 1;
        state.call(FakeCall::ReadReviewTimeline)?;
        state.pull(&pr)?;
        Ok(state.review_timelines.get(&pr).cloned().unwrap_or_default())
    }
}

impl Teams for FakeTracker {
    /// The seeded members of the team `slug`; a team never seeded is
    /// [`FakeTrackerError::NoSuchTeam`], and one [`FakeTracker::fail_team_members`] named fails
    /// as it says.
    async fn read_team_members(&self, slug: &str) -> Result<Vec<Login>, Self::Error> {
        let mut state = self.state();
        state.team_member_reads += 1;
        let slug = slug.to_owned();
        match state.failing_teams.get(&slug) {
            Some(ReadFailureKind::NotFound) => return Err(FakeTrackerError::NoSuchTeam { slug }),
            Some(ReadFailureKind::RateLimited { retry_after }) => {
                let wait = *retry_after;
                return Err(FakeTrackerError::TeamRateLimited { slug, wait });
            }
            Some(ReadFailureKind::Other) => {
                return Err(FakeTrackerError::TeamMembersFailed { slug });
            }
            None => {}
        }
        state
            .team_members
            .get(&slug)
            .cloned()
            .ok_or(FakeTrackerError::NoSuchTeam { slug })
    }
}

/// The fake as its own merge token source: the one fixed token, as
/// [`HeldToken`](crate::keeper::land::HeldToken) gives it.
impl MergeTokens<FakeTracker> for FakeTracker {
    async fn merge_token(&self) -> Result<Token, FakeTrackerError> {
        Ok(Token::new("ghs_fake_merge".to_owned(), u64::MAX))
    }
}

/// The repository the fake's texts land on, `fake/fake`, which reads from no source.
static FAKE_LANDING: LazyLock<RepoLocator> =
    LazyLock::new(|| RepoLocator::parse("fake/fake").expect("a repository locator"));

impl Merges for FakeTracker {
    type MergeToken = Token;

    /// [`neutralise`] on `FAKE_LANDING`, `fake/fake`, with no sources, so every text comes back
    /// byte-identical.
    fn neutralise(&self, text: &str, surface: Surface) -> Neutralised {
        neutralise(text, surface, &FAKE_LANDING, &SourceRefs::empty())
    }

    /// The commits [`FakeTracker::set_pull_commits`] seeded, none when it seeded none; a pull
    /// request that was not seeded is [`FakeTrackerError::NoSuchPull`]. It fails when the test
    /// made [`FakeCall::ReadPullCommits`] fail.
    async fn read_pull_commits(&self, pr: PrNumber) -> Result<Vec<PrCommit>, Self::Error> {
        let mut state = self.state();
        state.call(FakeCall::ReadPullCommits)?;
        state.pr_list(&pr, &state.pull_commits)
    }

    /// Records the call, then answers the pull request's next script if one is queued, applying
    /// its effect on the pull request's state (see [`FakeMerge`]), and otherwise its state, in
    /// this order, as GitHub refuses (405) a pull request that cannot be merged whatever the
    /// `sha`:
    ///
    /// 1. a pull request that is merged, not `open`, or seeded with `mergeable: Some(false)` is
    ///    [`MergeOutcome::NotMergeable`];
    /// 2. a `sha` that is not the current head is [`MergeOutcome::HeadMoved`];
    /// 3. any other is merged and closed with the merge commit `format!("{:040x}", pr.0)`.
    ///
    /// A pull request that was not seeded is [`FakeTrackerError::NoSuchPull`], scripted or not.
    async fn merge(
        &self,
        token: &Token,
        pr: PrNumber,
        sha: RevId,
        title: Neutralised,
        message: Neutralised,
    ) -> Result<MergeOutcome, Self::Error> {
        let mut state = self.state();
        state.writes.push(FakeWrite::Merge {
            pr: pr.clone(),
            sha: sha.clone(),
            title: title.into_string(),
            message: message.into_string(),
            token: token.clone(),
        });
        state.merge(&pr, &sha)
    }

    fn may_have_landed(error: &FakeTrackerError) -> bool {
        matches!(error, FakeTrackerError::MergeLost { landed: true })
    }
}

impl PullConversations for FakeTracker {
    /// Counts the read, then answers as [`Issues::read_issue`] does for the pull request's number
    /// from its start.
    async fn read_pull_conversation(&self, pr: PrNumber) -> Result<IssueRead, Self::Error> {
        self.state().pull_conversation_reads += 1;
        Issues::read_issue(self, IssueNumber(pr.0), None).await
    }
}

impl CheckRunPosts for FakeTracker {
    /// Records the post, unless the next scripted answer fails it, or, with none queued, the
    /// test made posts fail; a commit that is not a full commit id is
    /// [`FakeTrackerError::InvalidRev`], as GitHub's client refuses it.
    async fn post_check_run(
        &self,
        sha: RevId,
        name: &str,
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<(), Self::Error> {
        let mut fake = self.state();
        fake.answer_check_post(&sha)?;
        fake.record_check_run(&sha, name, state, content.clone());
        Ok(())
    }

    /// Answered as [`post_check_run`](CheckRunPosts::post_check_run) is. The newest recorded
    /// post of `name` on `sha` is the run's present content: nothing is recorded when it has the
    /// wanted state, title, summary and external id, where one is set, nor when it has neither those nor the expected ones,
    /// which is `false`.
    async fn replace_check_run(
        &self,
        sha: RevId,
        name: &str,
        expected: (CheckRunState, &CheckRunContent),
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<bool, Self::Error> {
        let mut fake = self.state();
        fake.answer_check_post(&sha)?;
        let current = fake
            .posted_check_runs
            .iter()
            .rfind(|post| post.sha == sha && post.name == name);
        if let Some(current) = current {
            let holds = |state: CheckRunState, content: &CheckRunContent| {
                current.state == state
                    && current.content.title == content.title
                    && current.content.summary == content.summary
                    && (content.external_id.is_none()
                        || current.content.external_id == content.external_id)
            };
            if holds(state, content) {
                return Ok(true);
            }
            if !holds(expected.0, expected.1) {
                return Ok(false);
            }
        }
        fake.record_check_run(&sha, name, state, content.clone());
        Ok(true)
    }

    fn refused_for_good(error: &FakeTrackerError) -> bool {
        matches!(error, FakeTrackerError::CheckPostFailed { for_good: true })
    }

    fn rate_limit_wait(error: &FakeTrackerError) -> Option<Duration> {
        match error {
            FakeTrackerError::CheckPostPaused { wait } => Some(*wait),
            _ => None,
        }
    }
}

/// Marks `pull` merged and closed with the merge commit `commit`.
fn mark_merged(pull: &mut PullDetail, commit: &RevId, now: &str) {
    pull.merged = true;
    pull.state = "closed".into();
    pull.merge_commit = Some(commit.clone());
    pull.merged_at = Some(now.to_owned());
}

/// One call [`FakePulls`] answered or failed: the repository as asked, the state and the page
/// bound.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullListingCall {
    pub repository: String,
    pub state: PullState,
    pub max_pages: u32,
}

/// `mutex` locked; a poisoned one is still consistent, as each writer changes one entry.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The sweep's pull listing over seeded pull requests, per code repository compared in ASCII
/// lower case.
#[derive(Debug, Default)]
pub struct FakePulls {
    open: Mutex<HashMap<String, Vec<PullSummary>>>,
    closed: Mutex<HashMap<String, Vec<PullSummary>>>,
    failing: Mutex<HashSet<String>>,
    calls: Mutex<Vec<PullListingCall>>,
}

impl FakePulls {
    /// A listing with no pull request in any repository.
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds `pull` in `repository`, among the open or the closed ones by its state.
    pub fn put(&self, repository: &str, pull: PullSummary) {
        let table = match pull.state {
            PullState::Open => &self.open,
            PullState::Closed => &self.closed,
        };
        lock(table)
            .entry(repository.to_ascii_lowercase())
            .or_default()
            .push(pull);
    }

    /// Makes every following listing of `repository` fail.
    pub fn fail(&self, repository: &str) {
        lock(&self.failing).insert(repository.to_ascii_lowercase());
    }

    /// Every call so far, in order.
    pub fn calls(&self) -> Vec<PullListingCall> {
        lock(&self.calls).clone()
    }
}

impl PullListing for FakePulls {
    type Error = FakeTrackerError;

    async fn list_pulls(
        &self,
        repository: &str,
        _settings: &AdmissionSettings,
        state: PullState,
        max_pages: u32,
    ) -> Result<Vec<PullSummary>, FakeTrackerError> {
        lock(&self.calls).push(PullListingCall {
            repository: repository.to_owned(),
            state,
            max_pages,
        });
        let folded = repository.to_ascii_lowercase();
        if lock(&self.failing).contains(&folded) {
            return Err(FakeTrackerError::ListingFailed);
        }
        let table = match state {
            PullState::Open => &self.open,
            PullState::Closed => &self.closed,
        };
        Ok(lock(table).get(&folded).cloned().unwrap_or_default())
    }
}
