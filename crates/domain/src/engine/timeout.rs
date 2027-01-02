//! A waiting call's timeouts, a human call's or an event wait's, as
//! `docs/architecture/pipelines.md` §6.9 and the section "Timeouts" of
//! `docs/architecture/pipeline-engine.md` state them: when a timeout step falls due, and which
//! waiting call a timeout chain belongs to.
//!
//! The due rule reads no clock. The caller gives both times it needs, when the call's own job
//! became unblocked and the time now, as [`PlaneTime`] values; no state or plan holds one.

use super::plan::{FrameRef, PayloadChange, Plan};
use super::state::{LiveJob, LiveWork, RunState, TimeoutClock};
use super::step::StepError;
use super::view::RunView;
use crate::ids::{FrameId, JobId};
use crate::pipeline::load::{CallPlace, PlaceChain};
use crate::pipeline::{Duration, DurationUnit};

/// A moment in plane time, in whole seconds from the plane's epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlaneTime(pub u64);

impl PlaneTime {
    /// The moment `duration` after this one.
    pub fn after(self, duration: Duration) -> PlaneTime {
        PlaneTime(self.0.saturating_add(seconds(duration)))
    }
}

/// The length of `duration` in seconds.
fn seconds(duration: Duration) -> u64 {
    let unit = match duration.unit {
        DurationUnit::Minutes => 60,
        DurationUnit::Hours => 60 * 60,
        DurationUnit::Days => 24 * 60 * 60,
    };
    u64::from(duration.amount) * unit
}

/// The timeout step of the waiting call `job`, a human call or an event wait, that is due at
/// `now`, by its index counted from 0; `None` when none is.
///
/// `unblocked` is when the call's own job became unblocked, once its `before` hooks had
/// ended; `None` while it has not. A step is due when it has not fired and its duration has
/// passed since then, the lowest such index first. No step is due while a live job blocks the
/// call, for a call that is late, has timed out or is an assessment, or while a timeout chain of
/// the call runs: a step that falls due meanwhile fires once that chain has ended.
///
/// A job that is no live call job is refused.
pub fn due(
    state: &RunState,
    job: &JobId,
    unblocked: Option<PlaneTime>,
    now: PlaneTime,
) -> Result<Option<usize>, StepError> {
    let Some(clocks) = waiting(state, job)? else {
        return Ok(None);
    };
    let Some(unblocked) = unblocked else {
        return Ok(None);
    };
    Ok(unfired(clocks, unblocked)
        .find(|(_, at)| *at <= now)
        .map(|(index, _)| index))
}

/// The clocks of a waiting call whose flags are `late`, `assessment` and `timed_out` while a
/// step of it may fall due by these alone: `None` for a call that is late, has timed out or is
/// an assessment, and for one with no steps. [`due`] also waits while a live job blocks the call
/// or a timeout chain of it runs, which only the run state says.
pub fn armed(
    clocks: &[TimeoutClock],
    late: bool,
    assessment: bool,
    timed_out: bool,
) -> Option<&[TimeoutClock]> {
    if late || assessment || timed_out || clocks.is_empty() {
        return None;
    }
    Some(clocks)
}

/// When the next of `clocks` falls due, counted from `unblocked` as [`due`] counts it: the
/// earliest time among the unfired steps, whatever order they are declared in; `None` when every
/// step has fired.
pub fn next_due(clocks: &[TimeoutClock], unblocked: PlaneTime) -> Option<PlaneTime> {
    unfired(clocks, unblocked).map(|(_, at)| at).min()
}

/// Each unfired step of `clocks` by its index, with the time it falls due counted from
/// `unblocked`.
fn unfired(
    clocks: &[TimeoutClock],
    unblocked: PlaneTime,
) -> impl Iterator<Item = (usize, PlaneTime)> + '_ {
    clocks
        .iter()
        .enumerate()
        .filter(|(_, clock)| !clock.fired)
        .map(move |(index, clock)| (index, unblocked.after(clock.after)))
}

/// The clocks of the waiting call `job` while a step of it may fall due, as [`due`] says but for
/// the time; `None` while none may.
pub(super) fn waiting<'s>(
    state: &'s RunState,
    job: &JobId,
) -> Result<Option<&'s [TimeoutClock]>, StepError> {
    let live = state
        .jobs
        .iter()
        .find(|live| live.id == *job)
        .ok_or_else(|| StepError::UnknownJob(job.clone()))?;
    let LiveWork::Call {
        frame,
        place,
        late,
        assessment,
        timeouts,
        timed_out,
    } = &live.work
    else {
        return Err(StepError::UnknownJob(job.clone()));
    };
    let Some(timeouts) = armed(timeouts, *late, *assessment, *timed_out) else {
        return Ok(None);
    };
    let blocked = state.jobs.iter().any(|other| other.blocks.contains(job));
    if blocked || chain_runs(state, frame, place) {
        return Ok(None);
    }
    Ok(Some(timeouts))
}

/// Whether a timeout chain of the call at `place` in `frame` runs: a live job that is not late
/// stands at a place below the call's through a `timeout` step, in its frame or in a frame
/// entered from such a place.
fn chain_runs(state: &RunState, frame: &FrameId, place: &CallPlace) -> bool {
    state
        .jobs
        .iter()
        .any(|job| in_chain(state, job, frame, place))
}

/// Whether the live job `job` belongs to a timeout chain of the call at `place` in `frame`, and
/// is not late.
fn in_chain(state: &RunState, job: &LiveJob, frame: &FrameId, place: &CallPlace) -> bool {
    let LiveWork::Call {
        frame: of,
        place: at,
        late: false,
        ..
    } = &job.work
    else {
        return false;
    };
    let mut of = of;
    let mut at = at;
    for _ in 0..=state.frames.len() {
        if of == frame && below_timeout(place, at) {
            return true;
        }
        let Some(entered) = state
            .frames
            .iter()
            .find(|seen| seen.id == *of)
            .and_then(|seen| seen.entered_by.as_ref())
        else {
            return false;
        };
        of = &entered.parent;
        at = &entered.place;
    }
    false
}

/// Whether `at` stands below the call at `place` through one of its `timeout` steps.
pub(super) fn below_timeout(place: &CallPlace, at: &CallPlace) -> bool {
    at.pass == place.pass
        && at.site == place.site
        && at.steps.starts_with(&place.steps)
        && at
            .steps
            .get(place.steps.len())
            .is_some_and(|step| matches!(step.chain, PlaceChain::Timeout(_)))
}

/// The places of the waiting calls whose timeout chains hold `place` in its own frame, outermost
/// first: the place up to each of its `timeout` steps.
pub(super) fn timed_calls(place: &CallPlace) -> Vec<CallPlace> {
    place
        .steps
        .iter()
        .enumerate()
        .filter(|(_, step)| matches!(step.chain, PlaceChain::Timeout(_)))
        .map(|(at, _)| place.holder(at))
        .collect()
}

/// The places of the waiting calls whose timeout chains hold `frame` through the places that
/// entered it or a frame above it, each with its frame, innermost first.
pub(super) fn entering_timed_calls(
    view: &RunView<'_>,
    frame: &FrameRef,
) -> Vec<(FrameRef, CallPlace)> {
    let mut found = Vec::new();
    let mut at = frame.clone();
    for _ in 0..=view.frames().count() {
        let Some((parent, place)) = view.frame(&at).and_then(|seen| seen.entered_by) else {
            break;
        };
        for call in timed_calls(place).into_iter().rev() {
            found.push((parent.clone(), call));
        }
        at = parent;
    }
    found
}

/// The live own job of the waiting call at `place` in `frame`; `None` when it has none.
pub(super) fn own_job<'s>(
    state: &'s RunState,
    frame: &FrameRef,
    place: &CallPlace,
) -> Option<&'s LiveJob> {
    let FrameRef::Stored(frame) = frame else {
        return None;
    };
    state.jobs.iter().find(|job| {
        matches!(
            &job.work,
            LiveWork::Call { frame: of, place: at, assessment: false, .. }
                if of == frame && at == place
        )
    })
}

/// Whether the live job `job` is a waiting call whose deletion is `deadline`: a status has left a
/// timeout chain of it, in the state or in the plan.
pub(super) fn timed_out(job: &LiveJob, plan: &Plan) -> bool {
    let stored = matches!(
        job.work,
        LiveWork::Call {
            timed_out: true,
            ..
        }
    );
    stored
        || plan
            .payloads
            .iter()
            .any(|update| update.job == job.id && update.change == PayloadChange::TimedOut)
}
