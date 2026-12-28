//! The text form of a reply (#339 Decision 8), read into the same [`Reply`] as the structured
//! form, so that one check of the plane serves both.
//!
//! - A head line `s<n>/<id>:` answers a question: the words after the colon are option labels,
//!   separated by `;`, and the lines up to the next head line are its text. An `open` question's
//!   head line stays empty, and its answer is the text below it.
//! - A head line `s<n>: investigate` ends a set as `investigate`, with the lines below it as its
//!   text.
//! - The text before the first head line is the message.
//!
//! A head line is a line whose first word, up to a colon, starts with `s` and a digit. The reader
//! resolves no label and reads no question: it gives the reply, or every fault with its line,
//! and applies nothing. Labels cannot hold `;` or a line break (`LabelForm`), so the split is
//! safe.

use std::collections::BTreeSet;
use std::fmt;

use mintswarm_domain::interaction::reply::{Reference, Reply, ReplyEntry};

/// The word that ends a set as `investigate`.
pub const INVESTIGATE: &str = "investigate";

/// What is wrong with a line of a reply's text form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextFaultKind {
    /// The head line's reference is no short reference.
    MalformedReference,
    /// The reference has a head line already.
    RepeatedHead,
    /// A set's head line says something other than `investigate`.
    SetHeadNotInvestigate,
    /// A label between two `;` is empty.
    EmptyLabel,
}

impl TextFaultKind {
    /// The fault's stable name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MalformedReference => "MALFORMED_REFERENCE",
            Self::RepeatedHead => "REPEATED_HEAD",
            Self::SetHeadNotInvestigate => "SET_HEAD_NOT_INVESTIGATE",
            Self::EmptyLabel => "EMPTY_LABEL",
        }
    }
}

/// A fault of the text form, at its line, counted from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextFault {
    /// The line, from 1.
    pub line: usize,
    /// What is wrong.
    pub kind: TextFaultKind,
}

impl fmt::Display for TextFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.kind.name())
    }
}

/// The head of an entry being read: its reference, labels and the lines below it.
struct Head {
    reference: Reference,
    labels: Vec<String>,
    lines: Vec<String>,
}

/// Reads `text`, a reply's text form, into its [`Reply`], or gives every fault with its line.
pub fn read(text: &str) -> Result<Reply, Vec<TextFault>> {
    let mut faults = Vec::new();
    let mut message: Vec<String> = Vec::new();
    let mut heads: Vec<Head> = Vec::new();
    let mut seen = BTreeSet::new();
    // Lines below a faulty head line belong to no entry.
    let mut lost = false;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let Some((word, rest)) = head_line(line) else {
            match heads.last_mut() {
                Some(head) if !lost => head.lines.push(line.to_owned()),
                Some(_) => {}
                None => message.push(line.to_owned()),
            }
            continue;
        };
        lost = true;
        let fault = |kind| TextFault { line: number, kind };
        let Ok(reference) = Reference::parse(word) else {
            faults.push(fault(TextFaultKind::MalformedReference));
            continue;
        };
        if !seen.insert(reference.clone()) {
            faults.push(fault(TextFaultKind::RepeatedHead));
            continue;
        }
        let labels = match &reference {
            Reference::Set(_) => {
                if rest.trim() != INVESTIGATE {
                    faults.push(fault(TextFaultKind::SetHeadNotInvestigate));
                    continue;
                }
                Vec::new()
            }
            Reference::Question(..) if rest.trim().is_empty() => Vec::new(),
            Reference::Question(..) => {
                let labels: Vec<String> = rest
                    .split(';')
                    .map(|label| label.trim().to_owned())
                    .collect();
                if labels.iter().any(String::is_empty) {
                    faults.push(fault(TextFaultKind::EmptyLabel));
                    continue;
                }
                labels
            }
        };
        lost = false;
        heads.push(Head {
            reference,
            labels,
            lines: Vec::new(),
        });
    }
    if !faults.is_empty() {
        return Err(faults);
    }
    let entries = heads
        .into_iter()
        .map(|head| {
            let text = block(&head.lines);
            match head.reference {
                Reference::Set(set) => ReplyEntry::Investigate { set, text },
                Reference::Question(set, question) => ReplyEntry::Answer {
                    set,
                    question,
                    labels: head.labels,
                    text,
                },
            }
        })
        .collect();
    Ok(Reply {
        entries,
        message: block(&message),
        run: None,
    })
}

/// The reference word and what follows its colon, when `line` is a head line.
fn head_line(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start();
    let (word, rest) = trimmed.split_once(':')?;
    let mut chars = word.chars();
    let head = chars.next() == Some('s')
        && chars.next().is_some_and(|c| c.is_ascii_digit())
        && !word.contains(char::is_whitespace);
    head.then_some((word, rest))
}

/// `lines` without the blank lines around them, joined by line feeds; `None` when nothing is
/// left.
fn block(lines: &[String]) -> Option<String> {
    let first = lines.iter().position(|line| !line.trim().is_empty())?;
    let last = lines.iter().rposition(|line| !line.trim().is_empty())?;
    Some(lines[first..=last].join("\n"))
}
