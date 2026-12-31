//! `mintswarm_rules::root_fact`: an item's root span, with and without its parent link, the same
//! span whatever the provenance source and the item's kind and components.

#![cfg(test)]

use mintswarm_domain::facts::catalogue::{ItemOutcome, LinkKind, ProvenanceSource};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item};
use mintswarm_domain::tracker::IssueType;
use mintswarm_rules::decision_facts::provenance;
use mintswarm_rules::root_fact::item_root;

const START: u64 = 1_796_000_000_000_000_000;
const END: u64 = 1_796_119_200_000_000_000;

fn item_as(kind: IssueType, components: &[&str]) -> Item {
    Item::new(
        "github.com/mintswarm/mintswarm#569".parse().unwrap(),
        kind,
        components.iter().map(|c| (*c).to_owned()).collect(),
    )
}

fn parent() -> ItemKey {
    "github.com/mintswarm/mintswarm#501".parse().unwrap()
}

fn root(item: Item, parent: Option<ItemKey>, source: ProvenanceSource) -> Fact {
    item_root(
        item,
        START,
        END,
        ItemOutcome::Merged,
        Some(700),
        parent,
        provenance(source, Vec::new()),
    )
}

#[test]
fn a_root_with_a_parent_links_to_the_parent_items_root() {
    let fact = root(
        item_as(IssueType::Implementation, &["core"]),
        Some(parent()),
        ProvenanceSource::Tool,
    );
    let Fact::ItemRoot(root) = &fact else {
        panic!("not a root: {fact:?}");
    };
    assert_eq!((root.start, root.end), (START, END));
    assert_eq!(root.attributes.outcome, ItemOutcome::Merged);
    assert_eq!(root.attributes.landed_by, Some(700));
    assert_eq!(root.links.len(), 1);
    assert_eq!(root.links[0].linked.kind, LinkKind::Parent);
    assert_eq!(root.links[0].target.item, parent());
    assert_eq!(root.links[0].target.concerns, None);
}

#[test]
fn a_root_without_a_parent_has_no_link() {
    let fact = root(
        item_as(IssueType::Implementation, &[]),
        None,
        ProvenanceSource::Plane,
    );
    let Fact::ItemRoot(root) = &fact else {
        panic!("not a root: {fact:?}");
    };
    assert!(root.links.is_empty());
}

#[test]
fn the_span_id_is_the_same_whatever_the_source_kind_and_components() {
    for parent in [None, Some(parent())] {
        let tool = root(
            item_as(IssueType::Implementation, &["core"]),
            parent.clone(),
            ProvenanceSource::Tool,
        );
        for item in [
            item_as(IssueType::Implementation, &[]),
            item_as(IssueType::Plan, &["agents", "docs"]),
        ] {
            let plane = root(item, parent.clone(), ProvenanceSource::Plane);
            assert_eq!(tool.span_id(), plane.span_id());
            assert_eq!(tool.trace_id(), plane.trace_id());
        }
    }
}
