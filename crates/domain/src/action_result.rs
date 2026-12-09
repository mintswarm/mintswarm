//! The data of a `result`, the data-only kind every action returns: its status, its outcome and
//! its artefacts. The proto `ResultData` is the source of the generated schema; these types read
//! the same keys, and `crates/proto/tests/data_only.rs` keeps the two in agreement.
//!
//! The document is this data alone, with no stage-result header, and
//! [`read_data`](crate::frontmatter::read_data) reads it. Checking the outcome against the
//! action's known outcomes is the engine's.

use serde::{Deserialize, Serialize};

/// How an action ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultStatus {
    /// The action finished; its outcome says how.
    Complete,
    /// The action failed.
    Failed,
    /// The action waits on something outside it.
    Suspended,
    /// The action cannot proceed, for example on a self-contradictory issue.
    CannotProceed,
}

/// The data of a `result`.
///
/// An absent `artefacts` list reads as empty; the rule table refuses `null` for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultData {
    /// How the action ended.
    pub status: ResultStatus,
    /// The outcome, on one line, meaningful only when the status is `complete`, for example
    /// `change`.
    #[serde(default)]
    pub outcome: Option<String>,
    /// The artefacts the action returns, each by kind and output name.
    #[serde(default)]
    pub artefacts: Vec<ResultArtefact>,
}

/// One artefact a result returns, by kind and output name; both are required and on one line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultArtefact {
    /// The artefact's kind: a built-in or custom kind's name.
    pub kind: String,
    /// The output name the action declares it under.
    pub name: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::ResultStatus;

    #[test]
    fn each_status_round_trips_as_its_snake_case_name() {
        for (status, name) in [
            (ResultStatus::Complete, "complete"),
            (ResultStatus::Failed, "failed"),
            (ResultStatus::Suspended, "suspended"),
            (ResultStatus::CannotProceed, "cannot_proceed"),
        ] {
            assert_eq!(
                serde_json::to_value(status).expect("the status serialises"),
                json!(name)
            );
            let read: ResultStatus =
                serde_json::from_value(json!(name)).expect("the status deserialises");
            assert_eq!(read, status);
        }
    }
}
