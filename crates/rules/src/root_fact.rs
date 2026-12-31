//! The item root rule: the `item_root` span of a work item, from the issue's creation to its
//! landing, which `mintswarm-runner tool fact root` writes from the issue it reads and the plane
//! writes when the keeper merges a pull request that closes the issue, so both derive the same
//! span.
//!
//! [`item_root`] gives the span its start and end, `mintswarm.item.outcome`,
//! `mintswarm.item.landed_by` when a pull request landed it, and, when the issue has a parent,
//! one link of kind `parent` to the parent item's root.

use mintswarm_domain::facts::catalogue::{ItemOutcome, LinkKind, Linked, Provenance};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, Item, Link, LinkTarget, RootFact, kinds};

/// The `item_root` of `item` from `start` to `end`, in Unix nanoseconds, with `outcome`,
/// `landed_by` and `provenance`, and one `parent` link to the root of `parent` when given.
pub fn item_root(
    item: Item,
    start: u64,
    end: u64,
    outcome: ItemOutcome,
    landed_by: Option<u64>,
    parent: Option<ItemKey>,
    provenance: Provenance,
) -> Fact {
    let links = parent
        .map(|parent| Link {
            linked: Linked {
                kind: LinkKind::Parent,
            },
            target: LinkTarget {
                item: parent,
                concerns: None,
            },
            fact: None,
        })
        .into_iter()
        .collect();
    Fact::ItemRoot(RootFact {
        item,
        start,
        end,
        links,
        attributes: kinds::ItemRoot {
            provenance,
            outcome,
            landed_by,
        },
    })
}
