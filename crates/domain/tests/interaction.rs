//! The stored names of an interaction's endings and of what asked for it.

#![cfg(test)]

use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::interaction::{AskKind, InteractionEnding};

#[test]
fn every_ending_round_trips_by_its_name() {
    let names: Vec<&str> = InteractionEnding::ALL.iter().map(|e| e.as_str()).collect();
    assert_eq!(
        names,
        ["answered", "deadline", "observed", "closed", "withdrawn"]
    );
    for &ending in InteractionEnding::ALL {
        assert_eq!(InteractionEnding::parse(ending.as_str()), Some(ending));
    }
    for unknown in ["", "Answered", "open"] {
        assert_eq!(InteractionEnding::parse(unknown), None, "{unknown:?}");
    }
}

#[test]
fn only_the_endings_nobody_acted_on_need_a_reason() {
    let needing: Vec<InteractionEnding> = InteractionEnding::ALL
        .iter()
        .copied()
        .filter(|ending| ending.needs_reason())
        .collect();
    assert_eq!(
        needing,
        [InteractionEnding::Deadline, InteractionEnding::Withdrawn]
    );
}

#[test]
fn a_deletion_reason_is_an_ending() {
    for (reason, ending) in [
        (DeletionReason::Deadline, InteractionEnding::Deadline),
        (DeletionReason::Withdrawn, InteractionEnding::Withdrawn),
    ] {
        assert_eq!(InteractionEnding::from(reason), ending);
    }
}

#[test]
fn every_ask_kind_round_trips_by_its_name() {
    let names: Vec<&str> = AskKind::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(names, ["question_set", "permission"]);
    for &kind in AskKind::ALL {
        assert_eq!(AskKind::parse(kind.as_str()), Some(kind));
    }
    for unknown in ["", "questions", "QUESTION_SET"] {
        assert_eq!(AskKind::parse(unknown), None, "{unknown:?}");
    }
}
