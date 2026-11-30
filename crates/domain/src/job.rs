//! The job loop of the runner design, §6: a work item's states, the events that move it, the
//! counters and caps that guard it, and the transition table that ties them together as data.
//!
//! A **work item** is one issue's life in the factory. The table is a list of rows, each
//! (state, event, guard) → (next state, actions); [`transition`] looks a work item's
//! (state, event) pair up in it, picks the row whose guard holds and returns the next work item
//! and the actions the caller carries out. The domain applies the counter actions itself; every
//! other action is a label for the plane that runs the table. Facts that need I/O, such as
//! whether an approval refers to the current artefact, come in through [`Facts`].
//!
//! It also holds the job DAG's vocabulary: [`JobKind`], [`InteractionKind`], [`Executor`],
//! [`JobStatus`] and [`BlockReason`]. The model of a queued job and its rules are in
//! [`crate::queue`].

mod table;

use crate::records::Mode;

pub use table::{
    Action, Guard, Row, Target, Transition, TransitionError, rows_for, table, transition,
};

/// The number of failed attempts after which a stage escalates instead of running again (#3).
pub const ATTEMPT_CAP: u32 = 3;

/// The number of failed gate rounds per implement or address step after which the work item
/// escalates instead of running another round (decision 5).
pub const GATE_ROUND_CAP: u32 = 3;

/// Declares a closed enum whose values have stable snake_case names, with an `ALL` list, `as_str`
/// and a `Display` that writes the name.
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

            /// The value's stable snake_case name, as the design spells it.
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
    /// at once. The model of a queued job is in `crate::queue`.
    pub enum JobKind {
        /// Step `prepare`: pins the base commit and writes the inputs; a work item's entry job.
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
        /// A service job: one evaluation of a tracker number, at most one per number.
        Evaluate => "evaluate",
        /// A service job: one idempotent action with I/O, such as a tracker write.
        Effect => "effect",
        /// A service job: a runner agent reads a trusted comment the parser cannot fully read.
        Interpret => "interpret",
        /// A per-project service job, which has no work item: plans one evaluation per listed
        /// issue of a project.
        Sweep => "sweep",
        /// A service job: stores a sweep's checkpoint once every evaluation of it has completed.
        SweepCommit => "sweep_commit",
        /// A per-number service job, which has no work item: brings a tracker number's work
        /// items and jobs in line with the tracker (#831).
        Reconcile => "reconcile",
        /// A per-number service job, which has no work item: plans a tracker number's jobs again
        /// (#831).
        Replan => "replan",
        /// A plane-wide service job, which has neither a work item nor a project: deletes the
        /// attempt log's old rows, then plans itself again.
        PruneAttempts => "prune_attempts",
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
        /// job of its own, and an `evaluate` waiting on the `interpret` jobs of its number.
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

    /// Whether the outcome is counted against [`ATTEMPT_CAP`]: only the failures that retry.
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
    /// The states that `steer` or `continue` may resume for an escalation with this cause.
    pub const fn resume_candidates(self) -> &'static [JobState] {
        match self {
            Self::ReviewCap => &[JobState::Addressing],
            Self::AttemptsExhausted | Self::ModelUnavailable => JobState::STAGES,
            Self::GateCap | Self::OutOfFootprint => &[JobState::Implementing, JobState::Addressing],
            Self::InputUnusable => JobState::STEPS,
            Self::MergeRefused => &[JobState::Ready],
            Self::ParentTypeRefused => &[JobState::FilingChildren],
            Self::MergedHeadMismatch => &[JobState::Releasing],
        }
    }

    /// The state to resume, for an escalation raised in `from` during `step`: the failed stage or
    /// step, the step that produced the change, `ready` after a refused merge, or `releasing`
    /// after a merge at another head.
    pub const fn resume_state(self, from: JobState, step: Step) -> JobState {
        match self {
            Self::ReviewCap => JobState::Addressing,
            Self::AttemptsExhausted
            | Self::ModelUnavailable
            | Self::InputUnusable
            | Self::ParentTypeRefused => from,
            Self::GateCap | Self::OutOfFootprint => step.state(),
            Self::MergeRefused => JobState::Ready,
            Self::MergedHeadMismatch => JobState::Releasing,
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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
}

/// An escalation's cause and the state that `steer` or `continue` resumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Escalation {
    /// Why the work item escalated.
    pub cause: EscalationCause,
    /// The state to resume.
    pub resume: JobState,
}

/// The counters a work item's guards read, kept with the work item (`jobs.counters`, §12).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Counters {
    /// Counted failed attempts of the current stage.
    pub attempts: u32,
    /// Failed gate rounds of the current implement or address step.
    pub gate_rounds: u32,
    /// The number of the current or last agent review round; 0 before the first.
    pub review_round: u32,
    /// How many times `continue` raised the review cap for this work item.
    pub review_cap_extensions: u32,
    /// The step that produced the change under gates and review.
    pub step: Step,
    /// Whether the current address round was requested by a human from `ready`; it does not
    /// count against the review cap.
    pub human_round: bool,
    /// Whether the next plan decision must go to a human, whatever the mode (`replan`, N3).
    pub plan_approval_forced: bool,
    /// The open escalation, while the work item is in `escalated`.
    pub escalation: Option<Escalation>,
    /// The stage that `awaiting_input` resumes.
    pub resume: Option<JobState>,
}

impl Counters {
    /// The review cap: `pipeline.review.max_rounds` plus the `continue` extensions.
    pub const fn review_cap(&self, max_rounds: u32) -> u32 {
        max_rounds + self.review_cap_extensions
    }
}

/// A work item as the table sees it: its kind, state, `paused` flag and counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkItem {
    /// The work item's kind; re-classification changes it to `plan`.
    pub kind: WorkItemKind,
    /// The work item's state.
    pub state: JobState,
    /// Set by the operator or a throttle signal; a paused work item starts nothing new. The caller
    /// clears it on unpause or at the throttle's `resets_at`.
    pub paused: bool,
    /// The counters the guards read.
    pub counters: Counters,
}

impl WorkItem {
    /// A new, queued and unpaused work item of `kind`.
    pub fn new(kind: WorkItemKind) -> Self {
        Self {
            kind,
            state: JobState::Queued,
            paused: false,
            counters: Counters::default(),
        }
    }
}

/// The facts a guard needs that the domain cannot know by itself; the caller evaluates them, and
/// they are what `transitions.guard_inputs` records (§12).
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
    /// The work item is trusted, no blocker is unmerged, the account is not throttled, a worker is
    /// free, and the runner has the required harness, model and probes.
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
        AssignReason, AttemptOutcome, BlockReason, EscalationCause, Event, Executor,
        InteractionKind, JobKind, JobState, JobStatus, Step, WorkItemKind,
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
            let raised_in: &[JobState] = match cause {
                EscalationCause::ReviewCap => &[JobState::Reviewing],
                EscalationCause::AttemptsExhausted | EscalationCause::ModelUnavailable => {
                    JobState::STAGES
                }
                EscalationCause::GateCap => &[JobState::Gating],
                EscalationCause::OutOfFootprint => &[JobState::Committing],
                EscalationCause::InputUnusable => JobState::STEPS,
                EscalationCause::MergeRefused | EscalationCause::MergedHeadMismatch => {
                    &[JobState::Merging]
                }
                EscalationCause::ParentTypeRefused => &[JobState::FilingChildren],
            };
            for from in raised_in {
                for step in [Step::Implement, Step::Address] {
                    let resume = cause.resume_state(*from, step);
                    assert!(
                        cause.resume_candidates().contains(&resume),
                        "{cause} {from}"
                    );
                }
            }
        }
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
