//! The rules a ticket is judged by, as pure functions over its [`TicketContent`]: the body it is
//! filed with ([`render_body`]), the tracker's limits on it ([`over_limit`]) and the findings
//! that keep it from being filed ([`findings`]). They read nothing, so a caller gives them the
//! project's settings and the known issue numbers, read in whatever transaction it holds.
//!
//! Lengths are counted in Unicode code points, as GitHub counts an issue's body. A body is
//! counted with [`BODY_RESERVE_CHARS`] held back for the attribution line a submit adds, and with
//! every acceptance criterion as sent, the blank ones that the filed body leaves out included, so
//! no text is stored uncounted and a stored draft always fits once it is filed.

use std::collections::{BTreeSet, HashSet};
use std::hash::Hash;

use mintswarm_domain::tracker::{IssueType, Kinds};
use mintswarm_proto::control::v1 as pb;

/// The longest title GitHub accepts, in code points.
pub const TITLE_MAX_CHARS: usize = 256;

/// The longest issue body GitHub accepts, in code points.
pub const BODY_MAX_CHARS: usize = 65_536;

/// The part of [`BODY_MAX_CHARS`] a draft may not use, kept for the attribution line the filed
/// body ends with.
pub const BODY_RESERVE_CHARS: usize = 1_024;

/// The longest part of a kind or a component name a finding's message quotes, in code points.
const QUOTED_MAX_CHARS: usize = 100;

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

/// The work kind `name` is the `tracker.kinds` name of; `None` for any other text, `goal` and
/// `idea` included.
fn work_kind(name: &str) -> Option<IssueType> {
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

/// What keeps `content` from being filed in a project with the work kinds `kinds` and the
/// components `component_names`, `known` being the issue numbers with a full row in its
/// work-item DAG: one finding for each problem, in the order of `TicketDraft`'s fields, and none
/// when the ticket is valid.
///
/// - `KIND_INVALID`: the kind is not `design`, `plan` or `implementation`, or the project maps
///   nothing to it.
/// - `FIELD_MISSING`: the title or a section is blank, or every acceptance criterion is.
/// - `COMPONENT_UNKNOWN` and `ISSUE_UNKNOWN`: once for each distinct unknown name or number of a
///   field.
pub fn findings(
    content: &TicketContent,
    kinds: &Kinds,
    component_names: &BTreeSet<String>,
    known: &BTreeSet<u64>,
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
        }
    }
    if content
        .acceptance_criteria
        .iter()
        .all(|criterion| blank(criterion))
    {
        found.push(finding(
            "acceptance_criteria",
            "FIELD_MISSING",
            "there is no acceptance criterion".to_owned(),
        ));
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
    found
}
