//! The tracker corpus model, design #848 §4, §5, §6.3 and §10: the pure rules both corpus sources
//! share, so the runner's GitHub source and the plane's ingest turn the same tracker facts into
//! the same documents.
//!
//! - [`trust`]: whether an author is trusted on a tracker, by the tracker's case (§5.2);
//! - [`document`]: the corpus documents of one item, keyed by tracker, number and part, with
//!   their text, filter fields and marks (§5.1), and the comment selection of §5.2;
//! - [`chunk`]: the chunks a document is searched by (§6.3);
//! - [`seed`]: the tracker seed's row selection and table (§10);
//! - [`KNOWN_MARKERS`], [`BEE_CUTOVER`] and [`consumes_tracker_corpus`].
//!
//! Nothing here reads a tracker, a store or the clock.

pub mod chunk;
pub mod document;
pub mod seed;
pub mod trust;

pub use chunk::CAP;
pub use document::{
    CommentFacts, DecisionState, Document, DocumentKey, FactoryLogins, Fields, ItemFacts,
    ItemState, ItemType, Marks, MergedNotPullRequest, Part, Status, comment_indexed, documents,
};
pub use seed::{
    ItemKey, Row, RowFacts, SEED_ROWS, Seed, SeedError, SeedInput, Target, render_seed, select_seed,
};
pub use trust::{AuthorAssociation, Evidence, is_trusted};

use crate::facts::catalogue::Stage;

/// The marker lines that make a factory comment part of the corpus: the steer line, and the
/// opening line of every plan, design and decomposition approval, changes request or rejection
/// record. A line counts when, trimmed, it equals one of them.
pub const KNOWN_MARKERS: [&str; 10] = [
    "<!-- mintswarm: steer -->",
    "<!-- mintswarm: plan approved -->",
    "<!-- mintswarm: plan changes_requested -->",
    "<!-- mintswarm: plan rejected -->",
    "<!-- mintswarm: design approved -->",
    "<!-- mintswarm: design changes_requested -->",
    "<!-- mintswarm: design rejected -->",
    "<!-- mintswarm: decomposition approved -->",
    "<!-- mintswarm: decomposition changes_requested -->",
    "<!-- mintswarm: decomposition rejected -->",
];

/// The time from which the bee no longer writes decisions: a bee comment created before it is
/// read like a keeper comment, and one created at or after it like any other bot's.
pub const BEE_CUTOVER: &str = "2026-12-01T00:00:00Z";

/// Whether a stage reads the tracker corpus: analyse, design, plan, decompose and the two
/// assessments do; the code stages and the steps around them do not.
pub fn consumes_tracker_corpus(stage: Stage) -> bool {
    matches!(
        stage,
        Stage::Analyse
            | Stage::Design
            | Stage::Plan
            | Stage::Decompose
            | Stage::Assess
            | Stage::AssessDecomposition
    )
}
