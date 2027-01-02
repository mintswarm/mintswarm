//! The deadline a human call's attention entry serves: the time of its next timeout step, read
//! from its job's payload as the engine's due rule counts it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_domain::engine::{PlaneTime, TimeoutClock};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::Job;
use mintswarm_proto::job::v1::InteractionKind;
use serde_json::Value;

/// When the next timeout step of the human call `job` falls, counted from its `open_since` as
/// [`next_timeout`] says; `None` for a job of another kind.
pub(super) fn human_call_deadline(job: &Job) -> Option<SystemTime> {
    if job.kind != Kind::Interaction(InteractionKind::HumanCall) {
        return None;
    }
    next_timeout(&job.payload, job.open_since)
}

/// When the next timeout step of a human call whose job's payload is `payload` falls, counted
/// from `unblocked`, when its job became unblocked: the earliest time among its unfired steps,
/// each the step's duration after the whole seconds of `unblocked`, as the engine's due rule
/// counts it. `None` for a call that is late, has timed out or is an assessment, for one with no
/// unfired step, and for a payload without the call payload's `late`, `timed_out` and
/// `assessment` flags and `timeouts` clocks.
pub(super) fn next_timeout(payload: &Value, unblocked: SystemTime) -> Option<SystemTime> {
    let flag = |key: &str| payload.get(key).and_then(Value::as_bool);
    if flag("late")? || flag("timed_out")? || flag("assessment")? {
        return None;
    }
    let clocks: Vec<TimeoutClock> =
        serde_json::from_value(payload.get("timeouts")?.clone()).ok()?;
    let from = PlaneTime(
        unblocked
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    );
    clocks
        .iter()
        .filter(|clock| !clock.fired)
        .map(|clock| from.after(clock.after).0)
        .min()
        .map(|seconds| UNIX_EPOCH + Duration::from_secs(seconds))
}
