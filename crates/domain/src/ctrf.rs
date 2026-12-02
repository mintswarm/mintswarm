//! The CTRF report of a gates round: the subset of CTRF 0.3.0 (<https://ctrf.io>) that the gate
//! runner writes, the failures selection over it, and, in [`verdict`], the gates verdict.
//!
//! [`Report`] is the one definition of the report's shape: the gate runner serialises it with
//! `serde_json::to_string_pretty` and a trailing newline, keys in the order its fields are
//! declared. Unknown keys are rejected. Each gate is one [`Test`], `passed` or `failed`, or
//! `skipped` when the gate selection left it out, with the gate's command, exit code, timeout,
//! whether the selection picked it and its units under [`EXTRA_KEY`] in its `extra`.
//!
//! The verdict and [`failures`] do not decode into these types: they walk the parsed JSON
//! condition by condition, as `run-gates.py --verdict` and `--failures` do, so a report the strict
//! types reject is still judged by the same rule.

pub mod verdict;

use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use verdict::{
    Condition, Freshness, GatesInput, InputError, InputFile, Verdict, kept_verdict, verdict,
};

/// The report's `reportFormat`.
pub const REPORT_FORMAT: &str = "CTRF";
/// The CTRF version the report follows, its `specVersion`.
pub const SPEC_VERSION: &str = "0.3.0";
/// The gate runner's tool name, `results.tool.name`.
pub const TOOL_NAME: &str = "mintswarm-gates";
/// The key of a test's `extra` that holds the gate's own fields.
pub const EXTRA_KEY: &str = "mintswarm.gate";
/// Where a job's gates round writes its report, relative to the worktree root.
pub const REPORT_PATH: &str = ".mintswarm/job/outputs/gates.ctrf.json";

/// A CTRF report of one gates round.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Report {
    /// Always [`REPORT_FORMAT`].
    pub report_format: String,
    /// Always [`SPEC_VERSION`].
    pub spec_version: String,
    /// A UUID naming this report.
    pub report_id: String,
    /// When the round started, as an ISO 8601 time with its offset.
    pub timestamp: String,
    /// The program that wrote the report.
    pub generated_by: String,
    /// The round's results.
    pub results: Results,
}

/// The results of a gates round.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Results {
    /// The tool that ran the gates.
    pub tool: Tool,
    /// The counts and times over every gate.
    pub summary: Summary,
    /// One test per gate, in the input's order.
    pub tests: Vec<Test>,
}

/// The tool that ran the gates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// Always [`TOOL_NAME`].
    pub name: String,
}

/// The counts and times over every gate of a round. Times are milliseconds since the Unix epoch;
/// durations are milliseconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    /// How many gates the round has, run or skipped.
    pub tests: u64,
    /// How many passed.
    pub passed: u64,
    /// How many failed or timed out.
    pub failed: u64,
    /// How many the gate selection left out.
    pub skipped: u64,
    /// How many are pending; the gate runner writes 0.
    pub pending: u64,
    /// How many ended otherwise; the gate runner writes 0.
    pub other: u64,
    /// When the round started.
    pub start: u64,
    /// When the round stopped.
    pub stop: u64,
    /// How long the round took.
    pub duration: u64,
}

/// One gate's result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Test {
    /// The gate's name.
    pub name: String,
    /// `passed`, `failed`, or `skipped` for a gate the selection left out.
    pub status: Status,
    /// How long the gate ran, in milliseconds.
    pub duration: u64,
    /// When the gate started, in milliseconds since the Unix epoch.
    pub start: u64,
    /// When the gate stopped, in milliseconds since the Unix epoch.
    pub stop: u64,
    /// The last lines of the gate's combined output; absent when it printed nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<Vec<String>>,
    /// Why a failed gate failed, `exit code N` or `timed out after N s`, or why a skipped gate
    /// was left out, the selection's reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// A failed gate's output lines as one string; absent when it printed nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    /// `timeout` when the gate timed out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_status: Option<String>,
    /// The gate's own fields.
    pub extra: Extra,
}

/// A test's `extra`: the gate's own fields under [`EXTRA_KEY`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extra {
    /// The gate's own fields.
    #[serde(rename = "mintswarm.gate")]
    pub gate: GateExtra,
}

/// The gate's own fields of a test.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GateExtra {
    /// The command the gate ran with `bash -c`, or the input's command, placeholders unexpanded,
    /// for a skipped gate; `null` only for a cached pass, which runs nothing.
    pub command: Option<String>,
    /// The command's exit code; `null` when it timed out or was skipped.
    pub exit_code: Option<i64>,
    /// Whether the gate timed out.
    pub timed_out: bool,
    /// The gate's timeout in seconds, as the input gave it: an integer or a fraction.
    pub timeout_seconds: serde_json::Number,
    /// Whether the gate selection picked the gate; `true` when every gate runs.
    pub selected: bool,
    /// The selection's units of the gate, each as the selection gives it: its crate, why it runs,
    /// its gate key, whether a recorded pass covers it and that pass. Empty when every gate runs.
    pub units: Vec<Value>,
}

/// A CTRF test status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The test passed.
    Passed,
    /// The test failed.
    Failed,
    /// The test was skipped.
    Skipped,
    /// The test is pending.
    Pending,
    /// The test ended otherwise.
    Other,
}

/// The report file as the caller found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportFile<'a> {
    /// There is no report.
    Missing,
    /// The report exists but could not be read; the reason.
    Unreadable(&'a str),
    /// The report's bytes.
    Bytes(&'a [u8]),
}

/// A failed gate: the same failures `run-gates.py --failures` selects, with only string fields
/// rendered.
///
/// This is a deliberate departure from `run-gates.py`, which also prints a non-string name, a
/// present non-string message and a truthy non-string trace with Python's `str`; here such a name
/// or trace is `None` and such a message falls back to the status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    /// The test's name; `None` when it is not a string.
    pub name: Option<String>,
    /// The test's `message` when it is a string, otherwise its status.
    pub message: String,
    /// The test's `trace` when it is a non-empty string.
    pub trace: Option<String>,
}

/// The report cannot give its failures: it is missing, unreadable or has no list of tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unreadable {
    reason: String,
}

impl Unreadable {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    /// Why the report is unreadable.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unreadable report: {}", self.reason)
    }
}

impl Error for Unreadable {}

/// The failed gates of a report, in order, as `run-gates.py --failures` selects them: every test
/// whose status is `failed` or `other`.
///
/// # Errors
///
/// [`Unreadable`] when the report is missing, cannot be read, is not UTF-8 JSON, has no
/// `results.tests` list, or holds a test that is not an object.
pub fn failures(report: ReportFile<'_>) -> Result<Vec<Failure>, Unreadable> {
    let report = match verdict::load_report(report) {
        Ok(Some(report)) => report,
        Ok(None) => {
            return Err(Unreadable::new(format!(
                "no report: {REPORT_PATH} does not exist"
            )));
        }
        Err((_, reason)) => return Err(Unreadable::new(reason)),
    };
    let tests = report
        .get("results")
        .ok_or_else(|| Unreadable::new("'results'"))?
        .get("tests")
        .ok_or_else(|| Unreadable::new("'tests'"))?
        .as_array()
        .ok_or_else(|| Unreadable::new("results.tests is not a list"))?;
    let mut failed = Vec::new();
    for test in tests {
        let test = test
            .as_object()
            .ok_or_else(|| Unreadable::new("a test is not an object"))?;
        let status = test.get("status").and_then(Value::as_str);
        let Some(status) = status.filter(|s| matches!(*s, "failed" | "other")) else {
            continue;
        };
        failed.push(Failure {
            name: test.get("name").and_then(Value::as_str).map(str::to_owned),
            message: test
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or(status)
                .to_owned(),
            trace: test
                .get("trace")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
        });
    }
    Ok(failed)
}
