//! The data of an `access_request`, the data-only kind an agent writes to ask for access it lacks:
//! the access, what it is for and why. The proto `AccessRequestData` is the source of the
//! generated schema; this type reads the same keys, and `crates/proto/tests/runner_report_kinds.rs`
//! keeps the two in agreement.
//!
//! The document is this data alone, with no stage-result header, and
//! [`read_data`](crate::frontmatter::read_data) reads it. Code consumes it; it is not the
//! runner's credential fetch, `CredentialRequest` in `connect.proto`. Routing it is the engine's.

use serde::{Deserialize, Serialize};

/// The data of an `access_request`. Every field is required and not empty; `access` and `purpose`
/// are one line each, and `reason` may span lines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessRequestData {
    /// The access asked for, for example a scope on a repository.
    pub access: String,
    /// What the access is for.
    pub purpose: String,
    /// Why the agent needs it.
    pub reason: String,
}
