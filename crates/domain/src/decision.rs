//! The body of a Decision issue (#764, "Decisions"), defined once here: [`DecisionBody`] renders
//! the template's sections and parses them back, so the decision tools can read a decision,
//! change one part of it and write it again. The issue's title is the decision's one-line
//! statement, and the body holds, in order:
//!
//! - `## Context`: why the decision was needed;
//! - `## Alternatives rejected`: what was turned down, and why;
//! - `## Depends on`: the decision or architecture section it rests on;
//! - `## Enforced by`: the gate that enforces it;
//! - `## Concerns`: the components or parts it concerns, one `` - `name` `` line each;
//! - `## Sources`: its sources, one `- URL` line each;
//! - `## Revoked`: why it was withdrawn, only once it is revoked.
//!
//! An optional section without text, and a list without entries, renders `None.`, which reads
//! back as no text. The body a filing writes ends in its key marker ([`crate::issue_key`]),
//! which [`split_key`] takes off before [`DecisionBody::parse`] reads the rest.
//!
//! [`decision_key`] derives a filing's idempotency key from its source, so filing twice from one
//! source files once.

use std::fmt;

use crate::corpus::document::DecisionState;
use crate::digest::sha256_hex;
use crate::issue_key::{self, IssueKey};

/// The heading of the context section.
pub const CONTEXT: &str = "Context";
/// The heading of the alternatives section.
pub const REJECTED: &str = "Alternatives rejected";
/// The heading of the dependency section.
pub const DEPENDS_ON: &str = "Depends on";
/// The heading of the enforcing-gate section.
pub const GATE: &str = "Enforced by";
/// The heading of the components section.
pub const CONCERNS: &str = "Concerns";
/// The heading of the sources section.
pub const SOURCES: &str = "Sources";
/// The heading of the revocation section.
pub const REVOKED: &str = "Revoked";

/// The headings every decision body holds, in order; [`REVOKED`] may follow them.
pub const HEADINGS: [&str; 6] = [CONTEXT, REJECTED, DEPENDS_ON, GATE, CONCERNS, SOURCES];

/// What an empty section renders.
const NONE: &str = "None.";

/// What opens a section heading line.
const HEADING: &str = "## ";

/// The key prefix of a decision filing.
const KEY_PREFIX: &str = "decision/";

/// The hex digits of the source's digest a key keeps.
const KEY_DIGITS: usize = 32;

/// A Decision issue's body, the template's sections in their typed form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecisionBody {
    /// Why the decision was needed.
    pub context: String,
    /// The alternatives rejected and why, `None` for none.
    pub rejected: Option<String>,
    /// The decision or architecture section it depends on, `None` for none.
    pub depends_on: Option<String>,
    /// The gate that enforces it, `None` for none.
    pub gate: Option<String>,
    /// The components or parts it concerns.
    pub components: Vec<String>,
    /// Its sources, as URLs.
    pub sources: Vec<String>,
    /// Why it was revoked, `None` while it is not.
    pub revoked: Option<String>,
}

/// Why a body does not read as a decision's template.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// A section the template needs is missing; the heading is named.
    Missing(String),
    /// A heading the template does not hold here: unknown, repeated or out of order.
    Unexpected(String),
    /// Text before the first heading.
    Preamble,
    /// A line of a list section that is no list entry; the section's heading is named.
    Entry(String),
}

impl fmt::Display for TemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TemplateError::Missing(heading) => write!(f, "the section `## {heading}` is missing"),
            TemplateError::Unexpected(heading) => {
                write!(f, "the heading `## {heading}` is not expected here")
            }
            TemplateError::Preamble => f.write_str("text stands before the first section"),
            TemplateError::Entry(heading) => {
                write!(f, "a line of `## {heading}` is not a list entry")
            }
        }
    }
}

impl std::error::Error for TemplateError {}

/// Why a text cannot go into a decision's body or title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextError {
    /// A line opens a section heading, `## `.
    Heading,
    /// A line is a key marker.
    KeyMarker,
    /// A one-line value (a statement, component or source) is empty or holds a line end.
    NotOneLine,
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TextError::Heading => f.write_str("a line opens a section heading `## `"),
            TextError::KeyMarker => f.write_str("a line is a key marker"),
            TextError::NotOneLine => f.write_str("the value is empty or holds a line end"),
        }
    }
}

impl std::error::Error for TextError {}

/// Checks a section's text: no line opens a heading or is a key marker.
pub fn check_text(text: &str) -> Result<(), TextError> {
    if issue_key::holds_key_marker(text) {
        return Err(TextError::KeyMarker);
    }
    if text
        .lines()
        .any(|line| line.trim_start().starts_with(HEADING) || line.trim() == "##")
    {
        return Err(TextError::Heading);
    }
    Ok(())
}

/// Checks a one-line value, a statement, component or source: not blank, with no line end, and
/// no key marker.
pub fn check_line(text: &str) -> Result<(), TextError> {
    if text.trim().is_empty() || text.contains(['\n', '\r']) {
        return Err(TextError::NotOneLine);
    }
    check_text(text)
}

impl DecisionBody {
    /// Checks every text of the body as [`check_text`] and [`check_line`] do.
    pub fn check(&self) -> Result<(), TextError> {
        check_text(&self.context)?;
        for text in [&self.rejected, &self.depends_on, &self.gate, &self.revoked]
            .into_iter()
            .flatten()
        {
            check_text(text)?;
        }
        for line in self.components.iter().chain(&self.sources) {
            check_line(line)?;
        }
        Ok(())
    }

    /// Adds `url` to the sources; `false` when it is already listed.
    pub fn add_source(&mut self, url: &str) -> bool {
        if self.sources.iter().any(|known| known == url) {
            return false;
        }
        self.sources.push(url.to_owned());
        true
    }

    /// The body's Markdown, its sections in the template's order, with no key marker.
    pub fn render(&self) -> String {
        let mut out = String::new();
        section(&mut out, CONTEXT, Some(&self.context));
        section(&mut out, REJECTED, self.rejected.as_deref());
        section(&mut out, DEPENDS_ON, self.depends_on.as_deref());
        section(&mut out, GATE, self.gate.as_deref());
        let concerns: Vec<String> = self
            .components
            .iter()
            .map(|name| format!("- `{name}`"))
            .collect();
        section(&mut out, CONCERNS, list(&concerns).as_deref());
        let sources: Vec<String> = self.sources.iter().map(|url| format!("- {url}")).collect();
        section(&mut out, SOURCES, list(&sources).as_deref());
        if let Some(reason) = &self.revoked {
            section(&mut out, REVOKED, Some(reason));
        }
        out
    }

    /// Reads a body that [`DecisionBody::render`] wrote, without its key marker line.
    pub fn parse(body: &str) -> Result<Self, TemplateError> {
        let sections = sections(body)?;
        let mut expected = HEADINGS.iter().chain([&REVOKED]);
        let mut texts: Vec<(&str, String)> = Vec::new();
        for (heading, text) in sections {
            match expected.find(|known| **known == heading) {
                Some(known) => {
                    // A heading the template skipped over is missing.
                    if let Some(skipped) = HEADINGS
                        .iter()
                        .take_while(|name| *name != known)
                        .find(|name| !texts.iter().any(|(seen, _)| seen == *name))
                    {
                        return Err(TemplateError::Missing((*skipped).to_owned()));
                    }
                    texts.push((known, text));
                }
                None => return Err(TemplateError::Unexpected(heading)),
            }
        }
        if let Some(missing) = HEADINGS
            .iter()
            .find(|name| !texts.iter().any(|(seen, _)| seen == *name))
        {
            return Err(TemplateError::Missing((*missing).to_owned()));
        }
        let mut body = DecisionBody::default();
        for (heading, text) in texts {
            match heading {
                CONTEXT => body.context = text,
                REJECTED => body.rejected = optional(text),
                DEPENDS_ON => body.depends_on = optional(text),
                GATE => body.gate = optional(text),
                CONCERNS => {
                    body.components = entries(&text, CONCERNS, |line| {
                        line.strip_prefix('`')?.strip_suffix('`')
                    })?;
                }
                SOURCES => body.sources = entries(&text, SOURCES, |line| Some(line))?,
                _ => body.revoked = Some(text),
            }
        }
        Ok(body)
    }
}

/// Appends one section: its heading, a blank line, its text or `None.`, and a blank line between
/// sections.
fn section(out: &mut String, heading: &str, text: Option<&str>) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(HEADING);
    out.push_str(heading);
    out.push_str("\n\n");
    let text = text.map(str::trim).filter(|text| !text.is_empty());
    out.push_str(text.unwrap_or(NONE));
    out.push('\n');
}

/// The lines as one text, `None` for none.
fn list(lines: &[String]) -> Option<String> {
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// A section's text, `None` for `None.` or nothing.
fn optional(text: String) -> Option<String> {
    (!text.is_empty() && text != NONE).then_some(text)
}

/// The entries of a list section: each non-empty line opens with `- `, and `entry` reads the
/// rest. `None.` is no entries.
fn entries(
    text: &str,
    heading: &str,
    entry: impl Fn(&str) -> Option<&str>,
) -> Result<Vec<String>, TemplateError> {
    if text.is_empty() || text == NONE {
        return Ok(Vec::new());
    }
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            line.strip_prefix("- ")
                .and_then(&entry)
                .filter(|value| !value.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| TemplateError::Entry(heading.to_owned()))
        })
        .collect()
}

/// The body's sections, each heading with its text trimmed of surrounding blank lines.
fn sections(body: &str) -> Result<Vec<(String, String)>, TemplateError> {
    let mut sections: Vec<(String, Vec<&str>)> = Vec::new();
    for line in body.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(heading) = line.strip_prefix(HEADING) {
            sections.push((heading.trim().to_owned(), Vec::new()));
        } else if let Some((_, lines)) = sections.last_mut() {
            lines.push(line);
        } else if !line.trim().is_empty() {
            return Err(TemplateError::Preamble);
        }
    }
    Ok(sections
        .into_iter()
        .map(|(heading, lines)| {
            (
                heading,
                lines.join("\n").trim_matches('\n').trim_end().to_owned(),
            )
        })
        .collect())
}

/// A body split into the text before its key marker and the key, when its last non-empty line
/// is a key marker.
pub fn split_key(body: &str) -> (&str, Option<IssueKey>) {
    let Some(key) = issue_key::key_of(body) else {
        return (body, None);
    };
    let marker = issue_key::marker(&key);
    let end = body.rfind(&marker).unwrap_or(body.len());
    (&body[..end], Some(key))
}

/// The idempotency key of a decision filed from `source`, and `part` when one source holds
/// several decisions: `decision/` and the first 32 hex digits of the SHA-256 of the source, with
/// a line end and the part after it when one is given.
pub fn decision_key(source: &str, part: Option<&str>) -> IssueKey {
    let mut text = source.to_owned();
    if let Some(part) = part {
        text.push('\n');
        text.push_str(part);
    }
    let digest = sha256_hex(text.as_bytes());
    let key = format!("{KEY_PREFIX}{}", &digest[..KEY_DIGITS]);
    IssueKey::parse(&key).expect("a decision key is ASCII hex under the key length")
}

/// A decision state by its name, `None` for a name that is no state.
pub fn state_named(name: &str) -> Option<DecisionState> {
    DecisionState::ALL
        .iter()
        .copied()
        .find(|state| state.as_str() == name)
}
