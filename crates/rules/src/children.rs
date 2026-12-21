//! A decomposition's children as tracker issues: the checks the decomposition floor and the
//! filing share, and the renderer of each child's issue.
//!
//! The checks read the children of the decomposition's frontmatter and its `### <key>` sections
//! under `## Children`, each with the floor's own wording:
//! - [`key_reasons`]: no key is empty, and no two children share a key;
//! - [`sibling_reasons`]: `depends_on` names only siblings;
//! - [`cycle_reasons`]: the dependencies have no cycle;
//! - [`wait_reasons`]: each external wait is a positive issue number;
//! - [`child_sections`] and [`section_reasons`]: each child has exactly one `### <key>` section
//!   under `## Children`, and no such section names an unknown key.
//!
//! [`render`] gives one [`RenderedChild`] per child, in order, or refuses the decomposition with
//! the reasons of those checks. A child's title is its frontmatter `title`, verbatim. Its body is
//! the key line ``Child of #P, key `k`, after: `d1`, `d2`.`` (`after: none.` without siblings to
//! wait for), a space, the approval sentence, ` Decomposition: <url>`, a blank line, and the
//! child's `### <key>` section without its heading, with every heading of level 4 or deeper
//! outside fenced blocks shifted up two levels (`####` to `##`), stripped of leading and trailing
//! whitespace and ended by one LF. Its labels are the trusted labels, then one label per component
//! from the component label pattern, each once.
//!
//! [`approval_sentence`] reads the sentence the key line carries from the approval record, and
//! [`filed_key`] reads the key back from a filed issue's body, so a later round finds the child
//! it filed.
//!
//! Nothing here does I/O.

use std::fmt;

use mintswarm_domain::tracker::IssueType;
use mintswarm_domain::{ChildKind, DecompositionChild};
use mintswarm_proto::frontmatter::KindFrontmatter;

use crate::command::PackageKind;
use crate::decomposition_floor::{NO_CHILDREN, NOT_A_DECOMPOSITION};
use crate::frontmatter;
use crate::markdown::{document_lines, headings_to, py_strip, section};
use crate::py::repr_str;
use crate::render::decision::{
    Decided, DecisionLine, JUDGED_POLICY, Marker, Ruling, decision_line, read,
};
use crate::render::span;

/// The placeholder a component label pattern holds once.
pub const COMPONENT_PLACEHOLDER: &str = "{name}";

/// The sentence of a record that names the maintainer's approving comment, before its URL.
const MAINTAINER_APPROVED: &str = "The maintainer approved the decomposition";

/// The line of an earlier record format that names the approving comment, before its URL.
const APPROVED_ON_THE_TRACKER: &str = "> Approved on the tracker: ";

/// What opens a marker line.
const MARKER_OPEN: &str = "<!-- mintswarm: ";

/// The keys of `children` in order, each once.
pub(crate) fn unique_keys(children: &[DecompositionChild]) -> Vec<&str> {
    let mut keys: Vec<&str> = Vec::new();
    for child in children {
        if !keys.contains(&child.key.as_str()) {
            keys.push(&child.key);
        }
    }
    keys
}

/// The `unique-keys` reasons: an empty key, and a key more than one child uses.
pub(crate) fn key_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let mut reasons = Vec::new();
    let mut repeated: Vec<&str> = Vec::new();
    for (index, child) in children.iter().enumerate() {
        let key = child.key.as_str();
        if key.is_empty() {
            reasons.push(format!("child {}: the key is empty", index + 1));
        } else if children[..index].iter().any(|c| c.key == key) && !repeated.contains(&key) {
            repeated.push(key);
            reasons.push(format!(
                "the key {} is used by more than one child",
                repr_str(key)
            ));
        }
    }
    reasons
}

/// The `depends-on-siblings` reasons: a `depends_on` entry that names no sibling.
pub(crate) fn sibling_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let mut reasons = Vec::new();
    for c in children {
        for dep in &c.depends_on {
            if !children.iter().any(|sibling| &sibling.key == dep) {
                reasons.push(format!(
                    "child {}: depends_on names {}, which is not a sibling",
                    repr_str(&c.key),
                    repr_str(dep)
                ));
            }
        }
    }
    reasons
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Colour {
    White,
    Grey,
    Black,
}

/// One reason per back edge found by a three-colour depth-first search over the sibling edges,
/// children and edges in document order, duplicate edges kept. An edge goes to the first child
/// with the key it names.
pub(crate) fn cycle_reasons(children: &[DecompositionChild]) -> Vec<String> {
    let index = |key: &str| children.iter().position(|c| c.key == key);
    let edges: Vec<Vec<usize>> = children
        .iter()
        .map(|c| c.depends_on.iter().filter_map(|dep| index(dep)).collect())
        .collect();
    let mut colour = vec![Colour::White; children.len()];
    let mut path = Vec::new();
    let mut reasons = Vec::new();

    fn visit(
        node: usize,
        children: &[DecompositionChild],
        edges: &[Vec<usize>],
        colour: &mut [Colour],
        path: &mut Vec<usize>,
        reasons: &mut Vec<String>,
    ) {
        colour[node] = Colour::Grey;
        path.push(node);
        for &dep in &edges[node] {
            match colour[dep] {
                Colour::Grey => {
                    let from = path.iter().position(|n| *n == dep).unwrap_or(0);
                    let cycle: Vec<&str> = path[from..]
                        .iter()
                        .chain(std::iter::once(&dep))
                        .map(|n| children[*n].key.as_str())
                        .collect();
                    reasons.push(format!(
                        "the dependencies form a cycle: {}",
                        cycle.join(", ")
                    ));
                }
                Colour::White => visit(dep, children, edges, colour, path, reasons),
                Colour::Black => {}
            }
        }
        path.pop();
        colour[node] = Colour::Black;
    }

    for node in 0..children.len() {
        if colour[node] == Colour::White {
            visit(node, children, &edges, &mut colour, &mut path, &mut reasons);
        }
    }
    reasons
}

/// The `external-waits` reasons: an external wait that is not a positive issue number.
pub(crate) fn wait_reasons(children: &[DecompositionChild]) -> Vec<String> {
    children
        .iter()
        .flat_map(|c| {
            c.external_waits
                .iter()
                .filter(|wait| **wait == 0)
                .map(move |wait| {
                    format!(
                        "child {}: external wait {wait} is not a positive issue number",
                        repr_str(&c.key)
                    )
                })
        })
        .collect()
}

/// A `### <name>` section under `## Children`: the lines after its heading up to the next `###`
/// heading or the end of `## Children`, and its `####` subsections.
pub(crate) struct ChildSection<'a> {
    pub(crate) name: &'a str,
    pub(crate) body: &'a [&'a str],
    /// The index in `body` and the title of each `####` heading, in order.
    pub(crate) subsections: Vec<(usize, &'a str)>,
}

/// The `### ` sections under `## Children`, in document order, or the `child-sections` reason
/// when the document has no single `## Children` section.
pub(crate) fn child_sections<'a>(lines: &'a [&'a str]) -> Result<Vec<ChildSection<'a>>, String> {
    let body = section(lines, "Children", &[1, 2])
        .map_err(|error| error.message("the decomposition", "Children"))?
        .body;
    let marks = headings_to(body, 4);
    let starts: Vec<usize> = marks
        .iter()
        .filter(|(_, level)| *level == 3)
        .map(|(index, _)| *index)
        .collect();
    let mut found = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(body.len());
        let subsections = marks
            .iter()
            .filter(|(index, level)| *level == 4 && *index > start && *index < end)
            .map(|(index, _)| (index - start - 1, py_strip(&body[*index][5..])))
            .collect();
        found.push(ChildSection {
            name: py_strip(&body[start][4..]),
            body: &body[start + 1..end],
            subsections,
        });
    }
    Ok(found)
}

/// The `child-sections` reasons: a child without exactly one `### <key>` section, and a section
/// that names no child.
pub(crate) fn section_reasons(
    children: &[DecompositionChild],
    sections: &[ChildSection<'_>],
) -> Vec<String> {
    let keys = unique_keys(children);
    let mut reasons = Vec::new();
    for key in &keys {
        match sections.iter().filter(|s| s.name == *key).count() {
            0 => reasons.push(format!(
                "child {}: no '### {key}' section under '## Children'",
                repr_str(key)
            )),
            1 => {}
            count => reasons.push(format!(
                "child {}: {count} '### {key}' sections under '## Children'",
                repr_str(key)
            )),
        }
    }
    for found in sections {
        if !keys.contains(&found.name) {
            reasons.push(format!(
                "the decomposition: '### {}' under '## Children' names no child",
                found.name
            ));
        }
    }
    reasons
}

/// What [`render`] puts around each child's section.
#[derive(Clone, Copy, Debug)]
pub struct Inputs<'a> {
    /// The parent issue's number.
    pub parent: u64,
    /// The approval sentence, as [`approval_sentence`] reads it from the record.
    pub approval_sentence: &'a str,
    /// The approved decomposition's URL.
    pub decomposition_url: &'a str,
    /// The labels every child carries, `tracker.ingest.trusted.labels`, in their order.
    pub trusted_labels: &'a [String],
    /// The component label pattern, holding [`COMPONENT_PLACEHOLDER`] once.
    pub component_label_pattern: &'a str,
}

/// One child as its tracker issue is filed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedChild {
    /// The child's key.
    pub key: String,
    /// The child's kind.
    pub kind: ChildKind,
    /// The kind of issue it is filed as.
    pub issue_type: IssueType,
    /// The issue's title.
    pub title: String,
    /// The issue's body.
    pub body: String,
    /// The issue's labels, each once, in order.
    pub labels: Vec<String>,
    /// The keys of the siblings it is blocked by, as the decomposition lists them.
    pub depends_on: Vec<String>,
    /// The existing issues it is blocked by, as the decomposition lists them.
    pub external_waits: Vec<u32>,
    /// The existing issue it is, when it is filed as none.
    pub existing: Option<u64>,
}

/// Why a decomposition is not rendered: the reasons in the floor's wording, at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused(pub Vec<String>);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("; "))
    }
}

impl std::error::Error for Refused {}

/// The children of the decomposition `text`, each rendered as its issue, as the module doc says.
///
/// The decomposition is refused when its frontmatter does not read as a decomposition's, when it
/// has no children, and on any reason of the shared checks: an empty or repeated key, an unknown
/// sibling, a cycle, an external wait of 0, and a child without exactly one `### <key>` section
/// or a section that names no child.
pub fn render(text: &str, inputs: &Inputs<'_>) -> Result<Vec<RenderedChild>, Refused> {
    let document = frontmatter::read(text).map_err(|_| refused(NOT_A_DECOMPOSITION))?;
    let KindFrontmatter::Decomposition(read) = &document.frontmatter else {
        return Err(refused(NOT_A_DECOMPOSITION));
    };
    let children = &read.data.children;
    if children.is_empty() {
        return Err(refused(NO_CHILDREN));
    }
    let lines = document_lines(text);
    let sections = child_sections(&lines).map_err(|reason| Refused(vec![reason]))?;
    let mut reasons = key_reasons(children);
    reasons.extend(sibling_reasons(children));
    reasons.extend(cycle_reasons(children));
    reasons.extend(wait_reasons(children));
    reasons.extend(section_reasons(children, &sections));
    if !reasons.is_empty() {
        return Err(Refused(reasons));
    }
    Ok(children
        .iter()
        .map(|child| {
            let found = sections
                .iter()
                .find(|s| s.name == child.key)
                .map_or(&[][..], |s| s.body);
            rendered(child, found, inputs)
        })
        .collect())
}

fn refused(reason: &str) -> Refused {
    Refused(vec![reason.to_owned()])
}

/// `child` rendered with its section `body`.
fn rendered(child: &DecompositionChild, body: &[&str], inputs: &Inputs<'_>) -> RenderedChild {
    let after = if child.depends_on.is_empty() {
        "none".to_owned()
    } else {
        child
            .depends_on
            .iter()
            .map(|key| format!("`{key}`"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let body = format!(
        "{} after: {after}. {} Decomposition: {}\n\n{}",
        key_prefix(inputs.parent, &child.key),
        inputs.approval_sentence,
        inputs.decomposition_url,
        shifted(body)
    );
    let mut labels: Vec<String> = Vec::new();
    let components = child
        .components
        .iter()
        .map(|name| component_label(inputs.component_label_pattern, name));
    for label in inputs.trusted_labels.iter().cloned().chain(components) {
        if !labels
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&label))
        {
            labels.push(label);
        }
    }
    RenderedChild {
        key: child.key.clone(),
        kind: child.kind,
        issue_type: match child.kind {
            ChildKind::Implementation => IssueType::Implementation,
            ChildKind::Plan => IssueType::Plan,
        },
        title: child.title.clone(),
        body,
        labels,
        depends_on: child.depends_on.clone(),
        external_waits: child.external_waits.clone(),
        existing: child.existing.map(|number| u64::from(number.get())),
    }
}

/// The component label of `name` by `pattern`: its [`COMPONENT_PLACEHOLDER`] replaced.
pub fn component_label(pattern: &str, name: &str) -> String {
    pattern.replacen(COMPONENT_PLACEHOLDER, name, 1)
}

/// The section `body` with every heading of level 4 or deeper outside fenced blocks shifted up
/// two levels, stripped of leading and trailing whitespace, and ended by one LF.
fn shifted(body: &[&str]) -> String {
    let marks = headings_to(body, u8::MAX);
    let lines: Vec<&str> = body
        .iter()
        .enumerate()
        .map(|(index, line)| {
            if marks.iter().any(|(at, level)| *at == index && *level >= 4) {
                &line[2..]
            } else {
                line
            }
        })
        .collect();
    format!("{}\n", py_strip(&lines.join("\n")))
}

/// The start of a child's key line, up to its `after:`: ``Child of #P, key `k`,``.
pub fn key_prefix(parent: u64, key: &str) -> String {
    format!("Child of #{parent}, key `{key}`,")
}

/// The key of the child of `parent` that an issue `body` was filed for: the `k` of a first line
/// that opens with ``Child of #P, key `k`,``; `None` for any other body.
pub fn filed_key(parent: u64, body: &str) -> Option<&str> {
    let first = body.split('\n').next()?;
    let rest = first.strip_prefix(&format!("Child of #{parent}, key `"))?;
    let end = rest.find("`,")?;
    let key = &rest[..end];
    (!key.is_empty() && !key.contains('`')).then_some(key)
}

/// The ruling of `line` on a `kind`, with who decided and when, as a child's key line says it.
fn ruling_sentence(kind: PackageKind, line: &DecisionLine) -> String {
    format!(
        "**{} {}** by {} at {}",
        kind.label(),
        line.ruling.word(),
        span(&line.by),
        span(&line.at)
    )
}

/// The sentence a child's key line carries about the approval, read from the decision record
/// `record_body` at `record_url`; `None` when the body is no decision record.
///
/// The record's [`DecisionLine`] is read first, and a line that is unusable gives nothing. An
/// approval under [`JUDGED_POLICY`] gives its ruling sentence, composed from the line, with the
/// record's URL, whatever else the record names; a rejection under it, and any other policy, give
/// nothing. A person's decision, and a record posted before records carried the line, are read as
/// follows.
///
/// A record that names the approving comment gives `The maintainer approved the decomposition
/// (<url>).`: the comment its `<!-- mintswarm: answer ID -->` line answers, at `record_url` with
/// its fragment made `#issuecomment-ID`, or, in an earlier record format, the URL its
/// `> Approved on the tracker: <url>` line names. Any other record gives its ruling sentence with
/// ` (<record_url>).` after it: composed from the line or, in a record without one, the first line
/// after its marker lines that is not blank, less its closing full stop.
pub fn approval_sentence(record_body: &str, record_url: &str) -> Option<String> {
    let Marker::Decision { kind, answer, .. } = read(record_body)? else {
        return None;
    };
    let line = match decision_line(record_body) {
        Decided::Unusable => return None,
        Decided::Absent => None,
        Decided::Read(line) => Some(line),
    };
    if let Some(line) = &line
        && let Some(policy) = &line.policy
    {
        let judged = policy == JUDGED_POLICY && line.ruling == Ruling::Approved;
        return judged.then(|| {
            format!(
                "{} under the maintainer's standing {JUDGED_POLICY} policy ({record_url}).",
                ruling_sentence(kind, line)
            )
        });
    }
    let text = record_body.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').map(py_strip).collect();
    let comment = match answer {
        Some(id) => Some(format!(
            "{}#issuecomment-{id}",
            record_url.split('#').next().unwrap_or(record_url)
        )),
        None => lines.iter().find_map(|line| {
            let rest = line.strip_prefix(APPROVED_ON_THE_TRACKER)?;
            let url = rest.split_whitespace().next()?;
            Some(url.to_owned())
        }),
    };
    if let Some(url) = comment {
        return Some(format!("{MAINTAINER_APPROVED} ({url})."));
    }
    if let Some(line) = &line {
        return Some(format!("{} ({record_url}).", ruling_sentence(kind, line)));
    }
    let ruling = lines
        .iter()
        .find(|line| !line.is_empty() && !line.starts_with(MARKER_OPEN))?;
    let ruling = ruling.strip_suffix('.').unwrap_or(ruling);
    Some(format!("{ruling} ({record_url})."))
}
