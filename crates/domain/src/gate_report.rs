//! The data of a `gate_report`, the data-only kind that reports one gate round: its verdict, its
//! counts and each gate's outcome. The proto `GateReportData` is the source of the generated
//! schema; these types read the same keys, and `crates/proto/tests/runner_report_kinds.rs` keeps
//! the two in agreement.
//!
//! The document is this data alone, with no stage-result header, and
//! [`read_data`](crate::frontmatter::read_data) reads it. The counts are not checked against the
//! gates list.

use serde::{Deserialize, Serialize};

/// How a gate round ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateReportVerdict {
    /// Every gate that ran passed.
    Passed,
    /// At least one gate failed.
    Failed,
}

/// How one gate of a round ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateReportStatus {
    /// The gate passed.
    Passed,
    /// The gate failed.
    Failed,
    /// The gate did not run.
    Skipped,
}

/// The data of a `gate_report`.
///
/// An absent `gates` list reads as empty; the rule table refuses `null` for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateReportData {
    /// The round, counted from 1.
    pub round: u32,
    /// The commit the gates ran at, on one line.
    pub commit: String,
    /// How the round ended.
    pub verdict: GateReportVerdict,
    /// How many gates passed.
    pub passed: u32,
    /// How many gates failed.
    pub failed: u32,
    /// How many gates were skipped.
    pub skipped: u32,
    /// Each gate's outcome, in the order the gates ran.
    #[serde(default)]
    pub gates: Vec<GateReportEntry>,
}

/// One gate's outcome in a gate round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateReportEntry {
    /// The gate's name, on one line.
    pub name: String,
    /// How the gate ended.
    pub status: GateReportStatus,
    /// A one-line note on the outcome, for example why the gate was skipped.
    #[serde(default)]
    pub message: Option<String>,
    /// The gate's output, which may span lines; absent when it wrote none.
    #[serde(default)]
    pub output: Option<String>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{GateReportStatus, GateReportVerdict};

    #[test]
    fn each_verdict_and_status_round_trips_as_its_snake_case_name() {
        for (verdict, name) in [
            (GateReportVerdict::Passed, "passed"),
            (GateReportVerdict::Failed, "failed"),
        ] {
            assert_eq!(
                serde_json::to_value(verdict).expect("serialises"),
                json!(name)
            );
            let read: GateReportVerdict =
                serde_json::from_value(json!(name)).expect("deserialises");
            assert_eq!(read, verdict);
        }
        for (status, name) in [
            (GateReportStatus::Passed, "passed"),
            (GateReportStatus::Failed, "failed"),
            (GateReportStatus::Skipped, "skipped"),
        ] {
            assert_eq!(
                serde_json::to_value(status).expect("serialises"),
                json!(name)
            );
            let read: GateReportStatus = serde_json::from_value(json!(name)).expect("deserialises");
            assert_eq!(read, status);
        }
    }
}
