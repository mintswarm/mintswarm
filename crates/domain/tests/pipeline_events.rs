//! The event catalogue, the `github` event source and its predicates over hand-built snapshots,
//! with the first-holding evaluation in the listener's order.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::item_dag::pull::PullState;
use mintswarm_domain::pipeline::events::{
    ChecksState, EVENT_NAMES, Event, GITHUB, GithubSnapshot, MergeableState, ReviewState,
    SnapshotReview, SubjectKind, first_holding, holds,
};
use mintswarm_domain::tracker::Login;

/// An open pull request with pending checks, unknown mergeability, no reviews and no known
/// reviews yet listed: no event holds on it.
fn quiet() -> GithubSnapshot {
    GithubSnapshot {
        checks: ChecksState::Pending,
        mergeable: MergeableState::Unknown,
        state: PullState::Open,
        reviews: Vec::new(),
        known_reviews: Some(BTreeSet::new()),
    }
}

fn review(id: u64, state: ReviewState, factory_app: bool) -> SnapshotReview {
    SnapshotReview {
        id,
        state,
        author: Login(if factory_app {
            "mintswarm-dev-bee[bot]".to_owned()
        } else {
            "a-reviewer".to_owned()
        }),
        author_is_factory_app: factory_app,
    }
}

/// The events that hold on `snapshot`, in catalogue order.
fn holding(snapshot: &GithubSnapshot) -> Vec<Event> {
    Event::ALL
        .iter()
        .copied()
        .filter(|&event| holds(event, snapshot))
        .collect()
}

#[test]
fn the_quiet_snapshot_holds_nothing() {
    assert!(holding(&quiet()).is_empty());
}

#[test]
fn checks_events_follow_the_derived_checks_state() {
    for &checks in ChecksState::ALL {
        let snapshot = GithubSnapshot { checks, ..quiet() };
        let expected: &[Event] = match checks {
            ChecksState::Pending => &[],
            ChecksState::Passed => &[Event::ChecksPassed],
            ChecksState::Failed => &[Event::ChecksFailed],
        };
        assert_eq!(holding(&snapshot), expected, "checks {checks}");
    }
}

#[test]
fn mergeability_events_follow_the_derived_mergeable_state() {
    for &mergeable in MergeableState::ALL {
        let snapshot = GithubSnapshot {
            mergeable,
            ..quiet()
        };
        let expected: &[Event] = match mergeable {
            MergeableState::Unknown => &[],
            MergeableState::Clean => &[Event::Mergeable],
            MergeableState::Conflict => &[Event::Conflict],
        };
        assert_eq!(holding(&snapshot), expected, "mergeable {mergeable}");
    }
}

#[test]
fn a_new_review_by_another_account_fires_its_event() {
    for &state in ReviewState::ALL {
        let snapshot = GithubSnapshot {
            reviews: vec![review(7, state, false)],
            ..quiet()
        };
        let expected: &[Event] = match state {
            ReviewState::Approved => &[Event::Approved],
            ReviewState::ChangesRequested => &[Event::ChangesRequested],
            ReviewState::Commented => &[Event::Commented],
            ReviewState::Dismissed | ReviewState::Pending => &[],
        };
        assert_eq!(holding(&snapshot), expected, "review {state}");
    }
}

#[test]
fn a_known_review_fires_nothing() {
    for &state in ReviewState::ALL {
        let snapshot = GithubSnapshot {
            reviews: vec![review(7, state, false)],
            known_reviews: Some(BTreeSet::from([7])),
            ..quiet()
        };
        assert!(holding(&snapshot).is_empty(), "review {state}");
    }
}

#[test]
fn a_review_by_a_factory_app_fires_nothing() {
    for &state in ReviewState::ALL {
        let snapshot = GithubSnapshot {
            reviews: vec![review(7, state, true)],
            ..quiet()
        };
        assert!(holding(&snapshot).is_empty(), "review {state}");
    }
}

#[test]
fn unknown_known_reviews_fire_no_review_event() {
    let snapshot = GithubSnapshot {
        checks: ChecksState::Passed,
        reviews: vec![
            review(7, ReviewState::Approved, false),
            review(8, ReviewState::ChangesRequested, false),
            review(9, ReviewState::Commented, false),
        ],
        known_reviews: None,
        ..quiet()
    };
    assert_eq!(holding(&snapshot), [Event::ChecksPassed]);
}

#[test]
fn only_the_new_review_counts_beside_known_ones() {
    let snapshot = GithubSnapshot {
        reviews: vec![
            review(7, ReviewState::Approved, false),
            review(8, ReviewState::Commented, false),
        ],
        known_reviews: Some(BTreeSet::from([7])),
        ..quiet()
    };
    assert_eq!(holding(&snapshot), [Event::Commented]);
}

#[test]
fn merged_and_closed_tell_a_merge_from_a_close() {
    for &state in PullState::ALL {
        let snapshot = GithubSnapshot { state, ..quiet() };
        let expected: &[Event] = match state {
            PullState::Open => &[],
            PullState::Merged => &[Event::Merged],
            PullState::Closed => &[Event::Closed],
        };
        assert_eq!(holding(&snapshot), expected, "state {state}");
    }
}

#[test]
fn first_holding_follows_the_listener_order() {
    let snapshot = GithubSnapshot {
        checks: ChecksState::Passed,
        mergeable: MergeableState::Clean,
        ..quiet()
    };
    assert_eq!(
        first_holding(&[Event::ChecksPassed, Event::Mergeable], &snapshot),
        Some(Event::ChecksPassed)
    );
    assert_eq!(
        first_holding(&[Event::Mergeable, Event::ChecksPassed], &snapshot),
        Some(Event::Mergeable)
    );
    assert_eq!(
        first_holding(&[Event::Merged, Event::Mergeable], &snapshot),
        Some(Event::Mergeable)
    );
}

#[test]
fn first_holding_is_none_when_nothing_holds() {
    let snapshot = GithubSnapshot {
        checks: ChecksState::Passed,
        ..quiet()
    };
    assert_eq!(
        first_holding(&[Event::Merged, Event::Conflict], &snapshot),
        None
    );
    assert_eq!(first_holding(&[], &snapshot), None);
}

#[test]
fn only_three_events_carry_a_refusal() {
    let carrying: Vec<Event> = Event::ALL
        .iter()
        .copied()
        .filter(|event| event.carries_refusal())
        .collect();
    assert_eq!(
        carrying,
        [
            Event::ChecksFailed,
            Event::Conflict,
            Event::ChangesRequested
        ]
    );
}

#[test]
fn the_catalogue_names_and_parses_its_nine_events() {
    let names: Vec<&str> = Event::ALL.iter().map(|event| event.as_str()).collect();
    assert_eq!(names, EVENT_NAMES);
    assert_eq!(
        EVENT_NAMES,
        [
            "checks_passed",
            "checks_failed",
            "conflict",
            "mergeable",
            "approved",
            "changes_requested",
            "commented",
            "merged",
            "closed",
        ]
    );
    for &event in Event::ALL {
        assert_eq!(Event::parse(event.as_str()), Some(event));
    }
    assert_eq!(Event::parse("nope"), None);
    assert_eq!(Event::parse("CHECKS_PASSED"), None);
}

#[test]
fn the_github_source_gives_every_event_on_a_pull_request() {
    assert_eq!(GITHUB.name, "github");
    assert_eq!(GITHUB.tracker, Host::Github);
    assert_eq!(GITHUB.subject, SubjectKind::PullRequest);
    assert_eq!(GITHUB.events, Event::ALL);
}
