//! The transition table of §6 as rows of data, its named guards and actions, and the lookup.

use super::{
    ATTEMPT_CAP, AssignReason, Escalation, EscalationCause, Event, Facts, GATE_ROUND_CAP, JobState,
    Step, WorkItem, WorkItemKind, named_enum,
};
use crate::records::Mode;
use std::fmt;
use std::sync::LazyLock;

named_enum! {
    /// A named guard of a row; [`Guard::holds`] evaluates it on the work item and the caller's
    /// facts.
    pub enum Guard {
        /// Holds always.
        Always => "always",
        /// The facts allow dispatch and the work item is not paused.
        Dispatchable => "dispatchable",
        /// Kind `implementation`, and the analysis proposes a split.
        AnalysisSplit => "analysis_split",
        /// Kind `implementation`, and the analysis proposes no split.
        AnalysisNoSplit => "analysis_no_split",
        /// Kind `design`.
        KindDesign => "kind_design",
        /// Kind `plan`.
        KindPlan => "kind_plan",
        /// Kind `implementation`, and the open escalation did not come after the merge; only
        /// implementation work items plan, and a merged change cannot be planned again.
        Replannable => "replannable",
        /// The approval refers to the current artefact's sha256.
        ArtefactApproved => "artefact_approved",
        /// The approval refers to the current plan's sha256, and the base has not moved or the
        /// stale-plan check passes.
        PlanApproved => "plan_approved",
        /// The decision is `auto`, and `replan` did not force a human approval (N3).
        DecisionAuto => "decision_auto",
        /// The decision is not `auto`, or `replan` forced a human approval.
        DecisionHuman => "decision_human",
        /// A trusted author answered.
        TrustedAnswer => "trusted_answer",
        /// The failure that just ended is not the last of [`ATTEMPT_CAP`].
        AttemptsLeft => "attempts_left",
        /// The failure that just ended is the last of [`ATTEMPT_CAP`].
        AttemptsExhausted => "attempts_exhausted",
        /// The work item itself was cancelled.
        JobCancelled => "job_cancelled",
        /// The work item was not cancelled; only the attempt was.
        JobNotCancelled => "job_not_cancelled",
        /// The branch has not been pushed yet.
        NotYetPushed => "not_yet_pushed",
        /// A later push of an agent round.
        AgentRoundPush => "agent_round_push",
        /// A later push of an address round requested by a human from `ready`.
        HumanRoundPush => "human_round_push",
        /// Gate rounds are left for this step, and `pipeline.gates.summary` is off.
        GateRoundsLeft => "gate_rounds_left",
        /// Gate rounds are left for this step, and `pipeline.gates.summary: agent`.
        GateRoundsLeftSummarised => "gate_rounds_left_summarised",
        /// The failed round is the last of [`GATE_ROUND_CAP`] for this step.
        GateRoundsExhausted => "gate_rounds_exhausted",
        /// A `blocker` or `major` finding is open, and the round is below the review cap.
        ReviewRoundsLeft => "review_rounds_left",
        /// A `blocker` or `major` finding is open, and the round is at the review cap.
        ReviewCapReached => "review_cap_reached",
        /// No `blocker` or `major` finding is open, and the landing mode runs the landing floor.
        NoBlockingFindings => "no_blocking_findings",
        /// No `blocker` or `major` finding is open, and the landing mode is `human`.
        NoBlockingFindingsLandingHuman => "no_blocking_findings_landing_human",
        /// The PR is approved, clean and at the recorded head.
        MergeReady => "merge_ready",
        /// The merged PR's head equals the recorded head.
        MergedHeadMatches => "merged_head_matches",
        /// The merged PR's head differs from the recorded head.
        MergedHeadDiffers => "merged_head_differs",
        /// The PR's `external_steps` are empty.
        NoExternalSteps => "no_external_steps",
        /// The PR's `external_steps` are not empty.
        ExternalSteps => "external_steps",
        /// The open escalation came from the review cap.
        EscalatedByReviewCap => "escalated_by_review_cap",
        /// The open escalation came from anything but the review cap.
        EscalatedOtherwise => "escalated_otherwise",
        /// The plan mode is `human`: no plan floor, assessment or decision runs.
        PlanModeHuman => "plan_mode_human",
        /// The plan mode is not `human`: the plan floor runs.
        PlanFloorRuns => "plan_floor_runs",
        /// The plan mode is `shadow` or `judged`: the assessment runs after the floor.
        PlanAssessed => "plan_assessed",
        /// The plan mode is `dangerously-auto`: the decision follows the floor alone.
        PlanFloorOnly => "plan_floor_only",
        /// The landing mode is `human`: no landing floor, landing stage or landing decision runs.
        LandingModeHuman => "landing_mode_human",
        /// The landing mode is not `human`: the landing floor runs.
        LandingFloorRuns => "landing_floor_runs",
        /// The landing mode is `shadow` or `judged`: the landing stage runs after the floor.
        LandingAssessed => "landing_assessed",
        /// The landing mode is `dangerously-auto`: the landing decision follows the floor alone.
        LandingFloorOnly => "landing_floor_only",
        /// The open escalation came from the review cap, and the landing mode is `human`.
        ReviewCapAcceptedHuman => "review_cap_accepted_human",
        /// The open escalation came from the review cap, and the landing floor runs.
        ReviewCapAcceptedFloor => "review_cap_accepted_floor",
    }
}

impl Guard {
    /// Whether the guard holds for `item` under `facts`.
    pub fn holds(self, item: &WorkItem, facts: &Facts) -> bool {
        let c = &item.counters;
        let implementation = item.kind == WorkItemKind::Implementation;
        let gates_left = c.gate_rounds + 1 < GATE_ROUND_CAP;
        let below_cap = c.review_round < c.review_cap(facts.review_max_rounds);
        let auto = facts.decision_auto && !c.plan_approval_forced;
        let by_review_cap = c.escalation.map(|e| e.cause == EscalationCause::ReviewCap);
        let merged_already = c
            .escalation
            .is_some_and(|e| e.cause == EscalationCause::MergedHeadMismatch);
        let assessed = |mode| matches!(mode, Mode::Shadow | Mode::Judged);
        let plan_human = facts.plan_mode == Mode::Human;
        let landing_human = facts.landing_mode == Mode::Human;
        match self {
            Self::Always => true,
            Self::Dispatchable => facts.dispatchable && !item.paused,
            Self::AnalysisSplit => implementation && facts.split_proposed,
            Self::AnalysisNoSplit => implementation && !facts.split_proposed,
            Self::KindDesign => item.kind == WorkItemKind::Design,
            Self::KindPlan => item.kind == WorkItemKind::Plan,
            Self::Replannable => implementation && !merged_already,
            Self::ArtefactApproved => facts.approval_matches,
            Self::PlanApproved => facts.approval_matches && facts.base_current,
            Self::DecisionAuto => auto,
            Self::DecisionHuman => !auto,
            Self::TrustedAnswer => facts.trusted_answer,
            Self::AttemptsLeft => c.attempts + 1 < ATTEMPT_CAP,
            Self::AttemptsExhausted => c.attempts + 1 >= ATTEMPT_CAP,
            Self::JobCancelled => facts.item_cancelled,
            Self::JobNotCancelled => !facts.item_cancelled,
            Self::NotYetPushed => !facts.pushed_before,
            Self::AgentRoundPush => facts.pushed_before && !c.human_round,
            Self::HumanRoundPush => facts.pushed_before && c.human_round,
            Self::GateRoundsLeft => gates_left && !facts.gates_summary_agent,
            Self::GateRoundsLeftSummarised => gates_left && facts.gates_summary_agent,
            Self::GateRoundsExhausted => !gates_left,
            Self::ReviewRoundsLeft => facts.blocking_findings_open && below_cap,
            Self::ReviewCapReached => facts.blocking_findings_open && !below_cap,
            Self::NoBlockingFindings => !facts.blocking_findings_open && !landing_human,
            Self::NoBlockingFindingsLandingHuman => !facts.blocking_findings_open && landing_human,
            Self::MergeReady => facts.merge_ready,
            Self::MergedHeadMatches => facts.merged_head_matches,
            Self::MergedHeadDiffers => !facts.merged_head_matches,
            Self::NoExternalSteps => !facts.external_steps,
            Self::ExternalSteps => facts.external_steps,
            Self::EscalatedByReviewCap => by_review_cap == Some(true),
            Self::EscalatedOtherwise => by_review_cap == Some(false),
            Self::PlanModeHuman => plan_human,
            Self::PlanFloorRuns => !plan_human,
            Self::PlanAssessed => assessed(facts.plan_mode),
            Self::PlanFloorOnly => facts.plan_mode == Mode::DangerouslyAuto,
            Self::LandingModeHuman => landing_human,
            Self::LandingFloorRuns => !landing_human,
            Self::LandingAssessed => assessed(facts.landing_mode),
            Self::LandingFloorOnly => facts.landing_mode == Mode::DangerouslyAuto,
            Self::ReviewCapAcceptedHuman => by_review_cap == Some(true) && landing_human,
            Self::ReviewCapAcceptedFloor => by_review_cap == Some(true) && !landing_human,
        }
    }
}

/// What a row does besides moving the work item. The domain applies the counter actions to the next
/// [`WorkItem`]; the plane that runs the table carries out the others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    /// Counts one failed attempt of the current stage.
    CountAttempt,
    /// Starts the attempt count of a newly entered stage at 0.
    ResetAttempts,
    /// Counts one failed gate round of the current step.
    CountGateRound,
    /// Starts the gate-round count of a new implement or address step at 0.
    ResetGateRounds,
    /// Starts the next agent review round.
    StartReviewRound,
    /// Resets the review round count to 0 (`steer`, `replan`; decision 6).
    ResetReviewRounds,
    /// Raises the review cap by one for this work item (`continue`).
    RaiseReviewCap,
    /// Records the step that produces the next change.
    SetStep(Step),
    /// Marks the address round as requested by a human from `ready`.
    SetHumanRound,
    /// Ends the human-requested address round.
    ClearHumanRound,
    /// Makes the next plan decision go to a human, whatever the mode (N3).
    ForcePlanApproval,
    /// Lifts [`Action::ForcePlanApproval`] once a human approved the plan.
    ClearForcedPlanApproval,
    /// Records the escalation's cause and the state to resume.
    Escalate(EscalationCause),
    /// Clears the escalation on a maintainer command.
    ClearEscalation,
    /// Records the stage that `awaiting_input` resumes.
    RecordResume,
    /// Clears the recorded stage once it resumes.
    ClearResume,
    /// Sets the work item's `paused` flag until the throttle's `resets_at`.
    Pause,
    /// Changes the work item's kind to `plan` (#146).
    SetKindPlan,
    /// Saves the stage's envelope and publishes it as an issue artifact.
    PublishArtefact,
    /// Assigns the issue or PR.
    Assign(AssignReason),
    /// Releases the work item's assignments.
    ReleaseIssue,
    /// Records the approval with the sha256 of the artefact it refers to.
    RecordApproval,
    /// Adds the approval comment as an input of the producing stage.
    AddCommentInput,
    /// Adds the trusted answer as an input of the resumed stage.
    AddAnswerInput,
    /// Adds the steer text as an input (`inputs/steer.md`).
    AddSteerInput,
    /// Adds the open findings as an input of the next plan.
    AddFindingsInput,
    /// Writes `inputs/gates.md` from the failed round, with the summary if there is one.
    WriteGatesInput,
    /// Sets the issue type to `Plan` (`tracker.kinds.plan.issue_type`).
    SetIssueTypePlan,
    /// Queues the bot comment naming the analysis finding that re-classified the issue.
    CommentReclassification,
    /// Posts the plan's TL;DR comment.
    PostTldr,
    /// Posts the auto-approval comment.
    PostAutoComment,
    /// Posts the plan's approval package.
    PostApprovalPackage,
    /// Stops the running attempt or step.
    CancelAttempt,
    /// Keeps the uncommitted diff as a record.
    KeepDiffRecord,
    /// Opens the draft PR.
    OpenDraftPr,
    /// Prepares the merge of the base into the pushed branch, for conflict mode.
    PrepareMerge,
    /// Posts the escalation comment, which links the last rounds and lists the commands.
    PostEscalationComment,
    /// Marks the PR ready, requests review and posts the approval comment, which states the plan
    /// and landing modes; under landing `human` that comment is the change's package record.
    MarkPrReady,
    /// Re-requests review from the reviewer who requested changes.
    ReRequestReview,
    /// Writes the merge-ready record (PR, head, approval) for the keeper.
    WriteMergeReadyRecord,
    /// Posts the external-steps comment.
    PostExternalStepsComment,
    /// Closes the issue.
    CloseIssue,
    /// Records the open findings as documented limits in the PR body and the approval request.
    RecordDocumentedLimits,
    /// Moves the PR back to draft, if one is open.
    PrToDraft,
    /// The hand-over: closes the PR if one is open and keeps the branch.
    ClosePrKeepBranch,
}

impl Action {
    /// The action's stable snake_case name, without its value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CountAttempt => "count_attempt",
            Self::ResetAttempts => "reset_attempts",
            Self::CountGateRound => "count_gate_round",
            Self::ResetGateRounds => "reset_gate_rounds",
            Self::StartReviewRound => "start_review_round",
            Self::ResetReviewRounds => "reset_review_rounds",
            Self::RaiseReviewCap => "raise_review_cap",
            Self::SetStep(_) => "set_step",
            Self::SetHumanRound => "set_human_round",
            Self::ClearHumanRound => "clear_human_round",
            Self::ForcePlanApproval => "force_plan_approval",
            Self::ClearForcedPlanApproval => "clear_forced_plan_approval",
            Self::Escalate(_) => "escalate",
            Self::ClearEscalation => "clear_escalation",
            Self::RecordResume => "record_resume",
            Self::ClearResume => "clear_resume",
            Self::Pause => "pause",
            Self::SetKindPlan => "set_kind_plan",
            Self::PublishArtefact => "publish_artefact",
            Self::Assign(_) => "assign",
            Self::ReleaseIssue => "release_issue",
            Self::RecordApproval => "record_approval",
            Self::AddCommentInput => "add_comment_input",
            Self::AddAnswerInput => "add_answer_input",
            Self::AddSteerInput => "add_steer_input",
            Self::AddFindingsInput => "add_findings_input",
            Self::WriteGatesInput => "write_gates_input",
            Self::SetIssueTypePlan => "set_issue_type_plan",
            Self::CommentReclassification => "comment_reclassification",
            Self::PostTldr => "post_tldr",
            Self::PostAutoComment => "post_auto_comment",
            Self::PostApprovalPackage => "post_approval_package",
            Self::CancelAttempt => "cancel_attempt",
            Self::KeepDiffRecord => "keep_diff_record",
            Self::OpenDraftPr => "open_draft_pr",
            Self::PrepareMerge => "prepare_merge",
            Self::PostEscalationComment => "post_escalation_comment",
            Self::MarkPrReady => "mark_pr_ready",
            Self::ReRequestReview => "re_request_review",
            Self::WriteMergeReadyRecord => "write_merge_ready_record",
            Self::PostExternalStepsComment => "post_external_steps_comment",
            Self::CloseIssue => "close_issue",
            Self::RecordDocumentedLimits => "record_documented_limits",
            Self::PrToDraft => "pr_to_draft",
            Self::ClosePrKeepBranch => "close_pr_keep_branch",
        }
    }

    /// Applies the action's counter change, if it has one, to `next`, the work item leaving `from`.
    fn apply(self, from: JobState, next: &mut WorkItem) {
        let c = &mut next.counters;
        match self {
            Self::CountAttempt => c.attempts += 1,
            Self::ResetAttempts => c.attempts = 0,
            Self::CountGateRound => c.gate_rounds += 1,
            Self::ResetGateRounds => c.gate_rounds = 0,
            Self::StartReviewRound => c.review_round += 1,
            Self::ResetReviewRounds => c.review_round = 0,
            Self::RaiseReviewCap => c.review_cap_extensions += 1,
            Self::SetStep(step) => c.step = step,
            Self::SetHumanRound => c.human_round = true,
            Self::ClearHumanRound => c.human_round = false,
            Self::ForcePlanApproval => c.plan_approval_forced = true,
            Self::ClearForcedPlanApproval => c.plan_approval_forced = false,
            Self::Escalate(cause) => {
                let resume = cause.resume_state(from, c.step);
                c.escalation = Some(Escalation { cause, resume });
            }
            Self::ClearEscalation => c.escalation = None,
            Self::RecordResume => c.resume = Some(from),
            Self::ClearResume => c.resume = None,
            Self::Pause => next.paused = true,
            Self::SetKindPlan => next.kind = WorkItemKind::Plan,
            _ => {}
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetStep(step) => write!(f, "set_step({})", step.state()),
            Self::Escalate(cause) => write!(f, "escalate({cause})"),
            Self::Assign(reason) => write!(f, "assign({reason})"),
            other => f.write_str(other.as_str()),
        }
    }
}

/// Where a row leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// A fixed state.
    Fixed(JobState),
    /// The recorded state: the escalation's resume state in `escalated`, otherwise the stage
    /// recorded by `stage_needs_input`.
    Resume,
    /// The step that produced the change: `implementing` or `addressing`.
    CurrentStep,
}

/// One row of the table: (state, event, guard) → (target, actions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The state the row leaves.
    pub from: JobState,
    /// The event the row takes.
    pub event: Event,
    /// The guard that must hold.
    pub guard: Guard,
    /// Where the row leads.
    pub target: Target,
    /// The row's actions, in order.
    pub actions: Vec<Action>,
}

impl Row {
    /// The states the row may lead to, with its dynamic targets expanded: `CurrentStep` to
    /// `implementing` and `addressing`; `Resume` to the stages from `awaiting_input`, and from
    /// `escalated` to the stages and every cause's [`EscalationCause::resume_candidates`].
    pub fn targets(&self) -> Vec<JobState> {
        match self.target {
            Target::Fixed(to) => vec![to],
            Target::CurrentStep => vec![JobState::Implementing, JobState::Addressing],
            Target::Resume if self.from == JobState::AwaitingInput => JobState::STAGES.to_vec(),
            Target::Resume => {
                let mut all = JobState::STAGES.to_vec();
                for cause in EscalationCause::ALL {
                    for &state in cause.resume_candidates() {
                        if !all.contains(&state) {
                            all.push(state);
                        }
                    }
                }
                all
            }
        }
    }
}

/// The result of a transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The index of the matched row in [`table`].
    pub row: usize,
    /// The work item after the transition, with the counter actions applied.
    pub item: WorkItem,
    /// The matched row's actions, for the plane to carry out.
    pub actions: &'static [Action],
}

/// Why a transition was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionError {
    /// No row of the table has this (state, event) pair.
    NotInTable {
        /// The work item's state.
        state: JobState,
        /// The refused event.
        event: Event,
    },
    /// Rows exist for the pair, but none of their guards holds.
    GuardRefused {
        /// The work item's state.
        state: JobState,
        /// The refused event.
        event: Event,
    },
    /// The row resumes a recorded state, and the work item has none.
    NoResumeState {
        /// The work item's state.
        state: JobState,
        /// The refused event.
        event: Event,
    },
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInTable { state, event } => {
                write!(f, "no row takes event {event} in state {state}")
            }
            Self::GuardRefused { state, event } => {
                write!(f, "no guard holds for event {event} in state {state}")
            }
            Self::NoResumeState { state, event } => {
                write!(f, "event {event} in state {state} has no state to resume")
            }
        }
    }
}

impl std::error::Error for TransitionError {}

/// The whole table, built once.
pub fn table() -> &'static [Row] {
    &TABLE
}

/// The rows, with their indices in [`table`], that take `event` in `state`; an error when there
/// are none.
pub fn rows_for(
    state: JobState,
    event: Event,
) -> Result<Vec<(usize, &'static Row)>, TransitionError> {
    let rows: Vec<_> = table()
        .iter()
        .enumerate()
        .filter(|(_, row)| row.from == state && row.event == event)
        .collect();
    if rows.is_empty() {
        Err(TransitionError::NotInTable { state, event })
    } else {
        Ok(rows)
    }
}

/// Moves `item` by `event`: takes the first row of the pair whose guard holds, resolves its target
/// and applies its counter actions to a copy of the item. `item` itself is never changed.
pub fn transition(
    item: &WorkItem,
    event: Event,
    facts: &Facts,
) -> Result<Transition, TransitionError> {
    let state = item.state;
    let (row, matched) = rows_for(state, event)?
        .into_iter()
        .find(|(_, row)| row.guard.holds(item, facts))
        .ok_or(TransitionError::GuardRefused { state, event })?;
    let to = match matched.target {
        Target::Fixed(to) => to,
        Target::CurrentStep => item.counters.step.state(),
        Target::Resume if state == JobState::Escalated => item
            .counters
            .escalation
            .map(|e| e.resume)
            .ok_or(TransitionError::NoResumeState { state, event })?,
        Target::Resume => item
            .counters
            .resume
            .ok_or(TransitionError::NoResumeState { state, event })?,
    };
    let mut next = *item;
    next.state = to;
    for action in &matched.actions {
        action.apply(state, &mut next);
    }
    Ok(Transition {
        row,
        item: next,
        actions: &matched.actions,
    })
}

static TABLE: LazyLock<Vec<Row>> = LazyLock::new(build);

/// The actions of every escalation: record it, assign the approvers and post the commands.
fn escalate(cause: EscalationCause) -> [Action; 3] {
    [
        Action::Escalate(cause),
        Action::Assign(AssignReason::Escalation),
        Action::PostEscalationComment,
    ]
}

fn build() -> Vec<Row> {
    use Action as A;
    use Event as E;
    use Guard as G;
    use JobState as S;
    use Target::{CurrentStep, Fixed, Resume};

    let mut rows = Vec::new();
    let mut row = |from, event, guard, target, actions: &[Action]| {
        rows.push(Row {
            from,
            event,
            guard,
            target,
            actions: actions.to_vec(),
        });
    };
    let new_implement = [
        A::SetStep(Step::Implement),
        A::ResetAttempts,
        A::ResetGateRounds,
    ];
    let new_address = [
        A::SetStep(Step::Address),
        A::ResetAttempts,
        A::ResetGateRounds,
    ];
    let hand_over = [A::ClosePrKeepBranch, A::ReleaseIssue];
    // A plan's implement step starts a new change, so it ends any human-requested round.
    let plan_implement = [&[A::ClearHumanRound][..], &new_implement].concat();

    // §6 "Failure, retry, cap and escalation": the attempt outcomes of every stage, and "any
    // stage | stage_needs_input".
    for &stage in S::STAGES {
        row(
            stage,
            E::AttemptFailed,
            G::AttemptsLeft,
            Fixed(stage),
            &[A::CountAttempt],
        );
        let exhausted = escalate(EscalationCause::AttemptsExhausted);
        let exhausted = [&[A::CountAttempt][..], &exhausted].concat();
        row(
            stage,
            E::AttemptFailed,
            G::AttemptsExhausted,
            Fixed(S::Escalated),
            &exhausted,
        );
        // "`throttled` is not an attempt: the job pauses until the harness's `resets_at`."
        row(
            stage,
            E::AttemptThrottled,
            G::Always,
            Fixed(stage),
            &[A::Pause],
        );
        // "`model_unavailable` escalates at once, without a retry."
        let unavailable = escalate(EscalationCause::ModelUnavailable);
        row(
            stage,
            E::ModelUnavailable,
            G::Always,
            Fixed(S::Escalated),
            &unavailable,
        );
        // `cancelled` is kept distinct: it ends the work item only when the work item was
        // cancelled.
        row(
            stage,
            E::AttemptCancelled,
            G::JobCancelled,
            Fixed(S::Cancelled),
            &hand_over,
        );
        row(
            stage,
            E::AttemptCancelled,
            G::JobNotCancelled,
            Fixed(stage),
            &[],
        );
        // `cancel` ends the work item whether or not an attempt is in flight.
        let cancel = [&[A::CancelAttempt][..], &hand_over].concat();
        row(stage, E::Cancel, G::Always, Fixed(S::Cancelled), &cancel);
        let needs_input = [A::RecordResume, A::Assign(AssignReason::NeedsInput)];
        row(
            stage,
            E::StageNeedsInput,
            G::Always,
            Fixed(S::AwaitingInput),
            &needs_input,
        );
    }
    // "A step whose input is unusable (exit 2 semantics) is not retried. [...] the job escalates."
    for &step in S::STEPS {
        let unusable = escalate(EscalationCause::InputUnusable);
        row(
            step,
            E::InputUnusable,
            G::Always,
            Fixed(S::Escalated),
            &unusable,
        );
        let cancel = [&[A::CancelAttempt][..], &hand_over].concat();
        row(step, E::Cancel, G::Always, Fixed(S::Cancelled), &cancel);
    }
    // `cancel` in the deterministic waits; there is no step to stop.
    for wait in [S::Queued, S::AwaitingChildren, S::Merging] {
        row(wait, E::Cancel, G::Always, Fixed(S::Cancelled), &hand_over);
    }

    // Queue and preparation: "`queued` → `preparing` → first stage".
    row(
        S::Queued,
        E::Dispatch,
        G::Dispatchable,
        Fixed(S::Preparing),
        &[],
    );
    row(
        S::Preparing,
        E::Prepared,
        G::Always,
        Fixed(S::Analysing),
        &[A::ResetAttempts],
    );

    // Analysis.
    let publish_next = [A::PublishArtefact, A::ResetAttempts];
    row(
        S::Analysing,
        E::StageComplete,
        G::AnalysisSplit,
        Fixed(S::Reclassifying),
        &[A::PublishArtefact],
    );
    row(
        S::Analysing,
        E::StageComplete,
        G::AnalysisNoSplit,
        Fixed(S::Planning),
        &publish_next,
    );
    row(
        S::Analysing,
        E::StageComplete,
        G::KindDesign,
        Fixed(S::Designing),
        &publish_next,
    );
    row(
        S::Analysing,
        E::StageComplete,
        G::KindPlan,
        Fixed(S::Decomposing),
        &publish_next,
    );
    row(
        S::AwaitingInput,
        E::Answered,
        G::TrustedAnswer,
        Resume,
        &[A::AddAnswerInput, A::ReleaseIssue, A::ClearResume],
    );
    row(
        S::AwaitingInput,
        E::Cancel,
        G::Always,
        Fixed(S::Cancelled),
        &hand_over,
    );

    // Re-classification (#146): set the type, change the kind, comment, dispatch decompose.
    row(
        S::Reclassifying,
        E::Reclassified,
        G::Always,
        Fixed(S::Decomposing),
        &[
            A::SetIssueTypePlan,
            A::SetKindPlan,
            A::CommentReclassification,
            A::ResetAttempts,
        ],
    );

    // Design, and the commands "at an approval": `approve`, `changes`, `reject`.
    row(
        S::Designing,
        E::StageComplete,
        G::Always,
        Fixed(S::AwaitingDesignApproval),
        &[A::PublishArtefact, A::Assign(AssignReason::Design)],
    );
    let approved_next = [A::RecordApproval, A::ReleaseIssue, A::ResetAttempts];
    let changes = [A::AddCommentInput, A::ReleaseIssue, A::ResetAttempts];
    let design = S::AwaitingDesignApproval;
    row(
        design,
        E::Approved,
        G::ArtefactApproved,
        Fixed(S::Decomposing),
        &approved_next,
    );
    row(
        design,
        E::ChangesRequested,
        G::Always,
        Fixed(S::Designing),
        &changes,
    );
    row(
        design,
        E::Reject,
        G::Always,
        Fixed(S::Rejected),
        &[A::ReleaseIssue],
    );
    row(
        design,
        E::Cancel,
        G::Always,
        Fixed(S::Cancelled),
        &hand_over,
    );

    // Decompose: "A decomposition always goes to a human."
    let decomposition = S::AwaitingDecompositionApproval;
    row(
        S::Decomposing,
        E::StageComplete,
        G::Always,
        Fixed(decomposition),
        &[A::PublishArtefact, A::Assign(AssignReason::Decomposition)],
    );
    row(
        decomposition,
        E::Approved,
        G::ArtefactApproved,
        Fixed(S::FilingChildren),
        &[A::RecordApproval, A::ReleaseIssue],
    );
    row(
        decomposition,
        E::ChangesRequested,
        G::Always,
        Fixed(S::Decomposing),
        &changes,
    );
    row(
        decomposition,
        E::Reject,
        G::Always,
        Fixed(S::Rejected),
        &[A::ReleaseIssue],
    );
    row(
        decomposition,
        E::Cancel,
        G::Always,
        Fixed(S::Cancelled),
        &hand_over,
    );
    // "`filing_children` refuses to file a child under a parent whose type is neither `Plan` nor
    // `Design`, and escalates instead"; "`awaiting_children`: done when every child is done".
    row(
        S::FilingChildren,
        E::ChildrenFiled,
        G::Always,
        Fixed(S::AwaitingChildren),
        &[],
    );
    let refused = escalate(EscalationCause::ParentTypeRefused);
    row(
        S::FilingChildren,
        E::ParentTypeRefused,
        G::Always,
        Fixed(S::Escalated),
        &refused,
    );
    row(
        S::AwaitingChildren,
        E::ChildrenDone,
        G::Always,
        Fixed(S::Done),
        &[A::ReleaseIssue, A::CloseIssue],
    );

    // Plan: "`planning` → `plan_floor` → `assessing` → `deciding` → `awaiting_plan_approval` or
    // `implementing`". The plan mode skips states: `human` goes from `planning` straight to
    // `awaiting_plan_approval` with the package, and `dangerously-auto` from `plan_floor` straight
    // to `deciding`, with no assessment.
    row(
        S::Planning,
        E::StageComplete,
        G::PlanFloorRuns,
        Fixed(S::PlanFloor),
        &[A::PublishArtefact],
    );
    row(
        S::Planning,
        E::StageComplete,
        G::PlanModeHuman,
        Fixed(S::AwaitingPlanApproval),
        &[
            A::PublishArtefact,
            A::PostTldr,
            A::PostApprovalPackage,
            A::Assign(AssignReason::PlanApproval),
        ],
    );
    row(
        S::PlanFloor,
        E::FloorRecorded,
        G::PlanAssessed,
        Fixed(S::Assessing),
        &[A::PostTldr, A::ResetAttempts],
    );
    row(
        S::PlanFloor,
        E::FloorRecorded,
        G::PlanFloorOnly,
        Fixed(S::Deciding),
        &[A::PostTldr, A::ResetAttempts],
    );
    row(
        S::Assessing,
        E::StageComplete,
        G::Always,
        Fixed(S::Deciding),
        &[A::PublishArtefact],
    );
    let auto = [&[A::PostAutoComment][..], &plan_implement].concat();
    row(
        S::Deciding,
        E::Decided,
        G::DecisionAuto,
        Fixed(S::Implementing),
        &auto,
    );
    row(
        S::Deciding,
        E::Decided,
        G::DecisionHuman,
        Fixed(S::AwaitingPlanApproval),
        &[
            A::PostApprovalPackage,
            A::Assign(AssignReason::PlanApproval),
        ],
    );
    let plan = S::AwaitingPlanApproval;
    let approve_plan = [
        &[
            A::RecordApproval,
            A::ClearForcedPlanApproval,
            A::ReleaseIssue,
        ][..],
        &plan_implement,
    ]
    .concat();
    row(
        plan,
        E::Approved,
        G::PlanApproved,
        Fixed(S::Implementing),
        &approve_plan,
    );
    row(
        plan,
        E::ChangesRequested,
        G::Always,
        Fixed(S::Planning),
        &changes,
    );
    row(
        plan,
        E::Reject,
        G::Always,
        Fixed(S::Rejected),
        &[A::ReleaseIssue],
    );
    row(plan, E::Cancel, G::Always, Fixed(S::Cancelled), &hand_over);

    // "`implementing` … `ready` | `veto` | before implement finishes"; read as before the first
    // push, since after it the PR exists and a veto is a rejection at PR approval.
    for from in [
        S::Implementing,
        S::Committing,
        S::Gating,
        S::SummarisingGates,
        S::Pushing,
    ] {
        row(
            from,
            E::Veto,
            G::NotYetPushed,
            Fixed(plan),
            &[A::CancelAttempt, A::Assign(AssignReason::PlanApproval)],
        );
    }

    // Implement, commit, gate and push: "`implementing` or `addressing` → `committing`".
    row(
        S::Implementing,
        E::StageComplete,
        G::Always,
        Fixed(S::Committing),
        &[],
    );
    row(
        S::Addressing,
        E::StageComplete,
        G::Always,
        Fixed(S::Committing),
        &[],
    );
    row(
        S::Committing,
        E::Committed,
        G::Always,
        Fixed(S::Gating),
        &[],
    );
    let footprint = [
        &[A::KeepDiffRecord][..],
        &escalate(EscalationCause::OutOfFootprint),
    ]
    .concat();
    row(
        S::Committing,
        E::OutOfFootprint,
        G::Always,
        Fixed(S::Escalated),
        &footprint,
    );
    row(
        S::Gating,
        E::GatesFailed,
        G::GateRoundsLeft,
        CurrentStep,
        &[A::CountGateRound, A::WriteGatesInput, A::ResetAttempts],
    );
    row(
        S::Gating,
        E::GatesFailed,
        G::GateRoundsLeftSummarised,
        Fixed(S::SummarisingGates),
        &[A::CountGateRound, A::ResetAttempts],
    );
    let gate_cap = [
        &[A::CountGateRound][..],
        &escalate(EscalationCause::GateCap),
    ]
    .concat();
    row(
        S::Gating,
        E::GatesFailed,
        G::GateRoundsExhausted,
        Fixed(S::Escalated),
        &gate_cap,
    );
    row(S::Gating, E::GatesPassed, G::Always, Fixed(S::Pushing), &[]);
    // "`summarising_gates` → `implementing`", back to the step that produced the change.
    row(
        S::SummarisingGates,
        E::StageComplete,
        G::Always,
        CurrentStep,
        &[A::WriteGatesInput, A::ResetAttempts],
    );
    row(
        S::Pushing,
        E::Pushed,
        G::NotYetPushed,
        Fixed(S::Reviewing),
        &[A::OpenDraftPr, A::StartReviewRound, A::ResetAttempts],
    );
    // A later push starts review round n + 1, or returns a human-requested round to `ready`.
    row(
        S::Pushing,
        E::Pushed,
        G::AgentRoundPush,
        Fixed(S::Reviewing),
        &[A::StartReviewRound, A::ResetAttempts],
    );
    row(
        S::Pushing,
        E::Pushed,
        G::HumanRoundPush,
        Fixed(S::Ready),
        &[A::ReRequestReview, A::ClearHumanRound],
    );
    // "`pushing` (behind, with conflict) → `implementing` (conflict mode) → `committing`".
    let conflict = [&[A::PrepareMerge][..], &new_implement].concat();
    row(
        S::Pushing,
        E::PushConflict,
        G::Always,
        Fixed(S::Implementing),
        &conflict,
    );

    // Review: "Only `blocker` and `major` findings continue the loop." Under landing `human` a
    // passed review goes straight to `ready`: no landing floor, stage or decision runs, and the
    // ready-for-review comment that `mark_pr_ready` posts is the change's package record.
    let review = S::Reviewing;
    let changes_required = E::VerdictChangesRequired;
    let ready = [
        A::PublishArtefact,
        A::MarkPrReady,
        A::Assign(AssignReason::Review),
    ];
    row(
        review,
        E::VerdictPass,
        G::LandingFloorRuns,
        Fixed(S::LandingFloor),
        &[A::PublishArtefact],
    );
    row(
        review,
        E::VerdictPass,
        G::LandingModeHuman,
        Fixed(S::Ready),
        &ready,
    );
    let address = [&[A::PublishArtefact][..], &new_address].concat();
    row(
        review,
        changes_required,
        G::ReviewRoundsLeft,
        Fixed(S::Addressing),
        &address,
    );
    let cap = [
        &[A::PublishArtefact][..],
        &escalate(EscalationCause::ReviewCap),
    ]
    .concat();
    row(
        review,
        changes_required,
        G::ReviewCapReached,
        Fixed(S::Escalated),
        &cap,
    );
    row(
        review,
        changes_required,
        G::NoBlockingFindings,
        Fixed(S::LandingFloor),
        &[A::PublishArtefact],
    );
    row(
        review,
        changes_required,
        G::NoBlockingFindingsLandingHuman,
        Fixed(S::Ready),
        &ready,
    );

    // Landing: "`landing_floor` → `landing_judging` → `landing_deciding` → `ready`". Landing
    // `human` never enters these states, and `dangerously-auto` goes from `landing_floor` straight
    // to `landing_deciding`, with no landing stage.
    row(
        S::LandingFloor,
        E::FloorRecorded,
        G::LandingAssessed,
        Fixed(S::LandingJudging),
        &[A::ResetAttempts],
    );
    row(
        S::LandingFloor,
        E::FloorRecorded,
        G::LandingFloorOnly,
        Fixed(S::LandingDeciding),
        &[],
    );
    row(
        S::LandingJudging,
        E::StageComplete,
        G::Always,
        Fixed(S::LandingDeciding),
        &[A::PublishArtefact],
    );
    row(
        S::LandingDeciding,
        E::Decided,
        G::Always,
        Fixed(S::Ready),
        &[A::MarkPrReady, A::Assign(AssignReason::Review)],
    );

    // Ready, merge and release.
    let human_round = [&[A::SetHumanRound][..], &new_address].concat();
    row(
        S::Ready,
        E::ReviewChangesRequested,
        G::Always,
        Fixed(S::Addressing),
        &human_round,
    );
    row(
        S::Ready,
        E::PrApproved,
        G::MergeReady,
        Fixed(S::Merging),
        &[A::WriteMergeReadyRecord],
    );
    row(
        S::Ready,
        E::Cancel,
        G::Always,
        Fixed(S::Cancelled),
        &hand_over,
    );
    row(
        S::Merging,
        E::Merged,
        G::MergedHeadMatches,
        Fixed(S::Releasing),
        &[],
    );
    // A PR merged at another head than the recorded one: the merge cannot be undone, so a
    // person checks it and `continue` resumes `releasing`.
    let mismatch = escalate(EscalationCause::MergedHeadMismatch);
    row(
        S::Merging,
        E::Merged,
        G::MergedHeadDiffers,
        Fixed(S::Escalated),
        &mismatch,
    );
    row(S::Merging, E::HeadMoved, G::Always, Fixed(S::Ready), &[]);
    let merge_refused = escalate(EscalationCause::MergeRefused);
    row(
        S::Merging,
        E::MergeRefused,
        G::Always,
        Fixed(S::Escalated),
        &merge_refused,
    );
    row(
        S::Releasing,
        E::Released,
        G::NoExternalSteps,
        Fixed(S::Done),
        &[A::ReleaseIssue, A::CloseIssue],
    );
    row(
        S::Releasing,
        E::Released,
        G::ExternalSteps,
        Fixed(S::AwaitingExternalSteps),
        &[
            A::ReleaseIssue,
            A::PostExternalStepsComment,
            A::Assign(AssignReason::ExternalSteps),
        ],
    );
    let external = S::AwaitingExternalSteps;
    row(
        external,
        E::ExternalStepsDone,
        G::Always,
        Fixed(S::Done),
        &[A::ReleaseIssue, A::CloseIssue],
    );
    row(
        external,
        E::Cancel,
        G::Always,
        Fixed(S::Cancelled),
        &hand_over,
    );

    // The commands "in `escalated`" (§6), decision 6, N2 and N3.
    let esc = S::Escalated;
    let leave = [A::ClearEscalation, A::ReleaseIssue];
    let fresh = [A::ResetAttempts, A::ResetGateRounds];
    let steer = [&[A::ResetReviewRounds, A::AddSteerInput][..], &leave].concat();
    row(
        esc,
        E::Steer,
        G::EscalatedByReviewCap,
        Fixed(S::Addressing),
        &[&steer[..], &new_address].concat(),
    );
    row(
        esc,
        E::Steer,
        G::EscalatedOtherwise,
        Resume,
        &[&steer[..], &fresh].concat(),
    );
    let raise = [&[A::RaiseReviewCap][..], &leave, &new_address].concat();
    row(
        esc,
        E::Continue,
        G::EscalatedByReviewCap,
        Fixed(S::Addressing),
        &raise,
    );
    row(
        esc,
        E::Continue,
        G::EscalatedOtherwise,
        Resume,
        &[&leave[..], &fresh].concat(),
    );
    // `accept` lands the change as it stands: through the landing floor, or under landing `human`
    // straight to `ready`.
    let accept = [&[A::RecordDocumentedLimits][..], &leave].concat();
    row(
        esc,
        E::Accept,
        G::ReviewCapAcceptedFloor,
        Fixed(S::LandingFloor),
        &accept,
    );
    row(
        esc,
        E::Accept,
        G::ReviewCapAcceptedHuman,
        Fixed(S::Ready),
        &[
            &accept[..],
            &[A::MarkPrReady, A::Assign(AssignReason::Review)],
        ]
        .concat(),
    );
    let replan = [
        &[
            A::ResetReviewRounds,
            A::ClearHumanRound,
            A::ForcePlanApproval,
            A::PrToDraft,
            A::AddFindingsInput,
        ][..],
        &leave,
        &[A::ResetAttempts],
    ]
    .concat();
    // Only implementation work items plan, so `replan` is refused for the other kinds. It is
    // refused too once the PR has merged at another head: the merge cannot be undone.
    row(esc, E::Replan, G::Replannable, Fixed(S::Planning), &replan);
    row(
        esc,
        E::Cancel,
        G::Always,
        Fixed(S::Cancelled),
        &[&[A::ClearEscalation][..], &hand_over].concat(),
    );

    rows
}

#[cfg(test)]
mod tests {
    use super::{Action, Guard, rows_for, table};
    use crate::job::{
        Counters, Escalation, EscalationCause, Event, Facts, JobState, Step, WorkItem, WorkItemKind,
    };
    use crate::records::Mode;

    /// A small deterministic generator, so the overlap check samples the same inputs every run.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn flag(&mut self) -> bool {
            self.next() & 1 == 1
        }

        fn below(&mut self, n: u64) -> u32 {
            u32::try_from(self.next() % n).unwrap()
        }
    }

    fn mode(rng: &mut XorShift) -> Mode {
        Mode::ALL[rng.below(Mode::ALL.len() as u64) as usize]
    }

    fn sample(rng: &mut XorShift) -> (WorkItem, Facts) {
        let causes = EscalationCause::ALL;
        let escalation = rng.below(causes.len() as u64 + 1) as usize;
        let item = WorkItem {
            kind: WorkItemKind::ALL[rng.below(3) as usize],
            state: JobState::Queued,
            paused: rng.flag(),
            counters: Counters {
                attempts: rng.below(4),
                gate_rounds: rng.below(4),
                review_round: rng.below(6),
                review_cap_extensions: rng.below(2),
                step: if rng.flag() {
                    Step::Implement
                } else {
                    Step::Address
                },
                human_round: rng.flag(),
                plan_approval_forced: rng.flag(),
                escalation: causes.get(escalation).map(|&cause| Escalation {
                    cause,
                    resume: JobState::Analysing,
                }),
                resume: None,
            },
        };
        let facts = Facts {
            review_max_rounds: rng.below(4) + 1,
            plan_mode: mode(rng),
            landing_mode: mode(rng),
            dispatchable: rng.flag(),
            split_proposed: rng.flag(),
            approval_matches: rng.flag(),
            base_current: rng.flag(),
            decision_auto: rng.flag(),
            gates_summary_agent: rng.flag(),
            pushed_before: rng.flag(),
            blocking_findings_open: rng.flag(),
            trusted_answer: rng.flag(),
            merge_ready: rng.flag(),
            merged_head_matches: rng.flag(),
            external_steps: rng.flag(),
            item_cancelled: rng.flag(),
        };
        (item, facts)
    }

    #[test]
    fn guards_of_one_pair_never_overlap() {
        let rows = table();
        let mut pairs: Vec<Vec<Guard>> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let same = |other: &&super::Row| other.from == row.from && other.event == row.event;
            if rows[..i].iter().any(|r| same(&r)) {
                continue;
            }
            let guards: Vec<_> = rows.iter().filter(same).map(|r| r.guard).collect();
            if guards.len() > 1 {
                pairs.push(guards);
            }
        }
        assert!(!pairs.is_empty());
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        for _ in 0..20_000 {
            let (item, facts) = sample(&mut rng);
            for guards in &pairs {
                let holding = guards.iter().filter(|g| g.holds(&item, &facts)).count();
                assert!(holding <= 1, "{guards:?} overlap for {item:?} {facts:?}");
            }
        }
    }

    /// When, apart from the modes, one guard of a split pair must hold.
    type Condition = fn(&WorkItem, &Facts) -> bool;

    /// A (state, event) pair the modes split, with its guards and its [`Condition`].
    type Split = (JobState, Event, Vec<Guard>, Condition);

    /// The (state, event) pairs the modes split, with the guards of each and the condition, apart
    /// from the modes, under which one of them must hold.
    fn mode_splits() -> Vec<Split> {
        let always: Condition = |_, _| true;
        let plan_floor: Condition = |_, f| f.plan_mode != Mode::Human;
        let landing_floor: Condition = |_, f| f.landing_mode != Mode::Human;
        let no_blocking: Condition = |_, f| !f.blocking_findings_open;
        let by_review_cap: Condition = |item, _| {
            item.counters
                .escalation
                .is_some_and(|e| e.cause == EscalationCause::ReviewCap)
        };
        let pairs = [
            (JobState::Planning, Event::StageComplete, always),
            // Under `human` the plan never reaches the floor, so neither guard holds there.
            (JobState::PlanFloor, Event::FloorRecorded, plan_floor),
            (JobState::Reviewing, Event::VerdictPass, always),
            (
                JobState::Reviewing,
                Event::VerdictChangesRequired,
                no_blocking,
            ),
            (JobState::Escalated, Event::Accept, by_review_cap),
            (JobState::LandingFloor, Event::FloorRecorded, landing_floor),
        ];
        pairs
            .into_iter()
            .map(|(from, event, condition)| {
                let guards = rows_for(from, event)
                    .expect("a pair of the table")
                    .into_iter()
                    .map(|(_, row)| row.guard)
                    .filter(|guard| {
                        // On `verdict_changes_required`, the findings guards that do not look at
                        // the mode.
                        !matches!(guard, Guard::ReviewRoundsLeft | Guard::ReviewCapReached)
                    })
                    .collect();
                (from, event, guards, condition)
            })
            .collect()
    }

    #[test]
    fn mode_guard_pairs_are_exhaustive() {
        let splits = mode_splits();
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        for plan_mode in Mode::ALL {
            for landing_mode in Mode::ALL {
                for _ in 0..2000 {
                    let (item, mut facts) = sample(&mut rng);
                    facts.plan_mode = plan_mode;
                    facts.landing_mode = landing_mode;
                    for (from, event, guards, condition) in &splits {
                        let holding: Vec<_> =
                            guards.iter().filter(|g| g.holds(&item, &facts)).collect();
                        let expected = usize::from(condition(&item, &facts));
                        assert_eq!(
                            holding.len(),
                            expected,
                            "{from} {event} {plan_mode:?}/{landing_mode:?}: {holding:?} for \
                             {item:?} {facts:?}"
                        );
                    }
                    // At the review cap, `steer` and `continue` hold whatever the modes are.
                    let by_review_cap = item
                        .counters
                        .escalation
                        .is_some_and(|e| e.cause == EscalationCause::ReviewCap);
                    for event in [Event::Steer, Event::Continue] {
                        let rows = rows_for(JobState::Escalated, event).expect("a pair");
                        let cap_rows = rows
                            .iter()
                            .filter(|(_, row)| row.guard == Guard::EscalatedByReviewCap);
                        for (_, row) in cap_rows {
                            assert_eq!(row.guard.holds(&item, &facts), by_review_cap, "{event}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rows_are_unique() {
        let rows = table();
        for (i, row) in rows.iter().enumerate() {
            let key = (row.from, row.event, row.guard);
            assert!(
                rows[i + 1..]
                    .iter()
                    .all(|r| (r.from, r.event, r.guard) != key),
                "duplicate row {key:?}"
            );
        }
    }

    #[test]
    fn entering_a_stage_resets_attempts() {
        for row in table() {
            if row.from == JobState::AwaitingInput {
                // Resumes the same stage: the answer is not an attempt, and the count stands.
                continue;
            }
            for to in row.targets() {
                if to.is_stage() && to != row.from {
                    assert!(row.actions.contains(&Action::ResetAttempts), "{row:?}");
                }
            }
        }
    }

    #[test]
    fn entering_a_step_from_outside_the_gate_loop_resets_gate_rounds() {
        let gate_loop = [
            JobState::Gating,
            JobState::SummarisingGates,
            JobState::AwaitingInput,
        ];
        for row in table() {
            if gate_loop.contains(&row.from) {
                continue;
            }
            for to in row.targets() {
                if matches!(to, JobState::Implementing | JobState::Addressing) && to != row.from {
                    assert!(row.actions.contains(&Action::ResetGateRounds), "{row:?}");
                }
            }
        }
    }

    #[test]
    fn action_names_are_snake_case() {
        let mut names: Vec<_> = table()
            .iter()
            .flat_map(|row| row.actions.iter().map(|a| a.to_string()))
            .collect();
        names.sort();
        names.dedup();
        for name in &names {
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || "_()".contains(c)),
                "{name}"
            );
        }
    }
}
