//! The failover restart, as the section "Failover" of `docs/architecture/pipeline-engine.md`
//! states it: the run has lost its home runner, with its worktree and unpushed commits, while a
//! job waited for it. The plan clears the home, replaces the run's live `prepare` with one from
//! the last pushed head, restarts the current frame at the first call site that ran after that
//! push, and charges the waiting call an attempt, failing it at `ATTEMPT_CAP`. Rewind chains go
//! on, and wait for the new `prepare`.
//!
//! A failover adds no walking or rewind rule of its own: it chooses the target and the charge,
//! and the walk and the step's end phase do the rest.

use super::ending::{delete, in_rewind, in_rewind_chain, set_state};
use super::guard::{ExceededEnd, GuardError};
use super::invocation::executor_of;
use super::plan::{
    DeletionReason, EdgeEnd, EdgeReason, FrameRef, JobRef, NewEdge, NewJob, Plan, PlannedResult,
    PlannedWork,
};
use super::results::{charged_attempts, last_push};
use super::rewind;
use super::state::{
    Cause, FrameStatus, InteractionKind, LiveJob, LiveWork, ReportedFact, ResultEnd,
};
use super::step::{Inputs, StepError};
use super::view::{RunView, ViewError};
use super::walk::{Failed, Item, Walk};
use crate::ids::{FrameId, JobId};
use crate::pipeline::StatusKey;
use crate::pipeline::builtins::Executor;
use crate::pipeline::load::CallPlace;
use crate::queue::ATTEMPT_CAP;

/// The call a failover charges an attempt: its frame and place, and its live job.
struct Charged {
    /// The call's frame.
    frame: FrameId,
    /// The call's place.
    place: CallPlace,
    /// Its live job, which waited for the home or for the `prepare` that did.
    job: JobId,
}

impl Inputs<'_> {
    /// The run has lost its home runner while the live job `job` waited for it: the failover
    /// restart, with no finished job.
    ///
    /// A job that is not live, is leased, or is neither a call job nor a `prepare` is refused
    /// ([`StepError::UnknownJob`]): only those wait for a home, and a job that waits holds no
    /// lease. The plan is built with a new `prepare`; when that plan closes the run, it is built
    /// again without one, so that no `prepare` outlives the closed run. A run whose closing value
    /// marks its worktree as given up gets no new `prepare` at all.
    pub(super) fn home_lost(&self, plan: &mut Plan, job: &JobId) -> Result<(), StepError> {
        let waiting = self.live(job)?;
        let waits = matches!(waiting.work, LiveWork::Call { .. } | LiveWork::Prepare);
        if !waits || waiting.leased {
            return Err(StepError::UnknownJob(job.clone()));
        }
        let lost = self
            .walk(None)
            .endings()
            .closing_value(plan)
            .is_some_and(|closing| closing.worktree_lost);
        let mut draft = plan.clone();
        self.fail_over(&mut draft, waiting, !lost)?;
        if !lost && draft.closed.is_some() {
            draft = plan.clone();
            self.fail_over(&mut draft, waiting, false)?;
        }
        *plan = draft;
        Ok(())
    }

    /// The failover's rule, in its order: the home is cleared, every live unleased `prepare` is
    /// replaced, the charged call and the current frame are found, the frame's target is read,
    /// the new `prepare` is inserted when `prepare` says so, the charge is recorded and the frame
    /// restarted, or the charged call fails at the cap, the kept rewind jobs wait for the new
    /// `prepare`, and the end phase runs.
    fn fail_over(
        &self,
        plan: &mut Plan,
        waiting: &LiveJob,
        prepare: bool,
    ) -> Result<(), StepError> {
        let walk = self.walk(None);
        plan.clear_home = true;
        self.replace_prepares(plan, &walk);
        let charged = self.charged(plan, &walk, waiting)?;
        let current = self.current_frame(plan, &walk, waiting)?;
        let restart = match current {
            Some(frame) => {
                let target = self.target(plan, &walk, &frame)?;
                Some((frame, target))
            }
            None => None,
        };
        let new_prepare = prepare.then(|| insert_prepare(plan, &walk));
        let at_cap = charged.as_ref().is_some_and(|call| {
            let stored = FrameRef::Stored(call.frame.clone());
            charged_attempts(&walk.view(plan), &stored, &call.place).saturating_add(1)
                >= ATTEMPT_CAP
        });
        if let Some(call) = charged.as_ref().filter(|_| !at_cap) {
            // Recorded before the restart, so that the redone call's job starts with the charge.
            self.record(plan, &walk, call, ResultEnd::LostAttempt)?;
        }
        let mut failed = None;
        if let Some((frame, target)) = &restart {
            let stands_in = charged
                .as_ref()
                .is_some_and(|call| FrameRef::Stored(call.frame.clone()) == *frame);
            if !(at_cap && stands_in) {
                failed = self.restart(plan, &walk, frame, *target)?;
            }
        }
        if let Some(call) = charged.as_ref().filter(|_| at_cap) {
            failed = self.fail_charged(plan, &walk, call)?.or(failed);
        }
        self.keep_rewinds(plan, &walk, new_prepare)?;
        self.end_phase(plan, &walk, None, failed)
    }

    /// Deletes every live unleased `prepare` of the run as `withdrawn`, whoever planned it, with
    /// the open interactions that block it but an escalation and a `cancelled` one: each prepared
    /// the worktree on the home that is gone.
    fn replace_prepares(&self, plan: &mut Plan, walk: &Walk<'_>) {
        let endings = walk.endings();
        for job in &self.state.jobs {
            if job.work == LiveWork::Prepare && !job.leased {
                delete(plan, &job.id, DeletionReason::Withdrawn);
                endings.withdraw_interactions(plan, &job.id, None);
            }
        }
    }

    /// The call the failover charges. A call job that is not late is its own call. A `prepare`
    /// charges the first call job of no rewind chain that it blocks, else the first job of a
    /// rewind chain that it blocks, else nothing. A late job is deleted with the interactions
    /// that block it, and charges nothing, since its call is no longer wanted.
    fn charged(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        waiting: &LiveJob,
    ) -> Result<Option<Charged>, StepError> {
        match &waiting.work {
            LiveWork::Call {
                frame,
                place,
                late: false,
                ..
            } => Ok(Some(Charged {
                frame: frame.clone(),
                place: place.clone(),
                job: waiting.id.clone(),
            })),
            LiveWork::Call { late: true, .. } => {
                walk.endings()
                    .end_job(plan, &waiting.id, DeletionReason::Withdrawn)?;
                Ok(None)
            }
            LiveWork::Prepare => {
                let view = walk.view(plan);
                let mut call = None;
                let mut rewinding = None;
                for blocked in &waiting.blocks {
                    let Some(job) = self.state.jobs.iter().find(|job| job.id == *blocked) else {
                        continue;
                    };
                    let LiveWork::Call {
                        frame,
                        place,
                        late: false,
                        ..
                    } = &job.work
                    else {
                        continue;
                    };
                    let stored = FrameRef::Stored(frame.clone());
                    let found = Charged {
                        frame: frame.clone(),
                        place: place.clone(),
                        job: job.id.clone(),
                    };
                    if rewind::root(&view, &stored, place)?.is_some() {
                        if rewinding.is_none() {
                            rewinding = Some(found);
                        }
                    } else if call.is_none() {
                        call = Some(found);
                    }
                }
                Ok(call.or(rewinding))
            }
            LiveWork::Interaction(_)
            | LiveWork::Release
            | LiveWork::AwaitMerged
            | LiveWork::CancelPath
            | LiveWork::Other => Ok(None),
        }
    }

    /// The frame the failover restarts: the waiting job's, when it is an active frame and the job
    /// a call job of no rewind chain that is not late, else the deepest active frame of no rewind
    /// chain; `None` when there is none, as in a closing run.
    fn current_frame(
        &self,
        plan: &Plan,
        walk: &Walk<'_>,
        waiting: &LiveJob,
    ) -> Result<Option<FrameRef>, StepError> {
        let view = walk.view(plan);
        let active = |frame: &FrameRef| {
            view.frame(frame)
                .is_some_and(|seen| seen.state.status == FrameStatus::Active)
                && !in_rewind_chain(&view, frame)
        };
        if let LiveWork::Call {
            frame,
            place,
            late: false,
            ..
        } = &waiting.work
        {
            let stored = FrameRef::Stored(frame.clone());
            if !in_rewind(place)
                && active(&stored)
                && rewind::root(&view, &stored, place)?.is_none()
            {
                return Ok(Some(stored));
            }
        }
        let mut deepest: Option<(usize, FrameRef)> = None;
        for frame in view.frames().filter(|frame| active(frame)) {
            let depth = depth(&view, &frame)?;
            if deepest.as_ref().is_none_or(|(most, _)| depth > *most) {
                deepest = Some((depth, frame));
            }
        }
        Ok(deepest.map(|(_, frame)| frame))
    }

    /// The position the failover restarts `frame` at. After the last push that is not late, it is
    /// the lowest position of a site with a result that is not late, in the frame's current pass
    /// and recorded after that push. With no such push, it is the lowest position of a site with
    /// a result that is not late, in any pass: nothing the frame committed has survived. With no
    /// result either way, it is the frame's own position. A result of a frame below counts at the
    /// site that entered it, and one of a rewind chain does not count.
    fn target(&self, plan: &Plan, walk: &Walk<'_>, frame: &FrameRef) -> Result<u32, StepError> {
        let view = walk.view(plan);
        let state = walk.frame_state(plan, frame)?;
        let pass = state.pass();
        let pushed = view
            .results()
            .filter(|result| !result.late)
            .filter(|result| {
                result
                    .facts
                    .iter()
                    .any(|fact| matches!(fact, ReportedFact::Pushed(_)))
            })
            .map(|result| result.at)
            .last();
        let mut lowest: Option<usize> = None;
        for result in view.results().filter(|result| !result.late) {
            let Some(place) = place_in(&view, frame, &result.frame, result.place)? else {
                continue;
            };
            if pushed.is_some_and(|at| result.at <= at || place.pass != pass) {
                continue;
            }
            let position = walk.position(plan, frame, &place.site)?;
            if lowest.is_none_or(|lowest| position < lowest) {
                lowest = Some(position);
            }
        }
        match lowest {
            Some(position) => Ok(
                u32::try_from(position).map_err(|_| GuardError::PositionOutOfRange(position))?
            ),
            None => Ok(state.position),
        }
    }

    /// Restarts `frame` at the site position `target`: the frame is cleared, its hold dropped and
    /// its next pass started at the target, raising no counter, and the walk plans the target.
    fn restart(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        frame: &FrameRef,
        target: u32,
    ) -> Result<Option<Failed>, StepError> {
        let list = walk.list(plan, frame)?;
        let state = walk
            .frame_state(plan, frame)?
            .end_exceeded(list, ExceededEnd::CutOff)?
            .next_pass(target);
        set_state(plan, frame, state);
        walk.endings().clear(plan, frame)?;
        let position =
            usize::try_from(target).map_err(|_| GuardError::PositionOutOfRange(usize::MAX))?;
        walk.run(
            plan,
            Item::Site {
                frame: frame.clone(),
                position,
            },
        )
    }

    /// The charged call has reached `ATTEMPT_CAP`: it gets the status `failed` with the cause
    /// `home_lost`, its live job is deleted with what blocks it, and the status goes where the
    /// call's statuses go. What the deleted job blocked waits for what the plan plans after it.
    fn fail_charged(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        call: &Charged,
    ) -> Result<Option<Failed>, StepError> {
        let end = ResultEnd::Status {
            status: StatusKey::Failed,
            cause: Some(Cause::HomeLost),
        };
        self.record(plan, walk, call, end)?;
        walk.endings()
            .end_job(plan, &call.job, DeletionReason::Withdrawn)?;
        let item = Item::Status {
            frame: FrameRef::Stored(call.frame.clone()),
            place: call.place.clone(),
            status: StatusKey::Failed,
        };
        let failed = walk.run(plan, item)?;
        let live = self.live(&call.job)?;
        self.link_successors(plan, live)?;
        Ok(failed)
    }

    /// Records `end` at the charged call, with what binding it again reads; a default rewind's
    /// call reads nothing.
    fn record(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        call: &Charged,
        end: ResultEnd,
    ) -> Result<(), StepError> {
        let stored = FrameRef::Stored(call.frame.clone());
        let path = walk.placed(plan, &stored, &call.place)?.path;
        let read = if rewind::is_default_place(&walk.view(plan), &stored, &call.place)? {
            Vec::new()
        } else {
            walk.rebind(plan, &stored, &call.place)?
        };
        plan.results.push(PlannedResult {
            frame: stored,
            place: call.place.clone(),
            path,
            end,
            read,
            produced: Vec::new(),
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        });
        Ok(())
    }

    /// Keeps each live job of a rewind chain that the plan does not delete and whose call runs on
    /// the runner, a leased one included: the new `prepare`, when the plan inserts one, blocks
    /// it, the `capacity` interactions that block it go, and its wait for a home starts afresh.
    fn keep_rewinds(
        &self,
        plan: &mut Plan,
        walk: &Walk<'_>,
        prepare: Option<usize>,
    ) -> Result<(), StepError> {
        let mut kept = Vec::new();
        {
            let view = walk.view(plan);
            for job in &self.state.jobs {
                let LiveWork::Call { frame, place, .. } = &job.work else {
                    continue;
                };
                if plan.deletions.iter().any(|gone| gone.job == job.id) {
                    continue;
                }
                let stored = FrameRef::Stored(frame.clone());
                if rewind::root(&view, &stored, place)?.is_none()
                    || rewind::is_default_place(&view, &stored, place)?
                {
                    continue;
                }
                let (executor, _) = executor_of(&walk.placed(plan, &stored, place)?)?;
                if executor == Executor::Runner {
                    kept.push(job.id.clone());
                }
            }
        }
        let endings = walk.endings();
        for job in kept {
            if let Some(prepare) = prepare {
                plan.edges.push(NewEdge {
                    blocked: EdgeEnd::Job(JobRef::Live(job.clone())),
                    blocker: EdgeEnd::Job(JobRef::New(prepare)),
                    reason: EdgeReason::Pipeline,
                });
            }
            endings.withdraw_interactions(plan, &job, Some(InteractionKind::Capacity));
            plan.home_waits.push(job);
        }
        Ok(())
    }
}

/// Inserts the failover's `prepare`, from the last push a result reports, a late one included, or
/// from the commit the run's entry started from when there is none. It blocks the item's
/// `release`, and gives its index.
fn insert_prepare(plan: &mut Plan, walk: &Walk<'_>) -> usize {
    let head = last_push(&walk.view(plan)).map(|push| push.head.clone());
    let index = plan.jobs.len();
    plan.jobs.push(NewJob {
        work: PlannedWork::Prepare { head },
        attempts: 0,
    });
    plan.edges.push(NewEdge {
        blocked: EdgeEnd::Release,
        blocker: EdgeEnd::Job(JobRef::New(index)),
        reason: EdgeReason::Pipeline,
    });
    index
}

/// The place in `frame` of a call at `place` in `of`: the place itself when `of` is `frame`, else
/// that of the call that entered the frame below `frame` on the way up; `None` when `of` is not
/// `frame` or below it, or when the way up passes a place in a rewind chain.
fn place_in(
    view: &RunView<'_>,
    frame: &FrameRef,
    of: &FrameRef,
    place: &CallPlace,
) -> Result<Option<CallPlace>, ViewError> {
    let mut at = of.clone();
    let mut place = place.clone();
    for _ in 0..=view.frames().count() {
        if in_rewind(&place) {
            return Ok(None);
        }
        if at == *frame {
            return Ok(Some(place));
        }
        let seen = view
            .frame(&at)
            .ok_or_else(|| ViewError::UnknownFrame(at.clone()))?;
        let Some((parent, entered)) = seen.entered_by else {
            return Ok(None);
        };
        place = entered.clone();
        at = parent;
    }
    Err(ViewError::UnknownFrame(of.clone()))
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
