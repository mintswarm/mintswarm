//! The hand-written rules of the `job/v1` kind vocabulary: the stage and step classes of the
//! generated [`JobKind`] and [`JobState`], the resume rules of the generated
//! [`EscalationCause`], a job's stored [`Kind`] and the [`Step`] that produced the change under
//! gates and review.
//!
//! Every value is stored and displayed by its generated `as_str_name()`; a `*_UNSPECIFIED` value
//! is never stored, and no rule here gives it a class.

use crate::job::v1::{EscalationCause, InteractionKind, JobKind, JobState};
use serde::{Deserialize, Serialize};

impl JobState {
    /// The states that run a stage agent; each takes the attempt-outcome events.
    pub const STAGES: &'static [Self] = &[
        Self::Analysing,
        Self::Designing,
        Self::Decomposing,
        Self::Planning,
        Self::Assessing,
        Self::Implementing,
        Self::SummarisingGates,
        Self::Reviewing,
        Self::Addressing,
        Self::LandingJudging,
    ];

    /// The deterministic step states; each takes `EVENT_INPUT_UNUSABLE`, which is never retried
    /// (§6).
    pub const STEPS: &'static [Self] = &[
        Self::Preparing,
        Self::Reclassifying,
        Self::FilingChildren,
        Self::PlanFloor,
        Self::Deciding,
        Self::Committing,
        Self::Gating,
        Self::Pushing,
        Self::LandingFloor,
        Self::LandingDeciding,
        Self::Releasing,
    ];

    /// The states in which the work item waits for a person.
    pub const HUMAN_WAITS: &'static [Self] = &[
        Self::AwaitingInput,
        Self::AwaitingDesignApproval,
        Self::AwaitingDecompositionApproval,
        Self::AwaitingPlanApproval,
        Self::Ready,
        Self::AwaitingExternalSteps,
        Self::Escalated,
    ];

    /// Whether the work item's life has ended: `JOB_STATE_DONE`, `JOB_STATE_REJECTED` or
    /// `JOB_STATE_CANCELLED`; never for `Unspecified`.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Rejected | Self::Cancelled)
    }

    /// Whether the work item waits for a person in this state; never for `Unspecified`.
    pub fn is_human_wait(self) -> bool {
        Self::HUMAN_WAITS.contains(&self)
    }

    /// Whether this state runs a stage agent; never for `Unspecified`.
    pub fn is_stage(self) -> bool {
        Self::STAGES.contains(&self)
    }

    /// Whether this state runs a deterministic step; never for `Unspecified`.
    pub fn is_step(self) -> bool {
        Self::STEPS.contains(&self)
    }
}

impl JobKind {
    /// The kinds that run a stage agent; each takes the attempt-outcome events. They are the
    /// stage values of [`JobState::STAGES`], in the same order.
    pub const STAGES: &'static [Self] = &[
        Self::Analyse,
        Self::Design,
        Self::Decompose,
        Self::Plan,
        Self::Assess,
        Self::Implement,
        Self::SummariseGates,
        Self::Review,
        Self::Address,
        Self::LandingJudge,
    ];

    /// The deterministic step kinds of the pipeline; each takes `EVENT_INPUT_UNUSABLE`, which is
    /// never retried (§6). They are the step values of [`JobState::STEPS`], in the same order.
    pub const STEPS: &'static [Self] = &[
        Self::Prepare,
        Self::Reclassify,
        Self::FileChildren,
        Self::PlanFloor,
        Self::DecidePlan,
        Self::Commit,
        Self::Gates,
        Self::Push,
        Self::LandingFloor,
        Self::DecideLanding,
        Self::Release,
    ];

    /// Whether this kind runs a stage agent; never for `Unspecified`.
    pub fn is_stage(self) -> bool {
        Self::STAGES.contains(&self)
    }

    /// Whether this kind is a deterministic step of the pipeline; never for `Unspecified`.
    pub fn is_step(self) -> bool {
        Self::STEPS.contains(&self)
    }
}

impl EscalationCause {
    /// The kinds that `steer` or `continue` may resume for an escalation with this cause; none
    /// for `Unspecified`.
    pub fn resume_candidates(self) -> Vec<Kind> {
        let jobs = |kinds: &[JobKind]| kinds.iter().copied().map(Kind::Job).collect();
        match self {
            Self::Unspecified => Vec::new(),
            Self::ReviewCap => vec![Kind::Job(JobKind::Address)],
            Self::AttemptsExhausted | Self::ModelUnavailable => jobs(JobKind::STAGES),
            Self::GateCap | Self::OutOfFootprint => jobs(&[JobKind::Implement, JobKind::Address]),
            Self::InputUnusable => jobs(JobKind::STEPS),
            Self::MergeRefused => vec![Kind::Interaction(InteractionKind::ReviewPr)],
            Self::ParentTypeRefused => vec![Kind::Job(JobKind::FileChildren)],
            Self::MergedHeadMismatch => vec![Kind::Job(JobKind::Release)],
        }
    }

    /// The kind to resume, for an escalation raised by a job of kind `from` during `step`: the
    /// failed stage or step, the step that produced the change, the `review_pr` interaction after
    /// a refused merge, or `release` after a merge at another head. `Unspecified` resumes `from`.
    pub const fn resume_state(self, from: Kind, step: Step) -> Kind {
        match self {
            Self::ReviewCap => Kind::Job(JobKind::Address),
            Self::Unspecified
            | Self::AttemptsExhausted
            | Self::ModelUnavailable
            | Self::InputUnusable
            | Self::ParentTypeRefused => from,
            Self::GateCap | Self::OutOfFootprint => Kind::Job(step.kind()),
            Self::MergeRefused => Kind::Interaction(InteractionKind::ReviewPr),
            Self::MergedHeadMismatch => Kind::Job(JobKind::Release),
        }
    }
}

/// A job's kind as its one stored `kind` column holds it: a [`JobKind`] or, for an interaction
/// job, an [`InteractionKind`]. Their generated names carry the `JOB_KIND_` and
/// `INTERACTION_KIND_` prefixes, so the name alone says which.
///
/// Whether a job of a kind has a work item is its scope: a [`JobScope`] that holds a
/// [`ServiceScope`] for the service jobs, or `JobScope::Plane` for the plane-wide ones.
///
/// [`JobScope`]: crate::job::queue::JobScope
/// [`ServiceScope`]: crate::job::queue::ServiceScope
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A job the plane, a runner or an observed fact carries out.
    Job(JobKind),
    /// A job that waits for a person.
    Interaction(InteractionKind),
}

impl Kind {
    /// The kind's stored name: the inner value's generated `as_str_name()`.
    pub fn as_str_name(self) -> &'static str {
        match self {
            Self::Job(kind) => kind.as_str_name(),
            Self::Interaction(kind) => kind.as_str_name(),
        }
    }

    /// The kind stored as `name`: a [`JobKind`] if one has that generated name, else an
    /// [`InteractionKind`]. `None` for any other name, a `*_UNSPECIFIED` one included.
    pub fn from_str_name(name: &str) -> Option<Self> {
        JobKind::from_str_name(name)
            .filter(|kind| *kind != JobKind::Unspecified)
            .map(Self::Job)
            .or_else(|| {
                InteractionKind::from_str_name(name)
                    .filter(|kind| *kind != InteractionKind::Unspecified)
                    .map(Self::Interaction)
            })
    }

    /// Whether a job of this kind may have no work item: true for the service jobs only, the
    /// `evaluate`, `sweep`, `sweep_commit`, `reconcile`, `replan`, `reconcile_pull`,
    /// `priority_read` and `interaction_deadline` jobs, whose [`JobScope`] is a [`ServiceScope`] instead, the `effect` jobs,
    /// which have either, and the plane-wide ones ([`Kind::plane_wide`]), whose scope is
    /// `JobScope::Plane`; and of the interactions, the review request and the escalation on a
    /// pull request, each scoped to its pull request's project and number, and the notice, scoped
    /// to its project with no number. An escalation of a work item's job keeps its work item.
    ///
    /// [`JobScope`]: crate::job::queue::JobScope
    /// [`ServiceScope`]: crate::job::queue::ServiceScope
    pub const fn may_lack_work_item(self) -> bool {
        matches!(
            self,
            Self::Job(
                JobKind::Evaluate
                    | JobKind::Effect
                    | JobKind::Sweep
                    | JobKind::SweepCommit
                    | JobKind::Reconcile
                    | JobKind::Replan
                    | JobKind::PruneAttempts
                    | JobKind::GithubStatusPoll
                    | JobKind::PruneJobLog
                    | JobKind::PruneRunners
                    | JobKind::ReconcilePull
                    | JobKind::PriorityRead
                    | JobKind::InteractionDeadline
            ) | Self::Interaction(
                InteractionKind::Escalation
                    | InteractionKind::ReviewRequest
                    | InteractionKind::Notice
            )
        )
    }

    /// Whether a job of this kind is a plane-wide service job, with neither a work item nor a
    /// project: true for `prune_attempts`, `github_status_poll`, `prune_job_log` and
    /// `prune_runners` alone. Its scope is always `JobScope::Plane`.
    pub const fn plane_wide(self) -> bool {
        matches!(
            self,
            Self::Job(
                JobKind::PruneAttempts
                    | JobKind::GithubStatusPoll
                    | JobKind::PruneJobLog
                    | JobKind::PruneRunners
            )
        )
    }

    /// Whether a job of this kind has a permanent record of what a person is shown and how it
    /// ended: true for every interaction kind except `capacity`, which no person answers, and for
    /// no job kind. The executor does not tell: a store goes by the kind alone.
    pub const fn has_record(self) -> bool {
        match self {
            Self::Job(_)
            | Self::Interaction(InteractionKind::Capacity | InteractionKind::Unspecified) => false,
            Self::Interaction(_) => true,
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str_name())
    }
}

/// The kind of step that produced the change under gates and review, stored in
/// `counters.step` by its snake_case name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// An implement step, also in conflict mode.
    #[default]
    Implement,
    /// An address step.
    Address,
}

impl Step {
    /// The stage state that runs this step.
    pub const fn state(self) -> JobState {
        match self {
            Self::Implement => JobState::Implementing,
            Self::Address => JobState::Addressing,
        }
    }

    /// The stage kind that runs this step.
    pub const fn kind(self) -> JobKind {
        match self {
            Self::Implement => JobKind::Implement,
            Self::Address => JobKind::Address,
        }
    }
}
