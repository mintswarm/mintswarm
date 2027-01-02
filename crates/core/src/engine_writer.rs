//! The engine writer: it loads a pipeline run's state, calls the engine step and writes the
//! step's plan, together with the end of the finished job, in one locked transaction under the
//! run's fence (`docs/architecture/pipeline-engine.md`, "How a plan meets the queue").
//!
//! [`EngineWriter::write`] takes what has finished ([`Finish`]) for a work item, and, under the job
//! queue's lock:
//!
//! 1. finds the item's active run and its fence, or answers [`Written::NoActiveRun`];
//! 2. reads the run's compiled program by its sha256 through the blob store, once per writer;
//! 3. loads the run ([`load`]) and turns the input into what the step takes;
//! 4. calls `engine::step`, and passes on [`Written::Closing`] when the step does not take an
//!    answer while the run is closing;
//! 5. resolves the plan into ordered writes ([`resolve`]), refusing an unreadable document of a
//!    kind with a summary, which fails the attempt as an invalid output ([`Written::OutputFailed`]);
//! 6. applies them ([`apply`]), ending the finished job in its place, and makes a console session's
//!    continued grants last.
//!
//! Nothing is written for an answer that is refused, a run that is closing or an item without an
//! active run: the transaction rolls back. Every error rolls it back too.
//!
//! The body is two parts, so that a caller loads the run once: `active_in` finds the active run
//! and its fence, reads its program and loads it (steps 1 to 3), and `step_in` turns the input
//! into the step's and writes its plan (steps 3 to 6).
//!
//! [`EngineWriter::answer`] and [`EngineWriter::answer_in`] ([`answer`]) end a human call or an
//! escalation by an outcome a person gives: they decide it with
//! `mintswarm_domain::interaction::outcome::decide` and write it as a [`Finish::Answer`] on the
//! run they loaded, in the writer's own locked transaction or in the caller's.
//!
//! Every write of a plan also coalesces a `reconcile_pull` for the pull request of each
//! `approve_pr` call it makes answerable, freed of its last `before` hook or opened with none, so
//! that `reconcile_pull` finds a review given while the call was blocked ([`observed`]). The same
//! module gives `reconcile_pull` the open `approve_pr` call of a pull request and ends it, as the
//! handler's `ReviewedCalls`.
//!
//! [`EngineWriter::enter`] ends a work item's leased `pin` with what `engine::entry` gives, in one
//! locked transaction of its own ([`enter`]): it admits the run and writes its root frame and first
//! jobs, writes an escalation, or deletes the item's `prepare` and `release`, and re-pins an item
//! whose pins do not cover its program. It takes the issue's facts as a value, read beforehand, and
//! reads no tracker and no repository.
//!
//! Only tests call the writer until #1253: the assigner and the executors would pick up the jobs
//! it inserts. A [`Finish::HomeLost`] comes from the report of the runs that have lost their home
//! runner, [`PgJobQueue::lost_homes`], and its plan's `home_waits` have their stamps cleared in
//! the same transaction.

mod answer;
#[cfg(all(test, feature = "pg-tests"))]
mod answer_test;
mod apply;
mod convert;
#[cfg(test)]
mod convert_test;
mod enter;
#[cfg(all(test, feature = "pg-tests"))]
mod entry_test;
#[cfg(all(test, feature = "pg-tests"))]
mod harness_test;
#[cfg(all(test, feature = "pg-tests"))]
mod home_loss_test;
mod load;
mod observed;
#[cfg(all(test, feature = "pg-tests"))]
mod observed_test;
mod resolve;
#[cfg(test)]
mod resolve_test;
#[cfg(all(test, feature = "pg-tests"))]
mod scripted_test;
#[cfg(all(test, feature = "pg-tests"))]
mod writer_test;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use mintswarm_domain::engine::{
    EntryError, EscalationAnswer, Finished as StepInput, JobEnd, JobResult, LiveWork, PlaneTime,
    Planned, StepError, due, step,
};
use mintswarm_domain::ids::{Fence, InteractionId, IssueNumber, JobId, ProjectId, ResourceId};
use mintswarm_domain::interaction::{AnswerRefusal, InteractionEnding};
use mintswarm_domain::pipeline::load::{CompiledProgram, Sha256};
use mintswarm_domain::pipeline::{Name, Outcome, StatusKey};
use mintswarm_domain::queue::RetryDecision;
use mintswarm_proto::job::interaction::{Answer, Answered};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Completed, ContinueFor, Fenced, Job, JobScope, LoggedOutcome, RetrySettings,
};
use mintswarm_proto::job::v1::InteractionKind;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::Value;

use self::apply::{Applied, Authority, EndOf, Target, apply};
use self::convert::{CallPayload, ConvertError, is_call};
use self::load::{Loaded, load_in};
use self::resolve::{Context, Finished, Refusal, resolve};
use crate::blob::BlobStore;
use crate::item_dag::TrackedItemsError;
use crate::pins::{PgPins, PgPinsError};
use crate::queue::{LockedTx, PgJobQueue, PgJobQueueError, TxError, TxFailure};
use crate::runs::{PgRuns, PgRunsError};

/// When the next timeout step of the human call `job` falls, as [`CallPayload::next_timeout`]
/// counts it from the job's `open_since`; `None` for a job of another kind and for one whose
/// payload is no call payload.
pub(crate) fn human_call_deadline(job: &Job) -> Option<std::time::SystemTime> {
    if job.kind != Kind::Interaction(InteractionKind::HumanCall) {
        return None;
    }
    CallPayload::from_value(&job.payload)
        .ok()?
        .next_timeout(job.open_since)
}

/// What has finished, for the writer.
#[derive(Debug, Clone)]
pub(crate) enum Finish {
    /// A leased job ended under its fence: a call job, the cancel path's job among them.
    Leased {
        /// The job.
        job: JobId,
        /// Its lease's fence.
        fence: Fence,
        /// How it ended; [`JobResult::Suspended`] when it suspended.
        end: JobResult,
        /// The attempt's usage.
        usage: Value,
        /// The console session that completes it and receives the continued grants.
        continue_for: Option<ContinueFor>,
    },
    /// An observed fact ended a call job that holds no lease.
    Observed {
        /// The job.
        job: JobId,
        /// How it ended.
        result: JobResult,
    },
    /// A job spent its retries.
    Exhausted {
        /// The job.
        job: JobId,
    },
    /// A job was refused, never to run again.
    Refused {
        /// The job.
        job: JobId,
    },
    /// A person answered an interaction.
    Answer {
        /// The interaction.
        interaction: InteractionId,
        /// The answer.
        answer: Answer,
        /// How the interaction ends: `answered` or `observed`.
        ending: InteractionEnding,
        /// What a human call's answer produced, each output with its sha256.
        outputs: Vec<(Name, Sha256)>,
    },
    /// A timeout step of a waiting human call is due.
    Timeout {
        /// The human call's job.
        job: JobId,
        /// The step.
        step: usize,
    },
    /// The run lost its home runner while `job` waited for it.
    HomeLost {
        /// The job.
        job: JobId,
    },
}

/// What a write did.
#[derive(Debug, PartialEq)]
pub(crate) enum Written {
    /// The finished job's end and the whole plan committed.
    Committed {
        /// The ids of the frames the plan entered.
        frames: Vec<crate::runs::FrameId>,
        /// The ids of the jobs the plan inserted.
        jobs: Vec<JobId>,
        /// The continued grants, for a leased job ended with `continue_for`.
        completed: Option<Completed>,
    },
    /// The work item has no active run; nothing was written.
    NoActiveRun,
    /// The run is closing and the step does not take the answer; nothing was written.
    Closing,
    /// The answer was refused; nothing was written.
    Refused(AnswerRefusal),
    /// A document of the finished attempt did not read: only the attempt's failure was written.
    OutputFailed(Fenced<RetryDecision>),
}

/// Why a write failed. Every error rolls the transaction back.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriterError {
    /// The job queue failed or refused.
    #[error("the job queue failed")]
    Queue(#[source] PgJobQueueError),
    /// The run's tables failed or refused.
    #[error("the run's tables failed")]
    Runs(#[source] PgRunsError),
    /// The pins failed.
    #[error("the pins failed")]
    Pins(#[source] PgPinsError),
    /// The locked transaction failed.
    #[error("the locked transaction failed")]
    Tx(#[source] TxError),
    /// The blob store failed.
    #[error("the blob store failed: {0}")]
    Blobs(String),
    /// The run's program is not stored, or does not read.
    #[error("the program {0} is not stored or does not read")]
    Program(String),
    /// A stored value is not of the engine's form.
    #[error(transparent)]
    Stored(#[from] ConvertError),
    /// The engine step refuses.
    #[error("the engine step refuses")]
    Engine(#[source] StepError),
    /// The plan names what it does not add, or the step's input does not fit the item.
    #[error("the plan does not fit: {0}")]
    Step(String),
    /// The job is not among the item's live jobs.
    #[error("the work item has no live job {0:?}")]
    UnknownJob(JobId),
    /// The job's end is no input of the step: a `prepare`'s own completion, for example.
    #[error("the end of {0:?} is no input of the engine step")]
    NotAStepInput(JobId),
    /// A job outside any call was refused; what that does is the step's to settle.
    #[error("{0:?} was refused outside a call")]
    RefusedOutsideCall(JobId),
    /// The timeout step is not due.
    #[error("the timeout step {step} of {job:?} is not due")]
    NotDue {
        /// The human call's job.
        job: JobId,
        /// The step.
        step: usize,
    },
    /// A result reads a revision the write does not know.
    #[error("the revision {0} is not known")]
    UnknownRevision(String),
    /// A resource of the item would be left owned by a job the write removed.
    #[error("resources would be owned by a removed job: {0:?}")]
    DanglingOwner(Vec<ResourceId>),
    /// A document of an output does not read, and no attempt holds the output.
    #[error("a document does not read: {0}")]
    Document(String),
    /// The answered interaction's record is of another work item.
    #[error("the interaction {0:?} is of another work item")]
    OtherItem(InteractionId),
    /// The work item of a `pin` that entry ends has no pins.
    #[error("the work item has no pins")]
    NoPins,
    /// Another run owns the work item's key, so entry admits no run.
    #[error("another run owns the work item")]
    Owned,
    /// The run entry refuses.
    #[error("the run entry refuses")]
    Entry(#[source] EntryError),
    /// A write that only a run makes, in a plan that admits none.
    #[error("the {0} write needs a run, and the plan admits none")]
    NoRun(&'static str),
    /// A run the write reads is not stored.
    #[error("the run {0:?} is not stored")]
    UnknownRun(crate::runs::RunId),
    /// An answer by an outcome was given to an interaction of a kind that takes none, such as a
    /// question set's: another path answers it.
    #[error("an interaction of the kind {0:?} is not answered by an outcome")]
    NoOutcomes(InteractionKind),
    /// The work-item DAG's pull rows failed.
    #[error("the work-item DAG failed")]
    Items(#[source] TrackedItemsError),
}

impl From<TrackedItemsError> for WriterError {
    fn from(error: TrackedItemsError) -> Self {
        Self::Items(error)
    }
}

impl From<PgJobQueueError> for WriterError {
    fn from(error: PgJobQueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<PgRunsError> for WriterError {
    fn from(error: PgRunsError) -> Self {
        Self::Runs(error)
    }
}

impl From<PgPinsError> for WriterError {
    fn from(error: PgPinsError) -> Self {
        Self::Pins(error)
    }
}

impl From<TxError> for WriterError {
    fn from(error: TxError) -> Self {
        Self::Tx(error)
    }
}

impl TxFailure for WriterError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Queue(error) => error.keeps_session(),
            Self::Runs(error) => error.keeps_session(),
            Self::Pins(error) => error.keeps_session(),
            Self::Tx(error) => TxFailure::keeps_session(error),
            Self::Items(error) => error.keeps_session(),
            _ => true,
        }
    }
}

/// What a write's body asks of its transaction. A caller that runs a body in its own transaction
/// rolls it back on [`Ending::Rollback`].
#[derive(Debug, PartialEq)]
pub(crate) enum Ending {
    /// Commit, and give this.
    Commit(Written),
    /// Roll back, and give this.
    Rollback(Written),
}

/// The engine writer over the job queue's database, the blob store that holds the compiled
/// programs and the documents, and the retry settings an attempt fails under.
pub(crate) struct EngineWriter<B> {
    queue: PgJobQueue,
    blobs: B,
    retries: RetrySettings,
    /// The decoded programs, by sha256; a program never changes under its sha256.
    programs: Mutex<HashMap<String, Arc<CompiledProgram>>>,
}

impl<B: BlobStore> EngineWriter<B> {
    /// The writer over `queue` and `blobs`, failing attempts under `retries`.
    pub(crate) fn new(queue: PgJobQueue, blobs: B, retries: RetrySettings) -> Self {
        Self {
            queue,
            blobs,
            retries,
            programs: Mutex::new(HashMap::new()),
        }
    }

    /// The blob store.
    pub(crate) fn blobs(&self) -> &B {
        &self.blobs
    }

    /// Writes what `finish` says has finished for the work item of `project` and `issue`, with
    /// the plan the step gives for it, in one locked transaction. It writes to the item's active
    /// run; the end of a `pin`, which starts one, is [`EngineWriter::enter`]'s.
    pub(crate) async fn write(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        finish: Finish,
    ) -> Result<Written, WriterError> {
        let tx = self.queue.begin_locked().await?;
        match self.write_in(&tx, project, issue, finish).await {
            Ok(Ending::Commit(written)) => tx.finish(Ok(written)).await,
            Ok(Ending::Rollback(written)) => {
                tx.rollback().await?;
                Ok(written)
            }
            Err(error) => tx.finish(Err(error)).await,
        }
    }

    /// The compiled program stored under `sha256`.
    async fn program(&self, sha256: &str) -> Result<Arc<CompiledProgram>, WriterError> {
        if let Some(program) = self.cached(sha256) {
            return Ok(program);
        }
        let bytes = self
            .blobs
            .get(sha256)
            .await
            .map_err(|error| WriterError::Blobs(error.to_string()))?
            .ok_or_else(|| WriterError::Program(sha256.to_owned()))?;
        let program = CompiledProgram::from_canonical_bytes(&bytes)
            .map_err(|_| WriterError::Program(sha256.to_owned()))?;
        let program = Arc::new(program);
        if let Ok(mut programs) = self.programs.lock() {
            programs.insert(sha256.to_owned(), Arc::clone(&program));
        }
        Ok(program)
    }

    /// The program cached under `sha256`.
    fn cached(&self, sha256: &str) -> Option<Arc<CompiledProgram>> {
        self.programs.lock().ok()?.get(sha256).cloned()
    }

    /// The body of [`EngineWriter::write`] in `tx`: [`EngineWriter::active_in`], then
    /// [`EngineWriter::step_in`].
    async fn write_in(
        &self,
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        finish: Finish,
    ) -> Result<Ending, WriterError> {
        let Some(active) = self.active_in(tx, project, issue).await? else {
            return Ok(Ending::Rollback(Written::NoActiveRun));
        };
        self.step_in(tx, active, project, issue, finish).await
    }

    /// The active run of the work item of `project` and `issue` in `tx`, with its fence, its
    /// program and its loaded state; `None` when the item has no active run.
    async fn active_in(
        &self,
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
    ) -> Result<Option<Active>, WriterError> {
        let Some((run, fence)) = PgRuns::active_run_in(tx, project, issue).await? else {
            return Ok(None);
        };
        let program = self.program(&run.run.program_sha256).await?;
        let item = PgJobQueue::item_jobs_in(tx, project, issue).await?;
        let loaded = load_in(tx, &run, item, project, issue).await?;
        Ok(Some(Active {
            run,
            fence,
            program,
            loaded,
        }))
    }

    /// Turns `finish` into the step's input for the `active` run, calls the step and writes its
    /// plan in `tx`.
    async fn step_in(
        &self,
        tx: &LockedTx,
        active: Active,
        project: &ProjectId,
        issue: &IssueNumber,
        finish: Finish,
    ) -> Result<Ending, WriterError> {
        let Active {
            run,
            fence,
            program,
            mut loaded,
        } = active;
        let input = match self.input(tx, &loaded, (project, issue), finish).await? {
            Ok(input) => input,
            Err(written) => return Ok(Ending::Rollback(written)),
        };
        let planned = step(
            &program,
            &loaded.state,
            loaded.opening.as_ref(),
            // The writer loads no subject yet (#2412), so an `await_event` call fails with
            // `no_subject`.
            None,
            &input.step,
        )
        .map_err(WriterError::Engine)?;
        let plan = match planned {
            Planned::Plan(plan) => plan,
            Planned::Closing => return Ok(Ending::Rollback(Written::Closing)),
        };
        self.write_plan_in(
            tx,
            Scope {
                authority: Authority::Run {
                    run: &run,
                    fence: &fence,
                },
                project,
                issue,
            },
            &program,
            &mut loaded,
            &plan,
            input.finished,
            input.end,
        )
        .await
    }

    /// Resolves and applies `plan` under the authority of `scope`, for the run loaded as
    /// `loaded`, with `finished` ending as `end` says, then makes the continued grants.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one write, each read once"
    )]
    async fn write_plan_in(
        &self,
        tx: &LockedTx,
        scope: Scope<'_>,
        program: &CompiledProgram,
        loaded: &mut Loaded,
        plan: &mintswarm_domain::engine::Plan,
        finished: Finished,
        end: EndOf,
    ) -> Result<Ending, WriterError> {
        let Scope {
            authority,
            project,
            issue,
        } = scope;
        let bases = if plan.clear_home {
            match loaded.item.jobs.iter().find_map(|job| match &job.scope {
                JobScope::Item(item) => Some(item.clone()),
                _ => None,
            }) {
                Some(item) => Some(PgPins::bases_in(tx, &item).await?),
                None => None,
            }
        } else {
            None
        };
        let context = Context {
            program,
            loaded,
            finished: &finished,
            bases: bases.as_ref(),
            item: (project, issue),
            admitted: matches!(authority, Authority::Run { .. }),
        };
        let writes = match resolve(plan, &context, &self.blobs).await? {
            Ok(writes) => writes,
            Err(Refusal::Document(reason)) => {
                return self.output_failed(tx, &end, reason).await;
            }
        };
        let target = Target {
            authority,
            project,
            issue,
            item: &loaded.item,
        };
        let mut ids = std::mem::take(&mut loaded.ids);
        let Applied {
            frames,
            jobs,
            ended,
            refused,
        } = apply(tx, &target, writes, end, &mut ids).await?;
        loaded.ids = ids;
        if let Some(refusal) = refused {
            return Ok(Ending::Rollback(Written::Refused(refusal)));
        }
        self.plan_observed_in(tx, (project, issue), program, loaded, plan, &frames)
            .await?;
        let completed = match ended {
            Some(ended) => Some(self.queue.continue_in(tx, ended, &jobs).await?),
            None => None,
        };
        Ok(Ending::Commit(Written::Committed {
            frames,
            jobs,
            completed,
        }))
    }

    /// Applies the hand-built `writes` to the work item's active run under `fence`, the fence the
    /// caller gives in place of the one the owner row holds, as the apply phase applies a
    /// resolved plan: the tests' stale fences.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) async fn apply_set(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        fence: &crate::runs::RunFence,
        writes: Vec<self::resolve::Write>,
    ) -> Result<Written, WriterError> {
        let tx = self.queue.begin_locked().await?;
        let body = async {
            let Some((run, _)) = PgRuns::active_run_in(&tx, project, issue).await? else {
                return Ok(Written::NoActiveRun);
            };
            let item = PgJobQueue::item_jobs_in(&tx, project, issue).await?;
            let mut loaded = load_in(&tx, &run, item, project, issue).await?;
            let target = Target {
                authority: Authority::Run { run: &run, fence },
                project,
                issue,
                item: &loaded.item,
            };
            let mut ids = std::mem::take(&mut loaded.ids);
            let applied = apply(&tx, &target, writes, EndOf::Nothing, &mut ids).await?;
            Ok(Written::Committed {
                frames: applied.frames,
                jobs: applied.jobs,
                completed: None,
            })
        };
        let written = body.await;
        tx.finish(written).await
    }

    /// Writes the plan `make` gives for the loaded run of the work item, with `finished` ending
    /// as `end` says, as [`EngineWriter::write`] writes a step's: the tests' entry and hand-built
    /// plans.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) async fn write_plan(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        make: impl FnOnce(&CompiledProgram, &Loaded) -> mintswarm_domain::engine::Plan,
        finished: Finished,
        end: EndOf,
    ) -> Result<Written, WriterError> {
        let tx = self.queue.begin_locked().await?;
        let body = async {
            let Some((run, fence)) = PgRuns::active_run_in(&tx, project, issue).await? else {
                return Ok(Ending::Rollback(Written::NoActiveRun));
            };
            let program = self.program(&run.run.program_sha256).await?;
            let item = PgJobQueue::item_jobs_in(&tx, project, issue).await?;
            let mut loaded = load_in(&tx, &run, item, project, issue).await?;
            let plan = make(&program, &loaded);
            let scope = Scope {
                authority: Authority::Run {
                    run: &run,
                    fence: &fence,
                },
                project,
                issue,
            };
            self.write_plan_in(&tx, scope, &program, &mut loaded, &plan, finished, end)
                .await
        };
        match body.await {
            Ok(Ending::Commit(written)) => tx.finish(Ok(written)).await,
            Ok(Ending::Rollback(written)) => {
                tx.rollback().await?;
                Ok(written)
            }
            Err(error) => tx.finish(Err(error)).await,
        }
    }

    /// Fails the attempt whose output did not read, as an invalid output.
    async fn output_failed(
        &self,
        tx: &LockedTx,
        end: &EndOf,
        reason: String,
    ) -> Result<Ending, WriterError> {
        let EndOf::Leased { fence, usage, .. } = end else {
            return Err(WriterError::Document(reason));
        };
        let failure = AttemptFailure::from(AttemptOutcomeKind::InvalidOutput);
        let decided = PgJobQueue::fail_in(
            tx,
            fence,
            failure,
            usage,
            |kind| self.retries.for_kind(kind),
            None,
        )
        .await?;
        Ok(Ending::Commit(Written::OutputFailed(decided)))
    }

    /// The step's input for `finish`, with what the resolver and the apply phase need of it; or
    /// what the write gives, rolled back: the refusal of an answer the interaction does not take,
    /// and no active run for an interaction that a run other than the loaded one opened.
    async fn input(
        &self,
        tx: &LockedTx,
        loaded: &Loaded,
        (project, issue): (&ProjectId, &IssueNumber),
        finish: Finish,
    ) -> Result<Result<Input, Written>, WriterError> {
        let live = |job: &JobId| {
            loaded
                .state
                .jobs
                .iter()
                .find(|live| live.id == *job)
                .ok_or_else(|| WriterError::UnknownJob(job.clone()))
        };
        let call = |job: &JobId| -> Result<Option<CallPayload>, WriterError> {
            let stored = loaded
                .jobs
                .get(job)
                .ok_or_else(|| WriterError::UnknownJob(job.clone()))?;
            if !is_call(stored.kind) || !matches!(live(job)?.work, LiveWork::Call { .. }) {
                return Ok(None);
            }
            Ok(Some(CallPayload::from_value(&stored.payload)?))
        };
        let ended = |job: &JobId, payload: &CallPayload, result: JobResult| {
            StepInput::Job(JobEnd {
                job: job.clone(),
                bindings: payload.bindings.clone(),
                result,
            })
        };
        let finished_call = |job: &JobId, payload: &CallPayload, attempt| Finished {
            job: Some(job.clone()),
            attempt,
            call: Some((payload.frame.clone(), payload.place.clone())),
        };
        let failed = || JobResult::Status(StatusKey::Failed);
        let input = match finish {
            Finish::Leased {
                job,
                fence,
                end,
                usage,
                continue_for,
            } => {
                let stored = loaded
                    .jobs
                    .get(&job)
                    .ok_or_else(|| WriterError::UnknownJob(job.clone()))?;
                if !stored.fence_matches(&fence) {
                    return Err(PgJobQueueError::Refused(crate::queue::JobRefusal::Stale).into());
                }
                let outcome = match end {
                    JobResult::Suspended => LoggedOutcome::Suspended,
                    _ => LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                };
                let (step, finished) = match call(&job)? {
                    Some(payload) => (
                        ended(&job, &payload, end),
                        finished_call(&job, &payload, Some(fence.attempt.clone())),
                    ),
                    None if live(&job)?.work == LiveWork::CancelPath => (
                        StepInput::CancelPath { job: job.clone() },
                        Finished {
                            job: Some(job.clone()),
                            attempt: Some(fence.attempt.clone()),
                            call: None,
                        },
                    ),
                    None => return Err(WriterError::NotAStepInput(job)),
                };
                Input {
                    step,
                    finished,
                    end: EndOf::Leased {
                        fence,
                        outcome,
                        usage,
                        continue_for,
                    },
                }
            }
            Finish::Observed { job, result } => {
                let payload = call(&job)?.ok_or_else(|| WriterError::NotAStepInput(job.clone()))?;
                Input {
                    step: ended(&job, &payload, result),
                    finished: finished_call(&job, &payload, None),
                    end: EndOf::Unleased { job },
                }
            }
            Finish::Exhausted { job } => match call(&job)? {
                Some(payload) => Input {
                    step: ended(&job, &payload, failed()),
                    finished: finished_call(&job, &payload, None),
                    end: EndOf::Unleased { job },
                },
                None => {
                    live(&job)?;
                    Input {
                        step: StepInput::Spent { job: job.clone() },
                        finished: Finished {
                            job: Some(job.clone()),
                            attempt: None,
                            call: None,
                        },
                        end: EndOf::Unleased { job },
                    }
                }
            },
            Finish::Refused { job } => match call(&job)? {
                Some(payload) => Input {
                    step: ended(&job, &payload, failed()),
                    finished: finished_call(&job, &payload, None),
                    end: EndOf::Unleased { job },
                },
                None => return Err(WriterError::RefusedOutsideCall(job)),
            },
            Finish::Answer {
                interaction,
                answer,
                ending,
                outputs,
            } => {
                let record = match PgJobQueue::answerable_in(tx, &interaction).await? {
                    Answered::Accepted(record) => record,
                    Answered::Refused(refusal) => return Ok(Err(Written::Refused(refusal))),
                };
                if record.project != *project || record.issue.as_ref() != Some(issue) {
                    return Err(WriterError::OtherItem(interaction));
                }
                // An interaction that outlived its run is answered as having none.
                if record
                    .run
                    .as_ref()
                    .is_some_and(|run| *run != loaded.state.run)
                {
                    return Ok(Err(Written::NoActiveRun));
                }
                let job = record.job.clone();
                let step = match record.kind {
                    InteractionKind::HumanCall => {
                        let payload =
                            call(&job)?.ok_or_else(|| WriterError::NotAStepInput(job.clone()))?;
                        let outcome = answer
                            .outcome
                            .as_deref()
                            .and_then(|outcome| Outcome::parse(outcome).ok())
                            .ok_or_else(|| WriterError::NotAStepInput(job.clone()))?;
                        let step = ended(
                            &job,
                            &payload,
                            JobResult::Outcome {
                                outcome,
                                outputs,
                                facts: Vec::new(),
                                made: Vec::new(),
                            },
                        );
                        return Ok(Ok(Input {
                            step,
                            finished: finished_call(&job, &payload, None),
                            end: EndOf::Answer {
                                interaction,
                                answer,
                                ending,
                            },
                        }));
                    }
                    InteractionKind::Answer => StepInput::Answered {
                        interaction: job.clone(),
                    },
                    InteractionKind::Escalation => {
                        let answer = match answer.outcome.as_deref() {
                            Some("continue") => EscalationAnswer::Continue,
                            Some("steer") => EscalationAnswer::Steer,
                            Some("cancel") => EscalationAnswer::Cancel,
                            _ => return Err(WriterError::NotAStepInput(job)),
                        };
                        StepInput::Escalation {
                            escalation: job.clone(),
                            answer,
                        }
                    }
                    _ => return Err(WriterError::NotAStepInput(job)),
                };
                Input {
                    step,
                    finished: Finished {
                        job: Some(job),
                        attempt: None,
                        call: None,
                    },
                    end: EndOf::Answer {
                        interaction,
                        answer,
                        ending,
                    },
                }
            }
            Finish::Timeout { job, step } => {
                let stored = loaded
                    .jobs
                    .get(&job)
                    .ok_or_else(|| WriterError::UnknownJob(job.clone()))?;
                let now = PgJobQueue::clock_in(tx).await?;
                let seconds = |at: std::time::SystemTime| {
                    PlaneTime(
                        at.duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |since| since.as_secs()),
                    )
                };
                let due = due(
                    &loaded.state,
                    &job,
                    Some(seconds(stored.open_since)),
                    seconds(now),
                )
                .map_err(WriterError::Engine)?;
                if due != Some(step) {
                    return Err(WriterError::NotDue { job, step });
                }
                Input {
                    step: StepInput::Timeout { job, step },
                    finished: Finished::default(),
                    end: EndOf::Nothing,
                }
            }
            Finish::HomeLost { job } => Input {
                step: StepInput::HomeLost { job },
                finished: Finished::default(),
                end: EndOf::Nothing,
            },
        };
        Ok(Ok(input))
    }
}

/// What a write is made under, and its work item.
#[derive(Clone, Copy)]
struct Scope<'a> {
    authority: Authority<'a>,
    project: &'a ProjectId,
    issue: &'a IssueNumber,
}

/// A work item's active run, as a write loads it once.
struct Active {
    /// The run's row.
    run: crate::runs::RunRow,
    /// Its fence.
    fence: crate::runs::RunFence,
    /// Its compiled program.
    program: Arc<CompiledProgram>,
    /// Its loaded state.
    loaded: Loaded,
}

/// The step's input, with what the resolver and the apply phase need of it.
struct Input {
    step: StepInput,
    finished: Finished,
    end: EndOf,
}
