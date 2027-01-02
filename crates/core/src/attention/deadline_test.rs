//! The next timeout step of a human call's payload.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use super::deadline::next_timeout;

const DAY: u64 = 24 * 60 * 60;

/// A human call's payload with `timeouts`, each `[after, fired]`, neither late, timed out nor an
/// assessment.
fn call(timeouts: &[(&str, bool)]) -> Value {
    let timeouts: Vec<Value> = timeouts
        .iter()
        .map(|(after, fired)| json!({ "after": after, "fired": fired }))
        .collect();
    json!({
        "assessment": false,
        "timeouts": timeouts,
        "late": false,
        "timed_out": false,
    })
}

/// The unblock time the tests count from.
fn unblocked() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn days_after(days: u64) -> Option<SystemTime> {
    Some(unblocked() + Duration::from_secs(days * DAY))
}

#[test]
fn the_next_timeout_is_the_first_unfired_step() {
    let payload = call(&[("2d", false), ("5d", false)]);
    assert_eq!(next_timeout(&payload, unblocked()), days_after(2));
    let payload = call(&[("2d", true), ("5d", false)]);
    assert_eq!(next_timeout(&payload, unblocked()), days_after(5));
}

#[test]
fn a_call_with_no_unfired_step_has_no_next_timeout() {
    let payload = call(&[("2d", true), ("5d", true)]);
    assert_eq!(next_timeout(&payload, unblocked()), None);
    assert_eq!(next_timeout(&call(&[]), unblocked()), None);
}

#[test]
fn a_late_timed_out_or_assessment_call_has_no_next_timeout() {
    for key in ["late", "timed_out", "assessment"] {
        let mut payload = call(&[("2d", false)]);
        payload[key] = json!(true);
        assert_eq!(next_timeout(&payload, unblocked()), None, "{key}");
    }
}

#[test]
fn steps_out_of_order_give_the_earliest_unfired_time() {
    let payload = call(&[("5d", false), ("2d", false)]);
    assert_eq!(next_timeout(&payload, unblocked()), days_after(2));
}

#[test]
fn the_next_timeout_counts_whole_seconds_of_the_unblock() {
    let payload = call(&[("1h", false)]);
    let at = unblocked() + Duration::from_nanos(750_000_000);
    assert_eq!(
        next_timeout(&payload, at),
        Some(unblocked() + Duration::from_secs(60 * 60))
    );
}

#[test]
fn a_payload_that_is_no_call_payload_has_no_next_timeout() {
    assert_eq!(next_timeout(&json!({}), unblocked()), None);
    let mut payload = call(&[("2d", false)]);
    payload["timeouts"] = json!("2d");
    assert_eq!(next_timeout(&payload, unblocked()), None);
    let mut payload = call(&[("2d", false)]);
    payload["late"] = json!("no");
    assert_eq!(next_timeout(&payload, unblocked()), None);
}
