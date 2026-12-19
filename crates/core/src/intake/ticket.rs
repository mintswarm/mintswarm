//! The rules a ticket is judged by, as pure functions over its [`TicketContent`]: the body it is
//! filed with ([`render_body`]), the plane's caps on its lists and names ([`over_cap`]), the
//! tracker's limits on it ([`over_limit`]) and the findings that keep it from being filed
//! ([`findings`]). They read nothing, so a caller gives them the project's settings and the known
//! issue numbers, read in whatever transaction it holds.
//!
//! - The caps hold a draft to [`ENTRIES_MAX`] components, labels and blockers, and a kind, a
//!   component or a label to [`NAME_MAX_CHARS`] code points.
//! - `TEXT_RESERVED` refuses a section holding a line that forges a keeper record: one that opens
//!   `<!-- mintswarm:` once stripped, or an ATX heading whose text starts with `Decision`, in any
//!   ASCII case. Both are found anywhere, fenced or not, so a body cut into sections cannot hide
//!   one behind a fence the ancestor-decisions reader would not see.
//! - `LABEL_RESERVED` refuses an extra label equal to a trusted label, in any ASCII case.
//! - [`attribution_line`] is the line a submit ends the filed body with, under the steer marker,
//!   and [`budgeted`] the findings a `TICKET_INVALID` detail carries, within [`DETAIL_MAX_BYTES`].
//!
//! Lengths are counted in Unicode code points, as GitHub counts an issue's body. A body is
//! counted with [`BODY_RESERVE_CHARS`] held back for the attribution line a submit adds, and with
//! every acceptance criterion as sent, the blank ones that the filed body leaves out included, so
//! no text is stored uncounted and a stored draft always fits once it is filed.

use std::collections::{BTreeSet, HashSet};
use std::hash::Hash;

use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_proto::control::v1 as pb;
use mintswarm_rules::markdown::py_strip;
use prost::Message;

use crate::keeper::pr::key_marker;

/// The longest title GitHub accepts, in code points.
pub const TITLE_MAX_CHARS: usize = 256;

/// The longest issue body GitHub accepts, in code points.
pub const BODY_MAX_CHARS: usize = 65_536;

/// The part of [`BODY_MAX_CHARS`] a draft may not use, kept for the attribution line the filed
/// body ends with.
pub const BODY_RESERVE_CHARS: usize = 1_024;

/// The most components, labels or blockers a draft may have, each list counted alone.
pub const ENTRIES_MAX: usize = 64;

/// The longest kind, component or label a draft may have, in code points.
pub const NAME_MAX_CHARS: usize = 256;

/// The most bytes the encoded `ValidateTicketResponse` of a `TICKET_INVALID` detail may take.
pub const DETAIL_MAX_BYTES: usize = 8_192;

/// The longest part of a kind or a component name a finding's message quotes, in code points.
const QUOTED_MAX_CHARS: usize = 100;

/// The label `mintswarm_label` adds to the filed issue.
const MINTSWARM_LABEL: &str = "mintswarm";

/// How a keeper record's marker line opens: a copy of `keeper::pr`'s, which a unit test ties to
/// it.
const MARKER_OPENING: &str = "<!-- mintswarm:";

/// The line breaks the attribution line's tail holds: a blank line before the steer marker, one
/// after it and one after the line.
const TAIL_BREAKS: usize = 3;

/// The content of a ticket draft, as the client sent it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TicketContent {
    /// The ticket's kind, meant to be a `tracker.kinds` name.
    pub kind: String,
    /// The title.
    pub title: String,
    /// The body's Problem section.
    pub problem: String,
    /// The body's Suggested approach section.
    pub suggested_approach: String,
    /// The body's Non-goals section.
    pub non_goals: String,
    /// The body's acceptance criteria, in order.
    pub acceptance_criteria: Vec<String>,
    /// The ticket's components, meant to be names of the config's `components`.
    pub components: Vec<String>,
    /// The number of the issue to file the ticket under; `None` for a top-level ticket.
    pub parent: Option<u64>,
    /// The numbers of the issues that block the ticket.
    pub blocked_by: Vec<u64>,
    /// Labels to add beside those of the components.
    pub labels: Vec<String>,
    /// Whether the filed issue gets the `mintswarm` label.
    pub mintswarm_label: bool,
}

/// Whether `text` holds nothing but whitespace.
fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// The body of `content` with `criteria` as its numbered list: the four headings with their
/// sections, and each criterion's continuation lines indented to its text.
fn body_with<'a>(content: &TicketContent, criteria: impl Iterator<Item = &'a str>) -> String {
    let mut body = format!(
        "## Problem\n\n{}\n\n## Suggested approach\n\n{}\n\n## Non-goals\n\n{}\n\n\
         ## Acceptance criteria\n\n",
        content.problem, content.suggested_approach, content.non_goals
    );
    for (at, criterion) in criteria.enumerate() {
        let marker = format!("{}. ", at + 1);
        for (line_at, line) in criterion.split('\n').enumerate() {
            if line_at == 0 {
                body.push_str(&marker);
            } else if !line.is_empty() {
                body.extend(std::iter::repeat_n(' ', marker.len()));
            }
            body.push_str(line);
            body.push('\n');
        }
    }
    body
}

/// The body `content` is filed with, before its attribution line: the sections `## Problem`,
/// `## Suggested approach`, `## Non-goals` and `## Acceptance criteria`, the criteria as a
/// numbered list without the blank ones.
pub fn render_body(content: &TicketContent) -> String {
    let criteria = content.acceptance_criteria.iter().map(String::as_str);
    body_with(content, criteria.filter(|criterion| !blank(criterion)))
}

/// The field of `content` that is longer than the tracker accepts: `title` above
/// [`TITLE_MAX_CHARS`], or `body` when the sections together, each criterion counted as sent, are
/// above [`BODY_MAX_CHARS`] less [`BODY_RESERVE_CHARS`]; `None` when both fit.
pub fn over_limit(content: &TicketContent) -> Option<&'static str> {
    if content.title.chars().count() > TITLE_MAX_CHARS {
        return Some("title");
    }
    let criteria = content.acceptance_criteria.iter().map(String::as_str);
    let counted = body_with(content, criteria).chars().count();
    (counted > BODY_MAX_CHARS - BODY_RESERVE_CHARS).then_some("body")
}

/// The first field of `content` over a cap, in field order: `kind` over [`NAME_MAX_CHARS`],
/// `components` with more than [`ENTRIES_MAX`] entries or one over [`NAME_MAX_CHARS`],
/// `blocked_by` with more than [`ENTRIES_MAX`] entries, and `labels` as `components`; `None` when
/// all fit.
pub fn over_cap(content: &TicketContent) -> Option<&'static str> {
    let long = |name: &String| name.chars().count() > NAME_MAX_CHARS;
    let names_over = |names: &[String]| names.len() > ENTRIES_MAX || names.iter().any(long);
    if long(&content.kind) {
        Some("kind")
    } else if names_over(&content.components) {
        Some("components")
    } else if content.blocked_by.len() > ENTRIES_MAX {
        Some("blocked_by")
    } else if names_over(&content.labels) {
        Some("labels")
    } else {
        None
    }
}

/// The work kind `name` is the `tracker.kinds` name of; `None` for any other text, `goal` and
/// `idea` included.
pub(super) fn work_kind(name: &str) -> Option<IssueType> {
    match name {
        "design" => Some(IssueType::Design),
        "plan" => Some(IssueType::Plan),
        "implementation" => Some(IssueType::Implementation),
        _ => None,
    }
}

/// `name` in quotes, cut to [`QUOTED_MAX_CHARS`].
fn quoted(name: &str) -> String {
    match name.char_indices().nth(QUOTED_MAX_CHARS) {
        Some((end, _)) => format!("\"{}…\"", &name[..end]),
        None => format!("\"{name}\""),
    }
}

fn finding(field: &str, reason: &str, message: String) -> pb::TicketFinding {
    pb::TicketFinding {
        field: field.to_owned(),
        reason: reason.to_owned(),
        message,
    }
}

/// Whether `line` is an ATX heading whose text starts with `Decision`, in any ASCII case: at most
/// three spaces, one to six `#`, then the end of the line or a space or a tab, as the
/// ancestor-decisions reader finds a heading.
fn decision_heading(line: &str) -> bool {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return false;
    }
    let after = rest.trim_start_matches('#');
    let level = rest.len() - after.len();
    let blank = |c: char| c == ' ' || c == '\t';
    if !(1..=6).contains(&level) || !(after.is_empty() || after.starts_with(blank)) {
        return false;
    }
    let text = after.trim_matches(blank);
    text.as_bytes()
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"Decision"))
}

/// The `TEXT_RESERVED` findings on the section `field` holds as `text`: one for its marker lines
/// and one for its Decision headings, each when it has any.
fn reserved_text(field: &str, text: &str) -> Vec<pb::TicketFinding> {
    let mut found = Vec::new();
    if text
        .split('\n')
        .any(|line| py_strip(line).starts_with(MARKER_OPENING))
    {
        found.push(finding(
            field,
            "TEXT_RESERVED",
            format!("a line opens {MARKER_OPENING:?}, which marks the keeper's records"),
        ));
    }
    if text.split('\n').any(decision_heading) {
        found.push(finding(
            field,
            "TEXT_RESERVED",
            "a heading starts with \"Decision\", which marks a maintainer decision".to_owned(),
        ));
    }
    found
}

/// The values of `values` that are not `known`, in order and each once.
fn unknown<'a, T: Eq + Hash>(
    values: &'a [T],
    known: impl Fn(&T) -> bool + 'a,
) -> impl Iterator<Item = &'a T> {
    let mut seen = HashSet::new();
    values
        .iter()
        .filter(move |value| !known(value) && seen.insert(*value))
}

/// What keeps `content` from being filed in a project with the work kinds `kinds`, the
/// components `component_names` and the trusted labels `trusted_labels`, `known` being the issue
/// numbers with a full row in its work-item DAG: one finding for each problem, in the order of
/// `TicketDraft`'s fields, and none when the ticket is valid.
///
/// - `KIND_INVALID`: the kind is not `design`, `plan` or `implementation`, or the project maps
///   nothing to it.
/// - `FIELD_MISSING`: the title or a section is blank, or every acceptance criterion is.
/// - `TEXT_RESERVED`: a section that is not blank holds a marker line or a Decision heading,
///   fenced or not; at most one finding of each for a section, the criteria counted as one.
/// - `COMPONENT_UNKNOWN` and `ISSUE_UNKNOWN`: once for each distinct unknown name or number of a
///   field.
/// - `LABEL_RESERVED`: once for each distinct extra label equal to a trusted label, in any ASCII
///   case.
pub fn findings(
    content: &TicketContent,
    kinds: &Kinds,
    component_names: &BTreeSet<String>,
    known: &BTreeSet<u64>,
    trusted_labels: &[String],
) -> Vec<pb::TicketFinding> {
    let mut found = Vec::new();
    if work_kind(&content.kind)
        .and_then(|kind| kinds.name_of(kind))
        .is_none()
    {
        found.push(finding(
            "kind",
            "KIND_INVALID",
            format!(
                "{} is not one of the project's work kinds",
                quoted(&content.kind)
            ),
        ));
    }
    for (field, text, message) in [
        ("title", &content.title, "the title is empty"),
        ("problem", &content.problem, "the Problem section is empty"),
        (
            "suggested_approach",
            &content.suggested_approach,
            "the Suggested approach section is empty",
        ),
        (
            "non_goals",
            &content.non_goals,
            "the Non-goals section is empty",
        ),
    ] {
        if blank(text) {
            found.push(finding(field, "FIELD_MISSING", message.to_owned()));
        } else if field != "title" {
            found.extend(reserved_text(field, text));
        }
    }
    let criteria = content.acceptance_criteria.join("\n");
    if blank(&criteria) {
        found.push(finding(
            "acceptance_criteria",
            "FIELD_MISSING",
            "there is no acceptance criterion".to_owned(),
        ));
    } else {
        found.extend(reserved_text("acceptance_criteria", &criteria));
    }
    found.extend(
        unknown(&content.components, |name| component_names.contains(name)).map(|name| {
            finding(
                "components",
                "COMPONENT_UNKNOWN",
                format!("the project has no component {}", quoted(name)),
            )
        }),
    );
    for (field, numbers) in [
        ("parent", content.parent.as_slice()),
        ("blocked_by", content.blocked_by.as_slice()),
    ] {
        found.extend(
            unknown(numbers, |number| known.contains(number)).map(|number| {
                finding(
                    field,
                    "ISSUE_UNKNOWN",
                    format!("the project's work-item DAG does not hold issue #{number}"),
                )
            }),
        );
    }
    let trusted = |label: &String| {
        trusted_labels
            .iter()
            .any(|trusted| trusted.eq_ignore_ascii_case(label))
    };
    found.extend(
        unknown(&content.labels, |label| !trusted(label)).map(|label| {
            finding(
                "labels",
                "LABEL_RESERVED",
                format!(
                    "{} is a trusted label, which a draft cannot ask for as an extra label{}",
                    quoted(label),
                    if label.eq_ignore_ascii_case(MINTSWARM_LABEL) {
                        "; set mintswarm_label for the `mintswarm` label"
                    } else {
                        ""
                    }
                ),
            )
        }),
    );
    found
}

/// The line that ends the body the keeper files for the draft `draft_name`, under the steer
/// marker: ``Filed by the keeper for `<requester>` from ticket draft `<draft_name>` through
/// `<client>`.``.
///
/// The text up to and including the draft's name is a stable prefix a later submit looks the
/// issue up by. The client loses its backticks and control characters, line breaks included,
/// and is cut so that a blank line, the steer marker, a line break, the line and a line break
/// together hold at most [`BODY_RESERVE_CHARS`] code points. With no client, or none left once
/// cleaned and cut, the line ends after the draft's name; when the prefix alone does not fit,
/// it is kept whole.
pub fn attribution_line(requester: &str, draft_name: &str, client: Option<&str>) -> String {
    let prefix = format!("Filed by the keeper for `{requester}` from ticket draft `{draft_name}`");
    let fixed = key_marker("steer").chars().count() + TAIL_BREAKS + prefix.chars().count();
    let room = BODY_RESERVE_CHARS
        .saturating_sub(fixed)
        .saturating_sub(" through ``.".chars().count());
    let client: String = client
        .unwrap_or_default()
        .chars()
        .filter(|c| *c != '`' && !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
        .take(room)
        .collect();
    if client.is_empty() {
        format!("{prefix}.")
    } else {
        format!("{prefix} through `{client}`.")
    }
}

/// The findings a `TICKET_INVALID` detail carries: the longest prefix of `findings`, in order,
/// whose `ValidateTicketResponse`, with `draft` unset, encodes within [`DETAIL_MAX_BYTES`].
pub fn budgeted(findings: Vec<pb::TicketFinding>) -> Vec<pb::TicketFinding> {
    let mut total = 0;
    let kept = findings
        .iter()
        .take_while(|finding| {
            let len = finding.encoded_len();
            total += 1 + prost::length_delimiter_len(len) + len;
            total <= DETAIL_MAX_BYTES
        })
        .count();
    let mut findings = findings;
    findings.truncate(kept);
    findings
}

#[cfg(test)]
mod tests {
    use super::{MARKER_OPENING, key_marker};

    #[test]
    fn the_marker_opening_is_the_keepers() {
        assert!(key_marker("steer").starts_with(MARKER_OPENING));
    }
}
