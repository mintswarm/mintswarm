//! The `related` renderer: the related list of an analysis, a design, a plan or a decomposition
//! as the `## Related` section people read.
//!
//! # Contract
//!
//! This renderer owns the section: the frontmatter's `related` is the data, and the section is
//! only its rendering for people. Every line ends with LF. With rows:
//!
//! ```text
//! ## Related
//!
//! | Item | Relation | Evidence |
//! | --- | --- | --- |
//! | <item> | <relation> | <evidence> |
//! ```
//!
//! - there is one row per item, in the order the list holds them;
//! - the item and the evidence are [`inert`] text, with each `|` escaped as `\|`;
//! - the relation is its serde name, such as `depends_on`.
//!
//! With an empty or absent list:
//!
//! ```text
//! ## Related
//!
//! None.
//! ```
//!
//! The item is written as the list holds it, `#N` or `owner/repo#N`; nothing here neutralises
//! the reference it makes where the section is posted. A document whose kind carries no related
//! list is refused with [`RenderError::NoRelated`].
//!
//! [`table`] writes the table alone, which the `plan_data`, `analysis_data`,
//! `decomposition_data` and `design_data` canonical forms write too.

use mintswarm_domain::RelatedItem;

use super::{Document, RenderError};
use crate::render::inert;

/// Renders the related list of `document` as the contract above writes it.
///
/// # Errors
///
/// [`RenderError::NoRelated`] when the document's kind carries no related list.
pub fn render(document: &Document) -> Result<String, RenderError> {
    let related = document
        .frontmatter
        .related()
        .ok_or(RenderError::NoRelated)?;
    let mut out = String::from("## Related\n\n");
    if related.is_empty() {
        out.push_str("None.\n");
        return Ok(out);
    }
    out.push_str(&table(related));
    Ok(out)
}

/// The table of `related` as the contract above writes it: the header row, the separator and one
/// row per item in order, each line ending with LF.
pub fn table(related: &[RelatedItem]) -> String {
    let mut out = String::from("| Item | Relation | Evidence |\n| --- | --- | --- |\n");
    for row in related {
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            cell(&row.item),
            row.relation.as_str(),
            cell(&row.evidence)
        ));
    }
    out
}

/// `text` as a table cell: [`inert`], with each `|` escaped.
fn cell(text: &str) -> String {
    inert(text).replace('|', "\\|")
}
