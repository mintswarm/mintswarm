//! The planner: turns a matched row of the pipeline table into the jobs, edges, effect jobs and
//! counter writes to plan for one work item.
//!
//! [`plan`] is pure. It reads a [`PlanInput`] (the finished job's kind, whether an attempt of it
//! was running, the event, the work item and the facts) and returns a [`Planned`] value whose
//! edge ends are relative ([`PlanEnd`]): a new job, the item's `release`, the finished job or the
//! resumed job. A store writes that value inside the locked transaction that completes the
//! finished job, so the planner's successors and the completion are one commit. The store does
//! not call the planner yet.
//!
//! Every planned job has an edge into the item's `release`, so `release` is never unblocked
//! early, except:
//! - the post-release jobs ([`Row::post_release`]), planned as `release` completes, which get no
//!   edge into it;
//! - the effects of a lifecycle row, which the lifecycle work orders.
//!
//! That edge is `pipeline`, or `interaction` when the finished job that stays, and is blocked,
//! is the release job itself.

use super::counters::{CounterWrite, Facts, JobCounterWrite, JobCounters, ReleaseWrite, WorkItem};
use super::table::{
    Action, ActionClass, GuardInput, Lifecycle, PlanError, Row, Target, escalate, matched,
};
use crate::job::kind::Kind;
use crate::job::queue::Job;
use crate::job::v1;
use crate::job::v1::{
    BlockReason, EscalationCause, Executor, InteractionKind, JobKind, WorkItemKind,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::queue::Retries;
use serde_json::{Map, Value, json};

/// What the planner reads of an `escalation` interaction job: why it was raised and the kind that
/// `steer` or `continue` resumes when the job it blocked no longer remains. A person is shown the
/// cause, so it is in the subject of the interaction's record; the resume kind is in the job's
/// payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EscalationPayload {
    /// Why the work item escalated.
    pub cause: EscalationCause,
    /// The kind to resume.
    pub resume: Kind,
}

impl EscalationPayload {
    /// The subject of the escalation's record: `{"cause": …}`.
    pub fn subject(self) -> Value {
        json!({ "cause": self.cause.as_str_name() })
    }

    /// The payload of the escalation job: `{"resume": …}`.
    pub fn payload(self) -> Value {
        json!({ "resume": self.resume.as_str_name() })
    }

    /// The escalation read back from its record's `subject` and its job's `payload`, or `None`
    /// when they hold none: a cause or a resume kind that is missing, is not a generated name, or
    /// is `*_UNSPECIFIED`.
    pub fn from_parts(subject: &Value, payload: &Value) -> Option<Self> {
        let cause = EscalationCause::from_str_name(subject.get("cause")?.as_str()?)
            .filter(|cause| *cause != EscalationCause::Unspecified)?;
        let resume = Kind::from_str_name(payload.get("resume")?.as_str()?)?;
        Some(Self { cause, resume })
    }
}

/// A dependency of a filed child, as `file_children` filed it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ChildDependency {
    /// Another child filed in the same step, by its index among the filed children.
    Sibling(usize),
    /// An issue outside the step, which the store resolves to its work item's `release`.
    Issue(IssueNumber),
}

/// A child issue that `file_children` filed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiledChild {
    /// The child's issue number.
    pub issue: IssueNumber,
    /// The child's kind.
    pub kind: WorkItemKind,
    /// The child's filed dependencies.
    pub blocked_by: Vec<ChildDependency>,
}

/// What the planner reads.
#[derive(Clone, Copy, Debug)]
pub struct PlanInput<'a> {
    /// The finished job's kind: the job whose attempt ended, or the interaction that completed.
    pub kind: Kind,
    /// Whether an attempt of it was running.
    pub running: bool,
    /// The event.
    pub event: v1::Event,
    /// The work item, before the row's writes.
    pub item: WorkItem,
    /// The finished job's counters, before the row's writes.
    pub job: JobCounters,
    /// The finished job's resolved retry settings.
    pub retries: Retries,
    /// The escalation being answered, when the finished job is one.
    pub escalation: Option<EscalationPayload>,
    /// The kind of the job the completed interaction blocked, when that job still remains.
    pub blocked: Option<Kind>,
    /// Whether the work item is admitted; nothing is planned for one that is not.
    pub admitted: bool,
    /// The facts the guards read.
    pub facts: &'a Facts,
    /// The children `file_children` filed, for its `children_filed` row.
    pub children: &'a [FiledChild],
}

/// A job to plan.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedJob {
    /// What it does.
    pub kind: Kind,
    /// Who takes it.
    pub executor: Executor,
    /// What the executor needs.
    pub payload: Value,
    /// What a person is shown, for the interaction's record: an escalation's cause. `None` for
    /// every other job.
    pub subject: Option<Value>,
    /// The counters it starts with.
    pub counters: JobCounters,
}

/// One end of a planned edge, relative to the plan.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PlanEnd {
    /// The new job at this index of [`Planned::jobs`].
    Job(usize),
    /// The effect job at this index of [`Planned::effects`].
    Effect(usize),
    /// The work item's release job.
    Release,
    /// The finished job, which stays.
    Finished,
    /// The job [`Planned::resume`] names.
    Resumed,
    /// The entry job, `pin`, of the child at this index of [`Planned::children`].
    ChildEntry(usize),
    /// The `prepare` job of the child at this index of [`Planned::children`], which its entry
    /// job blocks.
    ChildPrepare(usize),
    /// The release job of the child at this index of [`Planned::children`].
    ChildRelease(usize),
    /// The release job of this issue's work item, which the store resolves.
    Issue(IssueNumber),
}

/// A blocking edge to plan: `blocked` waits on `blocker`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PlannedEdge {
    /// The job that waits.
    pub blocked: PlanEnd,
    /// The job it waits on.
    pub blocker: PlanEnd,
    /// Why.
    pub reason: BlockReason,
}

/// The job a [`Planned::resume`] re-opens.
#[derive(Clone, Debug, PartialEq)]
pub enum ResumeTarget {
    /// The job the completed interaction blocked, which still remains.
    Blocked,
    /// A new job of the fallback kind, since the blocked job no longer remains.
    New(PlannedJob),
}

/// The job to re-open, with its counter write.
#[derive(Clone, Debug, PartialEq)]
pub struct Resume {
    /// The job.
    pub job: ResumeTarget,
    /// Its counter write; a new job carries it applied already.
    pub counters: JobCounterWrite,
}

/// A child work item to plan, with its entry, prepare and release jobs.
#[derive(Clone, Debug, PartialEq)]
pub struct PlannedChild {
    /// The child's issue number.
    pub issue: IssueNumber,
    /// The child's kind.
    pub kind: WorkItemKind,
    /// Its entry job, `pin`.
    pub entry: PlannedJob,
    /// Its `prepare` job, which the entry job blocks.
    pub prepare: PlannedJob,
    /// Its release job.
    pub release: PlannedJob,
}

/// What the planner plans for one work item.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    /// The index of the matched row in [`super::table::table`], when a row was matched.
    pub row: Option<usize>,
    /// The new jobs.
    pub jobs: Vec<PlannedJob>,
    /// The edges, with relative ends.
    pub edges: Vec<PlannedEdge>,
    /// The `effect` plane jobs, one per effect-class action of the row, in order.
    pub effects: Vec<PlannedJob>,
    /// The counter write for the finished job, when it stays.
    pub kept: Option<JobCounterWrite>,
    /// The job to re-open with its counter write: on a `Resume` row, or the item's release job
    /// on a row that supersedes the interaction.
    pub resume: Option<Resume>,
    /// A write to the item's release job.
    pub release_write: Option<ReleaseWrite>,
    /// The work item after the row's item-counter and item writes.
    pub item: WorkItem,
    /// The child work items to plan.
    pub children: Vec<PlannedChild>,
    /// The lifecycle target the row names, which the lifecycle work carries out.
    pub lifecycle: Option<Lifecycle>,
    /// What becomes of the job the completed interaction blocked, when one remains and the row
    /// decides it: re-opened by a `Resume` row (or, for the release job, by any row that
    /// supersedes it), or dropped when another row supersedes it.
    pub blocked: Option<BlockedFate>,
}

/// What becomes of the job a completed `answer` or `escalation` interaction blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlockedFate {
    /// It is re-opened with the counter write in [`Planned::resume`]: by a `Resume` row, or, for
    /// the item's release job, by a row that supersedes it, whose new jobs block it again.
    Reopen,
    /// It is superseded by the row's own target, such as `replan` planning `plan`: the store
    /// deletes it in the same transaction, so it never runs again beside the new job.
    Drop,
}

impl Planned {
    /// A plan with nothing in it, for `item`.
    fn empty(item: WorkItem) -> Self {
        Self {
            row: None,
            jobs: Vec::new(),
            edges: Vec::new(),
            effects: Vec::new(),
            kept: None,
            resume: None,
            release_write: None,
            item,
            children: Vec::new(),
            lifecycle: None,
            blocked: None,
        }
    }

    fn edge(&mut self, blocked: PlanEnd, blocker: PlanEnd, reason: BlockReason) {
        self.edges.push(PlannedEdge {
            blocked,
            blocker,
            reason,
        });
    }
}

/// Who takes a job of `kind`: a person for an interaction; a runner for a stage, the steps that
/// work in the job's worktree (`prepare`, `commit`, `gates`, `push`), the delegated landing steps,
/// `interpret`, and agent and command calls; an observed fact for the `await_*` jobs and the event
/// wait job; and the plane for every other job, `pin` among them. `JobKind::Unspecified` has no
/// executor, and the kind of a built-in call does not fix one, so both give
/// `Executor::Unspecified`; [`job_executor`] reads a built-in call's executor from the job.
pub const fn executor_of(kind: Kind) -> Executor {
    match kind {
        Kind::Interaction(_) => Executor::Interactive,
        Kind::Job(job) => match job {
            JobKind::Unspecified | JobKind::BuiltinCall => Executor::Unspecified,
            JobKind::Analyse
            | JobKind::Design
            | JobKind::Decompose
            | JobKind::Plan
            | JobKind::Assess
            | JobKind::Implement
            | JobKind::SummariseGates
            | JobKind::Review
            | JobKind::Address
            | JobKind::LandingJudge
            | JobKind::Prepare
            | JobKind::Commit
            | JobKind::Gates
            | JobKind::Push
            | JobKind::Rebase
            | JobKind::Resolve
            | JobKind::Interpret
            | JobKind::AgentCall
            | JobKind::CommandCall => Executor::Runner,
            JobKind::AwaitClosed | JobKind::AwaitMerged | JobKind::EventWait => Executor::External,
            JobKind::Pin
            | JobKind::CancelPath
            | JobKind::Reclassify
            | JobKind::FileChildren
            | JobKind::PlanFloor
            | JobKind::DecidePlan
            | JobKind::LandingFloor
            | JobKind::DecideLanding
            | JobKind::Land
            | JobKind::Release
            | JobKind::Evaluate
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
            | JobKind::InteractionDeadline => Executor::Plane,
        },
    }
}

/// Who takes `job`: the executor stored with it for a built-in call, which the built-in fixes and
/// not the kind, and [`executor_of`] its kind for every other job.
pub const fn job_executor(job: &Job) -> Executor {
    match job.kind {
        Kind::Job(JobKind::BuiltinCall) => job.executor,
        kind => executor_of(kind),
    }
}

/// A new job of `kind` with an empty payload.
fn new_job(kind: Kind, counters: JobCounters) -> PlannedJob {
    PlannedJob {
        kind,
        executor: executor_of(kind),
        payload: Value::Object(Map::new()),
        subject: None,
        counters,
    }
}

/// The jobs `item` gets as it enters or re-enters work: its entry job `pin` (index 0), its
/// `prepare` job (index 1) and its release job (index 2), with `prepare` blocked by `pin` and
/// `release` by `prepare`, each through a `pipeline` edge. The item's `blocked_by` edges go on
/// the entry job; the store places them.
pub fn enter(item: WorkItem) -> Planned {
    let mut planned = Planned::empty(item);
    planned.jobs = vec![
        new_job(Kind::Job(JobKind::Pin), JobCounters::default()),
        new_job(Kind::Job(JobKind::Prepare), JobCounters::default()),
        new_job(Kind::Job(JobKind::Release), JobCounters::default()),
    ];
    planned.edge(PlanEnd::Job(1), PlanEnd::Job(0), BlockReason::Pipeline);
    planned.edge(PlanEnd::Job(2), PlanEnd::Job(1), BlockReason::Pipeline);
    planned
}

/// What the work item's next jobs are after `input`'s event: the matched row's target, effects,
/// counter writes and edges. A work item that is not admitted gets an empty plan, with the item
/// unchanged.
pub fn plan(input: &PlanInput<'_>) -> Result<Planned, PlanError> {
    if !input.admitted {
        return Ok(Planned::empty(input.item));
    }
    let guard = GuardInput {
        item: &input.item,
        job: input.job,
        retries: input.retries,
        escalation: input.escalation.map(|e| e.cause),
        facts: input.facts,
    };
    let (index, row) = matched(input.kind, input.running, input.event, &guard)?;
    let mut planned = plan_row(row, input)?;
    planned.row = Some(index);
    Ok(planned)
}

/// The plan when the job of `kind` has run out of retries, as the store's `fail` or `expire`
/// reports it: the `attempts_exhausted` row's escalation, its effects and its edges. A kind with
/// no such row, `release` among them, gets the same actions. The failed job stays, blocked by the
/// escalation; its counted failure was already written by the store, so its counter write keeps
/// both counters.
///
/// An exhausted `pin` gets an empty plan, with no escalation: the plane's executor re-opens the
/// job, so the work item stays `queued` until its commits can be pinned.
pub fn exhausted(
    kind: Kind,
    item: WorkItem,
    job: JobCounters,
    admitted: bool,
    facts: &Facts,
) -> Result<Planned, PlanError> {
    if !admitted || kind == Kind::Job(JobKind::Pin) {
        return Ok(Planned::empty(item));
    }
    let row = super::table::table().iter().enumerate().find(|(_, row)| {
        row.from == kind
            && row.running
            && row.event == v1::Event::AttemptFailed
            && row.guard == super::table::Guard::AttemptsExhausted
    });
    let actions: Vec<Action> = match row {
        Some((_, row)) => row.actions.clone(),
        None => [
            &[Action::CountAttempt][..],
            &escalate(EscalationCause::AttemptsExhausted),
        ]
        .concat(),
    };
    let synthetic = Row {
        from: kind,
        running: true,
        event: v1::Event::AttemptFailed,
        guard: super::table::Guard::AttemptsExhausted,
        target: Target::Interaction(InteractionKind::Escalation),
        actions,
    };
    let input = PlanInput {
        kind,
        running: true,
        event: v1::Event::AttemptFailed,
        item,
        job,
        retries: Retries::default(),
        escalation: None,
        blocked: None,
        admitted,
        facts,
        children: &[],
    };
    let mut planned = plan_row(&synthetic, &input)?;
    planned.row = row.map(|(index, _)| index);
    planned.kept = Some(JobCounterWrite::default());
    Ok(planned)
}

/// The job-counter write the row's actions make, the last action on a counter winning.
fn counter_write(actions: &[Action]) -> JobCounterWrite {
    let mut write = JobCounterWrite::default();
    for action in actions {
        match action {
            Action::CountAttempt => write.attempts = CounterWrite::Count,
            Action::ResetAttempts => write.attempts = CounterWrite::Reset,
            Action::CountGateRound => write.gate_rounds = CounterWrite::Count,
            Action::ResetGateRounds => write.gate_rounds = CounterWrite::Reset,
            _ => {}
        }
    }
    write
}

/// The counters a new job starts with: `attempts` 0, and the finished job's `gate_rounds` under
/// the row's write.
fn new_counters(finished: JobCounters, write: JobCounterWrite) -> JobCounters {
    JobCounters {
        attempts: 0,
        gate_rounds: write.gate_rounds.apply(finished.gate_rounds),
    }
}

/// The args of an effect: only the action's own inputs.
fn effect_args(action: Action) -> Value {
    match action {
        Action::Assign(reason) => json!({ "reason": reason.as_str_name() }),
        _ => Value::Object(Map::new()),
    }
}

/// The `effect` plane job of one effect-class action.
fn effect_job(action: Action) -> PlannedJob {
    PlannedJob {
        kind: Kind::Job(JobKind::Effect),
        executor: Executor::Plane,
        payload: json!({ "action": action.as_str(), "args": effect_args(action) }),
        subject: None,
        counters: JobCounters::default(),
    }
}

/// Applies the row's item-counter, item-write and structural actions to `item`, and returns the
/// cause of the escalation the row raises, if it raises one.
fn apply_item_writes(row: &Row, item: &mut WorkItem) -> Option<EscalationCause> {
    let mut cause = None;
    for action in &row.actions {
        let c = &mut item.counters;
        match *action {
            Action::StartReviewRound => c.review_round += 1,
            Action::ResetReviewRounds => c.review_round = 0,
            Action::RaiseReviewCap => c.review_cap_extensions += 1,
            Action::SetStep(step) => c.step = step,
            Action::SetHumanRound => c.human_round = true,
            Action::ClearHumanRound => c.human_round = false,
            Action::ForcePlanApproval => c.plan_approval_forced = true,
            Action::ClearForcedPlanApproval => c.plan_approval_forced = false,
            Action::RecordResume => {
                c.resume = match row.from {
                    Kind::Job(kind) => Some(kind),
                    Kind::Interaction(_) => None,
                }
            }
            Action::ClearResume => c.resume = None,
            Action::Pause => item.paused = true,
            Action::SetKindPlan => item.kind = WorkItemKind::Plan,
            Action::Escalate(raised) => cause = Some(raised),
            _ => {}
        }
    }
    cause
}

/// Plans `row` for `input`.
fn plan_row(row: &Row, input: &PlanInput<'_>) -> Result<Planned, PlanError> {
    let mut planned = Planned::empty(input.item);
    let raised = apply_item_writes(row, &mut planned.item);
    let write = counter_write(&row.actions);
    let keeps = row.keeps_finished();
    let post_release = row.post_release();
    let finished_is_release = input.kind == Kind::Job(JobKind::Release);
    planned.effects = row
        .actions
        .iter()
        .filter(|a| a.class() == ActionClass::Effect)
        .map(|a| effect_job(*a))
        .collect();
    if keeps {
        planned.kept = Some(write);
    }

    // The job the row's effects block besides `release`, if any.
    let mut target_end = None;
    // Whether the effects block `release`.
    let mut effects_block_release = !post_release;
    match row.target {
        Target::Lifecycle(lifecycle) => {
            planned.lifecycle = Some(lifecycle);
            planned.kept = None;
            return Ok(planned);
        }
        Target::Start => {
            if !planned.effects.is_empty() {
                return Err(PlanError::EffectOnStart {
                    from: row.from,
                    event: row.event,
                });
            }
            return Ok(planned);
        }
        Target::Retry => target_end = Some(PlanEnd::Finished),
        Target::Release | Target::End => {}
        Target::Job(kind) => {
            target_end = Some(plan_new(
                &mut planned,
                Kind::Job(kind),
                input,
                write,
                post_release,
            ));
        }
        Target::CurrentStep => {
            let kind = Kind::Job(input.item.counters.step.kind());
            target_end = Some(plan_new(&mut planned, kind, input, write, post_release));
        }
        Target::Interaction(InteractionKind::Escalation) => {
            let cause = raised.ok_or(PlanError::NoEscalationResume {
                from: row.from,
                event: row.event,
            })?;
            let escalation = EscalationPayload {
                cause,
                resume: cause.resume_state(row.from, input.item.counters.step),
            };
            let index = planned.jobs.len();
            let mut job = new_job(
                Kind::Interaction(InteractionKind::Escalation),
                new_counters(input.job, write),
            );
            job.payload = escalation.payload();
            job.subject = Some(escalation.subject());
            planned.jobs.push(job);
            block_with_interaction(&mut planned, index, keeps, finished_is_release);
            target_end = Some(PlanEnd::Job(index));
        }
        Target::Interaction(InteractionKind::Answer) => {
            let index = planned.jobs.len();
            planned.jobs.push(new_job(
                Kind::Interaction(InteractionKind::Answer),
                new_counters(input.job, write),
            ));
            block_with_interaction(&mut planned, index, keeps, finished_is_release);
            target_end = Some(PlanEnd::Job(index));
        }
        Target::Interaction(kind) => {
            target_end = Some(plan_new(
                &mut planned,
                Kind::Interaction(kind),
                input,
                write,
                post_release,
            ));
        }
        Target::Resume => {
            let blocked_is_release = input.blocked == Some(Kind::Job(JobKind::Release));
            if input.blocked.is_some() {
                planned.resume = Some(Resume {
                    job: ResumeTarget::Blocked,
                    counters: write,
                });
                if !blocked_is_release {
                    target_end = Some(PlanEnd::Resumed);
                }
            } else {
                let fallback = match row.from {
                    Kind::Interaction(InteractionKind::Answer) => {
                        input.item.counters.resume.map(Kind::Job)
                    }
                    _ => input.escalation.map(|e| e.resume),
                }
                .ok_or(PlanError::NoResumeKind {
                    from: row.from,
                    event: row.event,
                })?;
                // The item's release job always remains: resuming it plans nothing, and the
                // completed interaction no longer blocks it.
                if fallback != Kind::Job(JobKind::Release) {
                    let counters = write.apply(JobCounters {
                        attempts: 0,
                        gate_rounds: input.job.gate_rounds,
                    });
                    planned.resume = Some(Resume {
                        job: ResumeTarget::New(new_job(fallback, counters)),
                        counters: write,
                    });
                    planned.edge(PlanEnd::Release, PlanEnd::Resumed, BlockReason::Pipeline);
                    target_end = Some(PlanEnd::Resumed);
                }
            }
        }
    }
    if post_release {
        effects_block_release = false;
    }
    planned.blocked = blocked_fate(row, input);
    if planned.blocked == Some(BlockedFate::Reopen) && row.target != Target::Resume {
        // The superseded job is the item's release job: it is re-opened with the row's counter
        // write and stays blocked by the jobs the row plans.
        planned.resume = Some(Resume {
            job: ResumeTarget::Blocked,
            counters: write,
        });
    }

    if row.from == Kind::Job(JobKind::FileChildren) && row.event == v1::Event::ChildrenFiled {
        plan_children(&mut planned, input.children)?;
    }

    for effect in 0..planned.effects.len() {
        if effects_block_release {
            planned.edge(
                PlanEnd::Release,
                PlanEnd::Effect(effect),
                BlockReason::Pipeline,
            );
        }
        if let Some(end) = &target_end {
            planned.edge(end.clone(), PlanEnd::Effect(effect), BlockReason::Pipeline);
        }
    }
    Ok(planned)
}

/// What becomes of the job the completed interaction blocked. Only the rows of an `answer` or
/// `escalation` interaction decide it, and only when that job remains: a `Resume` row re-opens it,
/// and every other row but a lifecycle one drops it, since the row's own target supersedes it.
/// The item's release job is never dropped: such a row re-opens it with the row's counter write
/// (`replan` resets its attempts), and the jobs the row plans block it again.
fn blocked_fate(row: &Row, input: &PlanInput<'_>) -> Option<BlockedFate> {
    let interaction = matches!(
        row.from,
        Kind::Interaction(InteractionKind::Answer | InteractionKind::Escalation)
    );
    let blocked = input.blocked?;
    if !interaction {
        return None;
    }
    match row.target {
        Target::Resume => Some(BlockedFate::Reopen),
        Target::Lifecycle(_) => None,
        _ if blocked == Kind::Job(JobKind::Release) => Some(BlockedFate::Reopen),
        _ => Some(BlockedFate::Drop),
    }
}

/// Plans a new job of `kind` with its edge into `release`, unless the row is post-release, and
/// returns its end.
fn plan_new(
    planned: &mut Planned,
    kind: Kind,
    input: &PlanInput<'_>,
    write: JobCounterWrite,
    post_release: bool,
) -> PlanEnd {
    let index = planned.jobs.len();
    planned
        .jobs
        .push(new_job(kind, new_counters(input.job, write)));
    if !post_release {
        planned.edge(PlanEnd::Release, PlanEnd::Job(index), BlockReason::Pipeline);
    }
    PlanEnd::Job(index)
}

/// Gives the `answer` or `escalation` interaction at `index` its edges. When the finished job
/// stays, the interaction blocks it with an `interaction` edge, and also blocks `release` with a
/// `pipeline` edge unless the finished job is `release` itself. When the finished job does not
/// stay, the interaction gets only its `pipeline` edge into `release`.
fn block_with_interaction(planned: &mut Planned, index: usize, keeps: bool, release: bool) {
    if keeps {
        if release {
            planned.edge(
                PlanEnd::Release,
                PlanEnd::Job(index),
                BlockReason::Interaction,
            );
            return;
        }
        planned.edge(
            PlanEnd::Finished,
            PlanEnd::Job(index),
            BlockReason::Interaction,
        );
    }
    planned.edge(PlanEnd::Release, PlanEnd::Job(index), BlockReason::Pipeline);
}

/// Plans each filed child with its entry, prepare and release jobs and their `pipeline` edges,
/// the parent's `children` edges, the children's `blocked_by` edges, and the parent's release
/// write.
fn plan_children(planned: &mut Planned, children: &[FiledChild]) -> Result<(), PlanError> {
    for (index, child) in children.iter().enumerate() {
        planned.children.push(PlannedChild {
            issue: child.issue.clone(),
            kind: child.kind,
            entry: new_job(Kind::Job(JobKind::Pin), JobCounters::default()),
            prepare: new_job(Kind::Job(JobKind::Prepare), JobCounters::default()),
            release: new_job(Kind::Job(JobKind::Release), JobCounters::default()),
        });
        planned.edge(
            PlanEnd::ChildPrepare(index),
            PlanEnd::ChildEntry(index),
            BlockReason::Pipeline,
        );
        planned.edge(
            PlanEnd::ChildRelease(index),
            PlanEnd::ChildPrepare(index),
            BlockReason::Pipeline,
        );
        planned.edge(
            PlanEnd::Release,
            PlanEnd::ChildRelease(index),
            BlockReason::Children,
        );
        for dependency in &child.blocked_by {
            let blocker = match dependency {
                &ChildDependency::Sibling(sibling) => {
                    if sibling == index || sibling >= children.len() {
                        return Err(PlanError::BadChildDependency {
                            child: index,
                            sibling,
                        });
                    }
                    PlanEnd::ChildRelease(sibling)
                }
                ChildDependency::Issue(issue) => PlanEnd::Issue(issue.clone()),
            };
            planned.edge(PlanEnd::ChildEntry(index), blocker, BlockReason::BlockedBy);
        }
    }
    planned.release_write = Some(ReleaseWrite::CompletesOnUnblock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{PlanEnd, PlanInput, Planned, exhausted, plan};
    use crate::job::counters::{Facts, JobCounters, WorkItem};
    use crate::job::kind::Kind;
    use crate::job::table::{Guard, Target, table};
    use crate::job::v1;
    use crate::job::v1::{BlockReason, InteractionKind, JobKind, WorkItemKind};
    use mintswarm_domain::queue::Retries;
    use mintswarm_domain::records::{Mode, ReviewCaps, ReviewClear};

    /// Plans `row` under facts that make its guard hold, with the blocked job remaining.
    fn plan_for(index: usize, facts: &Facts) -> Option<Planned> {
        let row = &table()[index];
        let mut item = WorkItem::new(WorkItemKind::Implementation);
        item.counters.resume = Some(JobKind::Analyse);
        let input = PlanInput {
            kind: row.from,
            running: row.running,
            event: row.event,
            item,
            job: JobCounters::default(),
            retries: Retries::default(),
            escalation: None,
            blocked: Some(Kind::Job(JobKind::Analyse)),
            admitted: true,
            facts,
            children: &[],
        };
        plan(&input).ok().filter(|p| p.row == Some(index))
    }

    /// The same cap for every review stage.
    const CAPS: ReviewCaps = ReviewCaps {
        plan: 3,
        design: 3,
        decomposition: 3,
        code: 3,
    };

    /// Every row the default facts, and the facts with every flag set, reach.
    fn reachable() -> Vec<(usize, Planned)> {
        let mut base = Facts::new(CAPS, ReviewClear::Major, Mode::Shadow, Mode::Shadow);
        let mut all = Vec::new();
        for flags in [false, true] {
            base.dispatchable = flags;
            base.trusted_answer = flags;
            base.approval_matches = flags;
            base.merge_ready = flags;
            base.merged_head_matches = flags;
            base.external_steps = flags;
            for index in 0..table().len() {
                if let Some(planned) = plan_for(index, &base) {
                    all.push((index, planned));
                }
            }
        }
        all
    }

    #[test]
    fn every_planned_job_has_an_edge_into_release_but_post_release_ones() {
        let all = reachable();
        assert!(all.len() > 40, "{}", all.len());
        for (index, planned) in all {
            let row = &table()[index];
            let into_release = |end: &PlanEnd| {
                planned
                    .edges
                    .iter()
                    .filter(|e| e.blocked == PlanEnd::Release && e.blocker == *end)
                    .map(|e| e.reason)
                    .collect::<Vec<_>>()
            };
            let lifecycle = matches!(row.target, Target::Lifecycle(_));
            let ends = (0..planned.jobs.len())
                .map(PlanEnd::Job)
                .chain((0..planned.effects.len()).map(PlanEnd::Effect));
            for end in ends {
                let reasons = into_release(&end);
                if row.post_release() || lifecycle {
                    assert!(reasons.is_empty(), "{row:?} {end:?}");
                } else {
                    assert_eq!(reasons.len(), 1, "{row:?} {end:?}");
                    let release_blocked = row.keeps_finished()
                        && row.from == Kind::Job(JobKind::Release)
                        && matches!(end, PlanEnd::Job(_));
                    let expected = if release_blocked {
                        BlockReason::Interaction
                    } else {
                        BlockReason::Pipeline
                    };
                    assert_eq!(reasons[0], expected, "{row:?} {end:?}");
                }
            }
        }
    }

    #[test]
    fn exhaustion_of_any_kind_escalates() {
        let facts = Facts::new(CAPS, ReviewClear::Major, Mode::Shadow, Mode::Shadow);
        let item = WorkItem::new(WorkItemKind::Implementation);
        for kind in [Kind::Job(JobKind::Analyse), Kind::Job(JobKind::Push)] {
            let planned = exhausted(kind, item, JobCounters::default(), true, &facts).unwrap();
            assert_eq!(planned.jobs.len(), 1);
            assert_eq!(
                planned.jobs[0].kind,
                Kind::Interaction(InteractionKind::Escalation)
            );
            assert_eq!(planned.row.is_some(), kind == Kind::Job(JobKind::Analyse));
        }
        let rows = table()
            .iter()
            .filter(|r| r.guard == Guard::AttemptsExhausted && r.event == v1::Event::AttemptFailed)
            .count();
        assert_eq!(rows, JobKind::STAGES.len());
    }
}
