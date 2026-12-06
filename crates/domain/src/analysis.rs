//! The data keys of an analysis's frontmatter: its related list, whether its issue should be
//! split, its judged size, its short title and the glossary changes it proposes. The proto
//! `AnalysisData` is the source of the generated schema; these types read the same keys, and
//! `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! The domain refuses what the schema cannot express, in [`AnalysisData::problem`], which
//! `read_kind` calls:
//!
//! - on a reply that is not `failed`, a missing or `null` `split`, `size`, `short_title` or
//!   `glossary`;
//! - a proposed split whose reason is `none` or whose finding is blank;
//! - a size value that is no [`Size`](crate::scale::Size) name as written, which the schema reads
//!   as a string;
//! - fewer than one or more than three size reasons, absent and empty lists included, or a blank
//!   one;
//! - a short title that fails [`short_title::is_name`];
//! - a glossary entry with an empty definition.

use serde::{Deserialize, Serialize};

use crate::design::glossary_problem;
use crate::glossary::Changes;
use crate::question::null_as_default;
use crate::related::RelatedItem;
use crate::scale::SizeJudgement;
use crate::short_title;

/// An analysis's data keys.
///
/// `related` may be absent or `null`, which reads as an empty list. `split`, `size`,
/// `short_title` and `glossary` read as `None` when absent or `null`; [`AnalysisData::problem`]
/// refuses that on a reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisData {
    /// The tracker items the work relates to, in the order the analysis lists them.
    #[serde(default, deserialize_with = "null_as_default")]
    pub related: Vec<RelatedItem>,
    /// Whether the issue should be split into children.
    #[serde(default)]
    pub split: Option<AnalysisSplit>,
    /// The judged size of the work the issue covers.
    #[serde(default)]
    pub size: Option<SizeJudgement>,
    /// The item's short name, for displays with little room.
    #[serde(default)]
    pub short_title: Option<String>,
    /// The glossary changes the analysis proposes.
    #[serde(default)]
    pub glossary: Option<Changes>,
}

impl AnalysisData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        if !failed {
            let missing = [
                ("split", self.split.is_none()),
                ("size", self.size.is_none()),
                ("short_title", self.short_title.is_none()),
            ]
            .into_iter()
            .find_map(|(key, absent)| absent.then_some(key));
            if let Some(key) = missing {
                return Some(format!("an analysis that is not failed needs {key}"));
            }
        }
        if let Some(problem) = self.split.as_ref().and_then(AnalysisSplit::problem) {
            return Some(problem);
        }
        if let Some(problem) = self.size.as_ref().and_then(SizeJudgement::problem) {
            return Some(problem);
        }
        if let Some(name) = &self.short_title
            && !short_title::is_name(name)
        {
            return Some(format!(
                "the short title {name:?} is not two or three words of ASCII letters and digits \
                 of at most {} characters",
                short_title::WIDTH
            ));
        }
        glossary_problem("an analysis", self.glossary.as_ref(), failed)
    }
}

/// Whether an analysis proposes to split its issue into children.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisSplit {
    /// Whether a split is proposed; it counts only for an implementation issue.
    pub proposed: bool,
    /// Why the split is proposed, or [`SplitReason::None`] when it is not.
    pub reason: SplitReason,
    /// The components the split spans; absent or `null` reads as none.
    #[serde(default, deserialize_with = "null_as_default")]
    pub components: Vec<String>,
    /// The finding that calls for the split; empty when none is proposed.
    pub finding: String,
}

impl AnalysisSplit {
    /// Why the split is unusable: a proposed split whose reason is `none` or whose finding is
    /// blank; `None` when it is usable.
    pub fn problem(&self) -> Option<String> {
        if !self.proposed {
            return None;
        }
        if self.reason == SplitReason::None {
            return Some("a proposed split needs a reason other than none".to_owned());
        }
        if self.finding.trim().is_empty() {
            return Some("a proposed split needs a finding".to_owned());
        }
        None
    }
}

/// Why an analysis proposes a split.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitReason {
    /// Independent changes in different components.
    Components,
    /// Another reason, which the finding states.
    Other,
    /// No split is proposed.
    None,
}

impl SplitReason {
    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Components => "components",
            Self::Other => "other",
            Self::None => "none",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{AnalysisData, AnalysisSplit, SplitReason};
    use crate::scale::Size;

    fn data(value: Value) -> AnalysisData {
        serde_json::from_value(value).expect("the data reads")
    }

    fn full() -> Value {
        json!({
            "split": { "proposed": false, "reason": "none", "components": [], "finding": "" },
            "size": { "value": "M", "reasons": ["One reader moves."] },
            "short_title": "Command line",
            "glossary": { "terms": [], "remove": [] }
        })
    }

    #[test]
    fn a_full_analysis_reads_and_is_usable() {
        let read = data(full());
        assert_eq!(read.problem(false), None);
        assert_eq!(read.size.as_ref().map(|size| size.value), Some(Size::M));
        assert_eq!(read.short_title.as_deref(), Some("Command line"));
        assert!(read.related.is_empty());
    }

    #[test]
    fn each_key_is_needed_unless_failed() {
        for key in ["split", "size", "short_title", "glossary"] {
            for null in [false, true] {
                let mut value = full();
                if null {
                    value[key] = Value::Null;
                } else {
                    value.as_object_mut().expect("an object").remove(key);
                }
                let read = data(value);
                assert!(read.problem(false).is_some(), "{key} null={null}");
                assert_eq!(read.problem(true), None, "{key} null={null}");
            }
        }
    }

    #[test]
    fn absent_or_null_components_read_as_empty() {
        for components in [None, Some(Value::Null)] {
            let mut split = json!({ "proposed": false, "reason": "none", "finding": "" });
            if let Some(value) = components {
                split["components"] = value;
            }
            let read: AnalysisSplit = serde_json::from_value(split).expect("the split reads");
            assert!(read.components.is_empty());
        }
    }

    #[test]
    fn a_proposed_split_needs_a_reason_and_a_finding() {
        let split = |reason: &str, finding: &str| AnalysisSplit {
            proposed: true,
            reason: serde_json::from_value(json!(reason)).expect("a reason"),
            components: vec!["domain".to_owned()],
            finding: finding.to_owned(),
        };
        assert!(split("none", "Two changes.").problem().is_some());
        assert!(split("components", " ").problem().is_some());
        assert_eq!(split("components", "Two changes.").problem(), None);
        assert_eq!(split("other", "Two changes.").problem(), None);
    }

    #[test]
    fn an_empty_definition_is_refused_whatever_the_status() {
        let mut value = full();
        value["glossary"]["terms"] = json!([{ "term": "bee", "definition": "", "kind": "domain" }]);
        let read = data(value);
        assert!(read.problem(false).is_some());
        assert!(read.problem(true).is_some());
    }

    #[test]
    fn a_malformed_short_title_is_refused() {
        for name in ["Command", "One two three four", "Command-line tool", ""] {
            let mut value = full();
            value["short_title"] = json!(name);
            assert!(data(value).problem(false).is_some(), "{name}");
        }
    }

    #[test]
    fn an_unknown_reason_or_split_key_is_refused() {
        for name in ["None", "unspecified", "size"] {
            assert!(
                serde_json::from_value::<SplitReason>(json!(name)).is_err(),
                "{name}"
            );
        }
        let mut value = full();
        value["split"]["extra"] = json!(1);
        assert!(serde_json::from_value::<AnalysisData>(value).is_err());
    }

    #[test]
    fn each_reason_serde_name_is_its_str() {
        for reason in [
            SplitReason::Components,
            SplitReason::Other,
            SplitReason::None,
        ] {
            assert_eq!(
                serde_json::to_value(reason).expect("a reason serialises"),
                json!(reason.as_str())
            );
        }
    }
}
