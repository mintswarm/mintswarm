//! The engine step: the pure function that takes a compiled program, a run's state with its
//! opening run, and what has just finished, and gives one plan that runs the run to its next
//! wait, as the section "How a step walks" of `docs/architecture/pipeline-engine.md` states it.
//!
//! The step works on a plan of its own and gives it only when every rule it calls has agreed, so
//! an error leaves no plan. It reads no clock, makes no id and does no I/O: what it plans to add
//! it names by index, as every rule it calls does.

use std::fmt;

use super::bind::BindError;
use super::ending::{ASSIGN, EndingError};
use super::guard::GuardError;
use super::invocation::{InvocationError, JobEnd, JobResult};
use super::plan::{
    Attempts, EdgeEnd, EdgeReason, Fate, FrameRef, JobRef, NewEdge, NewJob, NewResource, Plan,
    PlannedResult, PlannedWork, Reopening,
};
use super::record::{Ended, RecordError, record_outputs};
use super::state::RunState;
use super::state::{
    InteractionKind, LiveJob, LiveWork, Owner, PreviousRun, ReportedFact, ResultEnd,
};
use super::view::ViewError;
use super::walk::{Item, Walk, hook_holder};
use crate::ids::{FrameId, JobId};
use crate::pipeline::StatusKey;
use crate::pipeline::action::ActionImpl;
use crate::pipeline::load::{CallPlace, CompiledProgram, PlaceChain, PlaceError};

/// What has just finished, the input of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finished {
    /// A call job has ended, a person's answer to a human call and a late job included. Whether
    /// the job came late is read from the state.
    Job(JobEnd),
    /// The `answer` interaction a suspended call waits for has been answered.
    Answered {
        /// The interaction.
        interaction: JobId,
    },
    /// A job outside any call, such as the item's `prepare`, has spent its retries.
    Spent {
        /// The job.
        job: JobId,
    },
    /// A person has answered an escalation.
    Escalation {
        /// The escalation.
        escalation: JobId,
        /// The answer.
        answer: EscalationAnswer,
    },
}

/// A person's answer to an escalation that the step takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationAnswer {
    /// Run the work it waits for again.
    Continue,
    /// Run the work it waits for again, with the person's steer.
    Steer,
}

/// What a step gives.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a step gives one value, which the writer matches once and never stores"
)]
pub enum Planned {
    /// The plan.
    Plan(Plan),
    /// The run is closing, and the answer to an escalation that nothing waits for is not taken,
    /// since that escalation may hold the run's resources. There is no plan.
    Closing,
}

/// What the step refuses: a rule it calls refuses, or the finished input does not fit the state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    /// A rule of an invocation refuses, such as an assessment that ended with no verdict.
    Invocation(InvocationError),
    /// A rule of a frame's or a run's ending refuses.
    Ending(EndingError),
    /// Binding refuses.
    Bind(BindError),
    /// A rule of one frame refuses.
    Guard(GuardError),
    /// Recording refuses.
    Record(RecordError),
    /// The state does not fit the program.
    View(ViewError),
    /// The work item has no such live job, or not of the kind the input needs.
    UnknownJob(JobId),
    /// The job answered is not an escalation.
    NotAnEscalation(JobId),
    /// The job that spent its retries is a call job, whose spent retries arrive as its `failed`
    /// status.
    InCall(JobId),
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StepError::Invocation(error) => write!(f, "{error}"),
            StepError::Ending(error) => write!(f, "{error}"),
            StepError::Bind(error) => write!(f, "{error}"),
            StepError::Guard(error) => write!(f, "{error}"),
            StepError::Record(error) => write!(f, "{error}"),
            StepError::View(error) => write!(f, "{error}"),
            StepError::UnknownJob(job) => write!(f, "the work item has no such live job {job:?}"),
            StepError::NotAnEscalation(job) => write!(f, "the job {job:?} is no escalation"),
            StepError::InCall(job) => write!(
                f,
                "the job {job:?} is a call job, whose spent retries are its `failed` status"
            ),
        }
    }
}

impl std::error::Error for StepError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StepError::Invocation(error) => Some(error),
            StepError::Ending(error) => Some(error),
            StepError::Bind(error) => Some(error),
            StepError::Guard(error) => Some(error),
            StepError::Record(error) => Some(error),
            StepError::View(error) => Some(error),
            _ => None,
        }
    }
}

impl From<InvocationError> for StepError {
    fn from(error: InvocationError) -> StepError {
        StepError::Invocation(error)
    }
}

impl From<EndingError> for StepError {
    fn from(error: EndingError) -> StepError {
        StepError::Ending(error)
    }
}

impl From<BindError> for StepError {
    fn from(error: BindError) -> StepError {
        StepError::Bind(error)
    }
}

impl From<GuardError> for StepError {
    fn from(error: GuardError) -> StepError {
        StepError::Guard(error)
    }
}

impl From<RecordError> for StepError {
    fn from(error: RecordError) -> StepError {
        StepError::Record(error)
    }
}

impl From<ViewError> for StepError {
    fn from(error: ViewError) -> StepError {
        StepError::View(error)
    }
}

impl From<PlaceError> for StepError {
    fn from(error: PlaceError) -> StepError {
        StepError::View(error.into())
    }
}

/// Runs the run of `state`, whose program is `program` and whose opening run is `opening`, from
/// what has just `finished` to its next wait, and gives the plan; or, for an answer to an
/// escalation that nothing waits for while the run is closing, [`Planned::Closing`].
///
/// The same inputs always give the same result. An error leaves no plan.
pub fn step(
    program: &CompiledProgram,
    state: &RunState,
    opening: Option<&PreviousRun>,
    finished: &Finished,
) -> Result<Planned, StepError> {
    let mut plan = Plan::default();
    let inputs = Inputs {
        program,
        state,
        opening,
    };
    match finished {
        Finished::Job(end) => inputs.job(&mut plan, end)?,
        Finished::Answered { interaction } => {
            inputs
                .walk(Some(interaction))
                .invocations()
                .answered(&mut plan, interaction)?;
        }
        Finished::Spent { job } => inputs.spent(&mut plan, job)?,
        Finished::Escalation { escalation, answer } => {
            if inputs.escalation(&mut plan, escalation, *answer)? {
                return Ok(Planned::Closing);
            }
        }
    }
    Ok(Planned::Plan(plan))
}

/// What a job reported with an outcome its call does not declare, kept for its `failed` result.
struct Unknown {
    /// The indices of the resources it made, in the plan.
    made: Vec<usize>,
    /// The facts its built-in reported.
    facts: Vec<ReportedFact>,
}

/// What every step reads.
#[derive(Clone, Copy)]
struct Inputs<'a> {
    program: &'a CompiledProgram,
    state: &'a RunState,
    opening: Option<&'a PreviousRun>,
}

impl<'a> Inputs<'a> {
    fn walk<'s>(&self, finished: Option<&'s JobId>) -> Walk<'s>
    where
        'a: 's,
    {
        Walk {
            program: self.program,
            state: self.state,
            opening: self.opening,
            finished,
        }
    }

    /// The live job `job`.
    fn live(&self, job: &JobId) -> Result<&'a LiveJob, StepError> {
        self.state
            .jobs
            .iter()
            .find(|live| live.id == *job)
            .ok_or_else(|| StepError::UnknownJob(job.clone()))
    }

    /// A call job has ended: a late one records its result, and any other advances its
    /// invocation, after which the walk runs to the next wait.
    fn job(&self, plan: &mut Plan, end: &JobEnd) -> Result<(), StepError> {
        let live = self.live(&end.job)?;
        let LiveWork::Call {
            frame,
            place,
            late,
            assessment,
        } = &live.work
        else {
            return Err(StepError::UnknownJob(end.job.clone()));
        };
        if *late {
            return self.late(plan, end, frame, place, *assessment);
        }
        let mut end = end.clone();
        let walk = self.walk(Some(&live.id));
        let stored = FrameRef::Stored(frame.clone());
        let mut unknown = None;
        if !assessment {
            self.give_owners(&walk, plan, &mut end, frame, place)?;
            unknown = self.unknown_outcome(&walk, plan, &mut end, &stored, place)?;
        }
        let first_result = plan.results.len();
        let advanced = walk.invocations().advance(plan, &end)?;
        let ended = matches!(end.result, JobResult::Outcome { .. } | JobResult::Status(_));
        if ended && !assessment && walk.is_human(plan, &stored, place)? {
            walk.endings().end_interaction(plan, &end.job, frame)?;
        }
        match unknown {
            Some(unknown) => {
                if let Some(result) = plan.results.get_mut(first_result) {
                    result.made = unknown.made.clone();
                    result.facts = unknown.facts.clone();
                }
                self.escalated(plan, &unknown.facts);
            }
            None => {
                if let JobResult::Outcome { facts, .. } = &end.result {
                    self.escalated(plan, facts);
                }
            }
        }
        walk.run(plan, Item::Advanced(advanced))?;
        self.link_successors(plan, live);
        Ok(())
    }

    /// An outcome that the program does not resolve for the job's call is the status `failed`,
    /// with the same bindings. What the job reported with it still happened: the resources it
    /// made go into the plan, with the owners [`Self::give_owners`] gave them, before the status
    /// routes, and their indices and the facts come back for the job's result.
    fn unknown_outcome(
        &self,
        walk: &Walk<'_>,
        plan: &mut Plan,
        end: &mut JobEnd,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Option<Unknown>, StepError> {
        let JobResult::Outcome {
            outcome,
            facts,
            made,
            ..
        } = &end.result
        else {
            return Ok(None);
        };
        let placed = walk.placed(plan, frame, place)?;
        if placed.occurrence.routing.outcomes.contains_key(outcome) {
            return Ok(None);
        }
        let first = plan.resources.len();
        plan.resources.extend(made.iter().cloned());
        let unknown = Unknown {
            made: (first..plan.resources.len()).collect(),
            facts: facts.clone(),
        };
        end.result = JobResult::Status(StatusKey::Failed);
        Ok(Some(unknown))
    }

    /// Gives each resource the job made its owner: an assignment its human call's own job, as an
    /// interaction, while that job is live, and everything else the job's frame.
    fn give_owners(
        &self,
        walk: &Walk<'_>,
        plan: &Plan,
        end: &mut JobEnd,
        frame: &FrameId,
        place: &CallPlace,
    ) -> Result<(), StepError> {
        let JobResult::Outcome { made, .. } = &mut end.result else {
            return Ok(());
        };
        if made.is_empty() {
            return Ok(());
        }
        let interaction = self.assigning_call(walk, plan, frame, place)?;
        for resource in made.iter_mut() {
            resource.owner = match (&interaction, resource.effect == ASSIGN) {
                (Some(job), true) => Owner::Interaction(JobRef::Live(job.clone())),
                _ => Owner::Frame(frame.clone()),
            };
        }
        Ok(())
    }

    /// The live own job of the human call whose `before` batch holds the job at `place` in
    /// `frame`; `None` when there is none.
    fn assigning_call(
        &self,
        walk: &Walk<'_>,
        plan: &Plan,
        frame: &FrameId,
        place: &CallPlace,
    ) -> Result<Option<JobId>, StepError> {
        let before = place.steps.last().is_some_and(|step| {
            matches!(
                step.chain,
                PlaceChain::SiteBefore | PlaceChain::ActionBefore
            )
        });
        let Some(holder) = hook_holder(place).filter(|_| before) else {
            return Ok(None);
        };
        let stored = FrameRef::Stored(frame.clone());
        if !walk.is_human(plan, &stored, &holder)? {
            return Ok(None);
        }
        let own = self.state.jobs.iter().find(|job| {
            matches!(
                &job.work,
                LiveWork::Call { frame: of, place: at, assessment: false, .. }
                    if of == frame && *at == holder
            )
        });
        Ok(own.map(|job| job.id.clone()))
    }

    /// Each escalation that the facts a job reported name blocks the item's `release` through an
    /// `interaction` edge, unless it does already.
    fn escalated(&self, plan: &mut Plan, facts: &[ReportedFact]) {
        let releases: Vec<&JobId> = self
            .state
            .jobs
            .iter()
            .filter(|job| job.work == LiveWork::Release)
            .map(|job| &job.id)
            .collect();
        for fact in facts {
            let ReportedFact::Escalated(escalation) = fact else {
                continue;
            };
            let blocker = EdgeEnd::Job(JobRef::Live(escalation.clone()));
            let stored = self.state.jobs.iter().any(|job| {
                job.id == *escalation
                    && job.blocks.iter().any(|blocked| releases.contains(&blocked))
            });
            let planned = plan
                .edges
                .iter()
                .any(|edge| edge.blocker == blocker && edge.blocked == EdgeEnd::Release);
            if !stored && !planned {
                plan.edges.push(NewEdge {
                    blocked: EdgeEnd::Release,
                    blocker,
                    reason: EdgeReason::Interaction,
                });
            }
        }
    }

    /// The last call jobs the step planned, those no other planned call job waits for, block
    /// each live job that the finished job `live` blocked, but the item's `release` and the jobs
    /// the plan deletes: the calls of a hook's own routing run before the next element of its
    /// batch.
    fn link_successors(&self, plan: &mut Plan, live: &LiveJob) {
        let successors: Vec<&JobId> =
            live.blocks
                .iter()
                .filter(|blocked| {
                    self.state.jobs.iter().any(|job| {
                        job.id == **blocked && job.work != LiveWork::Release && !job.leased
                    }) && !plan.deletions.iter().any(|gone| gone.job == **blocked)
                })
                .collect();
        if successors.is_empty() {
            return;
        }
        let is_call = |index: usize| {
            plan.jobs
                .get(index)
                .is_some_and(|job| matches!(job.work, PlannedWork::Call { .. }))
        };
        let tails: Vec<usize> = (0..plan.jobs.len())
            .filter(|index| is_call(*index))
            .filter(|index| {
                !plan.edges.iter().any(|edge| {
                    edge.blocker == EdgeEnd::Job(JobRef::New(*index))
                        && matches!(edge.blocked, EdgeEnd::Job(JobRef::New(next)) if is_call(next))
                })
            })
            .collect();
        for successor in successors {
            for tail in &tails {
                let edge = NewEdge {
                    blocked: EdgeEnd::Job(JobRef::Live(successor.clone())),
                    blocker: EdgeEnd::Job(JobRef::New(*tail)),
                    reason: EdgeReason::Pipeline,
                };
                if !plan.edges.contains(&edge) {
                    plan.edges.push(edge);
                }
            }
        }
    }

    /// A late job has ended: its result is recorded, marked late, what it made goes where its
    /// frame's resources went, and no call is planned. A late human call's own job that ends
    /// with an outcome or a status gives what it owns to its frame. Each escalation the late
    /// result names blocks the item's `release`, as an on-time one does. An assessment's late
    /// end records nothing, since its call is no longer wanted.
    fn late(
        &self,
        plan: &mut Plan,
        end: &JobEnd,
        frame: &FrameId,
        place: &CallPlace,
        assessment: bool,
    ) -> Result<(), StepError> {
        let walk = self.walk(Some(&end.job));
        let endings = walk.endings();
        plan.finished = Some(Fate::Ended);
        if assessment {
            return Ok(());
        }
        let stored = FrameRef::Stored(frame.clone());
        let path = walk.placed(plan, &stored, place)?.path;
        let mut result = PlannedResult {
            frame: stored.clone(),
            place: place.clone(),
            path,
            end: ResultEnd::Suspended,
            read: end.bindings.read(),
            produced: Vec::new(),
            made: Vec::new(),
            facts: Vec::new(),
            late: true,
        };
        match &end.result {
            JobResult::Outcome {
                outcome,
                outputs,
                facts,
                made,
            } => {
                let ended = Ended {
                    frame,
                    place,
                    inputs: &end.bindings,
                    late: true,
                    outputs,
                };
                result.produced = record_outputs(self.program, self.state, plan, &ended)?;
                let first = plan.resources.len();
                for resource in made {
                    let owner = endings.late_owner(plan, frame, &resource.effect)?;
                    plan.resources.push(NewResource {
                        owner,
                        ..resource.clone()
                    });
                }
                result.made = (first..plan.resources.len()).collect();
                result.facts = facts.clone();
                result.end = ResultEnd::Outcome(outcome.clone());
            }
            JobResult::Status(status) => {
                result.end = ResultEnd::Status {
                    status: *status,
                    cause: None,
                };
            }
            JobResult::Suspended => {
                plan.results.push(result);
                endings.withdraw_blockers(plan, &end.job)?;
                return Ok(());
            }
        }
        let facts = result.facts.clone();
        plan.results.push(result);
        if walk.is_human(plan, &stored, place)? {
            endings.end_interaction(plan, &end.job, frame)?;
        }
        self.escalated(plan, &facts);
        Ok(())
    }

    /// A job outside any call has spent its retries: it is kept behind an escalation that the
    /// plan inserts, which blocks it and the item's `release` through `interaction` edges.
    fn spent(&self, plan: &mut Plan, job: &JobId) -> Result<(), StepError> {
        let live = self.live(job)?;
        match live.work {
            LiveWork::Prepare | LiveWork::AwaitMerged | LiveWork::Other => {}
            LiveWork::Call { .. } => return Err(StepError::InCall(job.clone())),
            LiveWork::Interaction(_) | LiveWork::Release => {
                return Err(StepError::UnknownJob(job.clone()));
            }
        }
        plan.finished = Some(Fate::Kept);
        let index = plan.jobs.len();
        plan.jobs.push(NewJob {
            work: PlannedWork::Escalation { cause: None },
            attempts: 0,
        });
        let escalation = EdgeEnd::Job(JobRef::New(index));
        for blocked in [EdgeEnd::Kept, EdgeEnd::Release] {
            plan.edges.push(NewEdge {
                blocked,
                blocker: escalation.clone(),
                reason: EdgeReason::Interaction,
            });
        }
        Ok(())
    }

    /// A person has answered the escalation `escalation`, and gives whether the answer is refused
    /// because the run is closing.
    ///
    /// The escalation is waited for when it blocks a job other than the item's `release`: each
    /// such job is re-opened with its attempts reset, whether or not the run is closing. One that
    /// nothing waits for ends, and what it owns goes to the frame of the `escalate` call that
    /// raised it; while the run is closing it may hold the run's resources, so its answer is
    /// refused instead.
    fn escalation(
        &self,
        plan: &mut Plan,
        escalation: &JobId,
        answer: EscalationAnswer,
    ) -> Result<bool, StepError> {
        let live = self.live(escalation)?;
        if live.work != LiveWork::Interaction(Some(InteractionKind::Escalation)) {
            return Err(StepError::NotAnEscalation(escalation.clone()));
        }
        let waiting: Vec<&JobId> = live
            .blocks
            .iter()
            .filter(|blocked| {
                !self
                    .state
                    .jobs
                    .iter()
                    .any(|job| job.id == **blocked && job.work == LiveWork::Release)
            })
            .collect();
        if waiting.is_empty() && self.state.closing.is_some() {
            return Ok(true);
        }
        plan.finished = Some(Fate::Ended);
        // `continue` and `steer` re-open the work alike; the steer reaches the job by its own
        // record, and `cancel` is the cancel path's.
        match answer {
            EscalationAnswer::Continue | EscalationAnswer::Steer => {}
        }
        for job in &waiting {
            plan.reopened.push(Reopening {
                job: (*job).clone(),
                attempts: Attempts::Reset,
            });
        }
        if waiting.is_empty()
            && let Some(frame) = self.raised_in(escalation)
        {
            self.walk(Some(escalation))
                .endings()
                .end_interaction(plan, escalation, frame)?;
        }
        Ok(false)
    }

    /// The frame of the `escalate` call whose result names `escalation`; `None` when none does.
    fn raised_in(&self, escalation: &JobId) -> Option<&'a FrameId> {
        self.state
            .results
            .iter()
            .rfind(|result| {
                result
                    .facts
                    .contains(&ReportedFact::Escalated(escalation.clone()))
            })
            .map(|result| &result.frame)
    }
}

/// Whether `action` is a human one; `None` is not.
pub(super) fn is_human_action(action: Option<&crate::pipeline::action::Action>) -> bool {
    matches!(
        action.map(|action| &action.impl_),
        Some(ActionImpl::Human { .. })
    )
}
