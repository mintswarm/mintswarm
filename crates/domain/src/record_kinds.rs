//! The data of a `floor_record` and a `ticket_refs`, two data-only kinds of evidence. The proto
//! `FloorRecordData` and `TicketRefsData` are the source of their generated schemas; these types
//! read the same keys, and `crates/proto/tests/record_kinds.rs` keeps the two in agreement.
//!
//! - A floor_record is what a floor outputs: its [`FloorOutcome`], how many rules it evaluated,
//!   how many hit and how many it did not evaluate, and each hit with its rule and detail. Neither
//!   the counts nor the outcome are checked against the hits.
//! - A ticket_refs lists the tickets `file_tickets` filed, each with its sibling key, number and
//!   URL, and says whether filing was partial. The flag is not checked against the tickets.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

/// How a floor ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloorOutcome {
    /// No rule hit.
    Clean,
    /// At least one rule hit.
    Hit,
}

/// The data of a `floor_record`.
///
/// An absent `hits` list reads as empty; the rule table refuses `null` for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorRecordData {
    /// How the floor ended.
    pub outcome: FloorOutcome,
    /// How many rules were evaluated.
    pub evaluated: u32,
    /// How many rules hit.
    pub hit: u32,
    /// How many rules were not evaluated.
    pub not_evaluated: u32,
    /// Each rule hit, in the order the floor evaluated them.
    #[serde(default)]
    pub hits: Vec<FloorHit>,
}

/// One rule a floor hit, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorHit {
    /// The rule's name, on one line.
    pub rule: String,
    /// Why the rule hit, never empty and possibly spanning lines.
    pub detail: String,
}

/// The data of a `ticket_refs`.
///
/// An absent `tickets` list reads as empty; the rule table refuses `null` for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketRefsData {
    /// The tickets filed, in the order they were filed.
    #[serde(default)]
    pub tickets: Vec<TicketRef>,
    /// Whether some tickets were left unfiled.
    pub partial: bool,
}

/// One ticket `file_tickets` filed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TicketRef {
    /// The sibling key the ticket was filed for, on one line.
    pub key: String,
    /// The ticket's number.
    pub number: NonZeroU64,
    /// The ticket's URL, on one line.
    pub url: String,
}
