//! The ledger fold: one copy of each fact from a journal read in write order.
//!
//! A fact may be written more than once, live and reconstructed, retried after a failed sync, or
//! copied by a process outside mintswarm, so copies are folded on read:
//!
//! - a span is identified by its trace and span id, a log record by its fact id;
//! - between two copies of one fact, `live` beats `reconstructed` whatever their order, and
//!   otherwise the later write wins, so two copies of equal provenance that differ in content
//!   keep the content of the later one.
//!
//! Write order is journal order: day file by day, then line by line. The ledger keeps each fact
//! at the position of its first copy.

use std::collections::{HashMap, HashSet};

use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::ProvenanceKind;
use mintswarm_domain::facts::ids::{FactId, ItemKey, SpanId, TraceId};

/// What makes two journal lines copies of one fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Identity {
    /// A span: its trace and span id.
    Span(TraceId, SpanId),
    /// A log record: its fact id.
    Log(FactId),
}

impl Identity {
    /// The identity of `fact`.
    pub fn of(fact: &Fact) -> Self {
        match fact.fact_id() {
            Some(id) => Identity::Log(id),
            None => Identity::Span(fact.trace_id(), fact.span_id()),
        }
    }
}

/// The facts of a journal, one copy each, in the order of their first copy.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ledger {
    facts: Vec<Fact>,
}

impl Ledger {
    /// The facts, one copy each, in the order of their first copy.
    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }

    /// The keys of the items the facts are about, in the order first seen.
    pub fn items(&self) -> Vec<&ItemKey> {
        let mut seen: HashSet<&ItemKey> = HashSet::new();
        let mut keys: Vec<&ItemKey> = Vec::new();
        for fact in &self.facts {
            let key = fact.item().key();
            if seen.insert(key) {
                keys.push(key);
            }
        }
        keys
    }
}

/// Folds `facts`, given in write order, into a [`Ledger`].
pub fn fold(facts: impl IntoIterator<Item = Fact>) -> Ledger {
    let mut index: HashMap<Identity, usize> = HashMap::new();
    let mut kept: Vec<Fact> = Vec::new();
    for fact in facts {
        match index.get(&Identity::of(&fact)) {
            Some(&at) => {
                if supersedes(&fact, &kept[at]) {
                    kept[at] = fact;
                }
            }
            None => {
                index.insert(Identity::of(&fact), kept.len());
                kept.push(fact);
            }
        }
    }
    Ledger { facts: kept }
}

/// Whether `later`, written after `earlier`, replaces it: unless it is reconstructed and the
/// earlier copy live.
fn supersedes(later: &Fact, earlier: &Fact) -> bool {
    !(later.provenance().kind == ProvenanceKind::Reconstructed
        && earlier.provenance().kind == ProvenanceKind::Live)
}
