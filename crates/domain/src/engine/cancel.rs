//! A person's cancel at an escalation that the run waits for, and the end of the cancel path's
//! job, as the subsection "Answers to an escalation" of `docs/architecture/pipeline-engine.md`
//! states them: a cancel gives up a failed rewind chain or a kept job, and the run then ends as at
//! a `stop` without an `escalate` ([`super::Endings::cancel`]). A rewind chain is always given up
//! by one rule, [`give_up_chain`], which the walk also calls for a chain that comes to a bound job
//! once the run has given up its worktree.
//!
//! A cancel adds no rewind or closing rule of its own: it gives up what the escalation held, and
//! the step's end phase runs the other rewinds, the releases and the close.

use std::cmp::Reverse;

use super::ending::{delete, set_owner};
use super::invocation::executor_of;
use super::plan::{DeletionReason, Fate, FrameRef, Plan};
use super::rewind::{self, Chain, RewindJob};
use super::state::{FrameStatus, LiveJob, LiveWork};
use super::step::{Inputs, StepError};
use super::view::{RunView, ViewError};
use super::walk::Walk;
use crate::ids::JobId;
use crate::pipeline::builtins::Executor;

impl Inputs<'_> {
    /// The cancel path's job `job` has ended, having undone what the work item owned: it ends,
    /// and [`super::Endings::cancelled`] retires what the item owns and closes the run. A job that
    /// is not a live cancel path's job is refused ([`StepError::UnknownJob`]).
    pub(super) fn cancel_path_done(&self, plan: &mut Plan, job: &JobId) -> Result<(), StepError> {
        let live = self.live(job)?;
        if live.work != LiveWork::CancelPath {
            return Err(StepError::UnknownJob(job.clone()));
        }
        plan.finished = Some(Fate::Ended);
        self.walk(Some(job)).endings().cancelled(plan, false)?;
        Ok(())
    }

    /// A person has cancelled at `escalation`, the escalation of the failed rewind `chain`, its
    /// rerun planned behind it or not. The escalation ends, the run ends by the cancel rule, the
    /// chain is given up with its rerun, each call job the escalation held back ends through
    /// `end_job`, and the end phase follows with no finished job.
    pub(super) fn give_up_rewind(
        &self,
        plan: &mut Plan,
        escalation: &LiveJob,
        chain: &Chain,
    ) -> Result<(), StepError> {
        plan.finished = Some(Fate::Ended);
        let walk = self.walk(Some(&escalation.id));
        let endings = walk.endings();
        endings.cancel(plan, false)?;
        give_up_chain(plan, &walk, chain)?;
        for blocked in &escalation.blocks {
            let call = self
                .state
                .jobs
                .iter()
                .any(|job| job.id == *blocked && matches!(job.work, LiveWork::Call { .. }));
            if call && !plan.deletions.iter().any(|gone| gone.job == *blocked) {
                endings.end_job(plan, blocked, DeletionReason::Withdrawn)?;
            }
        }
        self.end_phase(plan, &walk, None, None)
    }

    /// A person has cancelled at `escalation`, behind which the jobs `kept` have spent their
    /// retries. The escalation ends.
    ///
    /// A kept cancel path's job is deleted, and the cancel path ends as given up
    /// ([`super::Endings::cancelled`]): the run closes as `Stopped`, and nothing else happens.
    /// Otherwise each kept job is deleted as `withdrawn` with the open interactions that block it
    /// but an escalation and a `cancelled` one. A kept `prepare` gives up the run's worktree, and
    /// with it every rewind chain whose bound job it blocks. The run then ends by the cancel rule,
    /// each of those chains is given up, and the end phase follows with no finished job.
    pub(super) fn give_up_kept(
        &self,
        plan: &mut Plan,
        escalation: &LiveJob,
        kept: &[&JobId],
    ) -> Result<(), StepError> {
        plan.finished = Some(Fate::Ended);
        let walk = self.walk(Some(&escalation.id));
        let endings = walk.endings();
        let kept: Vec<&LiveJob> = kept
            .iter()
            .filter_map(|id| self.state.jobs.iter().find(|job| job.id == **id))
            .collect();
        if let Some(cancel_path) = kept.iter().find(|job| job.work == LiveWork::CancelPath) {
            delete(plan, &cancel_path.id, DeletionReason::Withdrawn);
            endings.cancelled(plan, true)?;
            return Ok(());
        }
        let mut worktree_lost = false;
        let mut chains: Vec<Chain> = Vec::new();
        for job in kept {
            if job.work == LiveWork::Prepare {
                worktree_lost = true;
                for chain in self.bound_chains(plan, &walk, job)? {
                    if !chains.contains(&chain) {
                        chains.push(chain);
                    }
                }
            }
            match job.work {
                LiveWork::Call { .. } => {
                    endings.end_job(plan, &job.id, DeletionReason::Withdrawn)?;
                }
                _ => {
                    delete(plan, &job.id, DeletionReason::Withdrawn);
                    endings.withdraw_interactions(plan, &job.id, None);
                }
            }
        }
        endings.cancel(plan, worktree_lost)?;
        for chain in &chains {
            give_up_chain(plan, &walk, chain)?;
        }
        self.end_phase(plan, &walk, None, None)
    }

    /// The rewind chains of the live call jobs that `prepare` blocks and that run on the runner,
    /// each chain once: those that need the worktree the `prepare` would have made. A default
    /// rewind runs on the plane and is never among them.
    fn bound_chains(
        &self,
        plan: &Plan,
        walk: &Walk<'_>,
        prepare: &LiveJob,
    ) -> Result<Vec<Chain>, StepError> {
        let view = walk.view(plan);
        let mut chains = Vec::new();
        for blocked in &prepare.blocks {
            let Some(job) = self.state.jobs.iter().find(|job| job.id == *blocked) else {
                continue;
            };
            let LiveWork::Call { frame, place, .. } = &job.work else {
                continue;
            };
            let stored = FrameRef::Stored(frame.clone());
            let Some((chain, _)) = rewind::root(&view, &stored, place)? else {
                continue;
            };
            if rewind::is_default_place(&view, &stored, place)? {
                continue;
            }
            let (executor, _) = executor_of(&walk.placed(plan, &stored, place)?)?;
            if executor == Executor::Runner && !chains.contains(&chain) {
                chains.push(chain);
            }
        }
        Ok(chains)
    }
}

/// Gives up the rewind chain `chain`, the one rule by which a cancel or a lost worktree ends a
/// chain. Every live job of the chain that the plan does not delete ends through `end_job`: an
/// unleased one is deleted, and a leased one marked late. Every active frame that a call of the
/// chain entered, at any depth, is abandoned, the deepest first; the chain's holder frame has
/// already been abandoned and is not among them. The resources the chain still owes go to the
/// receiver of the closing value ([`super::Endings::receiver`]), so that no rewind plans the chain
/// again.
pub(super) fn give_up_chain(
    plan: &mut Plan,
    walk: &Walk<'_>,
    chain: &Chain,
) -> Result<(), StepError> {
    let endings = walk.endings();
    let jobs: Vec<JobId> = rewind::jobs(&walk.view(plan), walk.finished)?
        .into_iter()
        .filter_map(|(job, of, _)| match job {
            RewindJob::Live(id) if of == *chain => Some(id),
            _ => None,
        })
        .collect();
    for job in jobs {
        endings.end_job(plan, &job, DeletionReason::Withdrawn)?;
    }
    for frame in entered_frames(&walk.view(plan), chain)? {
        let active = walk
            .view(plan)
            .frame(&frame)
            .is_some_and(|seen| seen.state.status == FrameStatus::Active);
        if active {
            endings.abandon(plan, &frame)?;
        }
    }
    let receiver = endings.receiver(plan);
    for resource in rewind::resources(&walk.view(plan), chain)? {
        set_owner(plan, resource, receiver.clone());
    }
    Ok(())
}

/// The active frames that a call of `chain` entered, at any depth below it, the deepest first.
fn entered_frames(view: &RunView<'_>, chain: &Chain) -> Result<Vec<FrameRef>, ViewError> {
    let mut found = Vec::new();
    for frame in view.frames() {
        let Some(seen) = view.frame(&frame) else {
            continue;
        };
        if seen.state.status != FrameStatus::Active {
            continue;
        }
        let Some((parent, place)) = seen.entered_by else {
            continue;
        };
        if rewind::root(view, &parent, place)?.is_some_and(|(of, _)| of == *chain) {
            found.push((depth(view, &frame)?, frame));
        }
    }
    found.sort_by_key(|(depth, _)| Reverse(*depth));
    Ok(found.into_iter().map(|(_, frame)| frame).collect())
}

/// The number of frames above `frame`.
fn depth(view: &RunView<'_>, frame: &FrameRef) -> Result<usize, ViewError> {
    let mut at = frame.clone();
    for depth in 0..=view.frames().count() {
        let seen = view
            .frame(&at)
            .ok_or_else(|| ViewError::UnknownFrame(at.clone()))?;
        match seen.entered_by {
            Some((parent, _)) => at = parent,
            None => return Ok(depth),
        }
    }
    Err(ViewError::UnknownFrame(frame.clone()))
}
