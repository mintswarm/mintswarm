//! The rule of a waiting call's next timeout step without a run: which calls' clocks may fire at
//! all ([`armed`]) and when the next unfired step falls due ([`next_due`]).

use mintswarm_domain::engine::{PlaneTime, TimeoutClock, armed, next_due};
use mintswarm_domain::pipeline::Duration;

const DAY: u64 = 24 * 60 * 60;
const UNBLOCKED: PlaneTime = PlaneTime(1_800_000_000);

fn clock(after: &str, fired: bool) -> TimeoutClock {
    TimeoutClock {
        after: Duration::parse(after).expect("a duration"),
        fired,
    }
}

fn days_after(days: u64) -> Option<PlaneTime> {
    Some(PlaneTime(UNBLOCKED.0 + days * DAY))
}

#[test]
fn the_next_due_step_is_the_earliest_unfired_one() {
    let clocks = [clock("2d", false), clock("5d", false)];
    assert_eq!(next_due(&clocks, UNBLOCKED), days_after(2));
    let clocks = [clock("2d", true), clock("5d", false)];
    assert_eq!(next_due(&clocks, UNBLOCKED), days_after(5));
    let clocks = [clock("5d", false), clock("2d", false)];
    assert_eq!(next_due(&clocks, UNBLOCKED), days_after(2), "out of order");
}

#[test]
fn no_step_is_next_once_every_step_has_fired() {
    let clocks = [clock("2d", true), clock("5d", true)];
    assert_eq!(next_due(&clocks, UNBLOCKED), None);
    assert_eq!(next_due(&[], UNBLOCKED), None);
}

#[test]
fn a_late_timed_out_assessment_or_stepless_call_is_not_armed() {
    let clocks = [clock("2d", false)];
    assert_eq!(armed(&clocks, false, false, false), Some(&clocks[..]));
    assert_eq!(armed(&clocks, true, false, false), None, "late");
    assert_eq!(armed(&clocks, false, true, false), None, "assessment");
    assert_eq!(armed(&clocks, false, false, true), None, "timed out");
    assert_eq!(armed(&[], false, false, false), None, "no steps");
}
