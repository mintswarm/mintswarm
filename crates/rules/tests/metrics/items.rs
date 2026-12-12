//! `metrics::items`: landed, closed, and in flight without a root up the parent chain.

use mintswarm_rules::metrics::{Status, items};

use super::support::{at, key, ledger, root, stage_run};

/// The status of item `number` in `statuses`.
fn status_of(statuses: &[(mintswarm_domain::facts::ids::ItemKey, Status)], number: u64) -> Status {
    statuses
        .iter()
        .find(|(k, _)| k.to_string() == key(number))
        .map(|(_, s)| *s)
        .unwrap()
}

#[test]
fn an_item_without_a_root_is_in_flight() {
    let statuses = items(&ledger(vec![stage_run(
        1,
        "plan",
        "a",
        "2026-12-02T10:00:00Z",
    )]));
    assert_eq!(status_of(&statuses, 1), Status::InFlight);
}

#[test]
fn an_item_whose_parent_has_no_root_is_in_flight() {
    let statuses = items(&ledger(vec![
        stage_run(1, "decompose", "a", "2026-12-02T10:00:00Z"),
        root(2, "merged", "2026-12-03T10:00:00Z", Some(1)),
    ]));
    assert_eq!(status_of(&statuses, 1), Status::InFlight);
    assert_eq!(status_of(&statuses, 2), Status::InFlight);
}

#[test]
fn an_item_whose_grandparent_has_no_root_is_in_flight() {
    let statuses = items(&ledger(vec![
        stage_run(1, "design", "a", "2026-12-01T10:00:00Z"),
        root(2, "decomposed", "2026-12-02T10:00:00Z", Some(1)),
        root(3, "merged", "2026-12-03T10:00:00Z", Some(2)),
    ]));
    assert_eq!(status_of(&statuses, 2), Status::InFlight);
    assert_eq!(status_of(&statuses, 3), Status::InFlight);
}

#[test]
fn a_parent_cycle_stops_the_walk() {
    let statuses = items(&ledger(vec![
        root(1, "decomposed", "2026-12-02T10:00:00Z", Some(2)),
        root(2, "merged", "2026-12-03T10:00:00Z", Some(1)),
    ]));
    assert_eq!(
        status_of(&statuses, 1),
        Status::Landed {
            at: at("2026-12-02T10:00:00Z")
        }
    );
    assert_eq!(
        status_of(&statuses, 2),
        Status::Landed {
            at: at("2026-12-03T10:00:00Z")
        }
    );
}

#[test]
fn rooted_items_land_or_close_at_their_root_end() {
    let statuses = items(&ledger(vec![
        root(1, "decomposed", "2026-12-02T10:00:00Z", None),
        root(2, "merged", "2026-12-03T10:00:00Z", Some(1)),
        root(3, "closed", "2026-12-04T10:00:00Z", None),
    ]));
    assert_eq!(
        status_of(&statuses, 2),
        Status::Landed {
            at: at("2026-12-03T10:00:00Z")
        }
    );
    assert_eq!(
        status_of(&statuses, 3),
        Status::Closed {
            at: at("2026-12-04T10:00:00Z")
        }
    );
    assert_eq!(Status::InFlight.as_str(), "in_flight");
}
