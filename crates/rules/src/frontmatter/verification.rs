//! The `verification` renderer: a handoff's verification rows as the `## Verification` section
//! people read in the PR body.
//!
//! # Contract
//!
//! This renderer owns the section: the frontmatter's `verification` is the data, and the section
//! is only its rendering for people. Every line ends with LF. With rows:
//!
//! ```text
//! ## Verification
//!
//! | Acceptance criterion | How it is met |
//! | --- | --- |
//! | <criterion> | <evidence> |
//! ```
//!
//! - there is one row per criterion, in the order the list holds them;
//! - the criterion and the evidence are [`inert`] text, with each `|` escaped as `\|`.
//!
//! With an empty list, or a failed handoff that left it out:
//!
//! ```text
//! ## Verification
//!
//! None.
//! ```
//!
//! A document that is not a handoff is refused with [`RenderError::NoVerification`].
//!
//! [`inert`]: crate::render::inert

use super::{Document, RenderError, cell};

/// Renders the verification rows of `document` as the contract above writes them.
///
/// # Errors
///
/// [`RenderError::NoVerification`] when the document is not a handoff.
pub fn render(document: &Document) -> Result<String, RenderError> {
    let rows = document
        .frontmatter
        .verification()
        .ok_or(RenderError::NoVerification)?;
    let mut out = String::from("## Verification\n\n");
    if rows.is_empty() {
        out.push_str("None.\n");
        return Ok(out);
    }
    out.push_str("| Acceptance criterion | How it is met |\n| --- | --- |\n");
    for row in rows {
        out.push_str(&format!(
            "| {} | {} |\n",
            cell(&row.criterion),
            cell(&row.evidence)
        ));
    }
    Ok(out)
}
