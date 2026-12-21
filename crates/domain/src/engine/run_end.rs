//! How a run ends, as `docs/architecture/pipelines.md` §6.3 and §6.7 and the section "How a run
//! ends" of `docs/architecture/pipeline-engine.md` state it: a root exit, a hand-over to an
//! escalation after `[escalate, stop]` or for a status that nothing catches, a `stop` without an
//! `escalate`, a `rematch`, and the closing rule that each calls.
//!
//! The rules stand on [`Endings`] beside the rules of a frame, over the helpers of
//! [`super::ending`]. Each appends to the step's plan and reads the run through the view, and a
//! rule that refuses leaves the plan as it was.

use super::ending::{
    ASSIGN, EndingError, Endings, atomically, delete, in_rewind, set_owner, set_state,
};
use super::plan::{
    DeletionReason, EdgeEnd, EdgeReason, FrameRef, JobRef, NewEdge, NewJob, Plan, PlannedWork,
};
use super::results::committed_merges;
use super::state::{Cause, Closing, FrameStatus, InteractionKind, LiveWork, Owner, RunEnding};
use super::view::{ResourceRef, RunView};
use crate::ids::{FrameId, JobId};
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
    /// run never closes here, since the cancel path follows the rewinds.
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
    /// A run closing as `Stopped` stays open for the cancel path. Something is left while an
    /// abandoned frame owns a resource, a frame owns an assignment, a live call job of the run
    /// other than the finished one is not deleted, the plan inserts a call job, or a live
    /// `prepare` is leased. Otherwise the plan closes the run with its ending and deletes an
    /// unleased live `prepare` as `withdrawn`. After `Rematched` it also clears the item's pins
    /// and inserts a `pin` that names this run and a `prepare` that waits for it, both blocking
    /// `release`.
    pub fn close(&self, plan: &mut Plan) -> Result<bool, EndingError> {
        atomically(plan, |plan| self.close_in(plan))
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
        let running = self.running_rewind(&view);
        let mut moved = Vec::new();
        for resource in view.resources() {
            let kept = match &resource.owner {
                Owner::WorkItem => false,
                Owner::Interaction(_) => true,
                Owner::Frame(frame) => {
                    resource.effect == ASSIGN
                        || self.in_rewind_chain(&view, &FrameRef::Stored(frame.clone()))
                }
            };
            if !kept && running.as_ref() != Some(&resource.id) {
                moved.push(resource.id);
            }
        }
        for resource in moved {
            set_owner(plan, resource, heir.clone());
        }
        plan.closing = Some(Closing {
            ending: RunEnding::Failed,
            heir: Some(heir),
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
        plan.closing = Some(Closing { ending, heir: None });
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
        if ending == RunEnding::Stopped || self.left_to_do(&self.view(plan)) {
            return Ok(false);
        }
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
        if ending == RunEnding::Rematched {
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
                work: PlannedWork::Prepare,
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
        Ok(true)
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

    /// The resource whose rewind is running: while a live job of a rewind chain exists, the
    /// newest resource that an abandoned frame owns, an assignment excepted. Rewinds run one at a
    /// time, the newest first, and a resource is retired only when its whole chain has ended.
    fn running_rewind(&self, view: &RunView<'_>) -> Option<ResourceRef> {
        let running = self.state.jobs.iter().any(|job| match &job.work {
            LiveWork::Call { frame, place, .. } => {
                !deleted(view.plan, &job.id)
                    && (in_rewind(place)
                        || self.in_rewind_chain(view, &FrameRef::Stored(frame.clone())))
            }
            _ => false,
        });
        if !running {
            return None;
        }
        view.resources()
            .filter(|resource| resource.effect != ASSIGN)
            .filter(|resource| match &resource.owner {
                Owner::Frame(frame) => view
                    .frame(&FrameRef::Stored(frame.clone()))
                    .is_some_and(|seen| seen.state.status == FrameStatus::Abandoned),
                Owner::Interaction(_) | Owner::WorkItem => false,
            })
            .last()
            .map(|resource| resource.id)
    }

    /// Whether `frame` belongs to a rewind chain: the place that entered it, or a frame above it,
    /// holds a `rewind` step.
    fn in_rewind_chain(&self, view: &RunView<'_>, frame: &FrameRef) -> bool {
        let mut at = frame.clone();
        for _ in 0..=view.frames().count() {
            let Some((parent, place)) = view.frame(&at).and_then(|seen| seen.entered_by) else {
                return false;
            };
            if in_rewind(place) {
                return true;
            }
            at = parent;
        }
        false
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
