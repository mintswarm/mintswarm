//! The canonical human form of each data-only kind: the markdown code fixes for people to read an
//! artefact's data, which interpolation substitutes for an artefact of that kind.
//!
//! [`render`] matches every [`DataFrontmatter`] variant, one per data-only kind, with no wildcard
//! arm, so a data-only kind that [`mintswarm_domain::read_data`] reads but that has no form here
//! does not compile.
//!
//! # Contract
//!
//! Every line ends with LF. In a `result`, every string from the data is [`inert`] text:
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
//! # Errors
//!
//! The form of a `questions` or an `assumptions` fails as [`RenderError::Question`] for the first
//! question that breaks a bullet rule, as [`questions`] lists them, for example an id that is not
//! `q<n>` for the n-th item; a `result` always renders.

use mintswarm_domain::{DataFrontmatter, ResultData, ResultStatus};

use super::{RenderError, questions};
use crate::render::inert;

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
