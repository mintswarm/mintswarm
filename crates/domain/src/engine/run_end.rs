//! How a run ends, as `docs/architecture/pipelines.md` §6.3 and §6.7 and the section "How a run
//! ends" of `docs/architecture/pipeline-engine.md` state it: a root exit, a hand-over to an
//! escalation after `[escalate, stop]` or for a status that nothing catches, a `stop` without an
//! `escalate`, a `rematch`, a person's cancel, the closing rule that each calls, and the end of
//! the cancel path that closes a stopped run.
//!
//! The rules stand on [`Endings`] beside the rules of a frame, over the helpers of
//! [`super::ending`]. Each appends to the step's plan and reads the run through the view, and a
//! rule that refuses leaves the plan as it was.

use super::ending::{
    ASSIGN, EndingError, Endings, atomically, delete, in_rewind_chain, set_owner, set_state,
};
use super::plan::{
    DeletionReason, EdgeEnd, EdgeReason, FrameRef, JobRef, NewEdge, NewJob, Plan, PlannedWork,
};
use super::results::committed_merges;
use super::rewind;
use super::state::{Cause, Closing, FrameStatus, InteractionKind, LiveWork, Owner, RunEnding};
use super::view::{ResourceRef, RunView};
use crate::ids::{FrameId, JobId, ResourceId};
use crate::pipeline::{Outcome, StatusKey};

/// The effect of the work item's own draft PR, which a recovery pipeline goes on from. The PR of
/// `propose_glossary` carries a glossary change and is never waited for.
const OPEN_DRAFT_PR: &str = "open_draft_pr";

impl<'a> Endings<'a> {
    /// The root frame exits with `outcome`, `done` when it falls off its end. Nothing is undone:
    /// the active frames below it are settled, as by a control expression at a root call site,
    /// its own call jobs end as [`Endings::end_job`] ends them, it is marked left with its
    /// revisions as they are, and its resources but an assignment go to the work item. The closing
    /// value is `Exit(outcome)` with the work item as heir.
    ///
    /// When the work item then owns a PR of `open_draft_pr`, the run has no committed merge and
    /// no `await_merged` of the item is live or planned, the plan inserts one that blocks
    /// `release`. Then [`Endings::close`]. It gives whether the plan closes the run.
    pub fn exit_root(&self, plan: &mut Plan, outcome: &Outcome) -> Result<bool, EndingError> {
        atomically(plan, |plan| self.exit_root_in(plan, outcome))
    }

    /// A `stop` after an `escalate`: `escalation` is the job of the escalation that the chain's
    /// latest `escalate` call raised. The root and every active frame below it, those of a rewind
    /// chain excepted, are marked left; their valid revisions are invalidated and their call jobs
    /// end as [`Endings::end_job`] ends them, and nothing is rewound. While `escalation` is still
    /// a live escalation it is the heir; otherwise a person has answered it, and the plan inserts
    /// an escalation of the engine's, with the cause `handed_over`, that blocks `release`.
    ///
    /// The heir receives every resource of the run and of the work item, except an assignment a
    /// frame owns, which is due for release, a resource an interaction owns, a resource of a
    /// rewind chain's frame and the resource whose rewind is running. The closing value is
    /// `Failed` with that heir. Then [`Endings::close`]. It gives whether the plan closes the run.
    pub fn hand_over(&self, plan: &mut Plan, escalation: &JobId) -> Result<bool, EndingError> {
        atomically(plan, |plan| {
            self.hand_over_in(plan, HandedTo::Chain(escalation))
        })
    }

    /// A status that nothing caught up to the root ends the run as `[escalate, stop]` would: as
    /// [`Endings::hand_over`], to an escalation that the plan inserts with the cause `uncaught`,
    /// naming `status`. It gives whether the plan closes the run.
    pub fn escalate_uncaught(
        &self,
        plan: &mut Plan,
        status: StatusKey,
    ) -> Result<bool, EndingError> {
        atomically(plan, |plan| {
            self.hand_over_in(plan, HandedTo::Uncaught(status))
        })
    }

    /// A `stop` without an `escalate`: the root and every active frame below it, those of a
    /// rewind chain excepted, are abandoned, and the closing value is `Stopped` with no heir. The
    /// run never closes here, since the cancel path follows the rewinds ([`Endings::close`]).
    pub fn stop(&self, plan: &mut Plan) -> Result<(), EndingError> {
        atomically(plan, |plan| self.abandon_run(plan, RunEnding::Stopped))
    }

    /// A `rematch`: the root and every active frame below it, those of a rewind chain excepted,
    /// are abandoned, and the closing value is `Rematched` with no heir, so the work item keeps
    /// its own resources. Then [`Endings::close`]. It gives whether the plan closes the run.
    pub fn rematch(&self, plan: &mut Plan) -> Result<bool, EndingError> {
        atomically(plan, |plan| {
            self.abandon_run(plan, RunEnding::Rematched)?;
            self.close_in(plan)
        })
    }

    /// Closes the run when nothing is left to undo or await, and gives whether it is closed. The
    /// closing value is the plan's before the state's, and a run without one is refused.
    ///
    /// Something is left while an abandoned frame owns a resource, a frame owns an assignment, a
    /// live call job of the run other than the finished one is not deleted, the plan inserts a
    /// call job, or a live `prepare` is leased. A run closing as `Stopped` then goes through the
    /// cancel path: once nothing is left, the plan inserts the cancel path's job, a plane job that
    /// blocks `release`, unless one is live or planned already, and the run stays open until that
    /// job has ended ([`Endings::cancelled`]). Any other run closes with its ending, and the plan
    /// deletes an unleased live `prepare` as `withdrawn`. After `Rematched` it also clears the
    /// item's pins and inserts a `pin` that names this run and a `prepare` that waits for it, both
    /// blocking `release`.
    pub fn close(&self, plan: &mut Plan) -> Result<bool, EndingError> {
        atomically(plan, |plan| self.close_in(plan))
    }

    /// A person's cancel at an escalation that the run waits for ends the run as a `stop` without
    /// an `escalate` would: a run that is not closing is abandoned as [`Endings::stop`] abandons
    /// it, a run closing as `Rematched` gets the closing value `Stopped` with no heir, so no `pin`
    /// follows, and a run closing as `Exit`, `Failed` or `Stopped` keeps its ending and heir.
    /// `worktree_lost` marks the closing value as having given up its worktree; a mark already set
    /// stays.
    pub fn cancel(&self, plan: &mut Plan, worktree_lost: bool) -> Result<(), EndingError> {
        atomically(plan, |plan| {
            let Some(mut closing) = self.closing_value(plan) else {
                self.abandon_run(plan, RunEnding::Stopped)?;
                if let Some(closing) = plan.closing.as_mut() {
                    closing.worktree_lost |= worktree_lost;
                }
                return Ok(());
            };
            let before = closing.clone();
            if closing.ending == RunEnding::Rematched {
                closing.ending = RunEnding::Stopped;
                closing.heir = None;
            }
            closing.worktree_lost |= worktree_lost;
            if closing != before {
                plan.closing = Some(closing);
            }
            Ok(())
        })
    }

    /// The end of the cancel path's job of a stopped run, the finished job: done when `given_up`
    /// is false, and given up by a person's cancel at its escalation otherwise.
    ///
    /// When the job is done, every stored resource the work item owns is retired. Either way the
    /// plan deletes each live `await_merged` as `withdrawn`, inserts the `cancelled` interaction,
    /// which blocks `release` through an `interaction` edge and names what the item still owns
    /// when the job was given up, and closes the run as `Stopped`, as [`Endings::close`] closes
    /// it. A run that is not closing is refused.
    pub fn cancelled(&self, plan: &mut Plan, given_up: bool) -> Result<(), EndingError> {
        atomically(plan, |plan| {
            if self.closing_value(plan).is_none() {
                return Err(EndingError::NotClosing);
            }
            let owned: Vec<ResourceId> = self
                .view(plan)
                .resources()
                .filter(|resource| resource.owner == Owner::WorkItem)
                .filter_map(|resource| match resource.id {
                    ResourceRef::Stored(id) => Some(id),
                    ResourceRef::New(_) => None,
                })
                .collect();
            let left = if given_up {
                owned
            } else {
                for id in owned {
                    if !plan.retired.contains(&id) {
                        plan.retired.push(id);
                    }
                }
                Vec::new()
            };
            let awaits: Vec<JobId> = self
                .state
                .jobs
                .iter()
                .filter(|job| job.work == LiveWork::AwaitMerged)
                .filter(|job| self.finished != Some(&job.id) && !deleted(plan, &job.id))
                .map(|job| job.id.clone())
                .collect();
            for job in awaits {
                delete(plan, &job, DeletionReason::Withdrawn);
            }
            let index = plan.jobs.len();
            plan.jobs.push(NewJob {
                work: PlannedWork::Cancelled { left },
                attempts: 0,
            });
            blocks_release(plan, index, EdgeReason::Interaction);
            self.shut(plan, &RunEnding::Stopped);
            Ok(())
        })
    }

    /// Who receives what a cancel gives up: the heir of the closing value, the plan's before the
    /// state's, and the work item when there is none.
    pub fn receiver(&self, plan: &Plan) -> Owner<FrameId, JobRef> {
        self.closing_value(plan)
            .and_then(|closing| closing.heir)
            .unwrap_or(Owner::WorkItem)
    }

    /// The closing value, the plan's before the state's; `None` while the run is not closing.
    pub(super) fn closing_value(&self, plan: &Plan) -> Option<Closing<JobRef>> {
        if let Some(closing) = &plan.closing {
            return Some(closing.clone());
        }
        self.state.closing.as_ref().map(|closing| Closing {
            ending: closing.ending.clone(),
            heir: closing.heir.as_ref().map(|heir| match heir {
                Owner::Frame(frame) => Owner::Frame(frame.clone()),
                Owner::Interaction(job) => Owner::Interaction(JobRef::Live(job.clone())),
                Owner::WorkItem => Owner::WorkItem,
            }),
            worktree_lost: closing.worktree_lost,
        })
    }

    fn exit_root_in(&self, plan: &mut Plan, outcome: &Outcome) -> Result<bool, EndingError> {
        let root = self.root_to_end(plan)?;
        let view = self.view(plan);
        let below = self.below(&view, &root);
        self.end_frames(plan, &below, FrameStatus::Abandoned)?;
        self.no_planned_call(plan, &root)?;
        for job in self.jobs_of(&root) {
            self.end_job_in(plan, &job, DeletionReason::Withdrawn)?;
        }
        let view = self.view(plan);
        let state = self.ended_state(&view, &root, FrameStatus::Left)?;
        let moved: Vec<ResourceRef> = match &root {
            FrameRef::Stored(id) => view
                .resources()
                .filter(|resource| resource.effect != ASSIGN)
                .filter(|resource| resource.owner == Owner::Frame(id.clone()))
                .map(|resource| resource.id)
                .collect(),
            FrameRef::New(_) => Vec::new(),
        };
        set_state(plan, &root, state);
        for resource in moved {
            set_owner(plan, resource, Owner::WorkItem);
        }
        plan.closing = Some(Closing {
            ending: RunEnding::Exit(outcome.clone()),
            heir: Some(Owner::WorkItem),
            worktree_lost: false,
        });
        if self.awaits_merge(&self.view(plan)) {
            let index = plan.jobs.len();
            plan.jobs.push(NewJob {
                work: PlannedWork::AwaitMerged,
                attempts: 0,
            });
            blocks_release(plan, index, EdgeReason::Pipeline);
        }
        self.close_in(plan)
    }

    /// Ends the run's frames as left, then finds the heir: the chain's escalation while it is
    /// open, else a new escalation of the engine's. Then it gives the heir what the frames and
    /// the work item own. The frames and their jobs come first, so that a deleted human call's
    /// assignment has gone to its frame.
    fn hand_over_in(&self, plan: &mut Plan, to: HandedTo<'_>) -> Result<bool, EndingError> {
        let root = self.root_to_end(plan)?;
        let view = self.view(plan);
        let mut frames = vec![root];
        frames.extend(self.below(&view, &frames[0]));
        self.end_frames(plan, &frames, FrameStatus::Left)?;
        let heir = match to {
            HandedTo::Chain(escalation) => match self.open_escalation(plan, escalation) {
                Some(open) => open,
                None => new_escalation(
                    plan,
                    Cause::HandedOver {
                        answered: escalation.clone(),
                    },
                ),
            },
            HandedTo::Uncaught(status) => new_escalation(plan, Cause::Uncaught { status }),
        };
        let view = self.view(plan);
        let running = match rewind::running(&view, self.finished)? {
            Some(chain) => rewind::resources(&view, &chain)?,
            None => Vec::new(),
        };
        let mut moved = Vec::new();
        for resource in view.resources() {
            let kept = match &resource.owner {
                Owner::WorkItem => false,
                Owner::Interaction(_) => true,
                Owner::Frame(frame) => {
                    resource.effect == ASSIGN
                        || in_rewind_chain(&view, &FrameRef::Stored(frame.clone()))
                }
            };
            if !kept && !running.contains(&resource.id) {
                moved.push(resource.id);
            }
        }
        for resource in moved {
            set_owner(plan, resource, heir.clone());
        }
        plan.closing = Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(heir),
            worktree_lost: false,
        });
        self.close_in(plan)
    }

    /// Abandons the root and every active frame below it, and sets the closing value `ending`
    /// with no heir.
    fn abandon_run(&self, plan: &mut Plan, ending: RunEnding) -> Result<(), EndingError> {
        let root = self.root_to_end(plan)?;
        let view = self.view(plan);
        let mut frames = vec![root];
        frames.extend(self.below(&view, &frames[0]));
        self.end_frames(plan, &frames, FrameStatus::Abandoned)?;
        plan.closing = Some(Closing {
            ending,
            heir: None,
            worktree_lost: false,
        });
        Ok(())
    }

    fn close_in(&self, plan: &mut Plan) -> Result<bool, EndingError> {
        let ending = match (&plan.closing, &self.state.closing) {
            (Some(closing), _) => closing.ending.clone(),
            (None, Some(closing)) => closing.ending.clone(),
            (None, None) => return Err(EndingError::NotClosing),
        };
        if plan.closed.is_some() {
            return Ok(true);
        }
        if self.left_to_do(&self.view(plan)) {
            return Ok(false);
        }
        if ending == RunEnding::Stopped {
            let live = self.state.jobs.iter().any(|job| {
                job.work == LiveWork::CancelPath
                    && self.finished != Some(&job.id)
                    && !deleted(plan, &job.id)
            });
            let planned = plan
                .jobs
                .iter()
                .any(|job| job.work == PlannedWork::CancelPath);
            if !live && !planned {
                let index = plan.jobs.len();
                plan.jobs.push(NewJob {
                    work: PlannedWork::CancelPath,
                    attempts: 0,
                });
                blocks_release(plan, index, EdgeReason::Pipeline);
            }
            return Ok(false);
        }
        self.shut(plan, &ending);
        Ok(true)
    }

    /// Closes the run with `ending`: the plan deletes an unleased live `prepare` as `withdrawn`,
    /// and after `Rematched` it clears the item's pins and inserts a `pin` and a `prepare` that
    /// waits for it, both blocking `release`.
    fn shut(&self, plan: &mut Plan, ending: &RunEnding) {
        plan.closed = Some(ending.clone());
        let prepares: Vec<JobId> = self
            .state
            .jobs
            .iter()
            .filter(|job| job.work == LiveWork::Prepare && !job.leased)
            .filter(|job| self.finished != Some(&job.id) && !deleted(plan, &job.id))
            .map(|job| job.id.clone())
            .collect();
        for prepare in prepares {
            delete(plan, &prepare, DeletionReason::Withdrawn);
        }
        if *ending == RunEnding::Rematched {
            plan.clear_pins = true;
            let pin = plan.jobs.len();
            plan.jobs.push(NewJob {
                work: PlannedWork::Pin {
                    rematched: Some(self.state.run.clone()),
                },
                attempts: 0,
            });
            let prepare = plan.jobs.len();
            plan.jobs.push(NewJob {
                work: PlannedWork::Prepare { head: None },
                attempts: 0,
            });
            plan.edges.push(NewEdge {
                blocked: EdgeEnd::Job(JobRef::New(prepare)),
                blocker: EdgeEnd::Job(JobRef::New(pin)),
                reason: EdgeReason::Pipeline,
            });
            blocks_release(plan, pin, EdgeReason::Pipeline);
            blocks_release(plan, prepare, EdgeReason::Pipeline);
        }
    }

    /// The root frame of a run that may end: it is not closing, it has a root frame, and that
    /// frame is active.
    fn root_to_end(&self, plan: &Plan) -> Result<FrameRef, EndingError> {
        if plan.closing.is_some() || self.state.closing.is_some() {
            return Err(EndingError::Closing);
        }
        let view = self.view(plan);
        let root = view
            .frames()
            .find(|frame| {
                view.frame(frame)
                    .is_some_and(|seen| seen.entered_by.is_none())
            })
            .ok_or(EndingError::NoRoot)?;
        self.active(&view, &root)?;
        Ok(root)
    }

    /// The live escalation `job`, as an owner; `None` when it is not live, not an escalation, the
    /// finished job or deleted by the plan.
    fn open_escalation(&self, plan: &Plan, job: &JobId) -> Option<Owner<FrameId, JobRef>> {
        let open = self.state.jobs.iter().any(|live| {
            live.id == *job && live.work == LiveWork::Interaction(Some(InteractionKind::Escalation))
        });
        let open = open && self.finished != Some(job) && !deleted(plan, job);
        open.then(|| Owner::Interaction(JobRef::Live(job.clone())))
    }

    /// Whether a root exit waits for the work item's draft PR to be merged: the item owns a PR of
    /// `open_draft_pr`, the run has no committed merge, and no `await_merged` of the item is live
    /// or planned.
    fn awaits_merge(&self, view: &RunView<'_>) -> bool {
        let owns_pr = view
            .resources()
            .any(|resource| resource.effect == OPEN_DRAFT_PR && resource.owner == Owner::WorkItem);
        let live = self.state.jobs.iter().any(|job| {
            job.work == LiveWork::AwaitMerged
                && self.finished != Some(&job.id)
                && !deleted(view.plan, &job.id)
        });
        let planned = view
            .plan
            .jobs
            .iter()
            .any(|job| job.work == PlannedWork::AwaitMerged);
        owns_pr && committed_merges(view).next().is_none() && !live && !planned
    }

    /// Whether anything is left to undo or await before the run closes.
    fn left_to_do(&self, view: &RunView<'_>) -> bool {
        let owned = view.resources().any(|resource| match &resource.owner {
            Owner::Frame(frame) => {
                resource.effect == ASSIGN
                    || view
                        .frame(&FrameRef::Stored(frame.clone()))
                        .is_some_and(|seen| seen.state.status == FrameStatus::Abandoned)
            }
            Owner::Interaction(_) | Owner::WorkItem => false,
        });
        let live = self.state.jobs.iter().any(|job| {
            let waited = match &job.work {
                LiveWork::Call { .. } => true,
                LiveWork::Prepare => job.leased,
                _ => false,
            };
            waited && self.finished != Some(&job.id) && !deleted(view.plan, &job.id)
        });
        let planned = view
            .plan
            .jobs
            .iter()
            .any(|job| matches!(job.work, PlannedWork::Call { .. }));
        owned || live || planned
    }
}

/// Whom a hand-over goes to.
#[derive(Debug, Clone, Copy)]
enum HandedTo<'j> {
    /// The escalation of the chain's latest `escalate` call, or a new one when it was answered.
    Chain(&'j JobId),
    /// A new escalation for a status that nothing caught.
    Uncaught(StatusKey),
}

/// Inserts an escalation of the engine's with `cause`, blocking `release`, and gives it as an
/// owner.
fn new_escalation(plan: &mut Plan, cause: Cause) -> Owner<FrameId, JobRef> {
    let index = plan.jobs.len();
    plan.jobs.push(NewJob {
        work: PlannedWork::Escalation { cause: Some(cause) },
        attempts: 0,
    });
    blocks_release(plan, index, EdgeReason::Interaction);
    Owner::Interaction(JobRef::New(index))
}

/// The job the plan inserts at `index` blocks the item's `release`.
fn blocks_release(plan: &mut Plan, index: usize, reason: EdgeReason) {
    plan.edges.push(NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::New(index)),
        reason,
    });
}

/// Whether the plan deletes the live job `job`.
fn deleted(plan: &Plan, job: &JobId) -> bool {
    plan.deletions.iter().any(|deletion| deletion.job == *job)
}
