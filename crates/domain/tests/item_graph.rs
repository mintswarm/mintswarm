//! The item graph: edges replaced whole, stubs, state ripples, open blockers, `forget` and the
//! edge delta.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::item_graph::{
    Edge, EdgeDelta, EdgeKind, ItemGraph, ItemRef, ItemState, outgoing,
};

const REPO: &str = "mintswarm/mintswarm";

fn item(issue: u64) -> ItemRef {
    ItemRef::new(REPO, IssueNumber(issue))
}

fn set(issues: &[u64]) -> BTreeSet<ItemRef> {
    issues.iter().copied().map(item).collect()
}

fn blocked_by(issue: u64) -> Edge<ItemRef> {
    Edge {
        kind: EdgeKind::BlockedBy,
        to: item(issue),
    }
}

#[test]
fn item_ref_folds_the_repository_case() {
    let folded = ItemRef::new("MintSwarm/MintSwarm", IssueNumber(7));
    assert_eq!(folded, item(7));
    assert_eq!(folded.repository(), REPO);
    assert_eq!(folded.issue(), &IssueNumber(7));
}

#[test]
fn observe_replaces_outgoing_edges_whole() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), Some(item(10)), set(&[2, 3]));
    assert_eq!(graph.parent(&item(1)), Some(&item(10)));

    graph.observe(item(1), None, set(&[4]));
    assert_eq!(graph.edges(&item(1)), BTreeSet::from([blocked_by(4)]));
    assert_eq!(graph.parent(&item(1)), None);
    assert!(graph.blocking(&item(4)).contains(&item(1)));
}

#[test]
fn observe_creates_stubs_for_unheld_targets() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), Some(item(10)), set(&[2]));

    assert!(!graph.is_stub(&item(1)));
    for target in [item(2), item(10)] {
        assert!(graph.contains(&target));
        assert!(graph.is_stub(&target));
        assert_eq!(graph.state(&target), Some(ItemState::Unknown));
    }
    assert_eq!(graph.children(&item(10)), set(&[1]));
    assert_eq!(graph.blocking(&item(2)), set(&[1]));
    assert_eq!(graph.len(), 3);
}

#[test]
fn observe_drops_a_stub_that_loses_its_last_edge() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2]));
    graph.observe(item(3), None, set(&[4]));
    graph.observe(item(4), None, []);

    graph.observe(item(1), None, []);
    graph.observe(item(3), None, []);
    assert!(!graph.contains(&item(2)));
    assert!(graph.contains(&item(4)), "an observed node stays");
}

#[test]
fn observe_keeps_an_existing_state() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2]));
    graph.set_state(item(2), ItemState::Closed);
    graph.observe(item(2), None, []);
    assert_eq!(graph.state(&item(2)), Some(ItemState::Closed));
    assert!(!graph.is_stub(&item(2)));
}

#[test]
fn set_state_leaves_a_stub_a_stub() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2]));
    graph.set_state(item(2), ItemState::Closed);
    assert!(graph.is_stub(&item(2)));
    assert_eq!(graph.state(&item(2)), Some(ItemState::Closed));

    graph.observe(item(1), None, []);
    assert!(!graph.contains(&item(2)));
}

#[test]
fn set_state_ripples_to_blocked_nodes() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2]));
    graph.observe(item(3), None, set(&[2]));
    graph.observe(item(4), None, set(&[5]));

    assert_eq!(graph.set_state(item(2), ItemState::Open), set(&[]));
    assert_eq!(graph.set_state(item(2), ItemState::Closed), set(&[1, 3]));
    assert_eq!(graph.open_blockers(&item(1)), set(&[]));
    assert_eq!(graph.set_state(item(2), ItemState::Gone), set(&[]));
    assert_eq!(graph.set_state(item(2), ItemState::Open), set(&[1, 3]));
    assert_eq!(graph.open_blockers(&item(1)), set(&[2]));
}

#[test]
fn set_state_on_an_unheld_node_adds_it_observed() {
    let mut graph = ItemGraph::new();
    assert_eq!(graph.set_state(item(1), ItemState::Open), set(&[]));
    assert_eq!(graph.state(&item(1)), Some(ItemState::Open));
    assert!(!graph.is_stub(&item(1)));
    assert!(graph.edges(&item(1)).is_empty());
}

#[test]
fn open_blockers_counts_unknown_as_open() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2, 3]));
    graph.set_state(item(3), ItemState::Closed);

    assert_eq!(graph.state(&item(2)), Some(ItemState::Unknown));
    assert_eq!(graph.open_blockers(&item(1)), set(&[2]));
}

#[test]
fn forget_keeps_a_pointed_at_node_as_stub() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2]));
    graph.observe(item(2), Some(item(10)), []);
    graph.set_state(item(2), ItemState::Open);

    graph.forget(&item(2));
    assert!(graph.contains(&item(2)));
    assert!(graph.is_stub(&item(2)));
    assert_eq!(graph.state(&item(2)), Some(ItemState::Open));
    assert!(graph.edges(&item(2)).is_empty());
    assert!(
        !graph.contains(&item(10)),
        "its parent stub lost its last edge"
    );
}

#[test]
fn forget_drops_a_node_nothing_points_at() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), None, set(&[2]));

    graph.forget(&item(1));
    assert!(!graph.contains(&item(1)));
    assert!(!graph.contains(&item(2)));
    assert!(graph.is_empty());
}

#[test]
fn a_node_that_points_at_itself_is_handled() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), Some(item(1)), set(&[1]));
    assert_eq!(graph.blocking(&item(1)), set(&[1]));
    assert_eq!(graph.set_state(item(1), ItemState::Closed), set(&[1]));

    graph.observe(item(1), None, []);
    assert!(graph.contains(&item(1)));
    assert!(graph.blocking(&item(1)).is_empty());

    graph.observe(item(1), None, set(&[1]));
    graph.forget(&item(1));
    assert!(graph.is_empty());
}

#[test]
fn edge_delta_reports_added_blockers() {
    let old = outgoing(None, set(&[2]));
    let new = outgoing(None, set(&[2, 3]));
    let delta = EdgeDelta::between(&old, &new);
    assert_eq!(delta.added, set(&[3]));
    assert!(delta.removed.is_empty());
    assert!(delta.blockers_changed());
    assert!(!delta.parent_changed());
}

#[test]
fn edge_delta_reports_removed_blockers() {
    let old = outgoing(None, set(&[2, 3]));
    let new = outgoing(None, set(&[3]));
    let delta = EdgeDelta::between(&old, &new);
    assert!(delta.added.is_empty());
    assert_eq!(delta.removed, set(&[2]));
    assert!(delta.blockers_changed());
}

#[test]
fn edge_delta_reports_parent_change() {
    let unchanged = outgoing(Some(&item(10)), set(&[2]));
    let delta = EdgeDelta::between(&unchanged, &unchanged);
    assert!(!delta.blockers_changed());
    assert!(!delta.parent_changed());

    let moved = outgoing(Some(&item(11)), set(&[2]));
    let delta = EdgeDelta::between(&unchanged, &moved);
    assert_eq!(delta.parent_before, Some(item(10)));
    assert_eq!(delta.parent_after, Some(item(11)));
    assert!(delta.parent_changed());
    assert!(!delta.blockers_changed());

    let dropped = EdgeDelta::between(&moved, &outgoing(None, set(&[2])));
    assert_eq!(dropped.parent_after, None);
    assert!(dropped.parent_changed());
}

#[test]
fn observe_returns_the_edge_delta() {
    let mut graph = ItemGraph::new();
    graph.observe(item(1), Some(item(10)), set(&[2, 3]));
    let delta = graph.observe(item(1), Some(item(11)), set(&[3, 4]));

    let expected = EdgeDelta::between(
        &outgoing(Some(&item(10)), set(&[2, 3])),
        &outgoing(Some(&item(11)), set(&[3, 4])),
    );
    assert_eq!(delta, expected);
    assert_eq!(delta.added, set(&[4]));
    assert_eq!(delta.removed, set(&[2]));
}
