//! The data keys of a memory assessment's frontmatter: the memory assessor's score for one memory
//! change and the reason for it, `score_reason`, the hard triggers it found, and the memories the
//! change supersedes or conflicts with. The proto `MemoryAssessmentData` is the source of the
//! generated schema; this type reads the same keys, and `crates/proto/tests/frontmatter.rs` keeps
//! the two in agreement. The reason is not `reason`, the header's key for why a stage failed.
//!
//! The domain refuses what the schema cannot express, in [`MemoryAssessmentData::problem`],
//! which `read_kind` calls: on a `complete` reply, an absent score or score reason, and whatever
//! the status, a blank score reason and a score outside [`SCORE_RANGE`].

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::reading::null_as_default;

/// The range a memory assessment's score lies in.
pub const SCORE_RANGE: RangeInclusive<i32> = -100..=100;

/// A memory assessment's data keys.
///
/// `score` and `score_reason` read as `None` when absent or `null`; [`MemoryAssessmentData::problem`]
/// refuses that on a `complete` reply. The three lists read an absent or `null` value as empty.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryAssessmentData {
    /// The score, from -100 to 100.
    #[serde(default)]
    pub score: Option<i32>,
    /// The reason for the score, on one line: not `reason`, the header's key.
    #[serde(default)]
    pub score_reason: Option<String>,
    /// The hard triggers found in the change.
    #[serde(default, deserialize_with = "null_as_default")]
    pub hard_triggers: Vec<String>,
    /// The paths of the memories the change supersedes.
    #[serde(default, deserialize_with = "null_as_default")]
    pub supersedes: Vec<String>,
    /// The paths of the memories the change conflicts with.
    #[serde(default, deserialize_with = "null_as_default")]
    pub conflicts_with: Vec<String>,
}

impl MemoryAssessmentData {
    /// Why the data is unusable for a reply that is `complete` when `complete` is true, or that is
    /// not otherwise; `None` when it is usable.
    pub fn problem(&self, complete: bool) -> Option<String> {
        if let Some(score) = self.score
            && !SCORE_RANGE.contains(&score)
        {
            return Some(format!(
                "the score {score} lies outside {} to {}",
                SCORE_RANGE.start(),
                SCORE_RANGE.end()
            ));
        }
        if let Some(reason) = &self.score_reason
            && reason.trim().is_empty()
        {
            return Some("the score reason is blank".to_owned());
        }
        if complete {
            if self.score.is_none() {
                return Some("a complete memory assessment needs a score".to_owned());
            }
            if self.score_reason.is_none() {
                return Some("a complete memory assessment needs a score reason".to_owned());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::MemoryAssessmentData;

    fn assessment(value: serde_json::Value) -> MemoryAssessmentData {
        serde_json::from_value(value).expect("the memory assessment data reads")
    }

    #[test]
    fn a_complete_assessment_with_a_score_and_its_reason_is_usable() {
        let data = assessment(json!({
            "score": 85,
            "score_reason": "A lesson about the gates.",
            "hard_triggers": [],
            "supersedes": ["stage/implement/gates.md"],
            "conflicts_with": null,
        }));
        assert_eq!(data.problem(true), None);
        assert_eq!(data.supersedes, ["stage/implement/gates.md"]);
        assert!(data.conflicts_with.is_empty());
    }

    #[test]
    fn a_complete_assessment_without_a_score_or_its_reason_is_refused() {
        assert!(
            assessment(json!({ "score_reason": "A lesson." }))
                .problem(true)
                .is_some()
        );
        assert!(assessment(json!({ "score": 10 })).problem(true).is_some());
    }

    #[test]
    fn a_reply_that_is_not_complete_may_leave_both_out() {
        assert_eq!(MemoryAssessmentData::default().problem(false), None);
    }

    #[test]
    fn a_blank_score_reason_is_refused_whatever_the_status() {
        let data = assessment(json!({ "score": 0, "score_reason": " " }));
        assert!(data.problem(true).is_some());
        assert!(data.problem(false).is_some());
    }

    #[test]
    fn the_score_lies_within_its_range() {
        for (score, usable) in [(-101, false), (101, false), (-100, true), (100, true)] {
            let data = assessment(json!({ "score": score, "score_reason": "A lesson." }));
            assert_eq!(data.problem(true).is_none(), usable, "{score}");
            assert_eq!(data.problem(false).is_none(), usable, "{score}");
        }
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(
            serde_json::from_value::<MemoryAssessmentData>(json!({ "score": 1, "extra": 1 }))
                .is_err()
        );
    }
}
