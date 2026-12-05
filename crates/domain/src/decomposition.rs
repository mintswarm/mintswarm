//! The data keys of a decomposition's frontmatter: its children, each with its key, kind, title,
//! components, sibling edges and external waits. The proto `DecompositionData` is the source of
//! the generated schema; these types read the same keys, and `crates/proto/tests/frontmatter.rs`
//! keeps the two in agreement.
//!
//! A child's body is not here: it is the prose section `### <key>` under the document's
//! `## Children`.

use serde::{Deserialize, Serialize};

use crate::question::null_as_default;

/// A decomposition's data keys.
///
/// `children` is required: a missing or `null` value is refused, and an empty list reads, so
/// that a `needs_input` decomposition without a sound split still saves. The generated schema
/// cannot require a repeated field, so this is the one refusal only the domain makes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecompositionData {
    /// The children, in the order the decomposition lists them.
    pub children: Vec<DecompositionChild>,
}

/// One child of a decomposition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecompositionChild {
    /// The child's key, unique among its siblings.
    pub key: String,
    pub kind: ChildKind,
    /// The child issue's title.
    pub title: String,
    /// The components the child touches.
    #[serde(default, deserialize_with = "null_as_default")]
    pub components: Vec<String>,
    /// The keys of the siblings the child is blocked by.
    #[serde(default, deserialize_with = "null_as_default")]
    pub depends_on: Vec<String>,
    /// The numbers of the existing issues in the same repository the child is blocked by.
    #[serde(default, deserialize_with = "null_as_default")]
    pub external_waits: Vec<u32>,
}

/// What a decomposition child becomes when it is filed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChildKind {
    /// It is implemented directly.
    Implementation,
    /// It is planned and decomposed again.
    Plan,
}

impl ChildKind {
    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implementation => "implementation",
            Self::Plan => "plan",
        }
    }
}
