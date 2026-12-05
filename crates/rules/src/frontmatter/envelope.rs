//! The `envelope` renderer: an assessment's or a landing document's envelope as the lines the
//! approval packages and the landing comments show.
//!
//! # Contract
//!
//! This renderer owns the envelope lines: the frontmatter's `envelope` is the data, and the lines
//! are only its rendering for people. Every line ends with LF, in this order:
//!
//! ```text
//! - **Confidence:** `<band name> · <confidence>`, <reason>
//! - **Hard triggers:** <every listed trigger in code spans, or none>
//! - **Doubt:** <statement>; if wrong: <consequence>; resolved by: <resolution>
//! ```
//!
//! - the band name is its display name, such as `Needs review`;
//! - the reason and each doubt field are code spans, written as the comments write them;
//! - the Hard triggers row lists every trigger the envelope lists, authority triggers included,
//!   since a document holds neither the threshold nor the authority split the decision records
//!   add;
//! - there is one Doubt row per doubt, in order, and none when the envelope has no doubt.
//!
//! The Hard triggers and Doubt rows come from the same helpers as the comments' rows,
//! [`hard_triggers_row`] and [`doubt_row`], so the package and the comments read alike. A
//! document without an envelope, of another kind or a failed reply, is refused with
//! [`RenderError::NoEnvelope`].

use super::{Document, RenderError};
use crate::plan_decision::envelope::band_name;
use crate::render::comment::{doubt_row, hard_triggers_row};
use crate::render::span;

/// Renders the envelope of `document` as the contract above writes it.
///
/// # Errors
///
/// [`RenderError::NoEnvelope`] when the document carries no envelope.
pub fn render(document: &Document) -> Result<String, RenderError> {
    let envelope = document
        .frontmatter
        .envelope()
        .ok_or(RenderError::NoEnvelope)?;
    let mut lines = vec![format!(
        "- **Confidence:** `{} · {}`, {}",
        band_name(envelope.band),
        envelope.confidence,
        span(&envelope.reason)
    )];
    lines.push(hard_triggers_row(
        envelope.hard_triggers.iter().map(String::as_str),
    ));
    lines.extend(envelope.doubts.iter().map(doubt_row));
    let mut out = String::new();
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}
