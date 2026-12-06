//! The relation write's link planner: where a row's item is, the links an approved artefact asks
//! for and the rows skipped, and the planned links held to the links read.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::source_ref::RepoLocator;
use mintswarm_domain::{RelatedItem, Relation};
use mintswarm_rules::related::{
    Link, LinkPlan, LinkState, LinksRead, Place, Skip, Skipped, compare, place, plan,
};

const ITEM: u64 = 50;

fn row(item: &str, relation: Relation) -> RelatedItem {
    RelatedItem {
        item: item.to_owned(),
        relation,
        evidence: "One needs the other.".to_owned(),
    }
}

fn home() -> RepoLocator {
    RepoLocator::parse("acme/widgets").unwrap()
}

fn sources() -> Vec<RepoLocator> {
    vec![RepoLocator::parse("upstream/widgets").unwrap()]
}

fn blocked_by(issue: u64, blocker: u64) -> Link {
    Link::BlockedBy { issue, blocker }
}

fn sub_issue(child: u64) -> Link {
    Link::SubIssue {
        parent: ITEM,
        child,
    }
}

fn skipped(item: &str, relation: Relation, skip: Skip) -> Skipped {
    Skipped {
        relation,
        item: item.to_owned(),
        skip,
    }
}

#[test]
fn an_item_is_placed_home_source_other_or_unreadable() {
    let (home, sources) = (home(), sources());
    let cases = [
        ("#12", Place::Home(12)),
        ("acme/widgets#12", Place::Home(12)),
        ("ACME/Widgets#12", Place::Home(12)),
        ("upstream/widgets#12", Place::Source),
        ("Upstream/Widgets#12", Place::Source),
        ("someone/else#12", Place::Other),
        ("12", Place::Unreadable),
        ("#", Place::Unreadable),
        ("#0", Place::Unreadable),
        ("#012", Place::Unreadable),
        ("#12a", Place::Unreadable),
        ("#-1", Place::Unreadable),
        ("acme#12", Place::Unreadable),
        ("", Place::Unreadable),
    ];
    for (item, expected) in cases {
        assert_eq!(place(item, &home, &sources), expected, "{item:?}");
    }
}

#[test]
fn depends_on_blocks_the_item_and_blocks_blocks_the_row() {
    let rows = [
        row("#12", Relation::DependsOn),
        row("acme/widgets#13", Relation::Blocks),
    ];
    assert_eq!(
        plan(&rows, &[], ITEM, &home(), &sources()),
        LinkPlan {
            links: vec![blocked_by(ITEM, 12), blocked_by(13, ITEM)],
            skipped: Vec::new(),
        }
    );
}

#[test]
fn rows_off_the_home_repository_naming_the_item_or_unreadable_are_skipped() {
    let rows = [
        row("upstream/widgets#7", Relation::DependsOn),
        row("upstream/widgets#8", Relation::Blocks),
        row("someone/else#9", Relation::DependsOn),
        row("#50", Relation::Blocks),
        row("issue 10", Relation::DependsOn),
    ];
    assert_eq!(
        plan(&rows, &[], ITEM, &home(), &sources()),
        LinkPlan {
            links: Vec::new(),
            skipped: vec![
                skipped(
                    "upstream/widgets#7",
                    Relation::DependsOn,
                    Skip::SourceTracker
                ),
                skipped("upstream/widgets#8", Relation::Blocks, Skip::SourceTracker),
                skipped("someone/else#9", Relation::DependsOn, Skip::OtherTracker),
                skipped("#50", Relation::Blocks, Skip::ItemItself),
                skipped("issue 10", Relation::DependsOn, Skip::Unreadable),
            ],
        }
    );
}

#[test]
fn the_other_relations_are_not_links() {
    let rows = [
        row("#12", Relation::Duplicate),
        row("#13", Relation::Overlaps),
        row("#14", Relation::Contradicts),
        row("#15", Relation::Supersedes),
        row("upstream/widgets#16", Relation::Overlaps),
    ];
    assert_eq!(
        plan(&rows, &[], ITEM, &home(), &sources()),
        LinkPlan::default()
    );
}

#[test]
fn a_link_two_rows_or_children_ask_for_is_planned_once() {
    let rows = [
        row("#12", Relation::DependsOn),
        row("acme/widgets#12", Relation::DependsOn),
    ];
    assert_eq!(
        plan(&rows, &[60, 60, ITEM, 61], ITEM, &home(), &sources()).links,
        [blocked_by(ITEM, 12), sub_issue(60), sub_issue(61)]
    );
}

#[test]
fn links_read_are_present_and_the_rest_missing() {
    let links = [
        blocked_by(ITEM, 12),
        blocked_by(ITEM, 14),
        blocked_by(13, ITEM),
        sub_issue(60),
        sub_issue(61),
    ];
    let read = LinksRead {
        blocked_by: BTreeMap::from([(ITEM, vec![12]), (13, Vec::new())]),
        parents: BTreeMap::from([(60, Some(ITEM)), (61, None)]),
    };
    assert_eq!(
        compare(&links, &read),
        [
            (blocked_by(ITEM, 12), LinkState::Present),
            (blocked_by(ITEM, 14), LinkState::Missing),
            (blocked_by(13, ITEM), LinkState::Missing),
            (sub_issue(60), LinkState::Present),
            (sub_issue(61), LinkState::Missing),
        ]
    );
}

#[test]
fn a_child_with_another_parent_is_never_reparented() {
    let read = LinksRead {
        blocked_by: BTreeMap::new(),
        parents: BTreeMap::from([(60, Some(70)), (61, None)]),
    };
    assert_eq!(
        compare(&[sub_issue(60), sub_issue(61)], &read),
        [
            (sub_issue(60), LinkState::Skipped(Skip::HasParent(70))),
            (sub_issue(61), LinkState::Missing),
        ]
    );
}

#[test]
fn links_and_skips_read_as_lines() {
    assert_eq!(blocked_by(ITEM, 12).to_string(), "#50 blocked by #12");
    assert_eq!(sub_issue(60).to_string(), "#60 sub-issue of #50");
    assert_eq!(Skip::HasParent(70).to_string(), "has parent #70");
    assert_eq!(Skip::SourceTracker.to_string(), "on a source tracker");
    assert_eq!(blocked_by(13, ITEM).on(), 13);
    assert_eq!(blocked_by(13, ITEM).target(), ITEM);
    assert_eq!(sub_issue(60).on(), ITEM);
    assert_eq!(sub_issue(60).target(), 60);
}
