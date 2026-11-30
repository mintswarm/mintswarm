//! The name of an artefact on the tracker, from its kind, its issue and its round.
//!
//! Render only: nothing parses a name, so a name is never read back into a kind.

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::IssueNumber;

/// The name `<Label> <issue> r<round>`, such as `Design 848 r2`, with the round always written.
///
/// The label is the kind's serde name with its underscores as spaces and its first letter in
/// upper case, so a name holds no colon and no comma.
pub fn name(kind: ArtefactKind, issue: &IssueNumber, round: u32) -> String {
    let words = kind.as_str().replace('_', " ");
    let mut chars = words.chars();
    let label = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    };
    format!("{label} {} r{round}", issue.0)
}
