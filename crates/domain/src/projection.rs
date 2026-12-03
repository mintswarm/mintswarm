//! The state projection: an issue's `msw-state` value, derived from its admission, whether the
//! issue is closed, its review round and the jobs of its work item's frontier, onto ten fixed
//! values from `none` to `done`.
//!
//! [`project`] is a pure function of an [`ItemView`] the caller fills in. Nothing stores its
//! result; the tracker field is its only output. The ten value names are the constants here,
//! the only Rust copy of each; `crates/config` re-exports them and requires every one of them in
//! `tracker.state.options`. [`kind_projection`] is the one table that says which value each job
//! and interaction kind projects onto. `docs/architecture/job-queue.md`, "Issue state",
//! describes the rules as a whole.

use std::collections::BTreeSet;

use crate::ids::JobId;
use crate::job::{BlockReason, InteractionKind, JobKind};
use crate::queue::{Edge, Kind};

/// The value of an issue with no work at hand: not a mintswarm item, de-admitted, or with no
/// own jobs.
pub const NONE: &str = "none";
/// The value of an issue whose entry job waits for its first runner.
pub const QUEUED: &str = "queued";
/// The value of an issue whose job at hand waits only on other issues.
pub const BLOCKED: &str = "blocked";
/// The value of an issue in agent work before an approval.
pub const PLANNING: &str = "planning";
/// The value of an issue whose design, decomposition or plan waits for a person's approval.
pub const AWAITING_APPROVAL: &str = "awaiting approval";
/// The value of an issue being implemented, or of a decomposed parent waiting on its children.
pub const IMPLEMENTING: &str = "implementing";
/// The value of an issue in review and address rounds, or in its landing floor, judge and
/// decision.
pub const IN_REVIEW: &str = "in review";
/// The value of an issue whose pull request waits to be merged, or is being merged and released.
pub const AWAITING_MERGE: &str = "awaiting merge";
/// The value of an issue that needs a person.
pub const ESCALATED: &str = "escalated";
/// The value of an issue that is closed.
pub const DONE: &str = "done";

/// The ten values, in lifecycle order.
pub const VALUES: [&str; 10] = [
    NONE,
    QUEUED,
    BLOCKED,
    PLANNING,
    AWAITING_APPROVAL,
    IMPLEMENTING,
    IN_REVIEW,
    AWAITING_MERGE,
    ESCALATED,
    DONE,
];

/// The values a frontier job can project onto, highest rank first: a person's attention
/// outranks an approval, and an approval outranks agent work beside it.
const RANK: [&str; 6] = [
    ESCALATED,
    AWAITING_APPROVAL,
    AWAITING_MERGE,
    IN_REVIEW,
    IMPLEMENTING,
    PLANNING,
];

/// What the projection reads of one issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemView {
    /// Whether the issue is admitted; a de-admitted item projects `none`.
    pub admitted: bool,
    /// Whether the issue is closed.
    pub closed: bool,
    /// The issue's work item, `None` when it has none.
    pub item: Option<ItemJobs>,
}

/// What the projection reads of one work item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemJobs {
    /// The item's `review_round` counter.
    pub review_round: u32,
    /// The item's live jobs, service and `capacity` jobs included; the projection keeps only
    /// its own jobs.
    pub jobs: Vec<JobView>,
    /// The blocking edges whose blocked job is one of `jobs`, whatever the blocker.
    pub edges: Vec<Edge>,
}

/// What the projection reads of one job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobView {
    /// The job's id, as the edges name it.
    pub id: JobId,
    /// The job's kind.
    pub kind: Kind,
    /// The job's attempts so far.
    pub attempts: u32,
    /// Whether the job was ever leased.
    pub ever_leased: bool,
}

/// What one kind projects onto, a row of the kind table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KindProjection {
    /// Always this value.
    Value(&'static str),
    /// `implementing` while the item's `review_round` is 0, `in review` once it is above 0.
    ByReviewRound,
    /// `implementing` while the job is the blocked job of a `children` edge (a decomposed
    /// parent's `release`), `awaiting merge` otherwise.
    Release,
    /// Not an own job: a service job, `await_closed` (external items only) or `capacity`. The
    /// projection never reads it.
    NotProjected,
}

/// The kind table: what a job of `kind` projects onto.
pub const fn kind_projection(kind: Kind) -> KindProjection {
    use KindProjection::{ByReviewRound, NotProjected, Release, Value};
    match kind {
        Kind::Job(kind) => match kind {
            JobKind::Prepare
            | JobKind::Analyse
            | JobKind::Reclassify
            | JobKind::Design
            | JobKind::Decompose
            | JobKind::FileChildren
            | JobKind::Plan
            | JobKind::PlanFloor
            | JobKind::Assess
            | JobKind::DecidePlan => Value(PLANNING),
            JobKind::Implement => Value(IMPLEMENTING),
            JobKind::Commit | JobKind::Gates | JobKind::SummariseGates | JobKind::Push => {
                ByReviewRound
            }
            JobKind::Review
            | JobKind::Address
            | JobKind::LandingFloor
            | JobKind::LandingJudge
            | JobKind::DecideLanding => Value(IN_REVIEW),
            JobKind::Land | JobKind::Rebase | JobKind::Resolve | JobKind::AwaitMerged => {
                Value(AWAITING_MERGE)
            }
            JobKind::Release => Release,
            JobKind::Evaluate
            | JobKind::Effect
            | JobKind::Interpret
            | JobKind::Sweep
            | JobKind::SweepCommit
            | JobKind::Reconcile
            | JobKind::Replan
            | JobKind::PruneAttempts
            | JobKind::GithubStatusPoll
            | JobKind::PruneJobLog
            | JobKind::AwaitClosed => NotProjected,
        },
        Kind::Interaction(kind) => match kind {
            InteractionKind::ApproveDesign
            | InteractionKind::ApproveDecomposition
            | InteractionKind::ApprovePlan => Value(AWAITING_APPROVAL),
            InteractionKind::ReviewPr => Value(AWAITING_MERGE),
            InteractionKind::Answer
            | InteractionKind::Escalation
            | InteractionKind::ExternalSteps
            | InteractionKind::Cancelled => Value(ESCALATED),
            InteractionKind::Capacity => NotProjected,
        },
    }
}

/// The issue's `msw-state` value, by the first rule that matches:
///
/// 1. a de-admitted item gives `none`;
/// 2. a closed issue gives `done`;
/// 3. no work item, no own jobs, or an empty frontier gives `none`;
/// 4. when every frontier job is the blocked job of at least one edge, and every edge into a
///    frontier job has reason `blocked_by`, the item is `blocked`;
/// 5. when the frontier is exactly one `prepare` never leased and with no attempts, the item
///    is `queued`;
/// 6. otherwise the highest-ranked value among the frontier's jobs wins.
///
/// The own jobs are those whose kind is projected. The frontier is the own jobs that no
/// `pipeline` edge from another own job blocks.
pub fn project(view: &ItemView) -> &'static str {
    if !view.admitted {
        return NONE;
    }
    if view.closed {
        return DONE;
    }
    let Some(item) = &view.item else {
        return NONE;
    };
    let own: Vec<&JobView> = item
        .jobs
        .iter()
        .filter(|job| kind_projection(job.kind) != KindProjection::NotProjected)
        .collect();
    let own_ids: BTreeSet<&JobId> = own.iter().map(|job| &job.id).collect();
    let frontier: Vec<&JobView> = own
        .iter()
        .copied()
        .filter(|job| {
            !item.edges.iter().any(|edge| {
                edge.reason == BlockReason::Pipeline
                    && edge.blocked == job.id
                    && edge.blocker != job.id
                    && own_ids.contains(&edge.blocker)
            })
        })
        .collect();
    if frontier.is_empty() {
        return NONE;
    }
    let edges_into = |job: &JobView| -> Vec<&Edge> {
        item.edges
            .iter()
            .filter(|edge| edge.blocked == job.id)
            .collect()
    };
    let blocked = frontier.iter().all(|job| {
        let edges = edges_into(job);
        !edges.is_empty()
            && edges
                .iter()
                .all(|edge| edge.reason == BlockReason::BlockedBy)
    });
    if blocked {
        return BLOCKED;
    }
    if let [job] = frontier.as_slice()
        && job.kind == Kind::Job(JobKind::Prepare)
        && !job.ever_leased
        && job.attempts == 0
    {
        return QUEUED;
    }
    let value_of = |job: &JobView| match kind_projection(job.kind) {
        KindProjection::Value(value) => value,
        KindProjection::ByReviewRound if item.review_round == 0 => IMPLEMENTING,
        KindProjection::ByReviewRound => IN_REVIEW,
        KindProjection::Release
            if edges_into(job)
                .iter()
                .any(|edge| edge.reason == BlockReason::Children) =>
        {
            IMPLEMENTING
        }
        KindProjection::Release => AWAITING_MERGE,
        KindProjection::NotProjected => NONE,
    };
    let values: Vec<&'static str> = frontier.iter().map(|job| value_of(job)).collect();
    RANK.into_iter()
        .find(|ranked| values.contains(ranked))
        .unwrap_or(NONE)
}
