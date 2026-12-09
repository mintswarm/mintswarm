//! The data of a `candidate`, a `pr_ref` and a `refusal`, three data-only kinds of landing. The
//! proto `CandidateData`, `PrRefData` and `RefusalData` are the source of their generated
//! schemas; these types read the same keys, and `crates/proto/tests/landing_kinds.rs` keeps the
//! two in agreement.
//!
//! - A candidate is the landing candidate `landing_floor` outputs: what may merge. Its
//!   `diff_sha256` is not checked against its `diff` here; `landing_floor` computes it.
//! - A pr_ref names an opened pull request and the opening run, the run that opened it.
//! - A refusal says why a pull request could not land: its [`RefusalKind`] and its content.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

/// The data of a `candidate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateData {
    /// The pull request's number.
    pub pr: NonZeroU64,
    /// The head commit, on one line.
    pub head: String,
    /// The base commit, on one line.
    pub base: String,
    /// The diff from the base to the head, never empty and possibly spanning lines.
    pub diff: String,
    /// The sha256 of the diff, on one line.
    pub diff_sha256: String,
    /// The sha256 of the plan revision the change implements, on one line.
    pub plan_sha256: String,
}

/// The data of a `pr_ref`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrRefData {
    /// The repository, as `owner/repo`.
    pub repository: String,
    /// The pull request's number.
    pub number: NonZeroU64,
    /// The head branch, on one line.
    pub head: String,
    /// The opening run, an opaque identifier on one line.
    pub run: String,
}

/// Why a pull request could not land.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalKind {
    /// A required check failed.
    ChecksFailed,
    /// The head conflicts with the base.
    Conflict,
    /// A review requested changes.
    ChangesRequested,
}

/// The data of a `refusal`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusalData {
    /// The refusal's kind.
    pub kind: RefusalKind,
    /// Its content, never empty and possibly spanning lines: the failing checks' logs, the
    /// conflicting files or the review comments.
    pub content: String,
}
