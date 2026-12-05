//! The lifecycle states of the state projection: the ten values, in lifecycle order, and their
//! lookup by name. The projection itself is tested in `crates/proto/tests/projection.rs`.

#![cfg(test)]

use mintswarm_domain::projection::{LifecycleState, VALUES};

#[test]
fn the_values_are_the_ten_in_lifecycle_order() {
    assert_eq!(
        VALUES,
        [
            "none",
            "queued",
            "blocked",
            "planning",
            "awaiting approval",
            "implementing",
            "in review",
            "awaiting merge",
            "escalated",
            "done",
        ]
    );
}

#[test]
fn the_lifecycle_states_are_the_ten_values() {
    let names: Vec<&str> = LifecycleState::ALL
        .iter()
        .map(|state| state.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "none",
            "queued",
            "blocked",
            "planning",
            "awaiting approval",
            "implementing",
            "in review",
            "awaiting merge",
            "escalated",
            "done",
        ]
    );
    assert_eq!(names, VALUES);
}

#[test]
fn lifecycle_states_are_found_by_exact_name() {
    for state in LifecycleState::ALL {
        assert_eq!(LifecycleState::from_name(state.as_str()), Some(*state));
    }
    for name in ["plan approved", "Queued", "analysing"] {
        assert_eq!(LifecycleState::from_name(name), None, "{name:?}");
    }
}
