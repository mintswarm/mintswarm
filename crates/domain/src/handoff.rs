//! The data keys of a handoff's frontmatter: its verification rows, each an acceptance criterion
//! and how it is met. The proto `HandoffData` is the source of the generated schema; these types
//! read the same keys, and `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! The domain refuses what the schema cannot express, in [`HandoffData::problem`], which
//! `read_kind` calls: on a reply that is not `failed`, an absent or `null` `verification`, and
//! whatever the status, a row whose criterion or evidence is blank. An empty list is read.

use serde::{Deserialize, Serialize};

/// A handoff's data keys.
///
/// `verification` reads as `None` when absent or `null`; [`HandoffData::problem`] refuses that on
/// a reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandoffData {
    /// The rows, one per acceptance criterion.
    #[serde(default)]
    pub verification: Option<Vec<VerificationRow>>,
}

impl HandoffData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        let Some(rows) = &self.verification else {
            return (!failed).then(|| "a handoff that is not failed needs verification".to_owned());
        };
        rows.iter().enumerate().find_map(|(index, row)| {
            if row.criterion.trim().is_empty() {
                Some(format!("verification row {index} has a blank criterion"))
            } else if row.evidence.trim().is_empty() {
                Some(format!("verification row {index} has blank evidence"))
            } else {
                None
            }
        })
    }
}

/// One verification row; both fields are required and on one line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerificationRow {
    /// The acceptance criterion.
    pub criterion: String,
    /// The test or check that meets it.
    pub evidence: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::HandoffData;

    fn handoff(rows: serde_json::Value) -> HandoffData {
        serde_json::from_value(json!({ "verification": rows })).expect("the handoff data reads")
    }

    #[test]
    fn rows_or_an_empty_list_are_usable() {
        let data = handoff(json!([{ "criterion": "It reads.", "evidence": "A test." }]));
        assert_eq!(data.problem(false), None);
        assert_eq!(handoff(json!([])).problem(false), None);
    }

    #[test]
    fn an_absent_or_null_list_is_refused_unless_failed() {
        for data in [HandoffData::default(), handoff(serde_json::Value::Null)] {
            assert!(data.problem(false).is_some());
            assert_eq!(data.problem(true), None);
        }
    }

    #[test]
    fn a_blank_criterion_or_evidence_is_refused() {
        for row in [
            json!({ "criterion": " ", "evidence": "A test." }),
            json!({ "criterion": "It reads.", "evidence": "" }),
        ] {
            assert!(handoff(json!([row])).problem(true).is_some());
        }
    }
}
