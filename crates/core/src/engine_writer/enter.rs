//! The entry write: a leased `pin` ends with what `engine::entry` gives for its work item, in one
//! locked transaction (`docs/architecture/pipeline-engine.md`, "How a run enters").
//!
//! In order, under the job queue's lock, [`EngineWriter::enter`]:
//!
//! 1. checks that the `pin` is a live `pin` job of the item, leased under the given fence;
//! 2. reads the item's pins ([`PgPins::get_in`]), and the program they record through the blob
//!    store, or the empty program when they record none;
//! 3. re-pins the item when the rows do not cover the program ([`rows_cover_program`]): it ends
//!    the `pin`, clears the pins and inserts a new `pin` naming the same rematched run, which blocks
//!    `prepare` and `release`, and writes nothing else;
//! 4. loads the entry's state under a minted run id ([`load_entry_in`]), with the run the `pin`
//!    names as the rematched run, and calls `engine::entry` with the issue's facts it was given;
//! 5. on a run, admits it under the minted id with its lineage and the work item's ownership, its
//!    definitions digest computed from the pin rows ([`definitions_digest`]) and its program's
//!    sha256 from the pins, binds the item's live `prepare` to it, and writes the plan under the
//!    run's fence; on an escalation or no run, writes the plan under the item's own authority,
//!    whose records name no run.
//!
//! It reads no tracker and no repository: the facts are read beforehand, outside the lock. Every
//! error rolls the transaction back, a key that another run owns ([`WriterError::Owned`])
//! included, so the `pin` stays leased.

use mintswarm_domain::engine::{
    EdgeEnd, EdgeReason, Entered, Entry, Fate, IssueFacts, JobRef, NewEdge, NewJob, Plan,
    PlannedWork, entry,
};
use mintswarm_domain::ids::{Fence, IssueNumber, JobId, ProjectId, WorkItemId};
use mintswarm_domain::pipeline::load::CompiledProgram;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobScope, LoggedOutcome};
use mintswarm_proto::job::v1::JobKind;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use uuid::Uuid;

use super::apply::{Authority, EndOf};
use super::convert::{rematched_of, run_id, stored_run};
use super::load::{Loaded, load_entry_in};
use super::resolve::Finished;
use super::{Ending, EngineWriter, Scope, WriterError, Written};
use crate::blob::BlobStore;
use crate::pins::{PgPins, definitions_digest, rows_cover_program};
use crate::queue::{JobRefusal, LockedTx, PgJobQueue, PgJobQueueError};
use crate::runs::{self, NewRun, OwnerKey, PgRuns, SubjectKind, TriggerKind};

/// A leased `pin` that has finished: its job, its lease's fence and the attempt's usage.
#[derive(Debug, Clone)]
pub(crate) struct PinEnd {
    /// The job.
    pub(crate) job: JobId,
    /// Its lease's fence.
    pub(crate) fence: Fence,
    /// The attempt's usage.
    pub(crate) usage: Value,
}

/// What an entry write did. In every case the `pin` ended in the same commit.
#[derive(Debug, PartialEq)]
pub(crate) enum EntryWritten {
    /// A run was admitted, with its root frame and first jobs.
    Run {
        /// The run.
        run: runs::RunId,
        /// The ids of the frames the plan entered, the root frame first.
        frames: Vec<runs::FrameId>,
        /// The ids of the jobs the plan inserted.
        jobs: Vec<JobId>,
    },
    /// No run: an escalation blocks the item's `prepare` and `release`.
    Escalation {
        /// The escalation's job.
        job: JobId,
    },
    /// No run: the item's `prepare` and `release` are deleted, and the item leaves the queue.
    NoRun,
    /// The pins did not cover the program: they are cleared, and a new `pin` takes them afresh.
    Repinned {
        /// The new `pin`.
        pin: JobId,
    },
}

impl<B: BlobStore> EngineWriter<B> {
    /// Ends the leased `pin` of the work item of `project` and `issue` with the entry's result
    /// for the issue's `facts`, in one locked transaction.
    pub(crate) async fn enter(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        pin: PinEnd,
        facts: IssueFacts,
    ) -> Result<EntryWritten, WriterError> {
        let tx = self.queue.begin_locked().await?;
        let result = self.enter_in(&tx, project, issue, pin, facts).await;
        tx.finish(result).await
    }

    /// The body of [`EngineWriter::enter`] in `tx`.
    async fn enter_in(
        &self,
        tx: &LockedTx,
        project: &ProjectId,
        issue: &IssueNumber,
        pin: PinEnd,
        facts: IssueFacts,
    ) -> Result<EntryWritten, WriterError> {
        let item = PgJobQueue::item_jobs_in(tx, project, issue).await?;
        let job = item
            .jobs
            .iter()
            .find(|job| job.id == pin.job)
            .ok_or_else(|| WriterError::UnknownJob(pin.job.clone()))?;
        if job.kind != Kind::Job(JobKind::Pin) {
            return Err(WriterError::NotAStepInput(pin.job));
        }
        if !job.fence_matches(&pin.fence) {
            return Err(PgJobQueueError::Refused(JobRefusal::Stale).into());
        }
        let JobScope::Item(work_item) = &job.scope else {
            return Err(WriterError::NotAStepInput(pin.job));
        };
        let work_item: WorkItemId = work_item.clone();
        let rematched = rematched_of(&job.payload)?;
        let pins = PgPins::get_in(tx, &work_item)
            .await?
            .ok_or(WriterError::NoPins)?;
        let program = match &pins.program {
            Some(sha256) => Some(self.program(sha256).await?),
            None => None,
        };
        let empty = CompiledProgram::default();
        let compiled = program.as_deref().unwrap_or(&empty);
        let finished = Finished {
            job: Some(pin.job.clone()),
            attempt: Some(pin.fence.attempt.clone()),
            call: None,
        };
        let end = EndOf::Leased {
            fence: pin.fence.clone(),
            outcome: LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            usage: pin.usage.clone(),
            continue_for: None,
        };
        let id = runs::RunId(Uuid::now_v7());

        if !rows_cover_program(&pins.rows, program.as_deref()) {
            let (mut loaded, _) = load_entry_in(tx, id, item, project, issue, None).await?;
            let plan = repin_plan(rematched.map(run_id));
            let jobs = self
                .write_item_plan(
                    tx,
                    (project, issue),
                    compiled,
                    &mut loaded,
                    &plan,
                    finished,
                    end,
                )
                .await?;
            let pin = jobs
                .into_iter()
                .next()
                .ok_or_else(|| WriterError::Step("the re-pin inserted no pin".to_owned()))?;
            return Ok(EntryWritten::Repinned { pin });
        }

        let (mut loaded, lineage) = load_entry_in(tx, id, item, project, issue, rematched).await?;
        let entered = entry(
            compiled,
            &Entry {
                run: loaded.state.run.clone(),
                issue: facts.clone(),
                lineage: &lineage,
                previous: loaded.state.previous.as_ref(),
                // The writer loads no subject yet (#2412).
                subject: None,
                pin: &pin.job,
                jobs: &loaded.state.jobs,
                resources: &loaded.state.resources,
            },
        )
        .map_err(WriterError::Entry)?;
        match entered {
            Entered::Run(run) => {
                let program_sha256 = pins
                    .program
                    .clone()
                    .ok_or_else(|| WriterError::Step("a run entered with no program".to_owned()))?;
                let new = NewRun {
                    project: project.clone(),
                    issue: issue.clone(),
                    pipeline: run.pipeline.to_string(),
                    definitions_digest: definitions_digest(&pins.rows),
                    program_sha256,
                    trigger_kind: TriggerKind::Issue,
                    trigger_subject: json!({
                        "type": facts.type_,
                        "labels": facts.labels,
                        "trusted": facts.trusted,
                    }),
                    lineage: run
                        .lineage
                        .iter()
                        .map(stored_run)
                        .collect::<Result<_, _>>()?,
                    origin: None,
                    home_runner: None,
                };
                let owner = OwnerKey {
                    project: project.clone(),
                    kind: SubjectKind::WorkItem,
                    number: issue.0,
                    group: String::new(),
                };
                let (admitted, fence) = PgRuns::admit_in(tx, id, &new, &owner, None)
                    .await?
                    .ok_or(WriterError::Owned)?;
                // The item's newest live `prepare` is the run's: its home is the runner that
                // takes it.
                if let Some(prepare) = loaded.item.prepare.clone() {
                    PgJobQueue::bind_run_in(tx, &[prepare], &fence.run).await?;
                }
                let row = PgRuns::run_in(tx, admitted)
                    .await?
                    .ok_or(WriterError::UnknownRun(admitted))?;
                let scope = Scope {
                    authority: Authority::Run {
                        run: &row,
                        fence: &fence,
                    },
                    project,
                    issue,
                };
                let ending = self
                    .write_plan_in(tx, scope, compiled, &mut loaded, &run.plan, finished, end)
                    .await?;
                let (frames, jobs) = committed(ending)?;
                Ok(EntryWritten::Run {
                    run: admitted,
                    frames,
                    jobs,
                })
            }
            Entered::Escalation(plan) => {
                let jobs = self
                    .write_item_plan(
                        tx,
                        (project, issue),
                        compiled,
                        &mut loaded,
                        &plan,
                        finished,
                        end,
                    )
                    .await?;
                let job = jobs.into_iter().next().ok_or_else(|| {
                    WriterError::Step("the escalation plan inserted no job".to_owned())
                })?;
                Ok(EntryWritten::Escalation { job })
            }
            Entered::NoRun(plan) => {
                self.write_item_plan(
                    tx,
                    (project, issue),
                    compiled,
                    &mut loaded,
                    &plan,
                    finished,
                    end,
                )
                .await?;
                Ok(EntryWritten::NoRun)
            }
        }
    }

    /// Writes `plan` under the work item's own authority, for no run, and gives the jobs it
    /// inserted.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one write, each read once"
    )]
    async fn write_item_plan(
        &self,
        tx: &LockedTx,
        (project, issue): (&ProjectId, &IssueNumber),
        program: &CompiledProgram,
        loaded: &mut Loaded,
        plan: &Plan,
        finished: Finished,
        end: EndOf,
    ) -> Result<Vec<JobId>, WriterError> {
        let scope = Scope {
            authority: Authority::Item,
            project,
            issue,
        };
        let ending = self
            .write_plan_in(tx, scope, program, loaded, plan, finished, end)
            .await?;
        committed(ending).map(|(_, jobs)| jobs)
    }
}

/// The frames and jobs of a committed write; any other ending is an error, which rolls the
/// entry back.
fn committed(ending: Ending) -> Result<(Vec<runs::FrameId>, Vec<JobId>), WriterError> {
    match ending {
        Ending::Commit(Written::Committed { frames, jobs, .. }) => Ok((frames, jobs)),
        Ending::Commit(other) | Ending::Rollback(other) => Err(WriterError::Step(format!(
            "the entry plan was not written: {other:?}"
        ))),
    }
}

/// The plan that re-pins a work item whose pins do not cover its program: it ends the `pin`,
/// clears the pins, and inserts a new `pin` naming `rematched`, which blocks the item's `prepare`
/// and `release`.
fn repin_plan(rematched: Option<mintswarm_domain::ids::RunId>) -> Plan {
    let mut plan = Plan {
        finished: Some(Fate::Ended),
        clear_pins: true,
        ..Plan::default()
    };
    plan.jobs.push(NewJob {
        work: PlannedWork::Pin { rematched },
        attempts: 0,
    });
    for blocked in [EdgeEnd::Prepare, EdgeEnd::Release] {
        plan.edges.push(NewEdge {
            blocked,
            blocker: EdgeEnd::Job(JobRef::New(0)),
            reason: EdgeReason::Pipeline,
        });
    }
    plan
}
