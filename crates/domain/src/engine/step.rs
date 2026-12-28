//! The engine step: the pure function that takes a compiled program, a run's state with its
//! opening run and its pull request, and what has just finished, and gives one plan that runs the run to its next
//! wait, as the section "How a step walks" of `docs/architecture/pipeline-engine.md` states it.
//!
//! The step works on a plan of its own and gives it only when every rule it calls has agreed, so
//! an error leaves no plan. It reads no clock, makes no id and does no I/O: what it plans to add
//! it names by index, as every rule it calls does.

use std::fmt;

use super::bind::{BindError, Bound};
use super::ending::{ASSIGN, EndingError};
use super::guard::GuardError;
use super::invocation::{Advanced, InvocationError, JobEnd, JobResult};
use super::plan::{
    Attempts, DeletionReason, EdgeEnd, EdgeReason, Fate, FrameRef, JobRef, NewEdge, NewJob,
    NewResource, PayloadChange, PayloadUpdate, Plan, PlannedResult, PlannedWork, Reopening,
};
use super::record::{Ended, RecordError, record_outputs};
use super::rewind::{self, Chain, RewindJob, Unmade};
use super::state::RunState;
use super::state::{
    FrameStatus, InteractionKind, LiveJob, LiveWork, Owner, PreviousRun, ReportedFact, ResultEnd,
};
use super::subject::Subject;
use super::timeout;
use super::view::{ResourceRef, ViewError};
use super::walk::{Failed, Item, Walk, hook_holder};
use crate::ids::{FrameId, JobId, ResourceId};
use crate::pipeline::action::ActionImpl;
use crate::pipeline::builtins::Executor;
use crate::pipeline::load::{CallPlace, CompiledProgram, PlaceChain, PlaceError};
use crate::pipeline::{Outcome, StatusKey};

/// The one outcome a default rewind declares, until the built-ins' rewinds give theirs (#1249).
const DONE: &str = "done";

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
    /// A timeout step of a waiting call, a human call or an event wait, is due ([`super::due`]).
    Timeout {
        /// The waiting call's own job.
        job: JobId,
        /// The step, by its index in the call site's `timeouts`, counted from 0.
        step: usize,
    },
    /// The run has lost its home runner, with its worktree and unpushed commits, while `job`
    /// waited for it: a failover restart follows ([`super::failover`]).
    HomeLost {
        /// The job that waits for the home: a call job, or a `prepare`, that holds no lease.
        job: JobId,
    },
    /// The cancel path's job of a stopped run has ended, having undone what the work item owned:
    /// the run closes as `stopped` behind a `cancelled` interaction.
    CancelPath {
        /// The cancel path's job.
        job: JobId,
    },
}

/// A person's answer to an escalation that the step takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscalationAnswer {
    /// Run the work it waits for again.
    Continue,
    /// Run the work it waits for again, with the person's steer.
    Steer,
    /// Give up the work it waits for, and end the run as a `stop` without an `escalate` does.
    Cancel,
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
    /// A resource is still to be undone, yet no recorded result names it as made, so nothing
    /// can undo it; `None` names one the plan records.
    Unmade(Option<ResourceId>),
    /// The timeout step is not due by the state: it has fired, the call has no such step, or the
    /// call does not wait alone, for its answer or its event, as [`super::due`] says but for the
    /// time.
    NotDue {
        /// The waiting call's own job.
        job: JobId,
        /// The step.
        step: usize,
    },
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
            StepError::Unmade(resource) => write!(
                f,
                "no recorded result made the resource {resource:?}, which is still to be undone"
            ),
            StepError::NotDue { job, step } => {
                write!(f, "the timeout step {step} of {job:?} is not due")
            }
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

impl From<Unmade> for StepError {
    fn from(error: Unmade) -> StepError {
        match error {
            Unmade::View(error) => StepError::View(error),
            Unmade::Resource(ResourceRef::Stored(id)) => StepError::Unmade(Some(id)),
            Unmade::Resource(ResourceRef::New(_)) => StepError::Unmade(None),
        }
    }
}

impl From<PlaceError> for StepError {
    fn from(error: PlaceError) -> StepError {
        StepError::View(error.into())
    }
}

/// Runs the run of `state`, whose program is `program`, whose opening run is `opening` and whose
/// pull request is `subject`, from what has just `finished` to its next wait, and gives the plan;
/// or, for an answer to an escalation that nothing waits for while the run is closing,
/// [`Planned::Closing`]. An `await_event` call in a run without a `subject` records `failed`.
///
/// The same inputs always give the same result. An error leaves no plan.
pub fn step(
    program: &CompiledProgram,
    state: &RunState,
    opening: Option<&PreviousRun>,
    subject: Option<&Subject>,
    finished: &Finished,
) -> Result<Planned, StepError> {
    let mut plan = Plan::default();
    let inputs = Inputs {
        program,
        state,
        opening,
        subject,
    };
    match finished {
        Finished::Job(end) => inputs.job(&mut plan, end)?,
        Finished::Answered { interaction } => {
            let walk = inputs.walk(Some(interaction));
            walk.or_give_up(&mut plan, (), |plan| {
                Ok(walk.invocations().answered(plan, interaction)?)
            })?;
        }
        Finished::Spent { job } => inputs.spent(&mut plan, job)?,
        Finished::Escalation { escalation, answer } => {
            if inputs.escalation(&mut plan, escalation, *answer)? {
                return Ok(Planned::Closing);
            }
        }
        Finished::Timeout { job, step } => inputs.timeout(&mut plan, job, *step)?,
        Finished::HomeLost { job } => inputs.home_lost(&mut plan, job)?,
        Finished::CancelPath { job } => inputs.cancel_path_done(&mut plan, job)?,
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
pub(super) struct Inputs<'a> {
    pub(super) program: &'a CompiledProgram,
    pub(super) state: &'a RunState,
    pub(super) opening: Option<&'a PreviousRun>,
    pub(super) subject: Option<&'a Subject>,
}

impl<'a> Inputs<'a> {
    pub(super) fn walk<'s>(&self, finished: Option<&'s JobId>) -> Walk<'s>
    where
        'a: 's,
    {
        Walk {
            program: self.program,
            state: self.state,
            opening: self.opening,
            subject: self.subject,
            finished,
        }
    }

    /// The live job `job`.
    pub(super) fn live(&self, job: &JobId) -> Result<&'a LiveJob, StepError> {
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
            timed_out,
            ..
        } = &live.work
        else {
            return Err(StepError::UnknownJob(end.job.clone()));
        };
        if *late {
            return self.late(plan, end, live, frame, place, *assessment);
        }
        if *timed_out {
            return self.timed_out(plan, end, live, frame, place);
        }
        let mut end = end.clone();
        let walk = self.walk(Some(&live.id));
        let stored = FrameRef::Stored(frame.clone());
        if !assessment && rewind::is_default_place(&walk.view(plan), &stored, place)? {
            return self.default_rewind(plan, &walk, live, &end, frame, place);
        }
        let ended = matches!(end.result, JobResult::Outcome { .. } | JobResult::Status(_));
        if ended && !assessment && walk.is_waiting(plan, &stored, place)? {
            self.end_chains(plan, &walk, frame, place)?;
        }
        let mut unknown = None;
        if !assessment {
            self.give_owners(&walk, plan, &mut end, frame, place)?;
            unknown = self.unknown_outcome(&walk, plan, &mut end, &stored, place)?;
        }
        let first_result = plan.results.len();
        let advanced = walk.or_give_up(plan, Advanced::Goes, |plan| {
            Ok(walk.invocations().advance(plan, &end)?)
        })?;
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
        let failed = walk.run(plan, Item::Advanced(advanced))?;
        self.link_successors(plan, live)?;
        self.end_phase(plan, &walk, Some(live), failed)
    }

    /// The waiting call at `place` in `frame` has ended while a timeout chain of it runs, by a
    /// person's answer to a human call or an event that ends an event wait: the end ends the
    /// wait, and so the chain. Each active frame that a call of the
    /// chain entered is abandoned, and each live job of the chain ends through `end_job`: an
    /// unleased one is deleted and a leased one marked late, so that it ends without routing
    /// anything. An escalation the chain raised stays.
    fn end_chains(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        frame: &FrameId,
        place: &CallPlace,
    ) -> Result<(), StepError> {
        let stored = FrameRef::Stored(frame.clone());
        let entered: Vec<FrameRef> = {
            let view = walk.view(plan);
            view.frames()
                .filter(|of| {
                    view.frame(of).is_some_and(|seen| {
                        seen.state.status == FrameStatus::Active
                            && seen.entered_by.is_some_and(|(parent, at)| {
                                parent == stored && timeout::below_timeout(place, at)
                            })
                    })
                })
                .collect()
        };
        let endings = walk.endings();
        for chain_frame in entered {
            endings.abandon(plan, &chain_frame)?;
        }
        let jobs: Vec<JobId> = self
            .state
            .jobs
            .iter()
            .filter(|job| {
                matches!(
                    &job.work,
                    LiveWork::Call { frame: of, place: at, .. }
                        if of == frame && timeout::below_timeout(place, at)
                )
            })
            .map(|job| job.id.clone())
            .collect();
        for job in jobs {
            endings.end_job(plan, &job, DeletionReason::Withdrawn)?;
        }
        Ok(())
    }

    /// A waiting call has ended, by a person's answer to a human call or an event that ends an
    /// event wait, after a status left its timeout chain, while an enclosing handler acts for that
    /// status: the end comes late. Its result is recorded, marked late, and routes nothing; what
    /// the call owns goes to its frame, where a human call's assignment is released. The call jobs it held back, which would go on in the frame the
    /// status left, end through `end_job`, as the frame's ending would end them. The end phase
    /// follows.
    fn timed_out(
        &self,
        plan: &mut Plan,
        end: &JobEnd,
        live: &LiveJob,
        frame: &FrameId,
        place: &CallPlace,
    ) -> Result<(), StepError> {
        let walk = self.walk(Some(&end.job));
        self.late_result(plan, &walk, end, frame, place, false)?;
        let held: Vec<&JobId> = live
            .blocks
            .iter()
            .filter(|blocked| {
                self.state
                    .jobs
                    .iter()
                    .any(|job| job.id == **blocked && matches!(job.work, LiveWork::Call { .. }))
            })
            .collect();
        for job in held {
            walk.endings()
                .end_job(plan, job, DeletionReason::Withdrawn)?;
        }
        self.end_phase(plan, &walk, Some(live), None)
    }

    /// The job of a default rewind has ended. It records its result, and neither the routing of
    /// the call it undoes nor that call's hooks apply. A default rewind declares only `done`,
    /// which retires what it undoes; any other outcome is the status `failed`, and a status is a
    /// failed rewind. What the job made goes to the work item, an `assign` resource to the job's
    /// frame, and each escalation it reported blocks `release`.
    fn default_rewind(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        live: &LiveJob,
        end: &JobEnd,
        frame: &FrameId,
        place: &CallPlace,
    ) -> Result<(), StepError> {
        plan.finished = Some(Fate::Ended);
        let stored = FrameRef::Stored(frame.clone());
        let holder = place.holder(place.steps.len() - 1);
        let chain = rewind::chain_at(&walk.view(plan), &stored, holder)?;
        let path = walk.placed(plan, &stored, place)?.path;
        let mut result = PlannedResult {
            frame: stored,
            place: place.clone(),
            path,
            end: failed_end(StatusKey::Failed),
            read: end.bindings.read(),
            produced: Vec::new(),
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        };
        let mut status = Some(StatusKey::Failed);
        match &end.result {
            JobResult::Outcome {
                outcome,
                facts,
                made,
                ..
            } => {
                let first = plan.resources.len();
                for resource in made {
                    let owner = if resource.effect == ASSIGN {
                        Owner::Frame(frame.clone())
                    } else {
                        Owner::WorkItem
                    };
                    plan.resources.push(NewResource {
                        owner,
                        ..resource.clone()
                    });
                }
                result.made = (first..plan.resources.len()).collect();
                result.facts = facts.clone();
                if *outcome == Outcome::parse(DONE).expect("`done` is an outcome") {
                    result.end = ResultEnd::Outcome(outcome.clone());
                    status = None;
                }
            }
            JobResult::Status(key) => {
                result.end = failed_end(*key);
                status = Some(*key);
            }
            // A built-in's undo runs on the plane and never suspends; a suspension is no end it
            // declares.
            JobResult::Suspended => {}
        }
        let facts = result.facts.clone();
        plan.results.push(result);
        self.escalated(plan, &facts);
        let failed = match status {
            None => {
                walk.retire(plan, &chain)?;
                None
            }
            Some(status) => Some(Failed { chain, status }),
        };
        self.end_phase(plan, walk, Some(live), failed)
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
    /// interaction, while that job is live, else the job's frame; anything else the work item when
    /// the job belongs to a rewind chain, since nothing undoes a rewind, and the job's frame
    /// otherwise.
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
        let stored = FrameRef::Stored(frame.clone());
        let rewinding = rewind::root(&walk.view(plan), &stored, place)?.is_some();
        for resource in made.iter_mut() {
            resource.owner = match (&interaction, resource.effect == ASSIGN) {
                (Some(job), true) => Owner::Interaction(JobRef::Live(job.clone())),
                (_, false) if rewinding => Owner::WorkItem,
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
    /// batch. A planned assignment release is no such job, since only an `assign` waits for it.
    pub(super) fn link_successors(&self, plan: &mut Plan, live: &LiveJob) -> Result<(), StepError> {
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
            return Ok(());
        }
        let releases = self.planned_releases(plan)?;
        let is_call = |index: usize| {
            !releases.contains(&index)
                && plan
                    .jobs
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
        Ok(())
    }

    /// The indices of the assignment releases the plan inserts.
    fn planned_releases(&self, plan: &Plan) -> Result<Vec<usize>, StepError> {
        let view = self.walk(None).view(plan);
        let mut found = Vec::new();
        for (job, chain, _) in rewind::jobs(&view, None)? {
            if let RewindJob::New(index) = job
                && rewind::is_release(&view, &chain)?
            {
                found.push(index);
            }
        }
        Ok(found)
    }

    /// A late job has ended: its result is recorded, marked late, what it made goes where its
    /// frame's resources went, and no call of the run's own is planned. A late human call's own
    /// job that ends with an outcome or a status gives what it owns to its frame. Each escalation
    /// the late result names blocks the item's `release`, as an on-time one does. An
    /// assessment's late end records nothing, since its call is no longer wanted. Then the end
    /// phase runs, which may plan a rewind or a release, or close the run.
    fn late(
        &self,
        plan: &mut Plan,
        end: &JobEnd,
        live: &LiveJob,
        frame: &FrameId,
        place: &CallPlace,
        assessment: bool,
    ) -> Result<(), StepError> {
        let walk = self.walk(Some(&end.job));
        self.late_result(plan, &walk, end, frame, place, assessment)?;
        self.end_phase(plan, &walk, Some(live), None)
    }

    /// Records what a late job made, as [`Self::late`] says.
    fn late_result(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        end: &JobEnd,
        frame: &FrameId,
        place: &CallPlace,
        assessment: bool,
    ) -> Result<(), StepError> {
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
            LiveWork::Prepare | LiveWork::AwaitMerged | LiveWork::CancelPath | LiveWork::Other => {}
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

    /// The timeout step `step` of the waiting call whose own job is `job` fires: it is marked fired,
    /// the job stays as it is, and the step's chain runs from its start at the call's place, with
    /// no finished job. A chain that runs out leaves the call waiting; a control expression in it
    /// ends the call as `deadline` before it acts. The end phase follows. A step that the state
    /// does not let fall due is refused ([`StepError::NotDue`]).
    fn timeout(&self, plan: &mut Plan, job: &JobId, step: usize) -> Result<(), StepError> {
        let not_due = || StepError::NotDue {
            job: job.clone(),
            step,
        };
        let clocks = timeout::waiting(self.state, job)?.ok_or_else(not_due)?;
        if clocks.get(step).is_none_or(|clock| clock.fired) {
            return Err(not_due());
        }
        let LiveWork::Call { frame, place, .. } = &self.live(job)?.work else {
            return Err(StepError::UnknownJob(job.clone()));
        };
        plan.payloads.push(PayloadUpdate {
            job: job.clone(),
            change: PayloadChange::Fired(step),
        });
        let walk = self.walk(None);
        let item = Item::Chain {
            frame: FrameRef::Stored(frame.clone()),
            holder: place.clone(),
            chain: PlaceChain::Timeout(step),
            from: 0,
        };
        let failed = walk.run(plan, item)?;
        self.end_phase(plan, &walk, None, failed)
    }

    /// A person has answered the escalation `escalation`, and gives whether the answer is refused
    /// because the run is closing.
    ///
    /// A failed rewind's escalation, the one whose cause names its chain ([`rewind::failed_by`]),
    /// ends, also while the run is closing. On a `continue` or a `steer` it re-opens nothing: the
    /// jobs it blocks have never run, and its chain's rerun, planned behind it, becomes ready as
    /// its edges go. When no rerun could be planned, the end phase plans the chain again once no
    /// newer chain runs or is owed, and the chain that runs holds back the call jobs the
    /// escalation blocked. A `cancel` gives the chain up instead ([`Inputs::give_up_rewind`]).
    ///
    /// Any other escalation is waited for when it blocks a job other than the item's `release`:
    /// on a `continue` or a `steer` each such job is re-opened with its attempts reset, whether or
    /// not the run is closing, and a `cancel` gives them up ([`Inputs::give_up_kept`]). One that
    /// nothing waits for ends on every answer, and what it owns goes to the frame of the
    /// `escalate` call that raised it; while the run is closing it may hold the run's resources,
    /// so its answer is refused instead. The end phase follows a taken answer.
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
        let walk = self.walk(Some(escalation));
        if let Some(chain) = rewind::failed_by(&walk.view(plan), escalation)? {
            if answer == EscalationAnswer::Cancel {
                self.give_up_rewind(plan, live, &chain)?;
                return Ok(false);
            }
            plan.finished = Some(Fate::Ended);
            let held = self.held(plan, &walk, &live.blocks)?;
            self.end_phase_holding(plan, &walk, None, None, &held)?;
            return Ok(false);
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
        if answer == EscalationAnswer::Cancel && !waiting.is_empty() {
            self.give_up_kept(plan, live, &waiting)?;
            return Ok(false);
        }
        plan.finished = Some(Fate::Ended);
        // `continue` and `steer` re-open the work alike, and the steer reaches the job by its own
        // record. Every answer ends an escalation that nothing waits for alike.
        for job in &waiting {
            plan.reopened.push(Reopening {
                job: (*job).clone(),
                attempts: Attempts::Reset,
            });
        }
        if waiting.is_empty()
            && let Some(frame) = self.raised_in(escalation)
        {
            walk.endings().end_interaction(plan, escalation, frame)?;
        }
        self.end_phase(plan, &walk, None, None)?;
        Ok(false)
    }

    /// The end phase, after the walk, a late job's end, an escalation's answer or a failover, in
    /// this order: the escalation of a failed rewind, with its rerun planned behind it; the next
    /// rewind chain, when none is running and no unanswered escalation of a failed run names it;
    /// the edges by which the running chain holds back what waits for it; the releases of the `assign` resources that are due; the edges into each `assign` job the
    /// plan inserts; and, while the run is closing, [`super::Endings::close`].
    ///
    /// `finished` is the live job whose end the step handles, and `failed` the rewind chain that a
    /// status left in its walk.
    pub(super) fn end_phase(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        finished: Option<&LiveJob>,
        failed: Option<Failed>,
    ) -> Result<(), StepError> {
        let waiting = self.waiting(plan, walk, finished)?;
        self.end_phase_holding(plan, walk, finished, failed, &waiting)
    }

    /// The end phase, with `waiting` the live jobs that wait for the rewinds.
    fn end_phase_holding(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        finished: Option<&LiveJob>,
        failed: Option<Failed>,
        waiting: &[JobId],
    ) -> Result<(), StepError> {
        let mut started: Vec<Chain> = Vec::new();
        if let Some(failed) = failed {
            // Its rerun is planned with its escalation; when that fails at once too, the loop
            // does not start it a third time.
            started.push(failed.chain.clone());
            self.escalate_rewind(plan, walk, finished, waiting, failed)?;
        }
        let mut awaited = None;
        loop {
            let view = walk.view(plan);
            if rewind::running(&view, walk.finished)?.is_some() {
                break;
            }
            let Some(chain) = rewind::next(&view)? else {
                break;
            };
            // A chain whose failed run's escalation is still unanswered runs again only on its
            // answer, and the older chains wait behind it.
            if let Some(escalation) = rewind::awaiting(&view, &chain, walk.finished) {
                awaited = Some(escalation);
                break;
            }
            // A chain that ended at once without retiring, such as one whose resources the same
            // plan records, is not started again.
            if started.contains(&chain) {
                break;
            }
            started.push(chain.clone());
            let run = rewind::next_run(&view, &chain)?;
            if let Some(failed) = self.start(plan, walk, &chain, run)? {
                self.escalate_rewind(plan, walk, finished, waiting, failed)?;
            }
        }
        self.hold_back(plan, walk, waiting, awaited.as_ref())?;
        let due = rewind::due_releases(&walk.view(plan), walk.finished)?;
        for chain in due {
            let run = rewind::next_run(&walk.view(plan), &chain)?;
            let release = insert_default(plan, &chain, run);
            self.take_over_late_assign(plan, finished, &chain, release);
        }
        self.assign_edges(plan, walk)?;
        if plan.closing.is_some() || self.state.closing.is_some() {
            walk.endings().close(plan)?;
        }
        Ok(())
    }

    /// The live jobs that the finished job blocked, when it belongs to a rewind chain other than
    /// an assignment release: the call jobs, of no rewind chain, that wait for the rewinds. The
    /// item's `release`, a leased job and the jobs the plan deletes are left out.
    fn waiting(
        &self,
        plan: &Plan,
        walk: &Walk<'_>,
        finished: Option<&LiveJob>,
    ) -> Result<Vec<JobId>, StepError> {
        let Some(LiveJob {
            work: LiveWork::Call { frame, place, .. },
            blocks,
            ..
        }) = finished
        else {
            return Ok(Vec::new());
        };
        let view = walk.view(plan);
        let stored = FrameRef::Stored(frame.clone());
        let Some((chain, _)) = rewind::root(&view, &stored, place)? else {
            return Ok(Vec::new());
        };
        if rewind::is_release(&view, &chain)? {
            return Ok(Vec::new());
        }
        self.held(plan, walk, blocks)
    }

    /// The live call jobs of no rewind chain among `blocks`: those that a rewind chain's job, or
    /// a failed rewind's escalation, blocks wait for the rewinds. A leased job and the jobs the
    /// plan deletes are left out.
    fn held(
        &self,
        plan: &Plan,
        walk: &Walk<'_>,
        blocks: &[JobId],
    ) -> Result<Vec<JobId>, StepError> {
        let view = walk.view(plan);
        let mut found = Vec::new();
        for blocked in blocks {
            let Some(job) = self.state.jobs.iter().find(|job| job.id == *blocked) else {
                continue;
            };
            let LiveWork::Call { frame, place, .. } = &job.work else {
                continue;
            };
            let gone = plan.deletions.iter().any(|gone| gone.job == job.id);
            let stored = FrameRef::Stored(frame.clone());
            if job.leased || gone || rewind::root(&view, &stored, place)?.is_some() {
                continue;
            }
            found.push(job.id.clone());
        }
        Ok(found)
    }

    /// Starts the run `run` of `chain`: its first entry through the walk, or the default rewind's
    /// job. It gives the failure when a status leaves the chain at once.
    fn start(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        chain: &Chain,
        run: u32,
    ) -> Result<Option<Failed>, StepError> {
        if chain.default {
            insert_default(plan, chain, run);
            return Ok(None);
        }
        let item = Item::Chain {
            frame: chain.frame.clone(),
            holder: chain.holder.clone(),
            chain: PlaceChain::Rewind { run },
            from: 0,
        };
        walk.run(plan, item)
    }

    /// A status has left the rewind chain of `failed`: the plan inserts an escalation whose cause
    /// names the chain, which blocks `release`, and plans the chain's run again from its start
    /// under the next run number, behind that escalation. For a chain other than an assignment
    /// release, the escalation also blocks the jobs that wait for the rewinds, and, when the
    /// rerun's first entry fails at once too, so that no rerun is planned, the first call jobs the
    /// plan inserts outside a rewind chain; for a release, the rerun takes over the failed
    /// release's edges into the `assign` jobs that waited for it, and the escalation blocks them
    /// too.
    fn escalate_rewind(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        finished: Option<&LiveJob>,
        waiting: &[JobId],
        failed: Failed,
    ) -> Result<(), StepError> {
        let chain = failed.chain;
        let view = walk.view(plan);
        let release = rewind::is_release(&view, &chain)?;
        let run = rewind::next_run(&view, &chain)?;
        let escalation = plan.jobs.len();
        plan.jobs.push(NewJob {
            work: PlannedWork::Escalation {
                cause: rewind::failure_cause(&chain),
            },
            attempts: 0,
        });
        let blocker = EdgeEnd::Job(JobRef::New(escalation));
        add_edge(
            plan,
            EdgeEnd::Release,
            blocker.clone(),
            EdgeReason::Interaction,
        );
        let first = plan.jobs.len();
        // A rerun whose first entry fails again at once raises no further escalation: the first
        // one stands, blocking no job of the chain but what waits for the rewinds. Its cause names
        // the chain, so `rewind::failed_by` still knows it, and its answer's end phase, and no
        // other, plans the chain again, also while the run is closing.
        self.start(plan, walk, &chain, run)?;
        let heads = heads(plan, first);
        for head in &heads {
            let blocked = EdgeEnd::Job(JobRef::New(*head));
            add_edge(plan, blocked, blocker.clone(), EdgeReason::Interaction);
        }
        if heads.is_empty() && !release {
            // No rerun holds back what waits for the rewinds, so the escalation does.
            for blocked in self.held_back(plan, walk, waiting)? {
                add_edge(plan, blocked, blocker.clone(), EdgeReason::Interaction);
            }
        }
        let waits: Vec<JobId> = if release {
            let releases = finished.map(|live| live.blocks.as_slice()).unwrap_or(&[]);
            releases
                .iter()
                .filter(|blocked| {
                    self.state
                        .jobs
                        .iter()
                        .any(|job| job.id == **blocked && job.work != LiveWork::Release)
                        && !plan.deletions.iter().any(|gone| gone.job == **blocked)
                })
                .cloned()
                .collect()
        } else {
            waiting.to_vec()
        };
        for job in waits {
            let blocked = EdgeEnd::Job(JobRef::Live(job));
            add_edge(
                plan,
                blocked.clone(),
                blocker.clone(),
                EdgeReason::Interaction,
            );
            if release {
                for index in first..plan.jobs.len() {
                    let rerun = EdgeEnd::Job(JobRef::New(index));
                    add_edge(plan, blocked.clone(), rerun, EdgeReason::Pipeline);
                }
            }
        }
        Ok(())
    }

    /// Every job of the running rewind chain blocks each job that waits for the rewinds: the live
    /// jobs in `waiting`, and the first call job of each batch the plan inserts outside a rewind
    /// chain. When no chain runs because the next one waits for the answer to its failed run's
    /// escalation, `awaited`, that escalation blocks them instead.
    fn hold_back(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        waiting: &[JobId],
        awaited: Option<&JobId>,
    ) -> Result<(), StepError> {
        let view = walk.view(plan);
        let mut blockers = Vec::new();
        let mut reason = EdgeReason::Pipeline;
        if let Some(running) = rewind::running(&view, walk.finished)? {
            for (job, chain, _) in rewind::jobs(&view, walk.finished)? {
                if chain == running {
                    blockers.push(job);
                }
            }
        } else if let Some(escalation) = awaited {
            blockers.push(RewindJob::Live(escalation.clone()));
            reason = EdgeReason::Interaction;
        } else {
            return Ok(());
        }
        let blocked = self.held_back(plan, walk, waiting)?;
        for blocker in blockers {
            for waits in &blocked {
                let (blocker, stored) = match &blocker {
                    RewindJob::Live(id) => (EdgeEnd::Job(JobRef::Live(id.clone())), Some(id)),
                    RewindJob::New(index) => (EdgeEnd::Job(JobRef::New(*index)), None),
                };
                let linked = match (stored, waits) {
                    (Some(id), EdgeEnd::Job(JobRef::Live(waits))) => self
                        .state
                        .jobs
                        .iter()
                        .any(|job| job.id == *id && job.blocks.contains(waits)),
                    _ => false,
                };
                if !linked {
                    add_edge(plan, waits.clone(), blocker, reason);
                }
            }
        }
        Ok(())
    }

    /// What waits for the rewinds: the live jobs in `waiting`, and the first call job of each
    /// batch the plan inserts outside a rewind chain.
    fn held_back(
        &self,
        plan: &Plan,
        walk: &Walk<'_>,
        waiting: &[JobId],
    ) -> Result<Vec<EdgeEnd>, StepError> {
        let view = walk.view(plan);
        let mut rewinding = Vec::new();
        for (job, _, _) in rewind::jobs(&view, walk.finished)? {
            if let RewindJob::New(index) = job {
                rewinding.push(index);
            }
        }
        let mut blocked: Vec<EdgeEnd> = waiting
            .iter()
            .map(|job| EdgeEnd::Job(JobRef::Live(job.clone())))
            .collect();
        let calls: Vec<usize> = (0..plan.jobs.len())
            .filter(|index| !rewinding.contains(index))
            .filter(|index| matches!(plan.jobs[*index].work, PlannedWork::Call { .. }))
            .collect();
        for index in &calls {
            let follows = plan.edges.iter().any(|edge| {
                edge.blocked == EdgeEnd::Job(JobRef::New(*index))
                    && matches!(&edge.blocker, EdgeEnd::Job(JobRef::New(before)) if calls.contains(before))
            });
            if !follows {
                blocked.push(EdgeEnd::Job(JobRef::New(*index)));
            }
        }
        Ok(blocked)
    }

    /// When the finished job is a late `assign`, the release that the plan inserts at `release`
    /// for what it made takes over its edges into the `assign` jobs that waited for it.
    fn take_over_late_assign(
        &self,
        plan: &mut Plan,
        finished: Option<&LiveJob>,
        chain: &Chain,
        release: usize,
    ) {
        let Some(LiveJob {
            work:
                LiveWork::Call {
                    frame,
                    place,
                    late: true,
                    ..
                },
            blocks,
            ..
        }) = finished
        else {
            return;
        };
        if chain.frame != FrameRef::Stored(frame.clone()) || chain.holder != *place {
            return;
        }
        for blocked in blocks {
            let waits = self
                .state
                .jobs
                .iter()
                .any(|job| job.id == *blocked && matches!(job.work, LiveWork::Call { .. }));
            if waits && !plan.deletions.iter().any(|gone| gone.job == *blocked) {
                add_edge(
                    plan,
                    EdgeEnd::Job(JobRef::Live(blocked.clone())),
                    EdgeEnd::Job(JobRef::New(release)),
                    EdgeReason::Pipeline,
                );
            }
        }
    }

    /// Every `assign` job the plan inserts outside a rewind chain waits for each assignment
    /// release of the run, live or planned, and for each late `assign` that is still live.
    fn assign_edges(&self, plan: &mut Plan, walk: &Walk<'_>) -> Result<(), StepError> {
        let view = walk.view(plan);
        let mut assigns = Vec::new();
        for (index, job) in plan.jobs.iter().enumerate() {
            let PlannedWork::Call {
                frame,
                place,
                assessment: false,
                ..
            } = &job.work
            else {
                continue;
            };
            if rewind::root(&view, frame, place)?.is_none()
                && self.calls_assign(walk, plan, frame, place)?
            {
                assigns.push(index);
            }
        }
        if assigns.is_empty() {
            return Ok(());
        }
        let mut blockers = Vec::new();
        for (job, chain, _) in rewind::jobs(&view, walk.finished)? {
            if rewind::is_release(&view, &chain)? {
                blockers.push(match job {
                    RewindJob::Live(id) => EdgeEnd::Job(JobRef::Live(id)),
                    RewindJob::New(index) => EdgeEnd::Job(JobRef::New(index)),
                });
            }
        }
        for job in &self.state.jobs {
            let LiveWork::Call {
                frame,
                place,
                late: true,
                ..
            } = &job.work
            else {
                continue;
            };
            let gone = plan.deletions.iter().any(|gone| gone.job == job.id);
            let stored = FrameRef::Stored(frame.clone());
            if walk.finished != Some(&job.id)
                && !gone
                && self.calls_assign(walk, plan, &stored, place)?
            {
                blockers.push(EdgeEnd::Job(JobRef::Live(job.id.clone())));
            }
        }
        for assign in assigns {
            for blocker in &blockers {
                let blocked = EdgeEnd::Job(JobRef::New(assign));
                add_edge(plan, blocked, blocker.clone(), EdgeReason::Pipeline);
            }
        }
        Ok(())
    }

    /// Whether the call at `place` in `frame` is the built-in `assign`.
    fn calls_assign(
        &self,
        walk: &Walk<'_>,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<bool, StepError> {
        let placed = walk.placed(plan, frame, place)?;
        Ok(placed.occurrence.action.is_none() && placed.site.call.as_str() == ASSIGN)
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

/// The result end of a status the engine records itself.
fn failed_end(status: StatusKey) -> ResultEnd {
    ResultEnd::Status {
        status,
        cause: None,
    }
}

/// Inserts the job of the run `run` of the default rewind `chain`, at the place of the call that
/// made what it undoes with a `rewind` step at index 0, and gives its index. The end phase inserts
/// it itself, never through the invocation rules, so the hooks of that call never apply. It
/// carries no bindings, since the resources it undoes are found by the result that made them; it
/// runs on the plane, needs no worktree and is no assessment. It starts at 0 attempts, since no
/// job has run at a place of its run, and blocks `release`.
fn insert_default(plan: &mut Plan, chain: &Chain, run: u32) -> usize {
    let index = plan.jobs.len();
    plan.jobs.push(NewJob {
        work: PlannedWork::Call {
            frame: chain.frame.clone(),
            place: chain.place(run, 0),
            bindings: Bound::default(),
            executor: Executor::Plane,
            worktree: false,
            assessment: false,
            timeouts: Vec::new(),
            timeout: None,
            wait: None,
        },
        attempts: 0,
    });
    let job = EdgeEnd::Job(JobRef::New(index));
    add_edge(plan, EdgeEnd::Release, job, EdgeReason::Pipeline);
    index
}

/// Adds the edge by which `blocker` blocks `blocked`, unless the plan has it already.
fn add_edge(plan: &mut Plan, blocked: EdgeEnd, blocker: EdgeEnd, reason: EdgeReason) {
    let edge = NewEdge {
        blocked,
        blocker,
        reason,
    };
    if !plan.edges.contains(&edge) {
        plan.edges.push(edge);
    }
}

/// The first jobs of the batches the plan inserts from `first` on: those that no other job from
/// `first` on blocks.
fn heads(plan: &Plan, first: usize) -> Vec<usize> {
    (first..plan.jobs.len())
        .filter(|index| {
            !plan.edges.iter().any(|edge| {
                edge.blocked == EdgeEnd::Job(JobRef::New(*index))
                    && matches!(edge.blocker, EdgeEnd::Job(JobRef::New(before)) if before >= first)
            })
        })
        .collect()
}

/// Whether `action` is a human one; `None` is not.
pub(super) fn is_human_action(action: Option<&crate::pipeline::action::Action>) -> bool {
    matches!(
        action.map(|action| &action.impl_),
        Some(ActionImpl::Human { .. })
    )
}
