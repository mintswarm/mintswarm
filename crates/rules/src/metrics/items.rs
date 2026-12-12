//! The per-item view: whether each item of the ledger has landed, closed or is still in flight.
//!
//! An item's root span is written once, when it lands, so an item without a root is in flight,
//! never an error. So is an item any of whose ancestors has no root: the walk follows each
//! root's `parent` link up the tree, and stops at a cycle.

use std::collections::{HashMap, HashSet};

use mintswarm_domain::facts::catalogue::{ItemOutcome, LinkKind};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, RootFact, kinds};

use super::Ledger;

/// Where an item stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Merged or decomposed, at its root's end in Unix nanoseconds.
    Landed { at: u64 },
    /// Closed without landing, at its root's end in Unix nanoseconds.
    Closed { at: u64 },
    /// It, or an ancestor, has no root yet.
    InFlight,
}

impl Status {
    /// The status as a report writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Landed { .. } => "landed",
            Status::Closed { .. } => "closed",
            Status::InFlight => "in_flight",
        }
    }
}

/// Each item of `ledger` with its status, in the order first seen.
pub fn items(ledger: &Ledger) -> Vec<(ItemKey, Status)> {
    let roots: HashMap<&ItemKey, &RootFact<kinds::ItemRoot>> = ledger
        .facts()
        .iter()
        .filter_map(|fact| match fact {
            Fact::ItemRoot(root) => Some((root.item.key(), root)),
            _ => None,
        })
        .collect();
    ledger
        .items()
        .into_iter()
        .map(|key| (key.clone(), status(key, &roots)))
        .collect()
}

/// The status of `key`, given every root.
fn status(key: &ItemKey, roots: &HashMap<&ItemKey, &RootFact<kinds::ItemRoot>>) -> Status {
    let Some(root) = roots.get(key) else {
        return Status::InFlight;
    };
    let mut seen = HashSet::from([key]);
    let mut at = *root;
    while let Some(parent) = parent(at) {
        if !seen.insert(parent) {
            break;
        }
        match roots.get(parent) {
            Some(up) => at = up,
            None => return Status::InFlight,
        }
    }
    match root.attributes.outcome {
        ItemOutcome::Merged | ItemOutcome::Decomposed => Status::Landed { at: root.end },
        ItemOutcome::Closed => Status::Closed { at: root.end },
    }
}

/// The item a root's `parent` link names.
fn parent(root: &RootFact<kinds::ItemRoot>) -> Option<&ItemKey> {
    root.links
        .iter()
        .find(|link| link.linked.kind == LinkKind::Parent)
        .map(|link| &link.target.item)
}
