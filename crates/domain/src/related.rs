//! The data keys of a design's frontmatter: the related list, each row an existing tracker item,
//! one relation and one line of evidence. An analysis, a plan and a decomposition embed the same
//! list beside their own keys ([`crate::analysis::AnalysisData`], [`crate::plan::PlanData`] and
//! [`crate::decomposition::DecompositionData`]). The proto
//! `RelatedData` is the source of the generated schema; these types read the same keys, and
//! `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! `item` is read as written, `#N` or `owner/repo#N`; nothing here parses it.

use serde::{Deserialize, Serialize};

use crate::question::null_as_default;

/// The data keys of a design; an analysis, a plan and a decomposition embed its `related`.
///
/// `related` may be absent or `null`, which reads as an empty list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelatedData {
    /// The tracker items the work relates to, in the order the artefact lists them.
    #[serde(default, deserialize_with = "null_as_default")]
    pub related: Vec<RelatedItem>,
}

/// One row of a related list; every field is required.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelatedItem {
    /// The item: `#N` in the same repository, or `owner/repo#N`.
    pub item: String,
    /// How the work relates to the item.
    pub relation: Relation,
    /// Why the relation holds, on one line.
    pub evidence: String,
}

/// How the work relates to an existing tracker item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    /// The item asks for the same change.
    Duplicate,
    /// The item asks for part of the same change.
    Overlaps,
    /// The work needs the item done first.
    DependsOn,
    /// The item needs the work done first.
    Blocks,
    /// The item asks for a change that conflicts with the work.
    Contradicts,
    /// The work replaces the item.
    Supersedes,
}

impl Relation {
    /// Every relation, in the proto's order.
    pub const ALL: [Self; 6] = [
        Self::Duplicate,
        Self::Overlaps,
        Self::DependsOn,
        Self::Blocks,
        Self::Contradicts,
        Self::Supersedes,
    ];

    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Duplicate => "duplicate",
            Self::Overlaps => "overlaps",
            Self::DependsOn => "depends_on",
            Self::Blocks => "blocks",
            Self::Contradicts => "contradicts",
            Self::Supersedes => "supersedes",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{RelatedData, RelatedItem, Relation};

    #[test]
    fn each_serde_name_is_its_str() {
        for relation in Relation::ALL {
            assert_eq!(
                serde_json::to_value(relation).expect("a relation serialises"),
                json!(relation.as_str())
            );
            assert_eq!(
                serde_json::from_value::<Relation>(json!(relation.as_str()))
                    .expect("its name reads"),
                relation
            );
        }
    }

    #[test]
    fn depends_on_reads() {
        let row: RelatedItem = serde_json::from_value(json!({
            "item": "#12",
            "relation": "depends_on",
            "evidence": "It needs the store."
        }))
        .expect("the row reads");
        assert_eq!(row.relation, Relation::DependsOn);
        assert_eq!(row.item, "#12");
        assert_eq!(row.evidence, "It needs the store.");
    }

    #[test]
    fn absent_or_null_related_reads_as_empty() {
        for value in [json!({}), json!({ "related": null })] {
            let data: RelatedData = serde_json::from_value(value).expect("the data reads");
            assert!(data.related.is_empty());
        }
    }

    #[test]
    fn a_row_missing_a_field_or_with_an_unknown_one_is_refused() {
        let row = json!({ "item": "#1", "relation": "blocks", "evidence": "E" });
        for field in ["item", "relation", "evidence"] {
            let mut missing = row.clone();
            missing.as_object_mut().expect("an object").remove(field);
            assert!(
                serde_json::from_value::<RelatedItem>(missing).is_err(),
                "{field}"
            );
        }
        let mut extra = row;
        extra["note"] = Value::from("x");
        assert!(serde_json::from_value::<RelatedItem>(extra).is_err());
    }

    #[test]
    fn an_unknown_or_unspecified_relation_is_refused() {
        for name in ["related_to", "unspecified", "DEPENDS_ON", "dependson"] {
            assert!(
                serde_json::from_value::<Relation>(json!(name)).is_err(),
                "{name}"
            );
        }
    }
}
