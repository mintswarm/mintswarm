//! The fixtures under `tests/fixtures/` that other crates' tests read, behind the
//! `test-fixtures` feature.

/// The owner cases of the [`approver`](crate::approver) walk, ported from
/// `assign-approvers.py`'s tests.
pub const ISSUE_OWNER: &str = include_str!("../tests/fixtures/issue_owner.json");
