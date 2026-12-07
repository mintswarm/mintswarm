//! The data keys of a design's frontmatter: its related list and its glossary changes. The
//! proto `DesignData` is the source of the generated schema; this type reads the same keys, and
//! `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! The domain refuses what the schema cannot express, in [`DesignData::problem`], which
//! `read_kind` calls: on a reply that is not `failed`, a missing or `null` `glossary`, and,
//! whatever the status, a glossary entry with an empty definition.

use serde::{Deserialize, Serialize};

use crate::glossary::Changes;
use crate::question::null_as_default;
use crate::related::RelatedItem;

/// A design's data keys; an analysis, a plan and a decomposition embed its `related`, and an
/// analysis and a plan its `glossary`.
///
/// `related` may be absent or `null`, which reads as an empty list. `glossary` reads as `None`
/// when absent or `null`; [`DesignData::problem`] refuses that on a reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesignData {
    /// The tracker items the work relates to, in the order the design lists them.
    #[serde(default, deserialize_with = "null_as_default")]
    pub related: Vec<RelatedItem>,
    /// The glossary changes the design commits on approval.
    #[serde(default)]
    pub glossary: Option<Changes>,
}

impl DesignData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        glossary_problem("a design", self.glossary.as_ref(), failed)
    }
}

/// Why the `glossary` key of `what`, such as `a design`, is unusable: absent on a reply that is
/// not `failed`, or holding changes that [`Changes::problem`] refuses; `None` when it is usable.
pub(crate) fn glossary_problem(
    what: &str,
    glossary: Option<&Changes>,
    failed: bool,
) -> Option<String> {
    match glossary {
        None if !failed => Some(format!("{what} that is not failed needs glossary")),
        None => None,
        Some(changes) => changes.problem(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::DesignData;

    fn data(value: Value) -> DesignData {
        serde_json::from_value(value).expect("the data reads")
    }

    #[test]
    fn absent_or_null_related_reads_as_empty() {
        for value in [
            json!({ "glossary": {} }),
            json!({ "related": null, "glossary": {} }),
        ] {
            let read = data(value);
            assert!(read.related.is_empty());
            assert_eq!(read.problem(false), None);
        }
    }

    #[test]
    fn glossary_is_needed_unless_failed() {
        for value in [json!({}), json!({ "glossary": null })] {
            let read = data(value);
            assert_eq!(
                read.problem(false).as_deref(),
                Some("a design that is not failed needs glossary")
            );
            assert_eq!(read.problem(true), None);
        }
    }

    #[test]
    fn an_empty_definition_is_refused_whatever_the_status() {
        let read = data(json!({
            "glossary": { "terms": [{ "term": "bee", "definition": "", "kind": "project" }] }
        }));
        assert!(read.problem(false).is_some());
        assert!(read.problem(true).is_some());
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(
            serde_json::from_value::<DesignData>(json!({ "glossary": { "add": [] } })).is_err()
        );
        assert!(serde_json::from_value::<DesignData>(json!({ "extra": 1 })).is_err());
    }
}
