//! The data keys of a decomposition's frontmatter: its children, each with its key, kind, title,
//! components, sibling edges and external waits, the existing issue it reuses if any, and its
//! related list. The proto
//! `DecompositionData` is the source of the generated schema; these types read the same keys, and
//! `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! A child's body is not here: it is the prose section `### <key>` under the document's
//! `## Children`.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use crate::question::null_as_default;
use crate::related::RelatedItem;

/// A decomposition's data keys.
///
/// `children` is required: a missing or `null` value is refused, and an empty list reads, so
/// that a `needs_input` decomposition without a sound split still saves. Its proto field is
/// `present`, so the generated schema refuses both too, and the rule table refuses them before
/// serde reads the data.
/// `related`, the related list as [`crate::design::DesignData`] holds it, may be absent or
/// `null`, which reads as an empty list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecompositionData {
    /// The children, in the order the decomposition lists them.
    pub children: Vec<DecompositionChild>,
    /// The tracker items the decomposition relates to, in the order it lists them.
    #[serde(default, deserialize_with = "null_as_default")]
    pub related: Vec<RelatedItem>,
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
    /// The number of the existing issue in the same repository that the child is: the child
    /// filing step files no issue for it and writes its blocked-by links on that issue. Absent
    /// or `null` for a child to be filed; 0 is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing: Option<NonZeroU32>,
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
