//! The pipeline table of §6 as rows of data, its named guards and actions, and the lookup.
//!
//! Each row is keyed by the finished job's kind, whether an attempt of it was running, an event
//! and a guard. Its [`Target`] and actions say what the planner plans next; the base rows were
//! written in [`JobState`] and are re-keyed here, keeping their guards and actions.

use super::counters::{Facts, GATE_ROUND_CAP, JobCounters, WorkItem};
use crate::job::kind::{Kind, Step};
use crate::job::specified;
use crate::job::v1;
use crate::job::v1::{AssignReason, EscalationCause, InteractionKind, JobKind, WorkItemKind};
use mintswarm_domain::names::named_enum;
use mintswarm_domain::queue::Retries;
use mintswarm_domain::records::Mode;
use std::fmt;
use std::sync::LazyLock;

#[cfg(doc)]
use crate::job::v1::JobState;

named_enum! {
    /// A named guard of a row; [`Guard::holds`] evaluates it on a [`GuardInput`].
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
        /// The failure that just ended is not the last the job's `Retries` allow.
        AttemptsLeft => "attempts_left",
        /// The failure that just ended is the last the job's `Retries` allow.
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
        /// A finding at or above `pipeline.clear` is open, and the round is below the review cap.
        ReviewRoundsLeft => "review_rounds_left",
        /// A finding at or above `pipeline.clear` is open, and the round is at the review cap.
        ReviewCapReached => "review_cap_reached",
        /// No finding at or above `pipeline.clear` is open, and the landing mode runs the landing
        /// floor.
        NoBlockingFindings => "no_blocking_findings",
        /// No finding at or above `pipeline.clear` is open, and the landing mode is `human`.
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

/// What a guard reads: the work item, the finished job's counters and retry settings, the open
/// escalation's cause and the caller's facts.
#[derive(Clone, Copy, Debug)]
pub struct GuardInput<'a> {
    /// The work item.
    pub item: &'a WorkItem,
    /// The finished job's counters, before the row's writes.
    pub job: JobCounters,
    /// The finished job's resolved retry settings.
    pub retries: Retries,
    /// The cause of the escalation being answered, when the finished job is one.
    pub escalation: Option<EscalationCause>,
    /// The facts the caller evaluated.
    pub facts: &'a Facts,
}

impl Guard {
    /// Whether the guard holds for `input`.
    pub fn holds(self, input: &GuardInput<'_>) -> bool {
        let item = input.item;
        let facts = input.facts;
        let c = &item.counters;
        let job = input.job;
        let implementation = item.kind == WorkItemKind::Implementation;
        let gates_left = job.gate_rounds + 1 < GATE_ROUND_CAP;
        let attempts_left = !input.retries.exhausted(job.attempts.saturating_add(1));
        let below_cap = c.review_round < c.review_cap(facts.review_caps.code);
        let auto = facts.decision_auto && !c.plan_approval_forced;
        let by_review_cap = input.escalation.map(|e| e == EscalationCause::ReviewCap);
        let merged_already = input.escalation == Some(EscalationCause::MergedHeadMismatch);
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
            Self::AttemptsLeft => attempts_left,
            Self::AttemptsExhausted => !attempts_left,
            Self::JobCancelled => facts.item_cancelled,
            Self::JobNotCancelled => !facts.item_cancelled,
            Self::NotYetPushed => !facts.pushed_before,
            Self::AgentRoundPush => facts.pushed_before && !c.human_round,
            Self::HumanRoundPush => facts.pushed_before && c.human_round,
            Self::GateRoundsLeft => gates_left && !facts.gates_summary_agent,
            Self::GateRoundsLeftSummarised => gates_left && facts.gates_summary_agent,
            Self::GateRoundsExhausted => !gates_left,
            Self::ReviewRoundsLeft => facts.findings_open_at_clear() && below_cap,
            Self::ReviewCapReached => facts.findings_open_at_clear() && !below_cap,
            Self::NoBlockingFindings => !facts.findings_open_at_clear() && !landing_human,
            Self::NoBlockingFindingsLandingHuman => {
                !facts.findings_open_at_clear() && landing_human
            }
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

/// What a row does besides planning its target. [`Action::class`] says how the planner carries it
/// out: as a counter or item write, a structural part of the plan, or an `effect` job.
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
    /// Plans the escalation with its cause and the kind to resume.
    Escalate(EscalationCause),
    /// Clears the escalation on a maintainer command: completing the escalation job clears it.
    ClearEscalation,
    /// Records the asking stage's kind, which the `answer` interaction resumes when the asking job
    /// no longer remains.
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

    /// How the planner carries the action out.
    pub const fn class(self) -> ActionClass {
        match self {
            Self::CountAttempt
            | Self::ResetAttempts
            | Self::CountGateRound
            | Self::ResetGateRounds => ActionClass::JobCounter,
            Self::StartReviewRound
            | Self::ResetReviewRounds
            | Self::RaiseReviewCap
            | Self::SetStep(_)
            | Self::SetHumanRound
            | Self::ClearHumanRound
            | Self::ForcePlanApproval
            | Self::ClearForcedPlanApproval => ActionClass::ItemCounter,
            Self::Pause | Self::SetKindPlan => ActionClass::ItemWrite,
            Self::Escalate(_) | Self::ClearEscalation | Self::RecordResume | Self::ClearResume => {
                ActionClass::Structural
            }
            Self::PublishArtefact
            | Self::Assign(_)
            | Self::ReleaseIssue
            | Self::RecordApproval
            | Self::AddCommentInput
            | Self::AddAnswerInput
            | Self::AddSteerInput
            | Self::AddFindingsInput
            | Self::WriteGatesInput
            | Self::SetIssueTypePlan
            | Self::CommentReclassification
            | Self::PostTldr
            | Self::PostAutoComment
            | Self::PostApprovalPackage
            | Self::CancelAttempt
            | Self::KeepDiffRecord
            | Self::OpenDraftPr
            | Self::PrepareMerge
            | Self::PostEscalationComment
            | Self::MarkPrReady
            | Self::ReRequestReview
            | Self::WriteMergeReadyRecord
            | Self::PostExternalStepsComment
            | Self::CloseIssue
            | Self::RecordDocumentedLimits
            | Self::PrToDraft
            | Self::ClosePrKeepBranch => ActionClass::Effect,
        }
    }
}

/// How the planner carries an [`Action`] out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionClass {
    /// A write to a job's counters: the kept, resumed or newly planned job's.
    JobCounter,
    /// A write to the work item's counters.
    ItemCounter,
    /// A write to the work item itself: its `paused` flag or its kind.
    ItemWrite,
    /// Part of the plan's shape: the escalation interaction, or the recorded resume kind.
    Structural,
    /// An idempotent action with I/O, planned as one `effect` plane job and run outside the
    /// transaction, with the action's record as the commit point.
    Effect,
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

named_enum! {
    /// A lifecycle target: a row that ends or restarts the work item's work, which the lifecycle
    /// work carries out. The planner only names it.
    pub enum Lifecycle {
        /// The work item is cancelled; after a hand-over the branch is kept.
        Cancel => "cancel",
        /// The work item is rejected at an approval and starts again from the named stage.
        Restart => "restart",
    }
}

/// What a row plans.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// A new job of this kind, with a `pipeline` edge into the item's `release`.
    Job(JobKind),
    /// A new interaction job of this kind, with a `pipeline` edge into the item's `release`
    /// unless it is planned as the release job completes; `answer` and `escalation` also block
    /// the job they suspend.
    Interaction(InteractionKind),
    /// A new job of the step that produced the change: `implement` or `address`.
    CurrentStep,
    /// No new job: the waiting job of the row's own kind is taken and runs.
    Start,
    /// No new job: the finished job stays, for another attempt or a decision outside the table.
    Retry,
    /// The job the completed interaction blocked is re-opened; when none remains, a new job of
    /// the fallback kind is planned.
    Resume,
    /// No new job: the item's `release` is left to run, or to complete once unblocked.
    Release,
    /// No new job: the item's work is done.
    End,
    /// A lifecycle target, named only.
    Lifecycle(Lifecycle),
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Job(kind) => write!(f, "job({kind})"),
            Self::Interaction(kind) => write!(f, "interaction({kind})"),
            Self::CurrentStep => f.write_str("current_step"),
            Self::Start => f.write_str("start"),
            Self::Retry => f.write_str("retry"),
            Self::Resume => f.write_str("resume"),
            Self::Release => f.write_str("release"),
            Self::End => f.write_str("end"),
            Self::Lifecycle(target) => write!(f, "lifecycle({target})"),
        }
    }
}

/// One row of the table: (kind, running, event, guard) → (target, actions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The finished job's kind.
    pub from: Kind,
    /// Whether an attempt of the job was running: true for an outcome of a running stage or step,
    /// false for an event that finds the job waiting.
    pub running: bool,
    /// The event the row takes.
    pub event: v1::Event,
    /// The guard that must hold.
    pub guard: Guard,
    /// What the row plans.
    pub target: Target,
    /// The row's actions, in order.
    pub actions: Vec<Action>,
}

impl Row {
    /// Whether the row fires as the item's release job completes: the release step's `released`
    /// rows, a decomposed parent's `children_done` row and the rows of the `external_steps`
    /// interaction, which only follows release. The jobs such a row plans get no edge into
    /// `release`.
    pub fn post_release(&self) -> bool {
        let release = self.from == Kind::Job(JobKind::Release);
        let completes = if self.running {
            v1::Event::Released
        } else {
            v1::Event::ChildrenDone
        };
        (release && self.event == completes)
            || self.from == Kind::Interaction(InteractionKind::ExternalSteps)
    }

    /// Whether the finished job stays after the row: on [`Target::Start`] and [`Target::Retry`],
    /// and for the events that end an attempt rather than the job (the attempt outcomes,
    /// `input_unusable` and `stage_needs_input`), unless the row names a lifecycle target.
    pub fn keeps_finished(&self) -> bool {
        match self.target {
            Target::Start | Target::Retry => true,
            Target::Lifecycle(_) => false,
            _ => matches!(
                self.event,
                v1::Event::AttemptFailed
                    | v1::Event::AttemptThrottled
                    | v1::Event::ModelUnavailable
                    | v1::Event::AttemptCancelled
                    | v1::Event::InputUnusable
                    | v1::Event::StageNeedsInput
            ),
        }
    }

    /// The kinds the row may lead to, with its dynamic targets expanded: `CurrentStep` to
    /// `implement` and `address`; `Resume` to the stages from `answer`, and from `escalation` to
    /// the stages and every cause's [`EscalationCause::resume_candidates`]; `Start` and `Retry`
    /// to the row's own kind, and `Release` to `release`.
    pub fn targets(&self) -> Vec<Kind> {
        let stages = || JobKind::STAGES.iter().copied().map(Kind::Job);
        match self.target {
            Target::Job(kind) => vec![Kind::Job(kind)],
            Target::Interaction(kind) => vec![Kind::Interaction(kind)],
            Target::CurrentStep => vec![Kind::Job(JobKind::Implement), Kind::Job(JobKind::Address)],
            Target::Start | Target::Retry => vec![self.from],
            Target::Release => vec![Kind::Job(JobKind::Release)],
            Target::End | Target::Lifecycle(_) => Vec::new(),
            Target::Resume if self.from == Kind::Interaction(InteractionKind::Answer) => {
                stages().collect()
            }
            Target::Resume => {
                let mut all: Vec<Kind> = stages().collect();
                for cause in specified::<EscalationCause>() {
                    for kind in cause.resume_candidates() {
                        if !all.contains(&kind) {
                            all.push(kind);
                        }
                    }
                }
                all
            }
        }
    }
}

/// Why a plan was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// No row of the table has this (kind, running, event) key.
    NotInTable {
        /// The finished job's kind.
        from: Kind,
        /// Whether an attempt of it was running.
        running: bool,
        /// The refused event.
        event: v1::Event,
    },
    /// Rows exist for the key, but none of their guards holds.
    GuardRefused {
        /// The finished job's kind.
        from: Kind,
        /// Whether an attempt of it was running.
        running: bool,
        /// The refused event.
        event: v1::Event,
    },
    /// The row resumes a job, none remains, and there is no fallback kind to plan.
    NoResumeKind {
        /// The finished job's kind.
        from: Kind,
        /// The refused event.
        event: v1::Event,
    },
    /// The row escalates, and the escalation has no kind to resume.
    NoEscalationResume {
        /// The finished job's kind.
        from: Kind,
        /// The refused event.
        event: v1::Event,
    },
    /// A `Start` row carries an effect-class action, which it may not.
    EffectOnStart {
        /// The row's kind.
        from: Kind,
        /// The row's event.
        event: v1::Event,
    },
    /// A filed child names a dependency on itself or on a sibling that was not filed.
    BadChildDependency {
        /// The child's index among the filed children.
        child: usize,
        /// The sibling index it names.
        sibling: usize,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mode = |running: bool| if running { "running" } else { "waiting" };
        match self {
            Self::NotInTable {
                from,
                running,
                event,
            } => write!(
                f,
                "no row takes event {event} for a {} {from} job",
                mode(*running)
            ),
            Self::GuardRefused {
                from,
                running,
                event,
            } => write!(
                f,
                "no guard holds for event {event} for a {} {from} job",
                mode(*running)
            ),
            Self::NoResumeKind { from, event } => {
                write!(f, "event {event} for a {from} job has no job to resume")
            }
            Self::NoEscalationResume { from, event } => {
                write!(
                    f,
                    "event {event} for a {from} job escalates with no kind to resume"
                )
            }
            Self::EffectOnStart { from, event } => {
                write!(f, "the start row {from} {event} carries an effect action")
            }
            Self::BadChildDependency { child, sibling } => {
                write!(
                    f,
                    "filed child {child} depends on sibling {sibling}, which is not another filed child"
                )
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// The whole table, built once.
pub fn table() -> &'static [Row] {
    &TABLE
}

/// The rows, with their indices in [`table`], that take `event` for a job of kind `from`, running
/// or waiting; an error when there are none.
pub fn rows_for(
    from: Kind,
    running: bool,
    event: v1::Event,
) -> Result<Vec<(usize, &'static Row)>, PlanError> {
    let rows: Vec<_> = table()
        .iter()
        .enumerate()
        .filter(|(_, row)| row.from == from && row.running == running && row.event == event)
        .collect();
    if rows.is_empty() {
        Err(PlanError::NotInTable {
            from,
            running,
            event,
        })
    } else {
        Ok(rows)
    }
}

/// The row, with its index in [`table`], that takes `event` for a job of kind `from`, running or
/// waiting, whose guard holds for `input`: the first such row.
pub fn matched(
    from: Kind,
    running: bool,
    event: v1::Event,
    input: &GuardInput<'_>,
) -> Result<(usize, &'static Row), PlanError> {
    rows_for(from, running, event)?
        .into_iter()
        .find(|(_, row)| row.guard.holds(input))
        .ok_or(PlanError::GuardRefused {
            from,
            running,
            event,
        })
}

static TABLE: LazyLock<Vec<Row>> = LazyLock::new(build);

/// The actions of every escalation: plan it, assign the approvers and post the commands.
pub(super) fn escalate(cause: EscalationCause) -> [Action; 3] {
    [
        Action::Escalate(cause),
        Action::Assign(AssignReason::Escalation),
        Action::PostEscalationComment,
    ]
}

fn build() -> Vec<Row> {
    use Action as A;
    use Guard as G;
    use InteractionKind as I;
    use JobKind as J;
    use Target::{CurrentStep, End, Interaction, Release, Resume, Retry, Start};
    use v1::Event as E;

    let job = Kind::Job;
    let wait = Kind::Interaction;
    let cancelled = Target::Lifecycle(Lifecycle::Cancel);
    let rejected = Target::Lifecycle(Lifecycle::Restart);
    let escalated = Interaction(I::Escalation);
    let mut rows = Vec::new();
    let mut row = |from, running, event, guard, target, actions: &[Action]| {
        rows.push(Row {
            from,
            running,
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
    for &stage in J::STAGES {
        let from = job(stage);
        row(
            from,
            true,
            E::AttemptFailed,
            G::AttemptsLeft,
            Retry,
            &[A::CountAttempt],
        );
        let exhausted = escalate(EscalationCause::AttemptsExhausted);
        let exhausted = [&[A::CountAttempt][..], &exhausted].concat();
        row(
            from,
            true,
            E::AttemptFailed,
            G::AttemptsExhausted,
            escalated,
            &exhausted,
        );
        // "`throttled` is not an attempt: the job pauses until the harness's `resets_at`."
        row(
            from,
            true,
            E::AttemptThrottled,
            G::Always,
            Retry,
            &[A::Pause],
        );
        // "`model_unavailable` escalates at once, without a retry."
        let unavailable = escalate(EscalationCause::ModelUnavailable);
        row(
            from,
            true,
            E::ModelUnavailable,
            G::Always,
            escalated,
            &unavailable,
        );
        // `cancelled` is kept distinct: it ends the work item only when the work item was
        // cancelled.
        row(
            from,
            true,
            E::AttemptCancelled,
            G::JobCancelled,
            cancelled,
            &hand_over,
        );
        row(
            from,
            true,
            E::AttemptCancelled,
            G::JobNotCancelled,
            Retry,
            &[],
        );
        // `cancel` ends the work item whether or not an attempt is in flight.
        let cancel = [&[A::CancelAttempt][..], &hand_over].concat();
        row(from, true, E::Cancel, G::Always, cancelled, &cancel);
        let needs_input = [A::RecordResume, A::Assign(AssignReason::NeedsInput)];
        row(
            from,
            true,
            E::StageNeedsInput,
            G::Always,
            Interaction(I::Answer),
            &needs_input,
        );
    }
    // "A step whose input is unusable (exit 2 semantics) is not retried. [...] the job escalates."
    for &step in J::STEPS {
        let from = job(step);
        let unusable = escalate(EscalationCause::InputUnusable);
        row(
            from,
            true,
            E::InputUnusable,
            G::Always,
            escalated,
            &unusable,
        );
        let cancel = [&[A::CancelAttempt][..], &hand_over].concat();
        row(from, true, E::Cancel, G::Always, cancelled, &cancel);
    }
    // `cancel` in the deterministic waits; there is no step to stop.
    for waiting in [J::Prepare, J::Release, J::AwaitMerged] {
        row(
            job(waiting),
            false,
            E::Cancel,
            G::Always,
            cancelled,
            &hand_over,
        );
    }

    // Queue and preparation: a waiting `prepare` is taken, then its completion plans the first
    // stage.
    row(
        job(J::Prepare),
        false,
        E::Dispatch,
        G::Dispatchable,
        Start,
        &[],
    );
    row(
        job(J::Prepare),
        true,
        E::Prepared,
        G::Always,
        Target::Job(J::Analyse),
        &[A::ResetAttempts],
    );

    // Analysis.
    let analyse = job(J::Analyse);
    let publish_next = [A::PublishArtefact, A::ResetAttempts];
    row(
        analyse,
        true,
        E::StageComplete,
        G::AnalysisSplit,
        Target::Job(J::Reclassify),
        &[A::PublishArtefact],
    );
    row(
        analyse,
        true,
        E::StageComplete,
        G::AnalysisNoSplit,
        Target::Job(J::Plan),
        &publish_next,
    );
    row(
        analyse,
        true,
        E::StageComplete,
        G::KindDesign,
        Target::Job(J::Design),
        &publish_next,
    );
    row(
        analyse,
        true,
        E::StageComplete,
        G::KindPlan,
        Target::Job(J::Decompose),
        &publish_next,
    );
    row(
        wait(I::Answer),
        false,
        E::Answered,
        G::TrustedAnswer,
        Resume,
        &[A::AddAnswerInput, A::ReleaseIssue, A::ClearResume],
    );
    row(
        wait(I::Answer),
        false,
        E::Cancel,
        G::Always,
        cancelled,
        &hand_over,
    );

    // Re-classification (#146): set the type, change the kind, comment, plan decompose.
    row(
        job(J::Reclassify),
        true,
        E::Reclassified,
        G::Always,
        Target::Job(J::Decompose),
        &[
            A::SetIssueTypePlan,
            A::SetKindPlan,
            A::CommentReclassification,
            A::ResetAttempts,
        ],
    );

    // Design, and the commands "at an approval": `approve`, `changes`, `reject`.
    row(
        job(J::Design),
        true,
        E::StageComplete,
        G::Always,
        Interaction(I::ApproveDesign),
        &[A::PublishArtefact, A::Assign(AssignReason::Design)],
    );
    let approved_next = [A::RecordApproval, A::ReleaseIssue, A::ResetAttempts];
    let changes = [A::AddCommentInput, A::ReleaseIssue, A::ResetAttempts];
    let design = wait(I::ApproveDesign);
    row(
        design,
        false,
        E::Approved,
        G::ArtefactApproved,
        Target::Job(J::Decompose),
        &approved_next,
    );
    row(
        design,
        false,
        E::ChangesRequested,
        G::Always,
        Target::Job(J::Design),
        &changes,
    );
    row(
        design,
        false,
        E::Reject,
        G::Always,
        rejected,
        &[A::ReleaseIssue],
    );
    row(design, false, E::Cancel, G::Always, cancelled, &hand_over);

    // Decompose: "A decomposition always goes to a human."
    let decomposition = wait(I::ApproveDecomposition);
    row(
        job(J::Decompose),
        true,
        E::StageComplete,
        G::Always,
        Interaction(I::ApproveDecomposition),
        &[A::PublishArtefact, A::Assign(AssignReason::Decomposition)],
    );
    row(
        decomposition,
        false,
        E::Approved,
        G::ArtefactApproved,
        Target::Job(J::FileChildren),
        &[A::RecordApproval, A::ReleaseIssue],
    );
    row(
        decomposition,
        false,
        E::ChangesRequested,
        G::Always,
        Target::Job(J::Decompose),
        &changes,
    );
    row(
        decomposition,
        false,
        E::Reject,
        G::Always,
        rejected,
        &[A::ReleaseIssue],
    );
    row(
        decomposition,
        false,
        E::Cancel,
        G::Always,
        cancelled,
        &hand_over,
    );
    // "`filing_children` refuses to file a child under a parent whose type is neither `Plan` nor
    // `Design`, and escalates instead"; the parent's release waits on every child's release and
    // completes, without running the release step, once they are all done.
    row(
        job(J::FileChildren),
        true,
        E::ChildrenFiled,
        G::Always,
        Release,
        &[],
    );
    let refused = escalate(EscalationCause::ParentTypeRefused);
    row(
        job(J::FileChildren),
        true,
        E::ParentTypeRefused,
        G::Always,
        escalated,
        &refused,
    );
    row(
        job(J::Release),
        false,
        E::ChildrenDone,
        G::Always,
        End,
        &[A::ReleaseIssue, A::CloseIssue],
    );

    // Plan: "`planning` → `plan_floor` → `assessing` → `deciding` → `awaiting_plan_approval` or
    // `implementing`". The plan mode skips jobs: `human` goes from `plan` straight to the
    // `approve_plan` interaction with the package, and `dangerously-auto` from `plan_floor`
    // straight to `decide_plan`, with no assessment.
    let plan = job(J::Plan);
    row(
        plan,
        true,
        E::StageComplete,
        G::PlanFloorRuns,
        Target::Job(J::PlanFloor),
        &[A::PublishArtefact],
    );
    row(
        plan,
        true,
        E::StageComplete,
        G::PlanModeHuman,
        Interaction(I::ApprovePlan),
        &[
            A::PublishArtefact,
            A::PostTldr,
            A::PostApprovalPackage,
            A::Assign(AssignReason::PlanApproval),
        ],
    );
    row(
        job(J::PlanFloor),
        true,
        E::FloorRecorded,
        G::PlanAssessed,
        Target::Job(J::Assess),
        &[A::PostTldr, A::ResetAttempts],
    );
    row(
        job(J::PlanFloor),
        true,
        E::FloorRecorded,
        G::PlanFloorOnly,
        Target::Job(J::DecidePlan),
        &[A::PostTldr, A::ResetAttempts],
    );
    row(
        job(J::Assess),
        true,
        E::StageComplete,
        G::Always,
        Target::Job(J::DecidePlan),
        &[A::PublishArtefact],
    );
    let auto = [&[A::PostAutoComment][..], &plan_implement].concat();
    row(
        job(J::DecidePlan),
        true,
        E::Decided,
        G::DecisionAuto,
        Target::Job(J::Implement),
        &auto,
    );
    row(
        job(J::DecidePlan),
        true,
        E::Decided,
        G::DecisionHuman,
        Interaction(I::ApprovePlan),
        &[
            A::PostApprovalPackage,
            A::Assign(AssignReason::PlanApproval),
        ],
    );
    let approval = wait(I::ApprovePlan);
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
        approval,
        false,
        E::Approved,
        G::PlanApproved,
        Target::Job(J::Implement),
        &approve_plan,
    );
    row(
        approval,
        false,
        E::ChangesRequested,
        G::Always,
        Target::Job(J::Plan),
        &changes,
    );
    row(
        approval,
        false,
        E::Reject,
        G::Always,
        rejected,
        &[A::ReleaseIssue],
    );
    row(approval, false, E::Cancel, G::Always, cancelled, &hand_over);

    // "`implementing` … `ready` | `veto` | before implement finishes"; read as before the first
    // push, since after it the PR exists and a veto is a rejection at PR approval.
    for from in [
        J::Implement,
        J::Commit,
        J::Gates,
        J::SummariseGates,
        J::Push,
    ] {
        row(
            job(from),
            true,
            E::Veto,
            G::NotYetPushed,
            Interaction(I::ApprovePlan),
            &[A::CancelAttempt, A::Assign(AssignReason::PlanApproval)],
        );
    }

    // Implement, commit, gate and push: "`implementing` or `addressing` → `committing`".
    row(
        job(J::Implement),
        true,
        E::StageComplete,
        G::Always,
        Target::Job(J::Commit),
        &[],
    );
    row(
        job(J::Address),
        true,
        E::StageComplete,
        G::Always,
        Target::Job(J::Commit),
        &[],
    );
    row(
        job(J::Commit),
        true,
        E::Committed,
        G::Always,
        Target::Job(J::Gates),
        &[],
    );
    let footprint = [
        &[A::KeepDiffRecord][..],
        &escalate(EscalationCause::OutOfFootprint),
    ]
    .concat();
    row(
        job(J::Commit),
        true,
        E::OutOfFootprint,
        G::Always,
        escalated,
        &footprint,
    );
    let gates = job(J::Gates);
    row(
        gates,
        true,
        E::GatesFailed,
        G::GateRoundsLeft,
        CurrentStep,
        &[A::CountGateRound, A::WriteGatesInput, A::ResetAttempts],
    );
    row(
        gates,
        true,
        E::GatesFailed,
        G::GateRoundsLeftSummarised,
        Target::Job(J::SummariseGates),
        &[A::CountGateRound, A::ResetAttempts],
    );
    let gate_cap = [
        &[A::CountGateRound][..],
        &escalate(EscalationCause::GateCap),
    ]
    .concat();
    row(
        gates,
        true,
        E::GatesFailed,
        G::GateRoundsExhausted,
        escalated,
        &gate_cap,
    );
    row(
        gates,
        true,
        E::GatesPassed,
        G::Always,
        Target::Job(J::Push),
        &[],
    );
    // "`summarising_gates` → `implementing`", back to the step that produced the change.
    row(
        job(J::SummariseGates),
        true,
        E::StageComplete,
        G::Always,
        CurrentStep,
        &[A::WriteGatesInput, A::ResetAttempts],
    );
    let push = job(J::Push);
    row(
        push,
        true,
        E::Pushed,
        G::NotYetPushed,
        Target::Job(J::Review),
        &[A::OpenDraftPr, A::StartReviewRound, A::ResetAttempts],
    );
    // A later push starts review round n + 1, or returns a human-requested round to `review_pr`.
    row(
        push,
        true,
        E::Pushed,
        G::AgentRoundPush,
        Target::Job(J::Review),
        &[A::StartReviewRound, A::ResetAttempts],
    );
    row(
        push,
        true,
        E::Pushed,
        G::HumanRoundPush,
        Interaction(I::ReviewPr),
        &[A::ReRequestReview, A::ClearHumanRound],
    );
    // "`pushing` (behind, with conflict) → `implementing` (conflict mode) → `committing`".
    let conflict = [&[A::PrepareMerge][..], &new_implement].concat();
    row(
        push,
        true,
        E::PushConflict,
        G::Always,
        Target::Job(J::Implement),
        &conflict,
    );

    // Review: "Only `blocker` and `major` findings continue the loop." Under landing `human` a
    // passed review goes straight to `review_pr`: no landing floor, stage or decision runs, and
    // the ready-for-review comment that `mark_pr_ready` posts is the change's package record.
    let review = job(J::Review);
    let changes_required = E::VerdictChangesRequired;
    let ready = [
        A::PublishArtefact,
        A::MarkPrReady,
        A::Assign(AssignReason::Review),
    ];
    row(
        review,
        true,
        E::VerdictPass,
        G::LandingFloorRuns,
        Target::Job(J::LandingFloor),
        &[A::PublishArtefact],
    );
    row(
        review,
        true,
        E::VerdictPass,
        G::LandingModeHuman,
        Interaction(I::ReviewPr),
        &ready,
    );
    let address = [&[A::PublishArtefact][..], &new_address].concat();
    row(
        review,
        true,
        changes_required,
        G::ReviewRoundsLeft,
        Target::Job(J::Address),
        &address,
    );
    let cap = [
        &[A::PublishArtefact][..],
        &escalate(EscalationCause::ReviewCap),
    ]
    .concat();
    row(
        review,
        true,
        changes_required,
        G::ReviewCapReached,
        escalated,
        &cap,
    );
    row(
        review,
        true,
        changes_required,
        G::NoBlockingFindings,
        Target::Job(J::LandingFloor),
        &[A::PublishArtefact],
    );
    row(
        review,
        true,
        changes_required,
        G::NoBlockingFindingsLandingHuman,
        Interaction(I::ReviewPr),
        &ready,
    );

    // Landing: "`landing_floor` → `landing_judging` → `landing_deciding` → `ready`". Landing
    // `human` never plans these jobs, and `dangerously-auto` goes from `landing_floor` straight
    // to `decide_landing`, with no landing stage.
    row(
        job(J::LandingFloor),
        true,
        E::FloorRecorded,
        G::LandingAssessed,
        Target::Job(J::LandingJudge),
        &[A::ResetAttempts],
    );
    row(
        job(J::LandingFloor),
        true,
        E::FloorRecorded,
        G::LandingFloorOnly,
        Target::Job(J::DecideLanding),
        &[],
    );
    row(
        job(J::LandingJudge),
        true,
        E::StageComplete,
        G::Always,
        Target::Job(J::DecideLanding),
        &[A::PublishArtefact],
    );
    row(
        job(J::DecideLanding),
        true,
        E::Decided,
        G::Always,
        Interaction(I::ReviewPr),
        &[A::MarkPrReady, A::Assign(AssignReason::Review)],
    );

    // Ready, merge and release.
    let ready_pr = wait(I::ReviewPr);
    let human_round = [&[A::SetHumanRound][..], &new_address].concat();
    row(
        ready_pr,
        false,
        E::ReviewChangesRequested,
        G::Always,
        Target::Job(J::Address),
        &human_round,
    );
    row(
        ready_pr,
        false,
        E::PrApproved,
        G::MergeReady,
        Target::Job(J::AwaitMerged),
        &[A::WriteMergeReadyRecord],
    );
    row(ready_pr, false, E::Cancel, G::Always, cancelled, &hand_over);
    let merging = job(J::AwaitMerged);
    row(
        merging,
        false,
        E::Merged,
        G::MergedHeadMatches,
        Release,
        &[],
    );
    // A PR merged at another head than the recorded one: the merge cannot be undone, so a
    // person checks it and `continue` resumes `release`.
    let mismatch = escalate(EscalationCause::MergedHeadMismatch);
    row(
        merging,
        false,
        E::Merged,
        G::MergedHeadDiffers,
        escalated,
        &mismatch,
    );
    row(
        merging,
        false,
        E::HeadMoved,
        G::Always,
        Interaction(I::ReviewPr),
        &[],
    );
    let merge_refused = escalate(EscalationCause::MergeRefused);
    row(
        merging,
        false,
        E::MergeRefused,
        G::Always,
        escalated,
        &merge_refused,
    );
    let release = job(J::Release);
    row(
        release,
        true,
        E::Released,
        G::NoExternalSteps,
        End,
        &[A::ReleaseIssue, A::CloseIssue],
    );
    row(
        release,
        true,
        E::Released,
        G::ExternalSteps,
        Interaction(I::ExternalSteps),
        &[
            A::ReleaseIssue,
            A::PostExternalStepsComment,
            A::Assign(AssignReason::ExternalSteps),
        ],
    );
    let external = wait(I::ExternalSteps);
    row(
        external,
        false,
        E::ExternalStepsDone,
        G::Always,
        End,
        &[A::ReleaseIssue, A::CloseIssue],
    );
    row(external, false, E::Cancel, G::Always, cancelled, &hand_over);

    // The commands "in `escalated`" (§6), decision 6, N2 and N3.
    let esc = wait(I::Escalation);
    let leave = [A::ClearEscalation, A::ReleaseIssue];
    let fresh = [A::ResetAttempts, A::ResetGateRounds];
    let steer = [&[A::ResetReviewRounds, A::AddSteerInput][..], &leave].concat();
    row(
        esc,
        false,
        E::Steer,
        G::EscalatedByReviewCap,
        Target::Job(J::Address),
        &[&steer[..], &new_address].concat(),
    );
    row(
        esc,
        false,
        E::Steer,
        G::EscalatedOtherwise,
        Resume,
        &[&steer[..], &fresh].concat(),
    );
    let raise = [&[A::RaiseReviewCap][..], &leave, &new_address].concat();
    row(
        esc,
        false,
        E::Continue,
        G::EscalatedByReviewCap,
        Target::Job(J::Address),
        &raise,
    );
    row(
        esc,
        false,
        E::Continue,
        G::EscalatedOtherwise,
        Resume,
        &[&leave[..], &fresh].concat(),
    );
    // `accept` lands the change as it stands: through the landing floor, or under landing `human`
    // straight to `review_pr`.
    let accept = [&[A::RecordDocumentedLimits][..], &leave].concat();
    row(
        esc,
        false,
        E::Accept,
        G::ReviewCapAcceptedFloor,
        Target::Job(J::LandingFloor),
        &accept,
    );
    row(
        esc,
        false,
        E::Accept,
        G::ReviewCapAcceptedHuman,
        Interaction(I::ReviewPr),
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
    row(
        esc,
        false,
        E::Replan,
        G::Replannable,
        Target::Job(J::Plan),
        &replan,
    );
    row(
        esc,
        false,
        E::Cancel,
        G::Always,
        cancelled,
        &[&[A::ClearEscalation][..], &hand_over].concat(),
    );

    debug_assert!(
        rows.iter()
            .filter(|row| row.target == Start)
            .all(|row| row.actions.iter().all(|a| a.class() != ActionClass::Effect)),
        "a start row carries an effect action"
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::{Action, ActionClass, Guard, GuardInput, Row, Target, rows_for, table};
    use crate::job::counters::{Facts, ItemCounters, JobCounters, WorkItem};
    use crate::job::kind::{Kind, Step};
    use crate::job::specified;
    use crate::job::v1;
    use crate::job::v1::{
        AssignReason, EscalationCause, InteractionKind, JobKind, JobState, WorkItemKind,
    };
    use mintswarm_domain::queue::Retries;
    use mintswarm_domain::records::{Mode, ReviewCaps, ReviewClear};
    use mintswarm_domain::review::Severity;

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

    fn clear(rng: &mut XorShift) -> ReviewClear {
        const ALL: [ReviewClear; 4] = [
            ReviewClear::Blocker,
            ReviewClear::Major,
            ReviewClear::Minor,
            ReviewClear::Nit,
        ];
        ALL[rng.below(ALL.len() as u64) as usize]
    }

    /// `None` or one of the severities, so open-free inputs keep their share of the samples.
    fn heaviest_open_finding(rng: &mut XorShift) -> Option<Severity> {
        let pick = rng.below(Severity::ALL.len() as u64 + 1) as usize;
        Severity::ALL.get(pick).copied()
    }

    /// One sampled guard input, owned.
    struct Sample {
        item: WorkItem,
        job: JobCounters,
        escalation: Option<EscalationCause>,
        facts: Facts,
    }

    impl Sample {
        fn input(&self) -> GuardInput<'_> {
            GuardInput {
                item: &self.item,
                job: self.job,
                retries: Retries::default(),
                escalation: self.escalation,
                facts: &self.facts,
            }
        }
    }

    fn sample(rng: &mut XorShift) -> Sample {
        let causes: Vec<EscalationCause> = specified().collect();
        let escalation = rng.below(causes.len() as u64 + 1) as usize;
        let item = WorkItem {
            kind: specified::<WorkItemKind>()
                .nth(rng.below(3) as usize)
                .expect("three work item kinds"),
            paused: rng.flag(),
            counters: ItemCounters {
                review_round: rng.below(6),
                review_cap_extensions: rng.below(2),
                step: if rng.flag() {
                    Step::Implement
                } else {
                    Step::Address
                },
                human_round: rng.flag(),
                plan_approval_forced: rng.flag(),
                resume: None,
            },
        };
        let job = JobCounters {
            attempts: rng.below(4),
            gate_rounds: rng.below(4),
        };
        let facts = Facts {
            review_caps: ReviewCaps {
                plan: rng.below(4) + 1,
                design: rng.below(4) + 1,
                decomposition: rng.below(4) + 1,
                code: rng.below(4) + 1,
            },
            clear: clear(rng),
            plan_mode: mode(rng),
            landing_mode: mode(rng),
            dispatchable: rng.flag(),
            split_proposed: rng.flag(),
            approval_matches: rng.flag(),
            base_current: rng.flag(),
            decision_auto: rng.flag(),
            gates_summary_agent: rng.flag(),
            pushed_before: rng.flag(),
            heaviest_open_finding: heaviest_open_finding(rng),
            trusted_answer: rng.flag(),
            merge_ready: rng.flag(),
            merged_head_matches: rng.flag(),
            external_steps: rng.flag(),
            item_cancelled: rng.flag(),
        };
        Sample {
            item,
            job,
            escalation: causes.get(escalation).copied(),
            facts,
        }
    }

    fn same_key(a: &Row, b: &Row) -> bool {
        a.from == b.from && a.running == b.running && a.event == b.event
    }

    #[test]
    fn guards_of_one_key_never_overlap() {
        let rows = table();
        let mut keys: Vec<Vec<Guard>> = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if rows[..i].iter().any(|r| same_key(r, row)) {
                continue;
            }
            let guards: Vec<_> = rows
                .iter()
                .filter(|r| same_key(r, row))
                .map(|r| r.guard)
                .collect();
            if guards.len() > 1 {
                keys.push(guards);
            }
        }
        assert!(!keys.is_empty());
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        for _ in 0..20_000 {
            let sample = sample(&mut rng);
            let input = sample.input();
            for guards in &keys {
                let holding = guards.iter().filter(|g| g.holds(&input)).count();
                assert!(holding <= 1, "{guards:?} overlap for {input:?}");
            }
        }
    }

    /// When, apart from the modes, one guard of a split key must hold.
    type Condition = fn(&GuardInput<'_>) -> bool;

    /// A (kind, running, event) key the modes split, with its guards and its [`Condition`].
    type Split = (Kind, bool, v1::Event, Vec<Guard>, Condition);

    /// The keys the modes split, with the guards of each and the condition, apart from the
    /// modes, under which one of them must hold.
    fn mode_splits() -> Vec<Split> {
        let always: Condition = |_| true;
        let plan_floor: Condition = |i| i.facts.plan_mode != Mode::Human;
        let landing_floor: Condition = |i| i.facts.landing_mode != Mode::Human;
        let no_blocking: Condition = |i| !i.facts.findings_open_at_clear();
        let by_review_cap: Condition = |i| i.escalation == Some(EscalationCause::ReviewCap);
        let job = Kind::Job;
        let keys = [
            (job(JobKind::Plan), true, v1::Event::StageComplete, always),
            // Under `human` the plan never reaches the floor, so neither guard holds there.
            (
                job(JobKind::PlanFloor),
                true,
                v1::Event::FloorRecorded,
                plan_floor,
            ),
            (job(JobKind::Review), true, v1::Event::VerdictPass, always),
            (
                job(JobKind::Review),
                true,
                v1::Event::VerdictChangesRequired,
                no_blocking,
            ),
            (
                Kind::Interaction(InteractionKind::Escalation),
                false,
                v1::Event::Accept,
                by_review_cap,
            ),
            (
                job(JobKind::LandingFloor),
                true,
                v1::Event::FloorRecorded,
                landing_floor,
            ),
        ];
        keys.into_iter()
            .map(|(from, running, event, condition)| {
                let guards = rows_for(from, running, event)
                    .expect("a key of the table")
                    .into_iter()
                    .map(|(_, row)| row.guard)
                    .filter(|guard| {
                        // On `verdict_changes_required`, the findings guards that do not look at
                        // the mode.
                        !matches!(guard, Guard::ReviewRoundsLeft | Guard::ReviewCapReached)
                    })
                    .collect();
                (from, running, event, guards, condition)
            })
            .collect()
    }

    #[test]
    fn mode_guard_pairs_are_exhaustive() {
        let splits = mode_splits();
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        let escalation = Kind::Interaction(InteractionKind::Escalation);
        for plan_mode in Mode::ALL {
            for landing_mode in Mode::ALL {
                for _ in 0..2000 {
                    let mut sample = sample(&mut rng);
                    sample.facts.plan_mode = plan_mode;
                    sample.facts.landing_mode = landing_mode;
                    let input = sample.input();
                    for (from, _, event, guards, condition) in &splits {
                        let holding: Vec<_> = guards.iter().filter(|g| g.holds(&input)).collect();
                        let expected = usize::from(condition(&input));
                        assert_eq!(
                            holding.len(),
                            expected,
                            "{from} {event} {plan_mode:?}/{landing_mode:?}: {holding:?} for \
                             {input:?}"
                        );
                    }
                    // At the review cap, `steer` and `continue` hold whatever the modes are.
                    let by_review_cap = input.escalation == Some(EscalationCause::ReviewCap);
                    for event in [v1::Event::Steer, v1::Event::Continue] {
                        let rows = rows_for(escalation, false, event).expect("a key");
                        let cap_rows = rows
                            .iter()
                            .filter(|(_, row)| row.guard == Guard::EscalatedByReviewCap);
                        for (_, row) in cap_rows {
                            assert_eq!(row.guard.holds(&input), by_review_cap, "{event}");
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
            let key = (row.from, row.running, row.event, row.guard);
            assert!(
                rows[i + 1..]
                    .iter()
                    .all(|r| (r.from, r.running, r.event, r.guard) != key),
                "duplicate row {key:?}"
            );
        }
    }

    #[test]
    fn entering_a_stage_resets_attempts() {
        for row in table() {
            if row.from == Kind::Interaction(InteractionKind::Answer) {
                // Resumes the same stage: the answer is not an attempt, and the count stands.
                continue;
            }
            for to in row.targets() {
                let stage = matches!(to, Kind::Job(kind) if kind.is_stage());
                if stage && to != row.from {
                    assert!(row.actions.contains(&Action::ResetAttempts), "{row:?}");
                }
            }
        }
    }

    #[test]
    fn entering_a_step_from_outside_the_gate_loop_resets_gate_rounds() {
        let gate_loop = [
            Kind::Job(JobKind::Gates),
            Kind::Job(JobKind::SummariseGates),
            Kind::Interaction(InteractionKind::Answer),
        ];
        let steps = [Kind::Job(JobKind::Implement), Kind::Job(JobKind::Address)];
        for row in table() {
            if gate_loop.contains(&row.from) {
                continue;
            }
            for to in row.targets() {
                if steps.contains(&to) && to != row.from {
                    assert!(row.actions.contains(&Action::ResetGateRounds), "{row:?}");
                }
            }
        }
    }

    #[test]
    fn action_names_are_snake_case_over_generated_kinds() {
        let mut names: Vec<_> = table()
            .iter()
            .flat_map(|row| row.actions.iter().map(|a| a.to_string()))
            .chain(table().iter().map(|row| row.target.to_string()))
            .collect();
        names.sort();
        names.dedup();
        let snake = |text: &str| {
            !text.is_empty() && text.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        };
        for name in &names {
            let (head, argument) = match name.split_once('(') {
                Some((head, rest)) => (head, Some(rest.strip_suffix(')').expect("closed"))),
                None => (name.as_str(), None),
            };
            assert!(snake(head), "{name}");
            let Some(argument) = argument else {
                continue;
            };
            // A kind, a cause, an assign reason or a step's state is named by its generated
            // `job/v1` name; every other argument is snake_case.
            let well_named = match head {
                "job" => JobKind::from_str_name(argument)
                    .is_some_and(|kind| kind != JobKind::Unspecified),
                "interaction" => InteractionKind::from_str_name(argument)
                    .is_some_and(|kind| kind != InteractionKind::Unspecified),
                "escalate" => EscalationCause::from_str_name(argument)
                    .is_some_and(|cause| cause != EscalationCause::Unspecified),
                "assign" => AssignReason::from_str_name(argument)
                    .is_some_and(|reason| reason != AssignReason::Unspecified),
                "set_step" => JobState::from_str_name(argument)
                    .is_some_and(|state| state != JobState::Unspecified),
                _ => snake(argument),
            };
            assert!(well_named, "{name}");
        }
    }

    #[test]
    fn no_row_targets_its_own_kind() {
        for row in table() {
            let own = match row.target {
                Target::Job(kind) => row.from == Kind::Job(kind),
                Target::Interaction(kind) => row.from == Kind::Interaction(kind),
                _ => false,
            };
            assert!(!own, "{row:?}");
        }
    }

    #[test]
    fn start_rows_wait_and_carry_no_effects() {
        let starts: Vec<_> = table()
            .iter()
            .filter(|row| row.target == Target::Start)
            .collect();
        assert!(!starts.is_empty());
        for row in starts {
            assert!(!row.running, "{row:?}");
            assert!(
                row.actions.iter().all(|a| a.class() != ActionClass::Effect),
                "{row:?}"
            );
        }
    }

    #[test]
    fn post_release_rows_are_exactly_the_release_completions() {
        let release = Kind::Job(JobKind::Release);
        let external = Kind::Interaction(InteractionKind::ExternalSteps);
        for row in table() {
            let completion = matches!(
                (row.running, row.event),
                (true, v1::Event::Released) | (false, v1::Event::ChildrenDone)
            );
            let expected = (row.from == release && completion) || row.from == external;
            assert_eq!(row.post_release(), expected, "{row:?}");
        }
        let count = table().iter().filter(|row| row.post_release()).count();
        // Two `released` rows, the `children_done` row, and `external_steps_done` and `cancel`.
        assert_eq!(count, 5);
    }
}
