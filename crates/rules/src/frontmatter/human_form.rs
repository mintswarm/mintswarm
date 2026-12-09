//! The canonical human form of each data-only kind: the markdown code fixes for people to read an
//! artefact's data, which interpolation substitutes for an artefact of that kind.
//!
//! [`render`] matches every [`DataFrontmatter`] variant, one per data-only kind, with no wildcard
//! arm, so a data-only kind that [`mintswarm_domain::read_data`] reads but that has no form here
//! does not compile.
//!
//! # Contract
//!
//! Every line ends with LF. Every string from the data is [`inert`] text, with two exceptions: the
//! strings of a `questions` and an `assumptions` are carried as their bullets carry them, and a
//! gate's output in a `gate_report` is written as cleaned lines inside a fenced `text` block.
//!
//! A `result`:
//!
//! ```text
//! **Status:** <status>
//!
//! **Outcome:** <outcome>
//!
//! **Artefacts:**
//!
//! - <name> (<kind>)
//! ```
//!
//! - the status is its serde name, such as `cannot_proceed`;
//! - the outcome paragraph is there only when the result has an outcome;
//! - there is one bullet per artefact, in the order the result lists them;
//! - with no artefacts, the last paragraph is `**Artefacts:** None.`.
//!
//! A `questions` and an `assumptions` are their list's question bullets, as
//! [`questions::bullets`] writes them for a header's questions, with empty output for an empty
//! list. Their strings are carried as that renderer carries them, not as [`inert`] text: on one
//! line by the string rule the reader applies, and refused by the bullet rules where a bullet
//! could not carry them back unchanged.
//!
//! An `access_request`:
//!
//! ```text
//! **Access:** <access>
//!
//! **Purpose:** <purpose>
//!
//! **Reason:** <reason>
//! ```
//!
//! A `gate_report`:
//!
//! ````text
//! **Round:** <round>, at <commit>
//!
//! **Verdict:** <verdict>: <passed> passed, <failed> failed, <skipped> skipped
//!
//! **Gates:**
//!
//! - <name>: <status>, <message>
//!
//! **Output of <name>:**
//!
//! ```text
//! <output>
//! ```
//! ````
//!
//! - the verdict and each status are their serde names, such as `skipped`;
//! - there is one bullet per gate, in the order the report lists them, and `, <message>` is there
//!   only when the gate has a message;
//! - with no gates, the gates paragraph is `**Gates:** None.`;
//! - each gate with output, in list order, adds its `**Output of <name>:**` paragraph and a fenced
//!   `text` block of its output's lines, split as [`str::lines`] splits them: each line keeps its
//!   tabs and loses `\r` and every other character [`is_removed`] names, and the fence is one
//!   backtick longer than the cleaned output's longest backtick run, at least three.
//!
//! # Errors
//!
//! The form of a `questions` or an `assumptions` fails as [`RenderError::Question`] for the first
//! question that breaks a bullet rule, as [`questions`] lists them, for example an id that is not
//! `q<n>` for the n-th item; a `result`, an `access_request` and a `gate_report` always render.

use mintswarm_domain::{
    AccessRequestData, DataFrontmatter, GateReportData, GateReportStatus, GateReportVerdict,
    ResultData, ResultStatus,
};

use super::{RenderError, questions};
use crate::render::{fence_len, inert, is_removed};

/// The canonical human form of `data`, as the contract above writes it.
///
/// # Errors
///
/// [`RenderError::Question`] for the first question of a `questions` or an `assumptions` that
/// breaks a bullet rule.
pub fn render(data: &DataFrontmatter) -> Result<String, RenderError> {
    match data {
        DataFrontmatter::Result(result) => Ok(result_form(result)),
        DataFrontmatter::Questions(data) => questions::bullets(&data.questions),
        DataFrontmatter::Assumptions(data) => questions::bullets(&data.assumptions),
        DataFrontmatter::AccessRequest(data) => Ok(access_request_form(data)),
        DataFrontmatter::GateReport(data) => Ok(gate_report_form(data)),
    }
}

/// The form of a `result`.
fn result_form(result: &ResultData) -> String {
    let mut out = format!("**Status:** {}\n\n", status(result.status));
    if let Some(outcome) = &result.outcome {
        out.push_str(&format!("**Outcome:** {}\n\n", inert(outcome)));
    }
    if result.artefacts.is_empty() {
        out.push_str("**Artefacts:** None.\n");
        return out;
    }
    out.push_str("**Artefacts:**\n\n");
    for artefact in &result.artefacts {
        out.push_str(&format!(
            "- {} ({})\n",
            inert(&artefact.name),
            inert(&artefact.kind)
        ));
    }
    out
}

/// The serde name of `status`.
const fn status(status: ResultStatus) -> &'static str {
    match status {
        ResultStatus::Complete => "complete",
        ResultStatus::Failed => "failed",
        ResultStatus::Suspended => "suspended",
        ResultStatus::CannotProceed => "cannot_proceed",
    }
}

/// The form of an `access_request`.
fn access_request_form(data: &AccessRequestData) -> String {
    format!(
        "**Access:** {}\n\n**Purpose:** {}\n\n**Reason:** {}\n",
        inert(&data.access),
        inert(&data.purpose),
        inert(&data.reason)
    )
}

/// The form of a `gate_report`.
fn gate_report_form(data: &GateReportData) -> String {
    let mut out = format!(
        "**Round:** {}, at {}\n\n**Verdict:** {}: {} passed, {} failed, {} skipped\n\n",
        data.round,
        inert(&data.commit),
        verdict(data.verdict),
        data.passed,
        data.failed,
        data.skipped
    );
    if data.gates.is_empty() {
        out.push_str("**Gates:** None.\n");
        return out;
    }
    out.push_str("**Gates:**\n\n");
    for gate in &data.gates {
        out.push_str(&format!(
            "- {}: {}",
            inert(&gate.name),
            gate_status(gate.status)
        ));
        if let Some(message) = &gate.message {
            out.push_str(&format!(", {}", inert(message)));
        }
        out.push('\n');
    }
    for gate in &data.gates {
        if let Some(output) = &gate.output {
            let cleaned = clean_output(output);
            let fence = "`".repeat(fence_len(&cleaned));
            out.push_str(&format!(
                "\n**Output of {}:**\n\n{fence}text\n{cleaned}\n{fence}\n",
                inert(&gate.name)
            ));
        }
    }
    out
}

/// A gate's output as the lines a fenced block carries: split as [`str::lines`] splits it, each
/// line keeping its tabs and losing `\r` and every other character [`is_removed`] names, joined
/// by LF.
fn clean_output(output: &str) -> String {
    output
        .lines()
        .map(|line| {
            line.chars()
                .filter(|c| *c == '\t' || !is_removed(*c))
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The serde name of `verdict`.
const fn verdict(verdict: GateReportVerdict) -> &'static str {
    match verdict {
        GateReportVerdict::Passed => "passed",
        GateReportVerdict::Failed => "failed",
    }
}

/// The serde name of `status`.
const fn gate_status(status: GateReportStatus) -> &'static str {
    match status {
        GateReportStatus::Passed => "passed",
        GateReportStatus::Failed => "failed",
        GateReportStatus::Skipped => "skipped",
    }
}
