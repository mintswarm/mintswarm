//! How an invocation runs, as the section "How an invocation runs" of
//! `docs/architecture/pipeline-engine.md` states it: the jobs of one call, its hooks in the order
//! of `docs/architecture/pipelines.md` §6.2 and its own work, joined to the item's `prepare` and
//! `release`, and what happens as each of them ends.
//!
//! A call's hooks are planned ahead in two batches, each job blocked by the one before it through
//! a `pipeline` edge: its `before` hooks with its own work, and its `after` hooks once that work
//! has ended. A batch stops before a call whose own work is a sequence, whose binding fails, or
//! that is an `await_event` call that cannot wait ([`super::subject`]), and goes on when the jobs
//! before the stop have ended. The own work of a `check_verdict` call in
//! the mode `judged` or `shadow` is two jobs at the call's place, its assessment's and then its
//! own.
//!
//! Each rule appends to the step's plan and reads the run through a [`RunView`], so it sees what
//! the same plan has already added. A rule that refuses leaves the plan as it was.

use std::fmt;

use super::bind::{BindError, Binding, Bound, bind};
use super::ending::{EndingError, Endings, atomically};
use super::plan::{
    Attempts, DeletionReason, EdgeEnd, EdgeReason, Fate, FrameRef, JobRef, NewEdge, NewJob,
    NewResource, PayloadChange, PayloadUpdate, Plan, PlannedResult, PlannedWork, Reopening,
};
use super::record::{Ended, RecordError, record_outputs};
use super::results::charged_attempts;
use super::state::{
    Cause, InteractionKind, LiveJob, LiveWork, PreviousRun, ReportedFact, ResultEnd, RunState,
};
use super::subject::{Subject, Waits, event_wait, is_await_event};
use super::view::{RunView, ViewError};
use crate::ids::JobId;
use crate::pipeline::action::{Action, ActionImpl};
use crate::pipeline::builtins::{self, Executor};
use crate::pipeline::call::ChainEntry;
use crate::pipeline::load::{
    CallPlace, CompiledProgram, PlaceChain, PlaceError, PlaceStep, PlacedCall, RouteSource, Sha256,
};
use crate::pipeline::{CallPath, Duration, Name, Outcome, ParamArg, ParamValue, StatusKey};
use crate::records::Mode;

/// The built-in whose call may have an assessment.
const CHECK_VERDICT: &str = "check_verdict";

/// The param of a `check_verdict` call that names its assessment.
const ASSESSMENT: &str = "assessment";

/// The output of an assessment that holds its verdict.
const VERDICT: &str = "verdict";

/// The rules of an invocation, over one run.
#[derive(Debug, Clone, Copy)]
pub struct Invocations<'a> {
    /// The run's compiled program.
    pub program: &'a CompiledProgram,
    /// Its stored state.
    pub state: &'a RunState,
    /// The opening run, which `origin_run` reads; `None` when there is none.
    pub opening: Option<&'a PreviousRun>,
    /// The run's pull request, which an `await_event` call waits on; `None` when the run has
    /// none.
    pub subject: Option<&'a Subject>,
    /// The job whose end the step handles; `None` when it handles none. [`Invocations::advance`]
    /// refuses the end of any other job.
    pub finished: Option<&'a JobId>,
}

/// A call job that has ended, as the writer reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobEnd {
    /// The job.
    pub job: JobId,
    /// What it carried as the call's inputs, read from its payload, never a new binding.
    pub bindings: Bound,
    /// How it ended.
    pub result: JobResult,
}

/// How a call job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobResult {
    /// With an outcome.
    Outcome {
        /// The outcome.
        outcome: Outcome,
        /// Each output it produced, with the sha256 of its content.
        outputs: Vec<(Name, Sha256)>,
        /// The facts its built-in reported.
        facts: Vec<ReportedFact>,
        /// The resources it made, with the owners the caller gives them.
        made: Vec<NewResource>,
    },
    /// With a status.
    Status(StatusKey),
    /// It suspended, waiting for the interactions open on it.
    Suspended,
}

/// How an invocation goes on, which the step matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Advanced {
    /// It goes on by itself, with the jobs the plan added or the jobs already waiting.
    Goes,
    /// The next element is a sequence, whose frame the step enters for the call at `place`.
    Enter {
        /// The frame of the call.
        frame: FrameRef,
        /// The call's place.
        place: CallPlace,
    },
    /// The call at `place` has a recorded outcome, whose routing the step runs.
    Outcome {
        /// The frame of the call.
        frame: FrameRef,
        /// The call's place.
        place: CallPlace,
        /// The outcome.
        outcome: Outcome,
    },
    /// The call at `place` has a recorded status, whose routing the step runs: its own handler
    /// when it catches it, else, for a call that is no hook, on out of its call list.
    Status {
        /// The frame of the call.
        frame: FrameRef,
        /// The call's place.
        place: CallPlace,
        /// The status.
        status: StatusKey,
    },
    /// A suspended job stays.
    Kept,
}

/// What the rules refuse, before they change the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvocationError {
    /// The state does not fit the program.
    View(ViewError),
    /// A rule of a frame's ending refuses.
    Ending(EndingError),
    /// Binding refuses.
    Bind(BindError),
    /// Recording refuses.
    Record(RecordError),
    /// The work item has no live call job of this id, or no open interaction for an answer.
    UnknownJob(JobId),
    /// The job is not the one whose end the step handles.
    NotFinished(JobId),
    /// The job came late: its call is no longer wanted, and the step that handles its end records
    /// its result.
    Late(JobId),
    /// The place is no hook, so it stands in no batch.
    NotAHook(CallPlace),
    /// The call calls a built-in that has no signature.
    UnknownBuiltin(Name),
    /// The `check_verdict` call at this path names no assessment by a literal.
    NoAssessment(CallPath),
    /// The assessment job ended with an outcome but no `verdict` output to hand to its call's
    /// waiting job.
    NoVerdict(JobId),
    /// The bound `pr` of an `await_event` call is no `pr_ref` revision that the subject resolves:
    /// one of this content sha256, or, for `None`, an input bound to no revision.
    UnresolvedPr(Option<Sha256>),
}

impl fmt::Display for InvocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InvocationError::View(error) => write!(f, "{error}"),
            InvocationError::Ending(error) => write!(f, "{error}"),
            InvocationError::Bind(error) => write!(f, "{error}"),
            InvocationError::Record(error) => write!(f, "{error}"),
            InvocationError::UnknownJob(job) => {
                write!(f, "the work item has no such live job {job:?}")
            }
            InvocationError::NotFinished(job) => {
                write!(f, "{job:?} is not the job whose end the step handles")
            }
            InvocationError::Late(job) => write!(f, "the job {job:?} came late"),
            InvocationError::NotAHook(place) => write!(f, "the call at {place:?} is no hook"),
            InvocationError::UnknownBuiltin(name) => {
                write!(f, "the built-in `{name}` has no signature")
            }
            InvocationError::NoAssessment(path) => {
                write!(f, "the `check_verdict` call {path} names no assessment")
            }
            InvocationError::NoVerdict(job) => {
                write!(f, "the assessment {job:?} ended with no `verdict` output")
            }
            InvocationError::UnresolvedPr(Some(sha256)) => write!(
                f,
                "the subject resolves no pull request for the bound `pr` {}",
                sha256.0
            ),
            InvocationError::UnresolvedPr(None) => {
                write!(f, "the bound `pr` is no revision")
            }
        }
    }
}

impl std::error::Error for InvocationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            InvocationError::View(error) => Some(error),
            InvocationError::Ending(error) => Some(error),
            InvocationError::Bind(error) => Some(error),
            InvocationError::Record(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ViewError> for InvocationError {
    fn from(error: ViewError) -> InvocationError {
        InvocationError::View(error)
    }
}

impl From<PlaceError> for InvocationError {
    fn from(error: PlaceError) -> InvocationError {
        InvocationError::View(error.into())
    }
}

impl From<EndingError> for InvocationError {
    fn from(error: EndingError) -> InvocationError {
        InvocationError::Ending(error)
    }
}

impl From<BindError> for InvocationError {
    fn from(error: BindError) -> InvocationError {
        InvocationError::Bind(error)
    }
}

impl From<RecordError> for InvocationError {
    fn from(error: RecordError) -> InvocationError {
        InvocationError::Record(error)
    }
}

/// Which batch of its holder a hook stands in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Batch {
    /// The `before` hooks, then the holder's own work.
    Before,
    /// The `after` hooks, then the dispatch of the outcome they hold.
    After(Outcome),
}

/// What follows an element of a batch.
enum Next {
    /// A hook, whose own `before` hooks come first.
    Hook(CallPlace),
    /// The holder's own work.
    Own(CallPlace),
    /// The dispatch of the holder's outcome.
    Dispatch(CallPlace, Outcome),
    /// Nothing: the call is no hook, and what follows it is the step's.
    Nothing,
}

/// Where a walk stands.
enum Cursor {
    /// At a call, whose `before` hooks come before its own work.
    Call(CallPlace),
    /// At a call's own work.
    Own(CallPlace),
}

/// Where a walk stopped.
enum Stop {
    /// At a dispatch, or after a call that is no hook.
    End,
    /// Before the own work of a sequence.
    Sequence(CallPlace),
    /// At a call that cannot be made, which has the status `failed` with this cause: its binding
    /// fails, its assessment is not expanded, or it is an `await_event` call that cannot wait.
    Failed(CallPlace, Cause),
}

/// What a walk did.
struct Walked {
    /// Where it stopped.
    stop: Stop,
    /// The last job it planned, by its index in the plan; `None` when it planned none.
    last: Option<usize>,
}

/// The assessment of a `check_verdict` call.
enum Assessment {
    /// It runs as a job with this executor and worktree need.
    Job(Executor, bool),
    /// The loader does not expand it yet.
    Unexpanded(Name),
}

impl<'a> Invocations<'a> {
    /// Plans the call at `place` in `frame`: its `before` batch, its hooks' own `before` hooks
    /// first, then its own work, each job blocked by the one before it, every job blocking the
    /// item's `release`, and the first one waiting for a `prepare` that is live or planned.
    ///
    /// The walk stops before the own work of a sequence, before a call whose binding fails and
    /// before an `await_event` call that cannot wait, and goes on past a hook's own work to the
    /// next element of the batch around it. When nothing could be planned before the stop, it
    /// gives [`Advanced::Enter`] for a sequence, and records the status of a call that cannot be
    /// made, which then goes where that call's routing sends it. A `check_verdict` call whose assessment the loader does not expand fails before any of
    /// its hooks.
    pub fn plan_call(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Advanced, InvocationError> {
        atomically(plan, |plan| {
            let walked = self.walk(plan, frame, Cursor::Call(place.clone()))?;
            self.walked(plan, frame, walked)
        })
    }

    /// The call job `end.job`, the finished job, has ended as `end` says.
    ///
    /// - **An outcome of a call's own job** records its revisions and its result, then plans its
    ///   `after` batch, whose last job blocks each live job that the finished job blocked but the
    ///   item's `release`. With no `after` hook, the outcome is dispatched at once.
    /// - **An outcome of an assessment** records nothing, and hands the verdict's sha256 to the
    ///   call's waiting job. One without a `verdict` output is refused.
    /// - **A status** is recorded at the job's place. An assessment's waiting job is deleted
    ///   first, since the status is its call's. The call's routing then applies: its handler when
    ///   it catches the status, else, for a hook, [`Invocations::fail_batch`] of its holder.
    /// - **A suspension** keeps the job, records nothing and deletes nothing. Each open
    ///   interaction that blocks it and does not block the item's `release` gets that edge.
    ///
    /// The dispatch of an outcome at a hook whose routing for it is empty goes on with the batch
    /// ([`Invocations::go_on`]); every other is given to the step. A late job is refused.
    pub fn advance(&self, plan: &mut Plan, end: &JobEnd) -> Result<Advanced, InvocationError> {
        atomically(plan, |plan| self.advance_in(plan, end))
    }

    /// Goes on with the batch of the hook at `place` in `frame`, after the hook: it plans the
    /// next elements that are not live yet, or dispatches the outcome an `after` batch holds once
    /// it is done. The step calls it once a sequence hook's routing has run, and once a hook's own
    /// outcome or status chain has ended.
    pub fn go_on(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Advanced, InvocationError> {
        atomically(plan, |plan| self.go_on_in(plan, frame, place))
    }

    /// Plans the `after` batch for `outcome` of the call at `place` in `frame`, whose own work has
    /// ended outside a job: a sequence whose frame has left. With no `after` hook, the outcome is
    /// dispatched at once.
    pub fn ended_with(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
        outcome: &Outcome,
    ) -> Result<Advanced, InvocationError> {
        atomically(plan, |plan| self.after_batch(plan, frame, place, outcome))
    }

    /// A hook of the call at `place` in `frame` ended with `status`, which its own routing does
    /// not catch: the call's live unleased jobs of that batch, its own work included, are deleted
    /// as `withdrawn` with what goes with them ([`Endings::end_job`]), so a deleted human call
    /// gives its assignment to its frame. The call's status is recorded, with the `read` of its
    /// first result, else of binding it again, and its routing applies, one level up again when
    /// it is itself a hook. In an `after` batch the outcome still to be dispatched is dropped.
    pub fn fail_batch(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
        status: StatusKey,
    ) -> Result<Advanced, InvocationError> {
        atomically(plan, |plan| self.fail_batch_in(plan, frame, place, status))
    }

    /// The `answer` interaction `interaction`, the finished job, has been answered: it ends, what
    /// it owns goes to its call's frame, the frame of any call job it blocks, leased or not, and
    /// each unleased call job it blocks is re-opened with its attempts kept. The same job, with its payload and bindings, is then ready again once
    /// nothing else blocks it. Nothing is recorded, and no attempt is charged.
    pub fn answered(&self, plan: &mut Plan, interaction: &JobId) -> Result<(), InvocationError> {
        atomically(plan, |plan| self.answered_in(plan, interaction))
    }

    fn view<'p>(&self, plan: &'p Plan) -> RunView<'p>
    where
        'a: 'p,
    {
        RunView {
            program: self.program,
            state: self.state,
            plan,
            opening: self.opening,
        }
    }

    fn endings(&self) -> Endings<'a> {
        Endings {
            program: self.program,
            state: self.state,
            finished: self.finished,
        }
    }

    /// The call at `place` in `frame`.
    fn placed(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<PlacedCall<'a>, InvocationError> {
        let key = self.view(plan).program_key(frame)?;
        Ok(self.program.resolve_place(&key, place)?)
    }

    fn advance_in(&self, plan: &mut Plan, end: &JobEnd) -> Result<Advanced, InvocationError> {
        if self.finished != Some(&end.job) {
            return Err(InvocationError::NotFinished(end.job.clone()));
        }
        let live = self
            .state
            .jobs
            .iter()
            .find(|live| live.id == end.job)
            .ok_or_else(|| InvocationError::UnknownJob(end.job.clone()))?;
        let LiveWork::Call {
            frame,
            place,
            late,
            assessment,
            ..
        } = &live.work
        else {
            return Err(InvocationError::UnknownJob(end.job.clone()));
        };
        if *late {
            return Err(InvocationError::Late(end.job.clone()));
        }
        let frame = FrameRef::Stored(frame.clone());
        match &end.result {
            JobResult::Suspended => {
                plan.finished = Some(Fate::Kept);
                self.keep(plan, live);
                Ok(Advanced::Kept)
            }
            JobResult::Outcome { outputs, .. } if *assessment => {
                plan.finished = Some(Fate::Ended);
                let verdict = outputs.iter().find(|(name, _)| name.as_str() == VERDICT);
                let Some((_, sha256)) = verdict else {
                    return Err(InvocationError::NoVerdict(end.job.clone()));
                };
                for job in self.waiting(plan, live, &frame, place) {
                    plan.payloads.push(PayloadUpdate {
                        job,
                        change: PayloadChange::Verdict(sha256.clone()),
                    });
                }
                Ok(Advanced::Goes)
            }
            JobResult::Outcome {
                outcome,
                outputs,
                facts,
                made,
            } => {
                plan.finished = Some(Fate::Ended);
                let FrameRef::Stored(id) = &frame else {
                    return Err(ViewError::UnknownFrame(frame).into());
                };
                let ended = Ended {
                    frame: id,
                    place,
                    inputs: &end.bindings,
                    late: false,
                    outputs,
                };
                let produced = record_outputs(self.program, self.state, plan, &ended)?;
                let first = plan.resources.len();
                plan.resources.extend(made.iter().cloned());
                let path = self.placed(plan, &frame, place)?.path;
                plan.results.push(PlannedResult {
                    frame: frame.clone(),
                    place: place.clone(),
                    path,
                    end: ResultEnd::Outcome(outcome.clone()),
                    read: end.bindings.read(),
                    produced,
                    made: (first..plan.resources.len()).collect(),
                    facts: facts.clone(),
                    late: false,
                });
                let jobs_before = plan.jobs.len();
                let advanced = self.after_batch(plan, &frame, place, outcome)?;
                let last = (plan.jobs.len() > jobs_before).then(|| plan.jobs.len() - 1);
                if let Some(last) = last {
                    self.link_before_successors(plan, live, last);
                }
                Ok(advanced)
            }
            JobResult::Status(status) => {
                plan.finished = Some(Fate::Ended);
                if *assessment {
                    for job in self.waiting(plan, live, &frame, place) {
                        self.endings()
                            .end_job(plan, &job, DeletionReason::Withdrawn)?;
                    }
                }
                let path = self.placed(plan, &frame, place)?.path;
                plan.results.push(status_result(
                    &frame,
                    place,
                    path,
                    *status,
                    None,
                    end.bindings.read(),
                ));
                self.route_status(plan, &frame, place, *status)
            }
        }
    }

    /// The live call jobs of the call at `place` in `frame` that wait for its assessment `live`.
    fn waiting(
        &self,
        plan: &Plan,
        live: &LiveJob,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Vec<JobId> {
        self.live_jobs(plan)
            .filter(|job| live.blocks.contains(&job.id))
            .filter(|job| match &job.work {
                LiveWork::Call {
                    frame: of,
                    place: at,
                    assessment,
                    ..
                } => FrameRef::Stored(of.clone()) == *frame && at == place && !assessment,
                _ => false,
            })
            .map(|job| job.id.clone())
            .collect()
    }

    /// The live jobs of the item, but the finished job and those the plan deletes.
    fn live_jobs<'p>(&self, plan: &'p Plan) -> impl Iterator<Item = &'a LiveJob> + use<'a, 'p> {
        let finished = self.finished;
        self.state.jobs.iter().filter(move |job| {
            finished != Some(&job.id) && !plan.deletions.iter().any(|gone| gone.job == job.id)
        })
    }

    /// Keeps the suspended job `live`: each open interaction that blocks it and has no edge into
    /// the item's `release` gets one.
    fn keep(&self, plan: &mut Plan, live: &LiveJob) {
        let releases: Vec<&JobId> = self
            .live_jobs(plan)
            .filter(|job| job.work == LiveWork::Release)
            .map(|job| &job.id)
            .collect();
        let open: Vec<&JobId> = self
            .live_jobs(plan)
            .filter(|job| matches!(job.work, LiveWork::Interaction(_)))
            .filter(|job| job.blocks.contains(&live.id))
            .filter(|job| !job.blocks.iter().any(|blocked| releases.contains(&blocked)))
            .map(|job| &job.id)
            .collect();
        for interaction in open {
            let blocker = EdgeEnd::Job(JobRef::Live(interaction.clone()));
            let linked = plan
                .edges
                .iter()
                .any(|edge| edge.blocker == blocker && edge.blocked == EdgeEnd::Release);
            if !linked {
                plan.edges.push(NewEdge {
                    blocked: EdgeEnd::Release,
                    blocker,
                    reason: EdgeReason::Pipeline,
                });
            }
        }
    }

    /// The planned job `last` blocks each live job that `live` blocked, but the item's `release`.
    fn link_before_successors(&self, plan: &mut Plan, live: &LiveJob, last: usize) {
        let successors: Vec<JobId> = live
            .blocks
            .iter()
            .filter(|blocked| {
                !self
                    .state
                    .jobs
                    .iter()
                    .any(|job| job.id == **blocked && job.work == LiveWork::Release)
            })
            .cloned()
            .collect();
        for blocked in successors {
            plan.edges.push(NewEdge {
                blocked: EdgeEnd::Job(JobRef::Live(blocked)),
                blocker: EdgeEnd::Job(JobRef::New(last)),
                reason: EdgeReason::Pipeline,
            });
        }
    }

    /// Plans the `after` batch for `outcome` of the call at `place`, or dispatches the outcome at
    /// once when it has no `after` hook.
    fn after_batch(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
        outcome: &Outcome,
    ) -> Result<Advanced, InvocationError> {
        let placed = self.placed(plan, frame, place)?;
        let batch = Batch::After(outcome.clone());
        match hooks(&placed, place, &batch).into_iter().next() {
            Some(first) => {
                let walked = self.walk(plan, frame, Cursor::Call(first))?;
                self.walked(plan, frame, walked)
            }
            None => self.dispatch(plan, frame, place, outcome),
        }
    }

    /// Dispatches `outcome` at the call at `place`: a hook whose routing for it is empty lets
    /// its batch go on, and every other dispatch is the step's.
    fn dispatch(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
        outcome: &Outcome,
    ) -> Result<Advanced, InvocationError> {
        if hook_of(place).is_some() {
            let placed = self.placed(plan, frame, place)?;
            let routed = placed
                .occurrence
                .routing
                .outcomes
                .get(outcome)
                .is_some_and(|route| !route.chain.0.is_empty());
            if !routed {
                return self.go_on_in(plan, frame, place);
            }
        }
        Ok(Advanced::Outcome {
            frame: frame.clone(),
            place: place.clone(),
            outcome: outcome.clone(),
        })
    }

    fn go_on_in(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Advanced, InvocationError> {
        if hook_of(place).is_none() {
            return Err(InvocationError::NotAHook(place.clone()));
        }
        let (cursor, live) = match self.next(plan, frame, place)? {
            Next::Hook(hook) => {
                let live = self.is_live(plan, frame, &hook, true);
                (Cursor::Call(hook), live)
            }
            Next::Own(holder) => {
                let live = self.is_live(plan, frame, &holder, false);
                (Cursor::Own(holder), live)
            }
            Next::Dispatch(holder, outcome) => {
                return self.dispatch(plan, frame, &holder, &outcome);
            }
            Next::Nothing => return Err(InvocationError::NotAHook(place.clone())),
        };
        if live {
            return Ok(Advanced::Goes);
        }
        let walked = self.walk(plan, frame, cursor)?;
        self.walked(plan, frame, walked)
    }

    /// Whether a job of the call at `place` in `frame` is live or planned: one of its own work,
    /// or with `below`, also one of a call below it.
    fn is_live(&self, plan: &Plan, frame: &FrameRef, place: &CallPlace, below: bool) -> bool {
        let matches = |at: &CallPlace| {
            at == place
                || (below
                    && at.pass == place.pass
                    && at.site == place.site
                    && at.steps.starts_with(&place.steps))
        };
        let live = self.live_jobs(plan).any(|job| match &job.work {
            LiveWork::Call {
                frame: of, place, ..
            } => FrameRef::Stored(of.clone()) == *frame && matches(place),
            _ => false,
        });
        live || plan.jobs.iter().any(|job| match &job.work {
            PlannedWork::Call {
                frame: of, place, ..
            } => of == frame && matches(place),
            _ => false,
        })
    }

    /// What follows the call at `place` in its batch.
    fn next(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        place: &CallPlace,
    ) -> Result<Next, InvocationError> {
        let Some((holder, batch)) = hook_of(place) else {
            return Ok(Next::Nothing);
        };
        let placed = self.placed(plan, frame, &holder)?;
        let list = hooks(&placed, &holder, &batch);
        let at = list.iter().position(|hook| hook == place);
        let Some(at) = at else {
            return Err(PlaceError::UnknownStep(place.steps.len().saturating_sub(1)).into());
        };
        Ok(match (list.get(at + 1), batch) {
            (Some(hook), _) => Next::Hook(hook.clone()),
            (None, Batch::Before) => Next::Own(holder),
            (None, Batch::After(outcome)) => Next::Dispatch(holder, outcome),
        })
    }

    /// Plans the jobs from `cursor` on, each blocked by the one before it, until a stop.
    fn walk(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        mut cursor: Cursor,
    ) -> Result<Walked, InvocationError> {
        let mut last = None;
        loop {
            cursor = match cursor {
                Cursor::Call(place) => {
                    let placed = self.placed(plan, frame, &place)?;
                    if let Some(Assessment::Unexpanded(action)) = self.assessment(&placed)? {
                        let cause = Cause::UnexpandedAssessment { action };
                        return Ok(Walked {
                            stop: Stop::Failed(place, cause),
                            last,
                        });
                    }
                    match hooks(&placed, &place, &Batch::Before).into_iter().next() {
                        Some(hook) => Cursor::Call(hook),
                        None => Cursor::Own(place),
                    }
                }
                Cursor::Own(place) => {
                    let placed = self.placed(plan, frame, &place)?;
                    if placed.expands.is_some() {
                        return Ok(Walked {
                            stop: Stop::Sequence(place),
                            last,
                        });
                    }
                    let bound = match bind(&self.view(plan), frame, &place)? {
                        Binding::Bound(bound) => bound,
                        Binding::Failed(cause) => {
                            return Ok(Walked {
                                stop: Stop::Failed(place, cause),
                                last,
                            });
                        }
                    };
                    let wait = match event_wait(&placed, &bound, self.subject)? {
                        Waits::No => None,
                        Waits::Wait(wait) => Some(wait),
                        Waits::Fails(cause) => {
                            return Ok(Walked {
                                stop: Stop::Failed(place, cause),
                                last,
                            });
                        }
                    };
                    let attempts = charged_attempts(&self.view(plan), frame, &place);
                    let assessment = self.assessment(&placed)?;
                    if let Some(Assessment::Job(executor, worktree)) = assessment {
                        let work = PlannedWork::Call {
                            frame: frame.clone(),
                            place: place.clone(),
                            bindings: bound.clone(),
                            executor,
                            worktree,
                            assessment: true,
                            timeouts: Vec::new(),
                            timeout: None,
                            wait: None,
                        };
                        last = Some(self.insert(plan, work, attempts, last));
                    }
                    let (executor, worktree) = executor_of(&placed)?;
                    let (timeouts, timeout) = timeouts_of(&placed);
                    let work = PlannedWork::Call {
                        frame: frame.clone(),
                        place: place.clone(),
                        bindings: bound,
                        executor,
                        worktree,
                        assessment: false,
                        timeouts,
                        timeout,
                        wait,
                    };
                    last = Some(self.insert(plan, work, attempts, last));
                    match self.next(plan, frame, &place)? {
                        Next::Hook(hook) => Cursor::Call(hook),
                        Next::Own(holder) => Cursor::Own(holder),
                        Next::Dispatch(..) | Next::Nothing => {
                            return Ok(Walked {
                                stop: Stop::End,
                                last,
                            });
                        }
                    }
                }
            };
        }
    }

    /// Inserts the job `work`, which blocks the item's `release` and waits for `predecessor`, or
    /// without one for a `prepare`: the newest the plan inserts, else a live one that the plan
    /// does not delete. It gives the job's index.
    fn insert(
        &self,
        plan: &mut Plan,
        work: PlannedWork,
        attempts: u32,
        predecessor: Option<usize>,
    ) -> usize {
        let index = plan.jobs.len();
        plan.jobs.push(NewJob { work, attempts });
        let job = EdgeEnd::Job(JobRef::New(index));
        plan.edges.push(NewEdge {
            blocked: EdgeEnd::Release,
            blocker: job.clone(),
            reason: EdgeReason::Pipeline,
        });
        let blocker = match predecessor {
            Some(before) => Some(EdgeEnd::Job(JobRef::New(before))),
            None => self.prepare_pending(plan),
        };
        if let Some(blocker) = blocker {
            plan.edges.push(NewEdge {
                blocked: job,
                blocker,
                reason: EdgeReason::Pipeline,
            });
        }
        index
    }

    /// The `prepare` a batch's first job waits for: the newest one the plan inserts, by its
    /// index, else [`EdgeEnd::Prepare`] while a live one stands that the plan does not delete;
    /// `None` when there is neither.
    fn prepare_pending(&self, plan: &Plan) -> Option<EdgeEnd> {
        let planned = plan
            .jobs
            .iter()
            .rposition(|job| matches!(job.work, PlannedWork::Prepare { .. }));
        match planned {
            Some(index) => Some(EdgeEnd::Job(JobRef::New(index))),
            None => self
                .live_jobs(plan)
                .any(|job| job.work == LiveWork::Prepare)
                .then_some(EdgeEnd::Prepare),
        }
    }

    /// What follows a walk: [`Advanced::Goes`] when it planned a job, else what its stop says.
    fn walked(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        walked: Walked,
    ) -> Result<Advanced, InvocationError> {
        if walked.last.is_some() {
            return Ok(Advanced::Goes);
        }
        match walked.stop {
            Stop::End => Ok(Advanced::Goes),
            Stop::Sequence(place) => Ok(Advanced::Enter {
                frame: frame.clone(),
                place,
            }),
            Stop::Failed(place, cause) => {
                let read = match &cause {
                    Cause::UnexpandedAssessment { .. }
                    | Cause::NoSubject
                    | Cause::UnsupportedEvent { .. }
                    | Cause::ForeignPr { .. } => match bind(&self.view(plan), frame, &place)? {
                        Binding::Bound(bound) => bound.read(),
                        Binding::Failed(_) => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                let path = self.placed(plan, frame, &place)?.path;
                plan.results.push(status_result(
                    frame,
                    &place,
                    path,
                    StatusKey::Failed,
                    Some(cause),
                    read,
                ));
                self.route_status(plan, frame, &place, StatusKey::Failed)
            }
        }
    }

    /// Where the status `status` of the call at `place`, recorded already, goes: to its handler
    /// when its routing catches it, else, for a hook, to the holder's batch, else to the step.
    fn route_status(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
        status: StatusKey,
    ) -> Result<Advanced, InvocationError> {
        let placed = self.placed(plan, frame, place)?;
        let caught = placed
            .occurrence
            .routing
            .statuses
            .get(&status)
            .is_some_and(|route| route.source != RouteSource::Unrouted);
        match hook_of(place) {
            Some((holder, _)) if !caught => self.fail_batch_in(plan, frame, &holder, status),
            _ => Ok(Advanced::Status {
                frame: frame.clone(),
                place: place.clone(),
                status,
            }),
        }
    }

    fn fail_batch_in(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        place: &CallPlace,
        status: StatusKey,
    ) -> Result<Advanced, InvocationError> {
        let batch: Vec<JobId> = self
            .live_jobs(plan)
            .filter(|job| match &job.work {
                LiveWork::Call {
                    frame: of,
                    place: at,
                    ..
                } => FrameRef::Stored(of.clone()) == *frame && in_batch(place, at),
                _ => false,
            })
            .map(|job| job.id.clone())
            .collect();
        for job in batch {
            self.endings()
                .end_job(plan, &job, DeletionReason::Withdrawn)?;
        }
        let first = self
            .view(plan)
            .results()
            .find(|result| {
                !result.late
                    && result.frame == *frame
                    && result.place == place
                    && matches!(result.end, ResultEnd::Outcome(_) | ResultEnd::Status { .. })
            })
            .map(|result| result.read.to_vec());
        let read = match first {
            Some(read) => read,
            None => match bind(&self.view(plan), frame, place)? {
                Binding::Bound(bound) => bound.read(),
                Binding::Failed(_) => Vec::new(),
            },
        };
        let path = self.placed(plan, frame, place)?.path;
        plan.results
            .push(status_result(frame, place, path, status, None, read));
        self.route_status(plan, frame, place, status)
    }

    fn answered_in(&self, plan: &mut Plan, interaction: &JobId) -> Result<(), InvocationError> {
        let unknown = || InvocationError::UnknownJob(interaction.clone());
        let live = self
            .state
            .jobs
            .iter()
            .find(|job| job.id == *interaction)
            .ok_or_else(unknown)?;
        if !matches!(
            live.work,
            LiveWork::Interaction(None | Some(InteractionKind::Answer))
        ) {
            return Err(unknown());
        }
        if self.finished != Some(interaction) {
            return Err(InvocationError::NotFinished(interaction.clone()));
        }
        plan.finished = Some(Fate::Ended);
        let mut owner = None;
        for blocked in &live.blocks {
            let call = self.state.jobs.iter().find(|job| job.id == *blocked);
            let Some(LiveJob {
                leased,
                work: LiveWork::Call { frame, .. },
                ..
            }) = call
            else {
                continue;
            };
            owner.get_or_insert(frame);
            if *leased {
                continue;
            }
            plan.reopened.push(Reopening {
                job: blocked.clone(),
                attempts: Attempts::Keep,
            });
        }
        if let Some(frame) = owner {
            self.endings().end_interaction(plan, interaction, frame)?;
        }
        Ok(())
    }

    /// The assessment of the call `placed`, when it is a `check_verdict` call in the mode
    /// `judged` or `shadow`; `None` for any other call.
    fn assessment(&self, placed: &PlacedCall<'_>) -> Result<Option<Assessment>, InvocationError> {
        if placed.occurrence.action.is_some() || placed.site.call.as_str() != CHECK_VERDICT {
            return Ok(None);
        }
        let mode = placed
            .occurrence
            .verdict
            .as_ref()
            .and_then(|verdict| verdict.mode.as_ref())
            .map(|mode| mode.value);
        if !matches!(mode, Some(Mode::Judged | Mode::Shadow)) {
            return Ok(None);
        }
        let none = || InvocationError::NoAssessment(placed.path.clone());
        let (_, value) = placed
            .site
            .params
            .iter()
            .find(|(name, _)| name.as_str() == ASSESSMENT)
            .ok_or_else(none)?;
        let named = match value {
            ParamArg::Text(ParamValue::Value(named)) => named,
            ParamArg::Text(ParamValue::Param(param)) => {
                return Err(BindError::Unsubstituted(param.0.clone()).into());
            }
            ParamArg::Setting(_) | ParamArg::Other(_) => return Err(none()),
        };
        let name = Name::parse(named).map_err(|_| none())?;
        let Some(action) = self.program.actions.get(&name) else {
            return Ok(Some(Assessment::Unexpanded(name)));
        };
        if !expanded(action) {
            return Ok(Some(Assessment::Unexpanded(name)));
        }
        let (executor, worktree) = executor_of_action(action);
        Ok(Some(Assessment::Job(executor, worktree)))
    }
}

/// Whether the loader expands the assessment `action` already: no sequence, and with no hook
/// and no load-time parameter.
fn expanded(action: &Action) -> bool {
    !matches!(action.impl_, ActionImpl::Sequence { .. })
        && action.before.0.is_empty()
        && action.after.0.is_empty()
        && action.params.is_empty()
}

/// The executor of the job of `placed`, and whether it needs the run's worktree.
pub(super) fn executor_of(placed: &PlacedCall<'_>) -> Result<(Executor, bool), InvocationError> {
    match &placed.occurrence.action {
        Some(action) => Ok(executor_of_action(action)),
        None => builtins::signature(placed.site.call.as_str())
            .map(|signature| (signature.executor, signature.worktree))
            .ok_or_else(|| InvocationError::UnknownBuiltin(placed.site.call.clone())),
    }
}

/// What the own job of `placed` carries of its call site's timeouts: for a waiting call, a human
/// call or an `await_event` call, the durations of its timeout steps, in order, and for an agent
/// or a command call its attempt timeout. Any other built-in carries neither.
fn timeouts_of(placed: &PlacedCall<'_>) -> (Vec<Duration>, Option<Duration>) {
    if is_await_event(placed) {
        let steps = placed.site.timeouts.iter().map(|step| step.after).collect();
        return (steps, None);
    }
    match placed
        .occurrence
        .action
        .as_ref()
        .map(|action| &action.impl_)
    {
        Some(ActionImpl::Human { .. }) => {
            let steps = placed.site.timeouts.iter().map(|step| step.after).collect();
            (steps, None)
        }
        Some(ActionImpl::Agent { .. } | ActionImpl::Command { .. }) => {
            (Vec::new(), placed.site.timeout)
        }
        Some(ActionImpl::Sequence { .. }) | None => (Vec::new(), None),
    }
}

/// The executor of a job of `action`, and whether it needs the run's worktree: an agent and a
/// command run on the runner in the worktree, and a human call is a person's.
fn executor_of_action(action: &Action) -> (Executor, bool) {
    match action.impl_ {
        ActionImpl::Agent { .. } | ActionImpl::Command { .. } => (Executor::Runner, true),
        ActionImpl::Human { .. } => (Executor::Interactive, false),
        // A sequence runs no job of its own; its calls do.
        ActionImpl::Sequence { .. } => (Executor::Plane, false),
    }
}

/// The holder of the hook at `place` and the batch it stands in; `None` when it is no hook.
fn hook_of(place: &CallPlace) -> Option<(CallPlace, Batch)> {
    let last = place.steps.last()?;
    let batch = match &last.chain {
        PlaceChain::SiteBefore | PlaceChain::ActionBefore => Batch::Before,
        PlaceChain::SiteAfter { outcome } | PlaceChain::ActionAfter { outcome } => {
            Batch::After(outcome.clone())
        }
        _ => return None,
    };
    Some((place.holder(place.steps.len() - 1), batch))
}

/// Whether the call job at `at` belongs to the batch of the call at `holder`: its own work, or a
/// call below one of its hooks.
fn in_batch(holder: &CallPlace, at: &CallPlace) -> bool {
    if at == holder {
        return true;
    }
    at.pass == holder.pass
        && at.site == holder.site
        && at.steps.starts_with(&holder.steps)
        && at.steps.get(holder.steps.len()).is_some_and(|step| {
            matches!(
                step.chain,
                PlaceChain::SiteBefore
                    | PlaceChain::ActionBefore
                    | PlaceChain::SiteAfter { .. }
                    | PlaceChain::ActionAfter { .. }
            )
        })
}

/// The places of the hooks of `placed`, the call at `place`, in `batch`, in hook order: for
/// `before` the call site's, then the action's; for `after` the action's, then the call site's,
/// each holding the outcome to dispatch.
fn hooks(placed: &PlacedCall<'_>, place: &CallPlace, batch: &Batch) -> Vec<CallPlace> {
    let action = placed.occurrence.action.as_ref();
    let chains = match batch {
        Batch::Before => [
            (Some(&placed.site.before), PlaceChain::SiteBefore),
            (
                action.map(|action| &action.before),
                PlaceChain::ActionBefore,
            ),
        ],
        Batch::After(outcome) => [
            (
                action.map(|action| &action.after),
                PlaceChain::ActionAfter {
                    outcome: outcome.clone(),
                },
            ),
            (
                Some(&placed.site.after),
                PlaceChain::SiteAfter {
                    outcome: outcome.clone(),
                },
            ),
        ],
    };
    let mut found = Vec::new();
    for (chain, step) in chains {
        let Some(chain) = chain else {
            continue;
        };
        for (index, entry) in chain.0.iter().enumerate() {
            if let ChainEntry::Call(_) = entry {
                let mut hook = place.clone();
                hook.steps.push(PlaceStep {
                    chain: step.clone(),
                    index,
                });
                found.push(hook);
            }
        }
    }
    found
}

/// The result `status` of the call at `place` in `frame`, with its cause and what it read.
fn status_result(
    frame: &FrameRef,
    place: &CallPlace,
    path: CallPath,
    status: StatusKey,
    cause: Option<Cause>,
    read: Vec<super::revision::RevisionRef>,
) -> PlannedResult {
    PlannedResult {
        frame: frame.clone(),
        place: place.clone(),
        path,
        end: ResultEnd::Status { status, cause },
        read,
        produced: Vec::new(),
        made: Vec::new(),
        facts: Vec::new(),
        late: false,
    }
}
