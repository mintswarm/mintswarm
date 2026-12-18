//! The `findings` renderer: a review round's findings as the `## Findings` section people read.
//!
//! # Contract
//!
//! This renderer owns the section: the frontmatter's `findings` is the data, and the section is
//! only its rendering for people. Every line ends with LF. With findings:
//!
//! ```text
//! ## Findings
//!
//! - **<id>** · `<severity>` · `<location>`: <claim>
//!   - Evidence: <evidence>
//!   - Fix: <suggested_fix>
//!   - Route: `<route>`
//! ```
//!
//! - there is one bullet per finding, in the order the list holds them;
//! - every text is [`inert`]: on one line, its backticks turned to `'`;
//! - the severity is its serde name, such as `blocker`;
//! - the Route line is there only when the finding has a route, its serde name, such as `analysis`.
//!
//! With an empty list, or a failed review that left it out:
//!
//! ```text
//! ## Findings
//!
//! None.
//! ```
//!
//! A document that is not a review is refused with [`RenderError::NoFindings`].
//!
//! [`bullets`] writes the bullets alone, which the `review_result` canonical form writes too.

use mintswarm_domain::Finding;

use super::{Document, RenderError};
use crate::render::inert;

/// Renders the findings of `document` as the contract above writes them.
///
/// # Errors
///
/// [`RenderError::NoFindings`] when the document is not a review.
pub fn render(document: &Document) -> Result<String, RenderError> {
    let findings = document
        .frontmatter
        .findings()
        .ok_or(RenderError::NoFindings)?;
    let mut out = String::from("## Findings\n\n");
    if findings.is_empty() {
        out.push_str("None.\n");
        return Ok(out);
    }
    out.push_str(&bullets(findings));
    Ok(out)
}

/// The bullets of `findings` as the contract above writes them, one per finding in order; empty
/// for no findings.
pub fn bullets(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|finding| {
            let route = finding.route.map_or_else(String::new, |route| {
                format!("  - Route: `{}`\n", route.as_str())
            });
            format!(
                "- **{}** · `{}` · `{}`: {}\n  - Evidence: {}\n  - Fix: {}\n{route}",
                inert(&finding.id),
                finding.severity.as_str(),
                inert(&finding.location),
                inert(&finding.claim),
                inert(&finding.evidence),
                inert(&finding.suggested_fix)
            )
        })
        .collect()
}
