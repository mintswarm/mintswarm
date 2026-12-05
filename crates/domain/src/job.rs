//! The vocabulary of the job loop of the runner design, §6: the states, the events that end a
//! job's attempt or complete it, the assign reasons and the attempt cap that guard the rows. The
//! kinds of work items, jobs and interactions, the escalation causes, the executors and the job
//! DAG's statuses and edge reasons are the generated enums of `mintswarm_proto::job::v1`; their
//! rules, a job's stored `Kind` and the `Step` that produced a change are in
//! `mintswarm_proto::job::kind`. How an attempt ended is `runner/v1`'s `AttemptOutcomeKind`.
//!
//! A **work item** is one issue's life in the factory, broken down into jobs. The pipeline table,
//! its planner, the counters its guards read and the facts they are evaluated on are in
//! `mintswarm_proto::job`: `job::table`, `job::planner` and `job::counters`.
//!
//! [`JobState`] is the `job/v1` vocabulary the table's base rows were written in, where one value
//! says where a whole work item stands; the model of a queued job and its rules are in
//! `mintswarm_proto::job::queue`.

use crate::names::named_enum;

/// The number of failed attempts after which a stage escalates instead of running again (#3).
pub const ATTEMPT_CAP: u32 = 3;

named_enum! {
    /// A state of the job loop (§6, "States"). `paused` is a flag on `WorkItem`, never a state.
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

#[cfg(test)]
mod tests {
    use super::{AssignReason, Event, JobState};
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
        assert_names(&JobState::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
        assert_names(&Event::ALL.iter().map(|v| v.as_str()).collect::<Vec<_>>());
        assert_names(
            &AssignReason::ALL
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
}
