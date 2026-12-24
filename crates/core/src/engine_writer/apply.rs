//! The apply phase: a resolved plan's writes, in their order, under an [`Authority`] in the
//! writer's locked transaction: the run's fence, or, for an entry plan that admits no run, the work
//! item's own authority, which allows only the queue's writes, the pins' clearing and the
//! item-scoped move of a work item's resource, and refuses every write a run's fence guards.
//!
//! It keeps the id table that the symbolic references map through: each frame, job and resource
//! the plan adds gets the id its insert returns, and each revision it records goes into the
//! revision ids by its run and key. It also keeps every job the transaction removes, which the
//! guard reads: no resource of the item may be left owned by one of them.

use mintswarm_domain::engine::Fate;
use mintswarm_domain::engine::{Closing, FrameRef, JobRef, Owner, RunEnding};
use mintswarm_domain::ids::{Fence, FrameId, InteractionId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::interaction::{AnswerRefusal, InteractionEnding};
use mintswarm_proto::job::interaction::{Answer, Answered};
use mintswarm_proto::job::queue::JobScope;
use mintswarm_proto::job::queue::{
    ContinueFor, Edge as QueueEdge, EdgeEnd, LoggedOutcome, NewEdge, Successors,
};
use mintswarm_proto::job::v1::BlockReason;
use serde_json::Value;

use super::WriterError;
use super::convert::{
    RevisionIds, closing_value, frame_id, resource_id, stored_frame, stored_owner,
};
use super::resolve::{End, Write};
use crate::pins::PgPins;
use crate::queue::{ChargedJob, EndedJob, ItemJobs, LockedTx, PgJobQueue};
use crate::runs::{self, PgRuns, RunFence, RunRow};

/// How the finished job ends, as the writer's input says.
#[derive(Debug, Clone)]
pub(crate) enum EndOf {
    /// A leased job, under its fence.
    Leased {
        /// The fence.
        fence: Fence,
        /// How the attempt is logged.
        outcome: LoggedOutcome,
        /// The attempt's usage.
        usage: Value,
        /// The console session that receives the continued grants.
        continue_for: Option<ContinueFor>,
    },
    /// A job without a lease, by its id.
    Unleased {
        /// The job.
        job: JobId,
    },
    /// An interaction, by a person's answer.
    Answer {
        /// The interaction.
        interaction: InteractionId,
        /// The answer.
        answer: Answer,
        /// How the interaction ends.
        ending: InteractionEnding,
    },
    /// No job ends: a timeout step or a lost home.
    Nothing,
}

/// What the apply phase wrote.
#[derive(Debug)]
pub(crate) struct Applied {
    /// The ids of the frames the plan entered, in its order.
    pub(crate) frames: Vec<runs::FrameId>,
    /// The ids of the jobs the plan inserted, in its order.
    pub(crate) jobs: Vec<JobId>,
    /// The ended leased job, for its continued grants.
    pub(crate) ended: Option<EndedJob>,
    /// The refusal of the answer, on which the writer rolls back.
    pub(crate) refused: Option<AnswerRefusal>,
}

/// What the writes are made under.
#[derive(Clone, Copy)]
pub(crate) enum Authority<'a> {
    /// A run, under its fence.
    Run {
        /// The run.
        run: &'a RunRow,
        /// Its fence.
        fence: &'a RunFence,
    },
    /// The work item, for no run: an entry plan's escalation or its leaving.
    Item,
}

/// Where the writes go: the authority they are made under, the work item and its jobs.
pub(crate) struct Target<'a> {
    /// What the writes are made under.
    pub(crate) authority: Authority<'a>,
    /// The work item's project.
    pub(crate) project: &'a ProjectId,
    /// The work item's number.
    pub(crate) issue: &'a IssueNumber,
    /// The work item's live jobs, as loaded.
    pub(crate) item: &'a ItemJobs,
}

/// The ids the apply phase has minted so far.
struct Minted {
    frames: Vec<runs::FrameId>,
    jobs: Vec<JobId>,
    resources: Vec<runs::ResourceId>,
}

impl Minted {
    fn frame(&self, frame: &FrameRef) -> Result<runs::FrameId, WriterError> {
        match frame {
            FrameRef::Stored(id) => Ok(stored_frame(id)?),
            FrameRef::New(index) => self
                .frames
                .get(*index)
                .copied()
                .ok_or_else(|| WriterError::Step(format!("no frame {index} was entered"))),
        }
    }

    fn job(&self, job: &JobRef) -> Result<JobId, WriterError> {
        match job {
            JobRef::Live(id) => Ok(id.clone()),
            JobRef::New(index) => self
                .jobs
                .get(*index)
                .cloned()
                .ok_or_else(|| WriterError::Step(format!("no job {index} was inserted"))),
        }
    }

    fn owner(&self, owner: &Owner<FrameId, JobRef>) -> Result<Owner<FrameId, JobId>, WriterError> {
        Ok(match owner {
            Owner::Frame(frame) => Owner::Frame(frame.clone()),
            Owner::Interaction(job) => Owner::Interaction(self.job(job)?),
            Owner::WorkItem => Owner::WorkItem,
        })
    }
}

impl<'a> Target<'a> {
    /// The run and its fence, for the write `what` that only a run makes; under the item's
    /// authority, [`WriterError::NoRun`].
    fn run(&self, what: &'static str) -> Result<(&'a RunRow, &'a RunFence), WriterError> {
        match self.authority {
            Authority::Run { run, fence } => Ok((run, fence)),
            Authority::Item => Err(WriterError::NoRun(what)),
        }
    }

    /// The fence, for the write `what` that only a run makes.
    fn fence(&self, what: &'static str) -> Result<&'a RunFence, WriterError> {
        self.run(what).map(|(_, fence)| fence)
    }
}

/// Makes `writes` in order under `target`'s authority, ending the finished job as `end_of` says.
pub(crate) async fn apply(
    tx: &LockedTx,
    target: &Target<'_>,
    writes: Vec<Write>,
    end_of: EndOf,
    ids: &mut RevisionIds,
) -> Result<Applied, WriterError> {
    let mut minted = Minted {
        frames: Vec::new(),
        jobs: Vec::new(),
        resources: Vec::new(),
    };
    let mut removed: Vec<JobId> = Vec::new();
    let mut ended = None;
    let mut end_of = Some(end_of);
    for write in writes {
        match write {
            Write::Frame {
                index,
                parent,
                mut frame,
                counters,
            } => {
                if index != minted.frames.len() {
                    return Err(WriterError::Step(format!("frame {index} is out of order")));
                }
                frame.parent = parent
                    .as_ref()
                    .map(|parent| minted.frame(parent))
                    .transpose()?;
                let fence = target.fence("frame")?;
                let id = PgRuns::insert_frame_in(tx, fence, &frame).await?;
                for (guarded, from, count) in counters {
                    PgRuns::set_counter_in(tx, fence, id, &guarded, &from, count).await?;
                }
                minted.frames.push(id);
            }
            Write::Jobs { jobs, edges } => {
                let mut charged = Vec::new();
                let binds: Vec<bool> = jobs.iter().map(|insert| insert.bound).collect();
                for insert in jobs {
                    let mut job = insert.job;
                    if let Some(frame) = &insert.frame {
                        let id = frame_id(minted.frame(frame)?);
                        if let Value::Object(map) = &mut job.job.payload {
                            map.insert("frame".to_owned(), Value::String(id.0));
                        }
                    }
                    charged.push(ChargedJob {
                        job,
                        attempts: insert.attempts,
                    });
                }
                let edge_end = |end: &End| match end {
                    End::Live(job) => EdgeEnd::Job(job.clone()),
                    End::New(index) => EdgeEnd::New(*index),
                };
                let edges = edges
                    .iter()
                    .map(|edge| NewEdge {
                        blocked: edge_end(&edge.blocked),
                        blocker: edge_end(&edge.blocker),
                        reason: edge.reason,
                    })
                    .collect();
                minted.jobs = PgJobQueue::insert_in(tx, charged, edges).await?;
                let bound: Vec<JobId> = minted
                    .jobs
                    .iter()
                    .zip(&binds)
                    .filter(|(_, bound)| **bound)
                    .map(|(job, _)| job.clone())
                    .collect();
                if !bound.is_empty() {
                    let fence = target.fence("bound job")?;
                    PgJobQueue::bind_run_in(tx, &bound, &fence.run).await?;
                }
            }
            Write::End { fate } => {
                let Some(end_of) = end_of.take() else {
                    continue;
                };
                match end(tx, target, end_of, fate, &mut removed).await? {
                    Ended::Leased(job) => ended = Some(job),
                    Ended::Refused(refusal) => {
                        return Ok(Applied {
                            frames: minted.frames,
                            jobs: minted.jobs,
                            ended: None,
                            refused: Some(refusal),
                        });
                    }
                    Ended::Done => {}
                }
            }
            Write::Payload { job, payload } => {
                PgJobQueue::replace_payload_in(tx, &job, &payload).await?;
            }
            Write::Reopen { job, attempts } => {
                PgJobQueue::reopen_in(tx, &job, attempts).await?;
            }
            Write::FrameState {
                frame,
                state,
                counters,
            } => {
                let fence = target.fence("frame state")?;
                PgRuns::update_frame_in(tx, fence, frame, &state).await?;
                for (guarded, from, count) in counters {
                    PgRuns::set_counter_in(tx, fence, frame, &guarded, &from, count).await?;
                }
            }
            Write::Revision {
                reference,
                revision,
                facts,
            } => {
                let fence = target.fence("revision")?;
                let id = PgRuns::insert_revision_in(tx, fence, &revision, &facts).await?;
                ids.insert(reference, id);
            }
            Write::Validity { key, validity } => {
                PgRuns::set_validity_in(tx, target.fence("validity")?, &key, validity).await?;
            }
            Write::Resource {
                index,
                effect,
                resource,
                owner,
            } => {
                if index != minted.resources.len() {
                    return Err(WriterError::Step(format!(
                        "resource {index} is out of order"
                    )));
                }
                let fence = target.fence("resource")?;
                let owner = stored_owner(&minted.owner(&owner)?)?;
                let id = PgRuns::insert_resource_in(
                    tx,
                    fence,
                    &runs::NewResource {
                        effect,
                        resource,
                        owner,
                    },
                )
                .await?;
                minted.resources.push(id);
            }
            Write::Move { resource, owner } => {
                let owner = stored_owner(&minted.owner(&owner)?)?;
                match (target.authority, owner) {
                    (Authority::Run { fence, .. }, owner) => {
                        PgRuns::move_resource_in(tx, fence, resource, &owner).await?;
                    }
                    (Authority::Item, runs::ResourceOwner::Interaction(job)) => {
                        PgRuns::move_item_resource_in(
                            tx,
                            target.project,
                            target.issue,
                            resource,
                            &job,
                        )
                        .await?;
                    }
                    (Authority::Item, _) => return Err(WriterError::NoRun("move")),
                }
            }
            Write::Result {
                frame,
                mut result,
                read,
                produced,
                made,
            } => {
                let unknown = |reference: &mintswarm_domain::engine::RevisionRef| {
                    WriterError::UnknownRevision(format!(
                        "{} of run {}",
                        reference.key.output, reference.run.0
                    ))
                };
                result.frame = minted.frame(&frame)?;
                result.read = read
                    .iter()
                    .map(|reference| ids.id(reference).ok_or_else(|| unknown(reference)))
                    .collect::<Result<_, _>>()?;
                result.produced = produced
                    .iter()
                    .map(|reference| ids.id(reference).ok_or_else(|| unknown(reference)))
                    .collect::<Result<_, _>>()?;
                result.made = made
                    .iter()
                    .map(|index| {
                        minted.resources.get(*index).copied().ok_or_else(|| {
                            WriterError::Step(format!("no resource {index} was recorded"))
                        })
                    })
                    .collect::<Result<_, _>>()?;
                PgRuns::insert_result_in(tx, target.fence("result")?, &result).await?;
            }
            Write::Retire { resource } => {
                PgRuns::retire_resource_in(tx, target.fence("retire")?, resource).await?;
            }
            Write::Delete { rule, jobs, keep } => {
                let withdrawn =
                    PgJobQueue::delete_unleased_keeping_in(tx, &jobs, &keep, &rule).await?;
                removed.extend(jobs);
                removed.extend(withdrawn.into_iter().map(|ended| ended.job));
            }
            Write::HomeWaits { jobs } => {
                PgJobQueue::restart_home_waits_in(tx, &jobs).await?;
            }
            Write::Guard => {
                let dangling =
                    PgRuns::dangling_owners_in(tx, target.project, target.issue, &removed).await?;
                if !dangling.is_empty() {
                    return Err(WriterError::DanglingOwner(
                        dangling.iter().map(|row| resource_id(row.id)).collect(),
                    ));
                }
            }
            Write::Closing { closing } => {
                let heir = closing
                    .heir
                    .as_ref()
                    .map(|owner| minted.owner(owner))
                    .transpose()?;
                let value = closing_value(&Closing {
                    ending: closing.ending.clone(),
                    heir,
                    worktree_lost: closing.worktree_lost,
                });
                PgRuns::set_closing_in(tx, target.fence("closing")?, Some(&value)).await?;
            }
            Write::Close { ending, clear_home } => {
                let (run, fence) = target.run("close")?;
                let home = if clear_home {
                    None
                } else {
                    run.run.home_runner.as_ref()
                };
                match &ending {
                    RunEnding::Exit(outcome) => {
                        PgRuns::update_run_in(tx, fence, home, Some(outcome.as_str())).await?;
                    }
                    RunEnding::Failed => {
                        PgRuns::end_by_engine_in(tx, fence, home, "failed").await?;
                    }
                    RunEnding::Stopped => {
                        PgRuns::end_by_engine_in(tx, fence, home, "stopped").await?;
                    }
                    RunEnding::Rematched => {
                        PgRuns::end_by_engine_in(tx, fence, home, "rematched").await?;
                    }
                }
                PgRuns::release_in(tx, fence).await?;
            }
            Write::ClearHome => {
                PgRuns::update_run_in(tx, target.fence("clear home")?, None, None).await?;
            }
            Write::ClearPins => {
                let item = target.item.jobs.iter().find_map(|job| match &job.scope {
                    JobScope::Item(item) => Some(item.clone()),
                    _ => None,
                });
                if let Some(item) = item {
                    PgPins::clear_in(tx, &item).await?;
                }
            }
            Write::Grants => {}
        }
    }
    Ok(Applied {
        frames: minted.frames,
        jobs: minted.jobs,
        ended,
        refused: None,
    })
}

/// What ending the finished job did.
enum Ended {
    /// A leased job ended, whose continued grants are still to make.
    Leased(EndedJob),
    /// The answer was refused.
    Refused(AnswerRefusal),
    /// Anything else.
    Done,
}

/// Ends the finished job as `end_of` says, with `fate` from the plan, and adds what it removed to
/// `removed`.
async fn end(
    tx: &LockedTx,
    target: &Target<'_>,
    end_of: EndOf,
    fate: Option<Fate>,
    removed: &mut Vec<JobId>,
) -> Result<Ended, WriterError> {
    match end_of {
        EndOf::Leased {
            fence,
            outcome,
            usage,
            continue_for,
        } => {
            if fate == Some(Fate::Kept) {
                let suspended = PgJobQueue::suspend_in(tx, &fence, &usage).await?;
                link_release(tx, target.item, &suspended.job).await?;
                return Ok(Ended::Done);
            }
            let job = target
                .item
                .jobs
                .iter()
                .find(|job| job.fence_matches(&fence))
                .map(|job| job.id.clone());
            let ended = PgJobQueue::end_leased_in(
                tx,
                &fence,
                outcome,
                &usage,
                Successors::default(),
                continue_for,
            )
            .await?;
            removed.extend(job);
            removed.extend(ended.withdrawn().iter().map(|ended| ended.job.clone()));
            Ok(Ended::Leased(ended))
        }
        EndOf::Unleased { job } => {
            if fate != Some(Fate::Kept) {
                PgJobQueue::end_unleased_in(tx, &job, Vec::new(), Vec::new()).await?;
                removed.push(job);
            }
            Ok(Ended::Done)
        }
        EndOf::Answer {
            interaction,
            answer,
            ending,
        } => match PgJobQueue::answer_in(tx, &interaction, answer, ending, Vec::new(), Vec::new())
            .await?
        {
            Answered::Accepted(wait) => {
                removed.push(wait.ended.job);
                removed.extend(wait.withdrawn.into_iter().map(|ended| ended.job));
                Ok(Ended::Done)
            }
            Answered::Refused(refusal) => Ok(Ended::Refused(refusal)),
        },
        EndOf::Nothing => Ok(Ended::Done),
    }
}

/// Adds the edge from the kept job `job` into the item's `release`, when it is missing.
async fn link_release(tx: &LockedTx, item: &ItemJobs, job: &JobId) -> Result<(), WriterError> {
    let Some(release) = &item.release else {
        return Ok(());
    };
    let present = item
        .edges
        .iter()
        .any(|edge| edge.blocked == *release && edge.blocker == *job);
    if !present {
        PgJobQueue::link_in(
            tx,
            &QueueEdge {
                blocked: release.clone(),
                blocker: job.clone(),
                reason: BlockReason::Pipeline,
            },
        )
        .await?;
    }
    Ok(())
}
