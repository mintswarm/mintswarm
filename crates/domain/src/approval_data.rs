//! The data of an `approval_record` and an `approval_package`, two data-only kinds of the approval
//! point. The proto `ApprovalRecordData` and `ApprovalPackageData` are the source of their
//! generated schemas; these types read the same keys, and `crates/proto/tests/approval_kinds.rs`
//! keeps the two in agreement.
//!
//! - An approval record is the keeper's record of the answer to a human action and the commit
//!   point of the decision. Its `outcome` is open: `builtins`, which holds the compiled program,
//!   checks it against the action's known outcomes. It carries no steer, which is a separate
//!   artefact the human action outputs. Its `person` is the identity that made the decision: the
//!   person who answered, or the keeper's identity when a delegated mode (`judged`,
//!   `dangerously-auto`) decided. Its `mode` is a string to the schema and a [`Mode`] here, so
//!   the domain alone refuses an unknown mode.
//! - An approval package is the person-facing text that asks for an approval and the digests it
//!   binds. Code (`build_package`) alone writes the text, and its canonical form writes it
//!   unchanged: text an agent produced must never reach this kind.

use serde::{Deserialize, Serialize};

use crate::records::Mode;

/// The data of an `approval_record`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalRecordData {
    /// The call path of the action answered.
    pub call_path: String,
    /// The outcome, one of the action's known outcomes, such as `approve` or `change`.
    pub outcome: String,
    /// The identity that made the decision: the person, or the keeper under a delegated mode.
    pub person: String,
    /// The approval mode in force at decision time.
    pub mode: Mode,
    /// The confidence threshold in force at decision time, when the mode has one; absent or
    /// `null` reads as none.
    #[serde(default)]
    pub min_confidence: Option<u32>,
    /// The digest of the subject the decision binds.
    pub subject: String,
}

/// The data of an `approval_package`.
///
/// An absent `bindings` list reads as empty; the rule table refuses `null` for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalPackageData {
    /// The person-facing text, written by code alone, never empty and possibly spanning lines.
    pub text: String,
    /// The digests the package binds, in order.
    #[serde(default)]
    pub bindings: Vec<ApprovalBinding>,
}

/// One digest an approval package binds, by the kind of what it binds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalBinding {
    /// The kind of what is bound, such as `plan`.
    pub kind: String,
    /// Its sha256 digest.
    pub sha256: String,
}
