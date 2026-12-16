//! The `responses` renderer: an address round's responses as the `## Responses` section people
//! read.
//!
//! # Contract
//!
//! This renderer owns the section: the frontmatter's `responses` is the data, and the section is
//! only its rendering for people. Every line ends with LF. With responses:
//!
//! ```text
//! ## Responses
//!
//! | Finding | Response | Commit | Detail |
//! | --- | --- | --- | --- |
//! | <finding> | <response> | `<commit>` | <detail> |
//! ```
//!
//! - there is one row per response, in the order the list holds them;
//! - the finding, the commit and the detail are [`inert`] text, with each `|` escaped as `\|`;
//! - the commit is a code span, or `—` when the response names none;
//! - the response is its serde name, such as `disputed`.
//!
//! [`table`] writes the same table without the heading, which the `address_data` canonical form
//! uses.
//!
//! With an empty list, or a failed round that left it out:
//!
//! ```text
//! ## Responses
//!
//! None.
//! ```
//!
//! A document that is not an address round is refused with [`RenderError::NoResponses`].
//!
//! [`inert`]: crate::render::inert

use mintswarm_domain::FindingResponse;

use super::{Document, RenderError, cell};

/// Renders the responses of `document` as the contract above writes them.
///
/// # Errors
///
/// [`RenderError::NoResponses`] when the document is not an address round.
pub fn render(document: &Document) -> Result<String, RenderError> {
    let responses = document
        .frontmatter
        .responses()
        .ok_or(RenderError::NoResponses)?;
    let mut out = String::from("## Responses\n\n");
    if responses.is_empty() {
        out.push_str("None.\n");
        return Ok(out);
    }
    out.push_str(&table(responses));
    Ok(out)
}

/// `responses` as the table of the contract above, its header rows included, each line ending
/// with LF.
pub(super) fn table(responses: &[FindingResponse]) -> String {
    let mut out =
        String::from("| Finding | Response | Commit | Detail |\n| --- | --- | --- | --- |\n");
    for answer in responses {
        let commit = answer
            .commit
            .as_deref()
            .map_or_else(|| "—".to_owned(), |commit| format!("`{}`", cell(commit)));
        out.push_str(&format!(
            "| {} | {} | {commit} | {} |\n",
            cell(&answer.finding),
            answer.response.as_str(),
            cell(&answer.detail)
        ));
    }
    out
}
