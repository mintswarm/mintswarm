//! The job loop of the runner design, §6, as the pipeline table over the job DAG: the events
//! that end a job's attempt or complete it, the counters and caps that guard the rows, and the
//! table that ties them together as data.
//!
//! A **work item** is one issue's life in the factory, broken down into jobs. The pipeline table is
//! a list of rows, each keyed by the finished job's kind (a [`JobKind`] or an [`InteractionKind`]),
//! whether an attempt of it was running, an event and a guard; its target and actions say what to
//! plan next. [`planner::plan`] turns the matched row into the jobs, edges, effect jobs and counter
//! writes to plan, as a pure value the store writes in its locked transaction. Facts that need I/O,
//! such as whether an approval refers to the current artefact, come in through [`Facts`].
//!
//! [`JobState`] is the `job/v1` vocabulary the table's base rows were written in, where one value
//! says where a whole work item stands. The job DAG's vocabulary is [`JobKind`],
//! [`InteractionKind`], [`Executor`], [`JobStatus`] and [`BlockReason`]; the model of a queued job
//! and its rules are in `mintswarm_proto::job::queue`.

pub mod planner;
mod table;

use crate::records::Mode;
use serde::{Deserialize, Serialize};

pub use table::{
    Action, ActionClass, Guard, GuardInput, Lifecycle, PlanError, Row, Target, matched, rows_for,
    table,
};

/// The number of failed attempts after which a stage escalates instead of running again (#3).
pub const ATTEMPT_CAP: u32 = 3;

/// The number of failed gate rounds per implement or address step after which the work item
/// escalates instead of running another round (decision 5).
pub const GATE_ROUND_CAP: u32 = 3;

/// Declares a closed enum whose values have stable names, with an `ALL` list, `as_str` and a
/// `Display` that writes the name.
macro_rules! named_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident {
            $( $(#[$vmeta:meta])* $variant:ident => $text:literal, )+
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        $vis enum $name {
            $( $(#[$vmeta])* $variant, )+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The value's stable name, as the design spells it.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $( Self::$variant => $text, )+
                }
            }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

pub(crate) use named_enum;

named_enum! {
    /// The kind of a work item, from the issue type per `tracker.kinds` (§6, "States"), or
    /// `external` for a blocker outside the factory.
    pub enum WorkItemKind {
        /// A design issue: analyse, design, approval, then decompose.
        Design => "design",
        /// A plan issue: analyse, then decompose into children.
        Plan => "plan",
        /// An implementation issue: analyse, plan, implement, review and land.
        Implementation => "implementation",
        /// A blocker outside the factory, such as an untrusted, hand-worked or foreign issue. It
        /// holds one `await_closed` job and is never projected.
        External => "external",
    }
}

named_enum! {
    /// The kind of a job of the job DAG: one unit of the pipeline model that the plane, a runner
    /// or an observed fact carries out. A person's waits are [`InteractionKind`]s instead.
    ///
    /// It replaces the stage and step values of [`JobState`], which name where a whole work item
    /// stands in the old loop; a job kind names one unit of work, and a work item has many jobs
    /// at once. The model of a queued job is in `mintswarm_proto::job::queue`.
    pub enum JobKind {
        /// The plane step that pins a work item's commits and reads its definitions and
        /// settings at them; a work item's entry job, ahead of `prepare`.
        Pin => "pin",
        /// Step `prepare`: writes the inputs at the pinned commits.
        Prepare => "prepare",
        /// Stage `analyse`.
        Analyse => "analyse",
        /// Re-classification of an implementation issue whose analysis proposes a split (#146).
        Reclassify => "reclassify",
        /// Stage `design`, for design issues only.
        Design => "design",
        /// Stage `decompose`.
        Decompose => "decompose",
        /// Step `file_children`: files the children and their dependency links.
        FileChildren => "file_children",
        /// Stage `plan`.
        Plan => "plan",
        /// Step `bundle` of the plan floor, once per plan revision.
        PlanFloor => "plan_floor",
        /// Stage `assess`.
        Assess => "assess",
        /// The plan-approval decision under `pipeline.plan.approval`.
        DecidePlan => "decide_plan",
        /// Stage `implement`, also in conflict mode.
        Implement => "implement",
        /// Step `commit`: the footprint check and the runner's commit.
        Commit => "commit",
        /// Step `gates`: one gate round.
        Gates => "gates",
        /// Stage `gates`, opt-in under `pipeline.gates.summary: agent`, after a failed round.
        SummariseGates => "summarise_gates",
        /// Step `push`; opens the draft PR on the first push.
        Push => "push",
        /// Stage `review`, one round.
        Review => "review",
        /// Stage `implement` in address mode: answers the findings.
        Address => "address",
        /// Steps `landing_facts` and `bundle` of the landing floor.
        LandingFloor => "landing_floor",
        /// Stage `landing`.
        LandingJudge => "landing_judge",
        /// The landing decision.
        DecideLanding => "decide_landing",
        /// Lands an approved PR on the work branch, after the PRs ranked before it.
        Land => "land",
        /// A work item's sink: releases assignments and closes the issue once every other job
        /// of the item is done. Cross-item edges point at it.
        Release => "release",
        /// A landing step delegated to a runner: takes in the work branch (#747).
        Rebase => "rebase",
        /// A landing step delegated to a runner: resolves the conflicts of a rebase (#747).
        Resolve => "resolve",
        /// An external job, completed when its issue is observed closed.
        AwaitClosed => "await_closed",
        /// An external job, completed when its PR is observed merged.
        AwaitMerged => "await_merged",
        /// A per-number service job, which has no work item: one evaluation of a tracker number,
        /// at most one per number under `evaluate:<project>:<number>`.
        Evaluate => "evaluate",
        /// A service job: one idempotent action with I/O, such as a tracker write.
        Effect => "effect",
        /// A service job: a runner agent reads a trusted comment the parser cannot fully read.
        Interpret => "interpret",
        /// A per-project service job, which has no work item: plans one evaluation per listed
        /// issue of a project.
        Sweep => "sweep",
        /// A per-project service job, which has no work item: stores a sweep's checkpoint once
        /// every evaluation it planned has completed.
        SweepCommit => "sweep_commit",
        /// A per-number service job, which has no work item: re-reads a tracker number into the
        /// work-item DAG and enqueues the `replan` jobs the change calls for (#831).
        Reconcile => "reconcile",
        /// A per-number service job, which has no work item: plans a tracker number's jobs again
        /// (#831).
        Replan => "replan",
        /// A plane-wide service job, which has neither a work item nor a project: deletes the
        /// attempt log's old rows, then plans itself again.
        PruneAttempts => "prune_attempts",
        /// A plane-wide service job, which has neither a work item nor a project: reads
        /// GitHub's status page into the store, then plans itself again.
        GithubStatusPoll => "github_status_poll",
        /// A plane-wide service job, which has neither a work item nor a project: folds each
        /// attempt's old job-log events into one summary row, then plans itself again.
        PruneJobLog => "prune_job_log",
        /// A plane-wide service job, which has neither a work item nor a project: deletes the
        /// runners offline for more than 14 days, then plans itself again.
        PruneRunners => "prune_runners",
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

    /// The deterministic step kinds of the pipeline; each takes `input_unusable`, which is never
    /// retried (§6). They are the step values of [`JobState::STEPS`], in the same order.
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

    /// Whether this kind runs a stage agent.
    pub fn is_stage(self) -> bool {
        Self::STAGES.contains(&self)
    }

    /// Whether this kind is a deterministic step of the pipeline.
    pub fn is_step(self) -> bool {
        Self::STEPS.contains(&self)
    }

    /// The kind with this snake_case name, if there is one.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|kind| kind.as_str() == name)
    }
}

named_enum! {
    /// The kind of an interaction job: a job that waits for a person, completed by an answer
    /// from the UI, an MCP session or a tracker command, the first answer winning.
    ///
    /// It replaces the human-wait values of [`JobState`]: there a work item stands still in one
    /// state, here an interaction job blocks the job it suspends. The open interaction jobs are
    /// the attention list.
    pub enum InteractionKind {
        /// A stage returned `needs_input`: its questions wait for an answer.
        Answer => "answer",
        /// A design artefact waits for approval.
        ApproveDesign => "approve_design",
        /// A decomposition waits for approval.
        ApproveDecomposition => "approve_decomposition",
        /// A plan's approval package waits for approval.
        ApprovePlan => "approve_plan",
        /// A ready PR waits for a person's review.
        ReviewPr => "review_pr",
        /// A PR's external steps wait for a person to carry them out.
        ExternalSteps => "external_steps",
        /// A job's retries ran out, or another cause escalated it; only a person clears it.
        Escalation => "escalation",
        /// A cancelled job waits for a person's decision.
        Cancelled => "cancelled",
        /// No runner fits a runner job; cleared when one does, or by a person.
        Capacity => "capacity",
    }
}

/// A job's kind as its one stored `kind` column holds it: a [`JobKind`] or, for an interaction
/// job, an [`InteractionKind`]. The two name sets are disjoint, so the name alone says which.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A job the plane, a runner or an observed fact carries out.
    Job(JobKind),
    /// A job that waits for a person.
    Interaction(InteractionKind),
}

impl Kind {
    /// The kind's stable snake_case name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Job(kind) => kind.as_str(),
            Self::Interaction(kind) => kind.as_str(),
        }
    }

    /// Whether a job of this kind may have no work item: true for the service jobs only, the
    /// `evaluate`, `sweep`, `sweep_commit`, `reconcile` and `replan` jobs, whose `JobScope` is
    /// a `ServiceScope` instead, and the plane-wide ones ([`Kind::plane_wide`]), whose scope is
    /// `JobScope::Plane`.
    pub const fn may_lack_work_item(self) -> bool {
        matches!(
            self,
            Self::Job(
                JobKind::Evaluate
                    | JobKind::Sweep
                    | JobKind::SweepCommit
                    | JobKind::Reconcile
                    | JobKind::Replan
                    | JobKind::PruneAttempts
                    | JobKind::GithubStatusPoll
                    | JobKind::PruneJobLog
                    | JobKind::PruneRunners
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

    /// The kind named `name`, or `None` when no job or interaction kind has that name.
    pub fn from_name(name: &str) -> Option<Self> {
        JobKind::ALL
            .iter()
            .find(|kind| kind.as_str() == name)
            .map(|kind| Self::Job(*kind))
            .or_else(|| {
                InteractionKind::ALL
                    .iter()
                    .find(|kind| kind.as_str() == name)
                    .map(|kind| Self::Interaction(*kind))
            })
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

named_enum! {
    /// Who takes a job. Each job has exactly one; together with the job's requirements it says
    /// who may pick the job up.
    pub enum Executor {
        /// Any plane instance takes it under a lease.
        Plane => "plane",
        /// The plane assigns it to one runner, which takes it under a lease.
        Runner => "runner",
        /// The UI, an MCP session or a tracker command completes it; it has no lease.
        Interactive => "interactive",
        /// An observed fact completes it, such as an issue closed or a PR merged; it has no
        /// lease.
        External => "external",
    }
}

named_enum! {
    /// A job's stored status. `ready`, `suspended` and `stale` are derived, never stored; a
    /// finished job has no status, because it is deleted.
    ///
    /// Unlike [`JobState`], which is where a whole work item stands, this is one job's status;
    /// [`JobStatus::Cancelled`] is not terminal, the job stays and blocks until a person decides.
    pub enum JobStatus {
        /// Waiting to be taken: ready once nothing blocks it and its `not_before` has passed.
        Open => "open",
        /// Held by one executor under a lease.
        Leased => "leased",
        /// The last attempt failed; it stays and blocks, and is retried after its backoff.
        Failed => "failed",
        /// Cancelled by a person; it stays and blocks until a person decides.
        Cancelled => "cancelled",
    }
}

named_enum! {
    /// Why one job blocks another: the reason of a blocking edge.
    pub enum BlockReason {
        /// Order inside one work item, including a work item's `release` waiting on every other
        /// job of its own, an `evaluate` waiting on the `interpret` jobs of its number, and a
        /// `sweep_commit` waiting on the `evaluate` jobs its sweep planned.
        Pipeline => "pipeline",
        /// A tracker dependency: this item's entry job waits on the blocker item's `release`.
        BlockedBy => "blocked_by",
        /// A decomposed parent's `release` waits on each child's `release`.
        Children => "children",
        /// A PR's `land` waits on the `land` ranked before it on the same work branch.
        LandingOrder => "landing_order",
        /// A suspended or waiting job waits on an interaction job.
        Interaction => "interaction",
        /// A runner job waits on the empty-pool interaction job raised for it.
        Capacity => "capacity",
    }
}

named_enum! {
    /// A state of the job loop (§6, "States"). `paused` is a flag on [`WorkItem`], never a state.
    pub enum JobState {
        /// Waiting for a trusted signal, its blockers, the account's throttle and a free worker.
        Queued => "queued",
        /// Step `prepare`: pins the base commit and writes the inputs.
        Preparing => "preparing",
        /// Stage `analyse`.
        Analysing => "analysing",
        /// Human wait: a stage returned `needs_input`, and the issue is assigned.
        AwaitingInput => "awaiting_input",
        /// Re-classification of an implementation issue whose analysis proposes a split (#146).
        Reclassifying => "reclassifying",
        /// Stage `design`, for design issues only.
        Designing => "designing",
        /// Human wait: the design artefact is published and the issue assigned.
        AwaitingDesignApproval => "awaiting_design_approval",
        /// Stage `decompose`.
        Decomposing => "decomposing",
        /// Human wait: the decomposition waits for approval.
        AwaitingDecompositionApproval => "awaiting_decomposition_approval",
        /// Step `file_children`: files the children and their dependency links.
        FilingChildren => "filing_children",
        /// Deterministic wait until every child is done.
        AwaitingChildren => "awaiting_children",
        /// Stage `plan`.
        Planning => "planning",
        /// Step `bundle` of the plan floor, once per plan revision.
        PlanFloor => "plan_floor",
        /// Stage `assess`.
        Assessing => "assessing",
        /// The plan-approval decision under `pipeline.plan.approval`.
        Deciding => "deciding",
        /// Human wait: the approval package is posted and the issue assigned.
        AwaitingPlanApproval => "awaiting_plan_approval",
        /// Stage `implement`, also in conflict mode.
        Implementing => "implementing",
        /// Step `commit`: the footprint check and the runner's commit.
        Committing => "committing",
        /// Step `gates`: one gate round; the verdict always comes from here.
        Gating => "gating",
        /// Stage `gates`, opt-in under `pipeline.gates.summary: agent`, after a failed round.
        SummarisingGates => "summarising_gates",
        /// Step `push`; opens the draft PR on the first push.
        Pushing => "pushing",
        /// Stage `review`, round n.
        Reviewing => "reviewing",
        /// Stage `implement` in address mode: answers the findings.
        Addressing => "addressing",
        /// Steps `landing_facts` and `bundle` of the landing floor.
        LandingFloor => "landing_floor",
        /// Stage `landing`.
        LandingJudging => "landing_judging",
        /// The landing decision.
        LandingDeciding => "landing_deciding",
        /// Human wait: the PR is ready, review is requested and the PR is assigned.
        Ready => "ready",
        /// The merge-ready record is written; waits for the watch to observe `merged`.
        Merging => "merging",
        /// Releases assignments, posts external steps if any, and closes.
        Releasing => "releasing",
        /// Human wait: the PR's `external_steps` are not empty.
        AwaitingExternalSteps => "awaiting_external_steps",
        /// Human wait, left only by a maintainer command.
        Escalated => "escalated",
        /// Terminal: the work item's work landed.
        Done => "done",
        /// Terminal: rejected at an approval.
        Rejected => "rejected",
        /// Terminal: cancelled; after a hand-over the branch is kept.
        Cancelled => "cancelled",
    }
}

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

    /// The deterministic step states; each takes `input_unusable`, which is never retried (§6).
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

    /// Whether the work item's life has ended: `done`, `rejected` or `cancelled`.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Rejected | Self::Cancelled)
    }

    /// Whether the work item waits for a person in this state.
    pub fn is_human_wait(self) -> bool {
        Self::HUMAN_WAITS.contains(&self)
    }

    /// Whether this state runs a stage agent.
    pub fn is_stage(self) -> bool {
        Self::STAGES.contains(&self)
    }

    /// Whether this state runs a deterministic step.
    pub fn is_step(self) -> bool {
        Self::STEPS.contains(&self)
    }
}

named_enum! {
    /// An event that moves a work item (§6, "Main guards and events", and the states and commands
    /// it implies). The approval commands `approve` and `changes` arrive as `approved` and
    /// `changes_requested`.
    pub enum Event {
        /// The queue starts a queued work item.
        Dispatch => "dispatch",
        /// `prepare` wrote the inputs.
        Prepared => "prepared",
        /// A stage returned a valid envelope with status `complete`.
        StageComplete => "stage_complete",
        /// A stage returned `needs_input`.
        StageNeedsInput => "stage_needs_input",
        /// A trusted author answered the question of `awaiting_input`.
        Answered => "answered",
        /// The `approve` command at an approval.
        Approved => "approved",
        /// The `changes` command at an approval.
        ChangesRequested => "changes_requested",
        /// The `reject` command at an approval.
        Reject => "reject",
        /// The `veto` command after a plan approval, before the first push.
        Veto => "veto",
        /// `reclassifying` set the issue type to `Plan` (#146).
        Reclassified => "reclassified",
        /// `file_children` filed every child and link.
        ChildrenFiled => "children_filed",
        /// `file_children` refused a parent whose type is neither `Plan` nor `Design`.
        ParentTypeRefused => "parent_type_refused",
        /// Every child of the work item is done.
        ChildrenDone => "children_done",
        /// A floor (plan or landing) was recorded.
        FloorRecorded => "floor_recorded",
        /// A decision (plan or landing) was taken.
        Decided => "decided",
        /// `commit` committed the staged work.
        Committed => "committed",
        /// `commit` found a changed path outside the footprint.
        OutOfFootprint => "out_of_footprint",
        /// A gate round failed.
        GatesFailed => "gates_failed",
        /// A gate round passed under the `--verdict` conditions.
        GatesPassed => "gates_passed",
        /// `push` pushed the branch.
        Pushed => "pushed",
        /// `push` found the pushed branch behind its base, with a conflict.
        PushConflict => "push_conflict",
        /// The review verdict `pass`.
        VerdictPass => "verdict_pass",
        /// The review verdict `changes_required`.
        VerdictChangesRequired => "verdict_changes_required",
        /// A human reviewer requested changes on the ready PR.
        ReviewChangesRequested => "review_changes_requested",
        /// The watch saw the PR approved.
        PrApproved => "pr_approved",
        /// The watch saw the PR merged.
        Merged => "merged",
        /// The PR's head moved away from the recorded head before the merge.
        HeadMoved => "head_moved",
        /// The keeper refused the merge.
        MergeRefused => "merge_refused",
        /// `releasing` released the assignments.
        Released => "released",
        /// A person finished the PR's external steps.
        ExternalStepsDone => "external_steps_done",
        /// A stage attempt ended `failed`, `timed_out`, `stalled`, `invalid_output` or `lost`.
        AttemptFailed => "attempt_failed",
        /// A stage attempt ended `throttled`.
        AttemptThrottled => "attempt_throttled",
        /// A stage attempt ended `model_unavailable`.
        ModelUnavailable => "model_unavailable",
        /// A stage attempt ended `cancelled`.
        AttemptCancelled => "attempt_cancelled",
        /// A deterministic step's input is unusable (exit 2 semantics).
        InputUnusable => "input_unusable",
        /// The `steer` command in `escalated`.
        Steer => "steer",
        /// The `continue` command in `escalated`.
        Continue => "continue",
        /// The `accept` command in `escalated`.
        Accept => "accept",
        /// The `replan` command in `escalated`.
        Replan => "replan",
        /// The `cancel` command; every state but the terminal ones takes it.
        Cancel => "cancel",
    }
}

named_enum! {
    /// How one stage attempt ended (§6, "Failure, retry, cap and escalation").
    pub enum AttemptOutcome {
        /// The stage returned an envelope.
        Succeeded => "succeeded",
        /// The harness failed.
        Failed => "failed",
        /// The attempt ran past its timeout.
        TimedOut => "timed_out",
        /// The attempt stopped making progress.
        Stalled => "stalled",
        /// The attempt was cancelled.
        Cancelled => "cancelled",
        /// The harness's account is throttled until its `resets_at`.
        Throttled => "throttled",
        /// The envelope stayed invalid after the one correction.
        InvalidOutput => "invalid_output",
        /// The configured model is not available.
        ModelUnavailable => "model_unavailable",
        /// The attempt's runner was lost.
        Lost => "lost",
    }
}

impl AttemptOutcome {
    /// The event this outcome raises in the stage's state. `succeeded` raises none: the envelope
    /// raises `stage_complete` or `stage_needs_input`.
    pub const fn event(self) -> Option<Event> {
        match self {
            Self::Succeeded => None,
            Self::Failed | Self::TimedOut | Self::Stalled | Self::InvalidOutput | Self::Lost => {
                Some(Event::AttemptFailed)
            }
            Self::Throttled => Some(Event::AttemptThrottled),
            Self::ModelUnavailable => Some(Event::ModelUnavailable),
            Self::Cancelled => Some(Event::AttemptCancelled),
        }
    }

    /// Whether the outcome raises the stage's `attempt_failed` event and counts against
    /// [`ATTEMPT_CAP`] in the stage table: only the failures that retry.
    ///
    /// It is the stage table's rule. The job queue's `fail` counts every failure it is given
    /// against `max_attempts`, `throttled` included.
    pub const fn counts_as_attempt(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::TimedOut | Self::Stalled | Self::InvalidOutput | Self::Lost
        )
    }

    /// Whether the outcome is retryable in principle: every outcome but `succeeded` and
    /// `model_unavailable`. Whether the stage actually runs again is the table's call, through
    /// the guards `attempts_left` (counted failures) and `job_not_cancelled` (`cancelled`).
    pub const fn retries(self) -> bool {
        !matches!(self, Self::Succeeded | Self::ModelUnavailable)
    }
}

named_enum! {
    /// Why a work item is in `escalated` (§6, "States", `escalated`).
    pub enum EscalationCause {
        /// The review cap was reached with a `blocker` or `major` finding open.
        ReviewCap => "review_cap",
        /// A stage failed [`ATTEMPT_CAP`] attempts.
        AttemptsExhausted => "attempts_exhausted",
        /// A stage's model is not available.
        ModelUnavailable => "model_unavailable",
        /// A step failed [`GATE_ROUND_CAP`] gate rounds.
        GateCap => "gate_cap",
        /// The commit changed a path outside the footprint.
        OutOfFootprint => "out_of_footprint",
        /// A deterministic step's input is unusable.
        InputUnusable => "input_unusable",
        /// The keeper refused the merge.
        MergeRefused => "merge_refused",
        /// `file_children` refused the parent's issue type.
        ParentTypeRefused => "parent_type_refused",
        /// The PR was merged at a head other than the recorded one.
        MergedHeadMismatch => "merged_head_mismatch",
    }
}

impl EscalationCause {
    /// The kinds that `steer` or `continue` may resume for an escalation with this cause.
    pub fn resume_candidates(self) -> Vec<Kind> {
        let jobs = |kinds: &[JobKind]| kinds.iter().copied().map(Kind::Job).collect();
        match self {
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
    /// a refused merge, or `release` after a merge at another head.
    pub const fn resume_state(self, from: Kind, step: Step) -> Kind {
        match self {
            Self::ReviewCap => Kind::Job(JobKind::Address),
            Self::AttemptsExhausted
            | Self::ModelUnavailable
            | Self::InputUnusable
            | Self::ParentTypeRefused => from,
            Self::GateCap | Self::OutOfFootprint => Kind::Job(step.kind()),
            Self::MergeRefused => Kind::Interaction(InteractionKind::ReviewPr),
            Self::MergedHeadMismatch => Kind::Job(JobKind::Release),
        }
    }
}

named_enum! {
    /// Who a row assigns the issue or PR to, and why.
    pub enum AssignReason {
        /// A stage returned `needs_input`.
        NeedsInput => "needs_input",
        /// The design waits for approval.
        Design => "design",
        /// The decomposition waits for approval.
        Decomposition => "decomposition",
        /// The plan waits for approval.
        PlanApproval => "plan_approval",
        /// The ready PR waits for review.
        Review => "review",
        /// The PR's external steps wait for a person.
        ExternalSteps => "external_steps",
        /// The work item escalated; assigned to the approvers.
        Escalation => "escalation",
    }
}

/// The kind of step that produced the change under gates and review.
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

/// The counters a work item's guards read, kept with the work item in `work_items.counters`. Each
/// key the stored object lacks reads as its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct ItemCounters {
    /// The number of the current or last agent review round; 0 before the first.
    pub review_round: u32,
    /// How many times `continue` raised the review cap for this work item.
    pub review_cap_extensions: u32,
    /// The step that produced the change under gates and review.
    pub step: Step,
    /// Whether the current address round was requested by a human from `review_pr`; it does not
    /// count against the review cap.
    pub human_round: bool,
    /// Whether the next plan decision must go to a human, whatever the mode (`replan`, N3).
    pub plan_approval_forced: bool,
    /// The stage that an `answer` interaction resumes when the asking job no longer remains.
    #[serde(with = "job_kind_name", skip_serializing_if = "Option::is_none")]
    pub resume: Option<JobKind>,
}

impl ItemCounters {
    /// The review cap: `pipeline.review.max_rounds` plus the `continue` extensions.
    pub const fn review_cap(&self, max_rounds: u32) -> u32 {
        max_rounds + self.review_cap_extensions
    }
}

/// An optional [`JobKind`] stored as its snake_case name.
mod job_kind_name {
    use super::JobKind;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(kind: &Option<JobKind>, s: S) -> Result<S::Ok, S::Error> {
        match kind {
            Some(kind) => s.serialize_some(kind.as_str()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<JobKind>, D::Error> {
        let Some(name) = Option::<String>::deserialize(d)? else {
            return Ok(None);
        };
        JobKind::from_name(&name)
            .map(Some)
            .ok_or_else(|| D::Error::custom(format!("unknown job kind {name}")))
    }
}

/// The counters a job carries itself: its counted failures and the gate rounds of the change it
/// works on. A new job starts with `attempts` 0 and inherits `gate_rounds` from the job it follows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct JobCounters {
    /// Counted failed attempts of the job.
    pub attempts: u32,
    /// Failed gate rounds of the current implement or address step.
    pub gate_rounds: u32,
}

/// How a row changes one job counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CounterWrite {
    /// Leaves it as it is.
    #[default]
    Keep,
    /// Sets it to 0.
    Reset,
    /// Raises it by one.
    Count,
}

impl CounterWrite {
    /// The counter's value after the write.
    pub const fn apply(self, value: u32) -> u32 {
        match self {
            Self::Keep => value,
            Self::Reset => 0,
            Self::Count => value.saturating_add(1),
        }
    }
}

/// How a row changes a job's [`JobCounters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct JobCounterWrite {
    /// The write to `attempts`.
    pub attempts: CounterWrite,
    /// The write to `gate_rounds`.
    pub gate_rounds: CounterWrite,
}

impl JobCounterWrite {
    /// The counters after the write.
    pub const fn apply(self, counters: JobCounters) -> JobCounters {
        JobCounters {
            attempts: self.attempts.apply(counters.attempts),
            gate_rounds: self.gate_rounds.apply(counters.gate_rounds),
        }
    }
}

/// A write a row makes to the work item's release job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReleaseWrite {
    /// The release job is completed without an attempt as soon as it is unblocked, reporting
    /// `children_done`: a decomposed parent's release, which waits on its children's releases and
    /// never runs the release step. The store keeps it as the flag `completes_on_unblock` in the
    /// release job's payload.
    CompletesOnUnblock,
}

/// A work item as the pipeline table sees it: its kind, `paused` flag and counters. Where it
/// stands is its jobs, not a value of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkItem {
    /// The work item's kind; re-classification changes it to `plan`.
    pub kind: WorkItemKind,
    /// Set by the operator or a throttle signal; a paused work item starts nothing new. The caller
    /// clears it on unpause or at the throttle's `resets_at`.
    pub paused: bool,
    /// The counters the guards read.
    pub counters: ItemCounters,
}

impl WorkItem {
    /// A new, unpaused work item of `kind`.
    pub fn new(kind: WorkItemKind) -> Self {
        Self {
            kind,
            paused: false,
            counters: ItemCounters::default(),
        }
    }
}

/// The facts a guard needs that the domain cannot know by itself; the caller evaluates them, and
/// they are what a planning decision records as its guard inputs (§12).
///
/// There is no default: [`Facts::new`] takes the review cap and both approval modes, so whoever
/// builds the facts reads them from the base config.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Facts {
    /// `pipeline.review.max_rounds`, read from the base ref.
    pub review_max_rounds: u32,
    /// `pipeline.plan.approval.mode`, read from the base ref as `RepoConfig::plan_approval().mode`:
    /// which of `plan_floor`, `assessing` and `deciding` the plan goes through.
    pub plan_mode: Mode,
    /// `pipeline.landing.mode`, read from the base ref as `RepoConfig::landing().mode`: which of
    /// `landing_floor`, `landing_judging` and `landing_deciding` the change goes through.
    pub landing_mode: Mode,
    /// The work item is trusted, the account is not throttled, a worker is free, and the runner has
    /// the required harness, model and probes. Blockers are the job DAG's edges, never a fact.
    pub dispatchable: bool,
    /// The analysis proposes a split (machine-readable, #146).
    pub split_proposed: bool,
    /// The approval refers to the current artefact's sha256.
    pub approval_matches: bool,
    /// The base has not moved since the plan, or the stale-plan check passes.
    pub base_current: bool,
    /// The plan decision's `effective` is `auto`.
    pub decision_auto: bool,
    /// `pipeline.gates.summary: agent`.
    pub gates_summary_agent: bool,
    /// The branch has been pushed before, so the PR exists.
    pub pushed_before: bool,
    /// A `blocker` or `major` finding is open.
    pub blocking_findings_open: bool,
    /// The answer comes from a trusted author, after the question.
    pub trusted_answer: bool,
    /// Approved by a required reviewer, no re-requested reviewer pending, mergeable state clean,
    /// and the head equals the recorded head.
    pub merge_ready: bool,
    /// The merged PR's head equals the recorded head.
    pub merged_head_matches: bool,
    /// The PR's `external_steps` are not empty.
    pub external_steps: bool,
    /// The work item itself was cancelled, so a cancelled attempt is not retried.
    pub item_cancelled: bool,
}

impl Facts {
    /// Facts with every flag false, the given review cap and the given plan and landing modes.
    pub fn new(review_max_rounds: u32, plan_mode: Mode, landing_mode: Mode) -> Self {
        Self {
            review_max_rounds,
            plan_mode,
            landing_mode,
            dispatchable: false,
            split_proposed: false,
            approval_matches: false,
            base_current: false,
            decision_auto: false,
            gates_summary_agent: false,
            pushed_before: false,
            blocking_findings_open: false,
            trusted_answer: false,
            merge_ready: false,
            merged_head_matches: false,
            external_steps: false,
            item_cancelled: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AssignReason, AttemptOutcome, BlockReason, CounterWrite, EscalationCause, Event, Executor,
        InteractionKind, ItemCounters, JobCounterWrite, JobCounters, JobKind, JobState, JobStatus,
        Kind, Step, WorkItemKind,
    };
    use std::collections::HashSet;

    fn assert_names(names: &[&str]) {
        let unique: HashSet<_> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "duplicate names in {names:?}");
        for name in names {
            assert!(
                !name.is_empty()
                    && !name.starts_with('_')
                    && !name.ends_with('_')
                    && name.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{name} is not snake_case"
            );
        }
    }

    #[test]
    fn names_are_unique_and_snake_case() {
        assert_names(
            &WorkItemKind::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
        assert_names(&JobState::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
        assert_names(&Event::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
        assert_names(
            &AttemptOutcome::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
        assert_names(
            &EscalationCause::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
        assert_names(
            &AssignReason::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
        assert_names(&JobKind::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
        assert_names(
            &InteractionKind::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
        assert_names(&Executor::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
        assert_names(
            &JobStatus::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
        assert_names(
            &BlockReason::ALL
                .iter()
                .map(|v| v.as_str())
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn states_are_those_of_the_design() {
        let names: Vec<_> = JobState::ALL.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            names,
            [
                "queued",
                "preparing",
                "analysing",
                "awaiting_input",
                "reclassifying",
                "designing",
                "awaiting_design_approval",
                "decomposing",
                "awaiting_decomposition_approval",
                "filing_children",
                "awaiting_children",
                "planning",
                "plan_floor",
                "assessing",
                "deciding",
                "awaiting_plan_approval",
                "implementing",
                "committing",
                "gating",
                "summarising_gates",
                "pushing",
                "reviewing",
                "addressing",
                "landing_floor",
                "landing_judging",
                "landing_deciding",
                "ready",
                "merging",
                "releasing",
                "awaiting_external_steps",
                "escalated",
                "done",
                "rejected",
                "cancelled",
            ]
        );
    }

    #[test]
    fn state_classes_are_disjoint() {
        for state in JobState::ALL {
            let classes = [
                state.is_terminal(),
                state.is_human_wait(),
                state.is_stage(),
                state.is_step(),
            ];
            assert!(classes.iter().filter(|c| **c).count() <= 1, "{state}");
        }
    }

    #[test]
    fn resume_state_is_a_candidate() {
        for cause in EscalationCause::ALL {
            let raised_by: &[JobKind] = match cause {
                EscalationCause::ReviewCap => &[JobKind::Review],
                EscalationCause::AttemptsExhausted | EscalationCause::ModelUnavailable => {
                    JobKind::STAGES
                }
                EscalationCause::GateCap => &[JobKind::Gates],
                EscalationCause::OutOfFootprint => &[JobKind::Commit],
                EscalationCause::InputUnusable => JobKind::STEPS,
                EscalationCause::MergeRefused | EscalationCause::MergedHeadMismatch => {
                    &[JobKind::AwaitMerged]
                }
                EscalationCause::ParentTypeRefused => &[JobKind::FileChildren],
            };
            for &from in raised_by {
                for step in [Step::Implement, Step::Address] {
                    let resume = cause.resume_state(Kind::Job(from), step);
                    assert!(
                        cause.resume_candidates().contains(&resume),
                        "{cause} {from}"
                    );
                }
            }
        }
    }

    #[test]
    fn kind_classes_mirror_the_state_classes() {
        let kind_of = |state: JobState| match state {
            JobState::Analysing => JobKind::Analyse,
            JobState::Designing => JobKind::Design,
            JobState::Decomposing => JobKind::Decompose,
            JobState::Planning => JobKind::Plan,
            JobState::Assessing => JobKind::Assess,
            JobState::Implementing => JobKind::Implement,
            JobState::SummarisingGates => JobKind::SummariseGates,
            JobState::Reviewing => JobKind::Review,
            JobState::Addressing => JobKind::Address,
            JobState::LandingJudging => JobKind::LandingJudge,
            JobState::Preparing => JobKind::Prepare,
            JobState::Reclassifying => JobKind::Reclassify,
            JobState::FilingChildren => JobKind::FileChildren,
            JobState::PlanFloor => JobKind::PlanFloor,
            JobState::Deciding => JobKind::DecidePlan,
            JobState::Committing => JobKind::Commit,
            JobState::Gating => JobKind::Gates,
            JobState::Pushing => JobKind::Push,
            JobState::LandingFloor => JobKind::LandingFloor,
            JobState::LandingDeciding => JobKind::DecideLanding,
            JobState::Releasing => JobKind::Release,
            other => panic!("{other} is neither a stage nor a step"),
        };
        let stages: Vec<_> = JobState::STAGES.iter().map(|s| kind_of(*s)).collect();
        assert_eq!(stages, JobKind::STAGES);
        let steps: Vec<_> = JobState::STEPS.iter().map(|s| kind_of(*s)).collect();
        assert_eq!(steps, JobKind::STEPS);
        for kind in JobKind::ALL {
            assert!(!(kind.is_stage() && kind.is_step()), "{kind}");
            assert_eq!(JobKind::from_name(kind.as_str()), Some(*kind));
        }
        assert_eq!(JobKind::from_name("queued"), None);
    }

    #[test]
    fn item_counters_read_missing_keys_as_defaults() {
        let read: ItemCounters = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(read, ItemCounters::default());
        let counters = ItemCounters {
            review_round: 2,
            step: Step::Address,
            resume: Some(JobKind::Plan),
            ..ItemCounters::default()
        };
        let value = serde_json::to_value(counters).unwrap();
        assert_eq!(value["step"], "address");
        assert_eq!(value["resume"], "plan");
        assert_eq!(
            serde_json::from_value::<ItemCounters>(value).unwrap(),
            counters
        );
        let unknown = serde_json::json!({"resume": "queued"});
        assert!(serde_json::from_value::<ItemCounters>(unknown).is_err());
    }

    #[test]
    fn counter_writes_apply() {
        let counters = JobCounters {
            attempts: 2,
            gate_rounds: 1,
        };
        let write = JobCounterWrite {
            attempts: CounterWrite::Reset,
            gate_rounds: CounterWrite::Count,
        };
        assert_eq!(
            write.apply(counters),
            JobCounters {
                attempts: 0,
                gate_rounds: 2
            }
        );
        assert_eq!(JobCounterWrite::default().apply(counters), counters);
    }

    #[test]
    fn outcomes_follow_the_retry_rules() {
        for outcome in AttemptOutcome::ALL {
            assert_eq!(
                outcome.counts_as_attempt(),
                outcome.event() == Some(Event::AttemptFailed),
                "{outcome}"
            );
        }
        assert!(!AttemptOutcome::Throttled.counts_as_attempt());
        assert!(AttemptOutcome::Throttled.retries());
        assert!(!AttemptOutcome::ModelUnavailable.retries());
        assert_eq!(AttemptOutcome::Succeeded.event(), None);
    }
}
