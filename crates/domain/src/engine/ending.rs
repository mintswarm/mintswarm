//! How a frame ends, as `docs/architecture/pipelines.md` §6.3 and §6.7 and the section "How a
//! frame ends" of `docs/architecture/pipeline-engine.md` state it: a normal leave, a control
//! expression that settles a status, abandonment, a `restart` with its irreversible barrier, the
//! jobs and interactions that go with a frame, and who owns what a late job makes.
//!
//! Each rule appends to the step's plan and reads the run through a [`RunView`], so it sees what
//! the same plan has already added. A rule that refuses leaves the plan as it was.
//!
//! How a run ends, by a root exit, a hand-over to an escalation, a `stop` or a `rematch`, and how
//! it closes, is in [`super::run_end`], over the helpers this module shares with it.

use std::collections::BTreeSet;
use std::fmt;

use super::guard::{ExceededEnd, GuardError, Guarded, Transfer};
use super::plan::{
    Deletion, DeletionReason, FrameRef, JobRef, PayloadChange, PayloadUpdate, Plan, PlannedResult,
    PlannedWork,
};
use super::record::set_validity;
use super::results::committed_merges;
use super::revision::{RevisionRef, Validity};
use super::state::{
    Cause, FrameState, FrameStatus, InteractionKind, LiveJob, LiveWork, Owner, ResultEnd, RunState,
};
use super::timeout;
use super::view::{ResourceRef, RunView, ViewError};
use crate::ids::{FrameId, JobId};
use crate::pipeline::action::ActionImpl;
use crate::pipeline::load::{CallPlace, CompiledProgram, PlaceChain, PlaceError, ProgramFrame};
use crate::pipeline::{Name, StatusKey};

/// The effect of an assignment, which belongs to its interaction and, once its interaction has
/// ended, to its call's frame, where it is due for release.
pub(super) const ASSIGN: &str = "assign";

/// The rules by which frames end, over one run.
#[derive(Debug, Clone, Copy)]
pub struct Endings<'a> {
    /// The run's compiled program.
    pub program: &'a CompiledProgram,
    /// Its stored state.
    pub state: &'a RunState,
    /// The job whose end the step handles; `None` when it handles none. It may still stand in
    /// [`RunState::jobs`], and no rule deletes it or marks it late.
    pub finished: Option<&'a JobId>,
}

/// What a `restart` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Restarted {
    /// It went ahead: the next pass starts at its target, and the frames below were abandoned.
    Ahead,
    /// The guard cancelled it at its counter's `max`. The `exceeded` chain named runs, and
    /// nothing has ended.
    Cancelled {
        /// The guarded call site.
        guarded: Name,
        /// The index, counted from 0, of the guard's entry in the guarded site's `rounds`.
        rounds: usize,
    },
    /// It would cross a committed merge. The issuing call has the status `failed`, recorded in
    /// the plan, which goes where this says.
    Refused(RefusedTo),
}

/// Where the `failed` status of a refused `restart` goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusedTo {
    /// To the issuing call's own routing of `failed`, as any status of that call.
    Handler,
    /// On from the issuing call, as a status that it does not catch: for a hook to the call
    /// site of the hook, for every other call out of the call list.
    Up,
    /// Out of the call list that holds the root, also when the issuing call is a hook: the
    /// `restart` ended the `exceeded` chain of that call's own cancelled transfer.
    CallList,
}

/// What the rules refuse, before they change the plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndingError {
    /// The state does not fit the program.
    View(ViewError),
    /// The guard refuses the transfer.
    Guard(GuardError),
    /// The frame has already ended.
    Ended(FrameRef),
    /// A root frame cannot leave by this rule; how a run ends is another's.
    Root(FrameRef),
    /// A late job of the frame made something, every frame up to the root has left, and the
    /// closing value names no heir.
    NoHeir(FrameId),
    /// A refused `restart` whose issuing call has no result, and the caller gave nothing it ran
    /// with.
    NoResult(CallPlace),
    /// The work item has no live call job of this id.
    UnknownJob(JobId),
    /// The plan has a call job in a frame that ends: jobs are planned after the endings.
    PlannedCall(FrameRef),
    /// The run is closing already, in the state or in the plan, so it cannot end again.
    Closing,
    /// The run is not closing, in the state or in the plan, so there is nothing to close.
    NotClosing,
    /// The run has no root frame.
    NoRoot,
}

impl fmt::Display for EndingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EndingError::View(error) => write!(f, "{error}"),
            EndingError::Guard(error) => write!(f, "{error}"),
            EndingError::Ended(frame) => write!(f, "the frame {frame:?} has already ended"),
            EndingError::Root(frame) => write!(f, "the frame {frame:?} is a root frame"),
            EndingError::NoHeir(frame) => write!(
                f,
                "every frame up from {frame:?} has left, and the closing value names no heir"
            ),
            EndingError::NoResult(place) => write!(
                f,
                "the refused restart's issuing call at {place:?} has no result, and nothing says \
                 what it ran with"
            ),
            EndingError::UnknownJob(job) => write!(f, "the work item has no live call job {job:?}"),
            EndingError::PlannedCall(frame) => {
                write!(f, "the plan has a call job in the ending frame {frame:?}")
            }
            EndingError::Closing => write!(f, "the run is closing already"),
            EndingError::NotClosing => write!(f, "the run is not closing"),
            EndingError::NoRoot => write!(f, "the run has no root frame"),
        }
    }
}

impl std::error::Error for EndingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            EndingError::View(error) => Some(error),
            EndingError::Guard(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ViewError> for EndingError {
    fn from(error: ViewError) -> EndingError {
        EndingError::View(error)
    }
}

impl From<PlaceError> for EndingError {
    fn from(error: PlaceError) -> EndingError {
        EndingError::View(error.into())
    }
}

impl From<GuardError> for EndingError {
    fn from(error: GuardError) -> EndingError {
        EndingError::Guard(error)
    }
}

/// Runs `rule` on a copy of `plan`, which replaces the plan only when the rule succeeds.
pub(super) fn atomically<T, E>(
    plan: &mut Plan,
    rule: impl FnOnce(&mut Plan) -> Result<T, E>,
) -> Result<T, E> {
    let mut draft = plan.clone();
    let done = rule(&mut draft)?;
    *plan = draft;
    Ok(done)
}

impl<'a> Endings<'a> {
    /// A control expression has taken effect at a call site of `frame`: the active frames below
    /// it are abandoned, those of a rewind chain excepted.
    pub fn settle(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        atomically(plan, |plan| self.settle_in(plan, frame))
    }

    /// As [`Endings::settle`], and the call jobs of `frame` itself end: an unleased one is
    /// deleted with the interactions that block it, and a leased one is marked late. A job whose
    /// place holds a `rewind` step stays. A `restart` that goes ahead and a failover clear the
    /// frame they go back in.
    pub fn clear(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        atomically(plan, |plan| self.clear_in(plan, frame))
    }

    /// The guarded `restart` `transfer` in `frame`.
    ///
    /// The barrier comes first: a `restart` that would cross a committed merge is refused, and
    /// the issuing call gets the result `failed` with the cause `crosses_merge`. Its `read` is
    /// that of the call's first result that is not late and ended with an outcome or a status,
    /// else `ran_with`, what the caller says the call ran with. A refused `restart` changes no
    /// frame, counter or hold. Then the guard decides: a cancelled `restart` changes only the
    /// frame's hold, and one that goes ahead starts the next pass and clears the frame
    /// ([`Endings::clear`]).
    pub fn restart(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        transfer: &Transfer,
        ran_with: Option<&[RevisionRef]>,
    ) -> Result<Restarted, EndingError> {
        atomically(plan, |plan| {
            self.restart_in(plan, frame, transfer, ran_with)
        })
    }

    /// `frame` leaves normally: the frames below it are settled, its resources but an assignment
    /// go to its parent frame, and it is marked left. Nothing is undone. Its own live jobs are
    /// its caller's, and a root frame's exit is how a run ends, which this rule refuses.
    pub fn leave(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        atomically(plan, |plan| self.leave_in(plan, frame))
    }

    /// `frame` and the active frames below it, those of a rewind chain excepted, are abandoned:
    /// each drops its hold, its valid revisions are invalidated, its call jobs end as
    /// [`Endings::clear`] ends them, and its resources stay with it until they are undone.
    pub fn abandon(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        atomically(plan, |plan| self.abandon_in(plan, frame))
    }

    /// Ends the call job `job`: an unleased one is deleted for `reason` with every open
    /// interaction that blocks it, and a leased one is marked late. The finished job is left
    /// alone. Every deleted interaction, the job itself when it is a human call, gives what it
    /// owns to its call's frame ([`Endings::end_interaction`]).
    ///
    /// An escalation, a `cancelled` interaction and a human call of a rewind chain that block it
    /// stay. A job deleted twice keeps one deletion, and `deadline` wins over `withdrawn`. A
    /// waiting call, a human call or an event wait, that a status has left a timeout chain of, as its live job or the plan marks it, is
    /// deleted as `deadline` whatever `reason` says, and so is one deleted as what blocks it.
    pub fn end_job(
        &self,
        plan: &mut Plan,
        job: &JobId,
        reason: DeletionReason,
    ) -> Result<(), EndingError> {
        atomically(plan, |plan| self.end_job_in(plan, job, reason))
    }

    /// Deletes the open interactions that block the call job `job`, which itself ends otherwise,
    /// as a late job that suspends does, and as [`Endings::end_job`] deletes them.
    pub fn withdraw_blockers(&self, plan: &mut Plan, job: &JobId) -> Result<(), EndingError> {
        atomically(plan, |plan| {
            let (_, frame, _) = self.call_job(job)?;
            let frame = frame.clone();
            self.withdraw(plan, job, &frame, &mut BTreeSet::new())
        })
    }

    /// Deletes as `withdrawn` the unleased open interactions that block the live job `job`, as a
    /// failover deletes them with a `prepare` it replaces and from a rewind job it keeps: each of
    /// the kind `only`, or, without one, each but an escalation and a `cancelled` interaction,
    /// which stay. A `capacity` interaction, the one that blocks such a job, owns nothing.
    pub(super) fn withdraw_interactions(
        &self,
        plan: &mut Plan,
        job: &JobId,
        only: Option<InteractionKind>,
    ) {
        let blockers: Vec<&JobId> = self
            .state
            .jobs
            .iter()
            .filter(|blocker| blocker.blocks.contains(job) && !blocker.leased)
            .filter(|blocker| match (&blocker.work, only) {
                (LiveWork::Interaction(kind), Some(only)) => *kind == Some(only),
                (
                    LiveWork::Interaction(Some(
                        InteractionKind::Escalation | InteractionKind::Cancelled,
                    )),
                    None,
                ) => false,
                (LiveWork::Interaction(_), None) => true,
                _ => false,
            })
            .map(|blocker| &blocker.id)
            .collect();
        for blocker in blockers {
            delete(plan, blocker, DeletionReason::Withdrawn);
        }
    }

    /// The interaction `job` ends or is deleted: everything it owns goes to its call's frame
    /// `frame`, where an assignment is due for release.
    pub fn end_interaction(
        &self,
        plan: &mut Plan,
        job: &JobId,
        frame: &FrameId,
    ) -> Result<(), EndingError> {
        atomically(plan, |plan| {
            let stored = FrameRef::Stored(frame.clone());
            self.view(plan)
                .frame(&stored)
                .ok_or(ViewError::UnknownFrame(stored))?;
            self.give_to_frame(plan, job, frame);
            Ok(())
        })
    }

    /// Who owns what a late job of `frame` made with the effect `effect`.
    ///
    /// An assignment goes to the job's own frame, where it is due for release. Anything that a job
    /// of a rewind chain's frame made goes to the work item, since nothing undoes a rewind. Anything else goes
    /// up from the frame while the frame has left: the first frame that is active or abandoned
    /// owns it, so an abandoned one has it undone. Above a root frame that has left, the heir of
    /// the closing value owns it, the plan's before the state's.
    pub fn late_owner(
        &self,
        plan: &Plan,
        frame: &FrameId,
        effect: &str,
    ) -> Result<Owner<FrameId, JobRef>, EndingError> {
        let view = self.view(plan);
        if effect == ASSIGN {
            view.frame(&FrameRef::Stored(frame.clone()))
                .ok_or_else(|| ViewError::UnknownFrame(FrameRef::Stored(frame.clone())))?;
            return Ok(Owner::Frame(frame.clone()));
        }
        if in_rewind_chain(&view, &FrameRef::Stored(frame.clone())) {
            return Ok(Owner::WorkItem);
        }
        let mut at = frame.clone();
        for _ in 0..=view.frames().count() {
            let here = FrameRef::Stored(at.clone());
            let seen = view
                .frame(&here)
                .ok_or_else(|| ViewError::UnknownFrame(here.clone()))?;
            if seen.state.status != FrameStatus::Left {
                return Ok(Owner::Frame(at));
            }
            match seen.entered_by {
                Some((FrameRef::Stored(parent), _)) => at = parent,
                Some((parent @ FrameRef::New(_), _)) => {
                    return Err(ViewError::UnknownFrame(parent).into());
                }
                None => return self.heir(plan, frame),
            }
        }
        Err(ViewError::UnknownFrame(FrameRef::Stored(frame.clone())).into())
    }

    /// Whether going back to the site `target` of `frame` would cross a committed merge: one that
    /// ran in `frame` or in any frame below it, whatever its status and late or not, whose call
    /// site in `frame` stands at or after `target`, in whatever pass.
    pub fn crosses_merge(
        &self,
        plan: &Plan,
        frame: &FrameRef,
        target: &Name,
    ) -> Result<bool, EndingError> {
        let view = self.view(plan);
        let target = view
            .position(frame, target)?
            .ok_or_else(|| GuardError::UnknownSite(target.clone()))?;
        for merge in committed_merges(&view) {
            let Some(site) = self.site_in(&view, frame, &merge.frame, merge.place)? else {
                continue;
            };
            if view
                .position(frame, &site)?
                .is_some_and(|position| position >= target)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn view<'p>(&self, plan: &'p Plan) -> RunView<'p>
    where
        'a: 'p,
    {
        RunView {
            program: self.program,
            state: self.state,
            plan,
            opening: None,
        }
    }

    fn settle_in(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        let view = self.view(plan);
        self.active(&view, frame)?;
        let below = self.below(&view, frame);
        self.end_frames(plan, &below, FrameStatus::Abandoned)
    }

    fn clear_in(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        self.settle_in(plan, frame)?;
        self.no_planned_call(plan, frame)?;
        for job in self.jobs_of(frame) {
            self.end_job_in(plan, &job, DeletionReason::Withdrawn)?;
        }
        Ok(())
    }

    fn restart_in(
        &self,
        plan: &mut Plan,
        frame: &FrameRef,
        transfer: &Transfer,
        ran_with: Option<&[RevisionRef]>,
    ) -> Result<Restarted, EndingError> {
        let view = self.view(plan);
        let state = self.active(&view, frame)?.clone();
        let list = self.list(&view, frame)?;
        if self.crosses_merge(plan, frame, &transfer.guarded)? {
            let refused = self.refusal(&view, frame, transfer, ran_with)?;
            let to = self.refused_to(&view, frame, &state, transfer);
            plan.results.push(refused);
            return Ok(Restarted::Refused(to));
        }
        match state.transfer(list, transfer)? {
            Guarded::Ahead(state) => {
                set_state(plan, frame, state);
                self.clear_in(plan, frame)?;
                Ok(Restarted::Ahead)
            }
            Guarded::Cancelled {
                state,
                guarded,
                rounds,
            } => {
                set_state(plan, frame, state);
                Ok(Restarted::Cancelled { guarded, rounds })
            }
        }
    }

    /// The result of a refused `restart` at its issuing call.
    fn refusal(
        &self,
        view: &RunView<'_>,
        frame: &FrameRef,
        transfer: &Transfer,
        ran_with: Option<&[RevisionRef]>,
    ) -> Result<PlannedResult, EndingError> {
        let issuer = &transfer.issuer;
        let first = view.results().find(|result| {
            !result.late
                && result.frame == *frame
                && result.place == issuer
                && matches!(result.end, ResultEnd::Outcome(_) | ResultEnd::Status { .. })
        });
        let read = match (first, ran_with) {
            (Some(first), _) => first.read.to_vec(),
            (None, Some(ran_with)) => ran_with.to_vec(),
            (None, None) => return Err(EndingError::NoResult(issuer.clone())),
        };
        let key = view.program_key(frame)?;
        let path = self.program.resolve_place(&key, issuer)?.path;
        Ok(PlannedResult {
            frame: frame.clone(),
            place: issuer.clone(),
            path,
            end: ResultEnd::Status {
                status: StatusKey::Failed,
                cause: Some(Cause::CrossesMerge {
                    restart: transfer.guarded.clone(),
                }),
            },
            read,
            produced: Vec::new(),
            made: Vec::new(),
            facts: Vec::new(),
            late: false,
        })
    }

    /// Where the status of a refused `restart` goes: out of the call list when the frame's hold
    /// was issued by the same call, on from the call when it already has a `failed` result that
    /// is not late, and else to its own handler.
    fn refused_to(
        &self,
        view: &RunView<'_>,
        frame: &FrameRef,
        state: &FrameState,
        transfer: &Transfer,
    ) -> RefusedTo {
        let issuer = &transfer.issuer;
        if state
            .hold
            .as_ref()
            .is_some_and(|hold| hold.issuer == *issuer)
        {
            return RefusedTo::CallList;
        }
        let failed = view.results().any(|result| {
            !result.late
                && result.frame == *frame
                && result.place == issuer
                && matches!(
                    result.end,
                    ResultEnd::Status {
                        status: StatusKey::Failed,
                        ..
                    }
                )
        });
        if failed {
            RefusedTo::Up
        } else {
            RefusedTo::Handler
        }
    }

    fn leave_in(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        let view = self.view(plan);
        let seen = view
            .frame(frame)
            .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
        let Some((parent, _)) = seen.entered_by else {
            return Err(EndingError::Root(frame.clone()));
        };
        self.active(&view, frame)?;
        self.settle_in(plan, frame)?;
        let view = self.view(plan);
        let state = self.ended_state(&view, frame, FrameStatus::Left)?;
        let moved: Vec<(ResourceRef, FrameId)> = match (frame, &parent) {
            (FrameRef::Stored(id), FrameRef::Stored(parent)) => view
                .resources()
                .filter(|resource| resource.effect != ASSIGN)
                .filter(|resource| resource.owner == Owner::Frame(id.clone()))
                .map(|resource| (resource.id, parent.clone()))
                .collect(),
            _ => Vec::new(),
        };
        set_state(plan, frame, state);
        for (resource, parent) in moved {
            set_owner(plan, resource, Owner::Frame(parent));
        }
        Ok(())
    }

    fn abandon_in(&self, plan: &mut Plan, frame: &FrameRef) -> Result<(), EndingError> {
        let view = self.view(plan);
        self.active(&view, frame)?;
        let mut frames = vec![frame.clone()];
        frames.extend(self.below(&view, frame));
        self.end_frames(plan, &frames, FrameStatus::Abandoned)
    }

    /// Ends each of `frames`, which are active, with `status`: `abandoned` for an abandonment,
    /// `left` for a hand-over. Either way each drops its hold, its valid revisions are
    /// invalidated and its call jobs end as [`Endings::end_job`] ends them.
    pub(super) fn end_frames(
        &self,
        plan: &mut Plan,
        frames: &[FrameRef],
        status: FrameStatus,
    ) -> Result<(), EndingError> {
        for frame in frames {
            self.no_planned_call(plan, frame)?;
        }
        for frame in frames {
            let view = self.view(plan);
            let state = self.ended_state(&view, frame, status)?;
            let valid: Vec<_> = match frame {
                FrameRef::Stored(id) => view
                    .revisions()
                    .filter(|revision| revision.validity == Validity::Valid)
                    .filter(|revision| revision.key.frame == *id)
                    .map(|revision| revision.key.clone())
                    .collect(),
                FrameRef::New(_) => Vec::new(),
            };
            set_state(plan, frame, state);
            for key in valid {
                set_validity(plan, &key, Validity::Invalidated);
            }
            for job in self.jobs_of(frame) {
                self.end_job_in(plan, &job, DeletionReason::Withdrawn)?;
            }
        }
        Ok(())
    }

    /// The state of `frame` once it has ended with `status`, its hold dropped.
    pub(super) fn ended_state(
        &self,
        view: &RunView<'_>,
        frame: &FrameRef,
        status: FrameStatus,
    ) -> Result<FrameState, EndingError> {
        let list = self.list(view, frame)?;
        let seen = view
            .frame(frame)
            .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
        let mut state = seen.state.end_exceeded(list, ExceededEnd::CutOff)?;
        state.status = status;
        Ok(state)
    }

    pub(super) fn end_job_in(
        &self,
        plan: &mut Plan,
        job: &JobId,
        reason: DeletionReason,
    ) -> Result<(), EndingError> {
        if self.finished == Some(job) {
            return Ok(());
        }
        let (live, frame, place) = self.call_job(job)?;
        if live.leased {
            let LiveWork::Call { late, .. } = live.work else {
                return Ok(());
            };
            if !late {
                mark_late(plan, job);
            }
            return Ok(());
        }
        let reason = if timeout::timed_out(live, plan) {
            DeletionReason::Deadline
        } else {
            reason
        };
        delete(plan, job, reason);
        if self.is_human(&self.view(plan), frame, place)? {
            self.give_to_frame(plan, job, frame);
        }
        self.withdraw(plan, job, frame, &mut BTreeSet::new())
    }

    /// Deletes every open interaction that blocks `blocked`, and so on up, each giving what it
    /// owns to its call's frame: a human call's own, any other `frame`, that of the call it
    /// blocks.
    fn withdraw(
        &self,
        plan: &mut Plan,
        blocked: &JobId,
        frame: &FrameId,
        seen: &mut BTreeSet<JobId>,
    ) -> Result<(), EndingError> {
        let blockers: Vec<&LiveJob> = self
            .state
            .jobs
            .iter()
            .filter(|job| job.blocks.contains(blocked))
            .filter(|job| self.finished != Some(&job.id) && !job.leased)
            .collect();
        for blocker in blockers {
            if !seen.insert(blocker.id.clone()) {
                continue;
            }
            let owner = match &blocker.work {
                LiveWork::Interaction(Some(InteractionKind::Escalation))
                | LiveWork::Interaction(Some(InteractionKind::Cancelled)) => continue,
                LiveWork::Interaction(_) => frame.clone(),
                LiveWork::Call {
                    frame: own, place, ..
                } => {
                    let view = self.view(plan);
                    let stored = FrameRef::Stored(own.clone());
                    if !self.is_human(&view, own, place)? || self.is_rewind(&view, &stored, place) {
                        continue;
                    }
                    own.clone()
                }
                LiveWork::Prepare
                | LiveWork::Release
                | LiveWork::AwaitMerged
                | LiveWork::CancelPath
                | LiveWork::Other => {
                    continue;
                }
            };
            let reason = if timeout::timed_out(blocker, plan) {
                DeletionReason::Deadline
            } else {
                DeletionReason::Withdrawn
            };
            delete(plan, &blocker.id, reason);
            self.give_to_frame(plan, &blocker.id, &owner);
            self.withdraw(plan, &blocker.id, &owner, seen)?;
        }
        Ok(())
    }

    /// Moves every resource that the interaction `job` owns to the frame `frame`.
    fn give_to_frame(&self, plan: &mut Plan, job: &JobId, frame: &FrameId) {
        let owner = Owner::Interaction(JobRef::Live(job.clone()));
        let owned: Vec<ResourceRef> = self
            .view(plan)
            .resources()
            .filter(|resource| resource.owner == owner)
            .map(|resource| resource.id)
            .collect();
        for resource in owned {
            set_owner(plan, resource, Owner::Frame(frame.clone()));
        }
    }

    /// The live call job `job`, with its frame and place.
    fn call_job(
        &self,
        job: &JobId,
    ) -> Result<(&'a LiveJob, &'a FrameId, &'a CallPlace), EndingError> {
        let live = self
            .state
            .jobs
            .iter()
            .find(|live| live.id == *job)
            .ok_or_else(|| EndingError::UnknownJob(job.clone()))?;
        match &live.work {
            LiveWork::Call { frame, place, .. } => Ok((live, frame, place)),
            _ => Err(EndingError::UnknownJob(job.clone())),
        }
    }

    /// The live call jobs of `frame`, but the finished job and one whose place holds a `rewind`
    /// step.
    pub(super) fn jobs_of(&self, frame: &FrameRef) -> Vec<JobId> {
        self.state
            .jobs
            .iter()
            .filter(|job| self.finished != Some(&job.id))
            .filter(|job| match &job.work {
                LiveWork::Call {
                    frame: of, place, ..
                } => FrameRef::Stored(of.clone()) == *frame && !in_rewind(place),
                _ => false,
            })
            .map(|job| job.id.clone())
            .collect()
    }

    /// Whether the call at `place` in `frame` calls a human action.
    fn is_human(
        &self,
        view: &RunView<'_>,
        frame: &FrameId,
        place: &CallPlace,
    ) -> Result<bool, EndingError> {
        let key = view.program_key(&FrameRef::Stored(frame.clone()))?;
        let call = self.program.resolve_place(&key, place)?;
        Ok(matches!(
            call.occurrence.action.as_ref().map(|action| &action.impl_),
            Some(ActionImpl::Human { .. })
        ))
    }

    /// Whether the call at `place` in `frame` belongs to a rewind chain: its place, or the place
    /// that entered its frame or a frame above it, holds a `rewind` step.
    fn is_rewind(&self, view: &RunView<'_>, frame: &FrameRef, place: &CallPlace) -> bool {
        in_rewind(place) || in_rewind_chain(view, frame)
    }

    /// The active frames below `frame`, from the top down. A frame entered through a `rewind`
    /// step is left out with everything below it, and so is one that has ended.
    pub(super) fn below(&self, view: &RunView<'_>, frame: &FrameRef) -> Vec<FrameRef> {
        let mut found = Vec::new();
        let mut next = vec![frame.clone()];
        while let Some(at) = next.pop() {
            for child in view.frames() {
                let Some(seen) = view.frame(&child) else {
                    continue;
                };
                let Some((parent, place)) = seen.entered_by else {
                    continue;
                };
                if parent != at
                    || seen.state.status != FrameStatus::Active
                    || in_rewind(place)
                    || found.contains(&child)
                {
                    continue;
                }
                found.push(child.clone());
                next.push(child);
            }
        }
        found
    }

    /// The state of `frame`, which must be active.
    pub(super) fn active<'v>(
        &self,
        view: &RunView<'v>,
        frame: &FrameRef,
    ) -> Result<&'v FrameState, EndingError> {
        let seen = view
            .frame(frame)
            .ok_or_else(|| ViewError::UnknownFrame(frame.clone()))?;
        if seen.state.status != FrameStatus::Active {
            return Err(EndingError::Ended(frame.clone()));
        }
        Ok(seen.state)
    }

    /// The call list of `frame` in the program.
    fn list(&self, view: &RunView<'_>, frame: &FrameRef) -> Result<&'a ProgramFrame, EndingError> {
        let key = view.program_key(frame)?;
        Ok(self.program.frame(&key).ok_or(PlaceError::UnknownFrame)?)
    }

    /// Refuses a call job that the plan has already planned in `frame`.
    pub(super) fn no_planned_call(&self, plan: &Plan, frame: &FrameRef) -> Result<(), EndingError> {
        let planned = plan
            .jobs
            .iter()
            .any(|job| matches!(&job.work, PlannedWork::Call { frame: of, .. } if of == frame));
        if planned {
            return Err(EndingError::PlannedCall(frame.clone()));
        }
        Ok(())
    }

    /// The call site in `frame` of a call at `place` in `of`: its own site when `of` is `frame`,
    /// else the site of the call that entered the frame below `frame` on the way up; `None` when
    /// `of` is not `frame` or below it.
    fn site_in(
        &self,
        view: &RunView<'_>,
        frame: &FrameRef,
        of: &FrameRef,
        place: &CallPlace,
    ) -> Result<Option<Name>, EndingError> {
        let mut at = of.clone();
        let mut site = place.site.clone();
        for _ in 0..=view.frames().count() {
            if at == *frame {
                return Ok(Some(site));
            }
            let seen = view
                .frame(&at)
                .ok_or_else(|| ViewError::UnknownFrame(at.clone()))?;
            let Some((parent, entered)) = seen.entered_by else {
                return Ok(None);
            };
            site = entered.site.clone();
            at = parent;
        }
        Err(ViewError::UnknownFrame(of.clone()).into())
    }

    /// The heir of the closing value, the plan's before the state's.
    fn heir(&self, plan: &Plan, frame: &FrameId) -> Result<Owner<FrameId, JobRef>, EndingError> {
        let heir = match (&plan.closing, &self.state.closing) {
            (Some(closing), _) => closing.heir.clone(),
            (None, Some(closing)) => closing.heir.as_ref().map(|heir| match heir {
                Owner::Frame(frame) => Owner::Frame(frame.clone()),
                Owner::Interaction(job) => Owner::Interaction(JobRef::Live(job.clone())),
                Owner::WorkItem => Owner::WorkItem,
            }),
            (None, None) => None,
        };
        heir.ok_or_else(|| EndingError::NoHeir(frame.clone()))
    }
}

/// Whether `place` holds a `rewind` step.
pub(super) fn in_rewind(place: &CallPlace) -> bool {
    place
        .steps
        .iter()
        .any(|step| matches!(step.chain, PlaceChain::Rewind { .. }))
}

/// Whether `frame` belongs to a rewind chain: the place that entered it, or a frame above it,
/// holds a `rewind` step.
pub(super) fn in_rewind_chain(view: &RunView<'_>, frame: &FrameRef) -> bool {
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

/// Puts the new state of `frame` into `plan`: in place for a frame the plan enters or has
/// changed already.
pub(super) fn set_state(plan: &mut Plan, frame: &FrameRef, state: FrameState) {
    match frame {
        FrameRef::Stored(id) => match plan.frame_states.iter_mut().find(|(of, _)| of == id) {
            Some((_, changed)) => *changed = state,
            None => plan.frame_states.push((id.clone(), state)),
        },
        FrameRef::New(index) => {
            if let Some(new) = plan.frames.get_mut(*index) {
                new.state = state;
            }
        }
    }
}

/// Gives `resource` the owner `owner` in `plan`: in place for one the plan records or has moved
/// already.
pub(super) fn set_owner(plan: &mut Plan, resource: ResourceRef, owner: Owner<FrameId, JobRef>) {
    match resource {
        ResourceRef::Stored(id) => match plan.moved.iter_mut().find(|(of, _)| *of == id) {
            Some((_, changed)) => *changed = owner,
            None => plan.moved.push((id, owner)),
        },
        ResourceRef::New(index) => {
            if let Some(new) = plan.resources.get_mut(index) {
                new.owner = owner;
            }
        }
    }
}

/// Deletes `job` for `reason`, once: `deadline` wins over `withdrawn`.
pub(super) fn delete(plan: &mut Plan, job: &JobId, reason: DeletionReason) {
    match plan
        .deletions
        .iter_mut()
        .find(|deletion| deletion.job == *job)
    {
        Some(deletion) => {
            if reason == DeletionReason::Deadline {
                deletion.reason = reason;
            }
        }
        None => plan.deletions.push(Deletion {
            job: job.clone(),
            reason,
        }),
    }
}

/// Marks the leased `job` late, once.
fn mark_late(plan: &mut Plan, job: &JobId) {
    let marked = plan
        .payloads
        .iter()
        .any(|update| update.job == *job && update.change == PayloadChange::Late);
    if !marked {
        plan.payloads.push(PayloadUpdate {
            job: job.clone(),
            change: PayloadChange::Late,
        });
    }
}
