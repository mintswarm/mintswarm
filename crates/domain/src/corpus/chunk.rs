//! The chunks a corpus document is searched by, design #848 §6.3.
//!
//! An item document gives a title chunk, `#<number> <title>`, and then its body cut into
//! sections at ATX headings outside code and HTML comments, as [`markup::classify`] reads the
//! text. A comment document is one section. A section longer than [`CAP`] characters is packed
//! greedily by paragraphs, split only at blank lines outside code, so a fenced block, or a
//! paragraph, longer than the cap stays whole. Every chunk starts with `#<number> <title>`, then
//! the section's heading path joined with ` / ` when it has one, then a blank line.

use std::ops::Range;

use crate::markup::{self, Class};

use super::document::{Document, Part};

/// The most characters a chunk's text holds, its prefix not counted, unless one paragraph or
/// code block alone is longer.
pub const CAP: usize = 1600;

/// One line of a text, without its line ending, with what the chunker reads of it.
struct Line<'a> {
    text: &'a str,
    /// Whether the line is blank and outside code: a paragraph break.
    paragraph_break: bool,
    /// The level and text of the ATX heading the line is.
    heading: Option<(usize, String)>,
}

/// A run of lines under one heading path.
struct Section<'a> {
    path: Vec<String>,
    /// The section's heading level, 0 for the text before the first heading.
    level: usize,
    lines: Vec<Line<'a>>,
}

impl Document {
    /// The document's chunks, each prefixed with its item number, title and heading path.
    pub fn chunks(&self) -> Vec<String> {
        let title = format!("#{} {}", self.key.number.0, self.fields.title);
        let mut out = Vec::new();
        let sections = match self.key.part {
            Part::Item => {
                out.push(title.clone());
                let body = self
                    .text
                    .strip_prefix(self.fields.title.as_str())
                    .and_then(|rest| rest.strip_prefix("\n\n"))
                    .unwrap_or("");
                sections(&lines(body, true))
            }
            Part::Comment(_) | Part::Artefact(_) => vec![Section {
                path: Vec::new(),
                level: 0,
                lines: lines(&self.text, false),
            }],
        };
        for (index, section) in sections.iter().enumerate() {
            let blank = section.lines.iter().all(|line| line.text.trim().is_empty());
            let parent = sections
                .get(index + 1)
                .is_some_and(|next| next.level > section.level);
            if blank && (section.level == 0 || parent) {
                continue;
            }
            let mut head = title.clone();
            head.push('\n');
            if !section.path.is_empty() {
                head.push_str(&section.path.join(" / "));
                head.push('\n');
            }
            head.push('\n');
            for text in pack(&section.lines) {
                out.push(format!("{head}{text}"));
            }
        }
        out
    }
}

/// The lines of `text`, each with its break and, when `headings` is set, its heading read
/// against [`markup::classify`].
///
/// An empty line is given one space before classifying, so that a blank line inside a fence
/// reads as code and one outside reads as text. A line outside code that opens an HTML comment,
/// `<!--` after at most three spaces, starts an HTML block that runs to the line holding `-->`;
/// its lines are neither headings nor breaks, as GitHub renders them.
fn lines(text: &str, headings: bool) -> Vec<Line<'_>> {
    let raw: Vec<&str> = text
        .split_inclusive('\n')
        .map(|line| line.trim_end_matches('\n').trim_end_matches('\r'))
        .collect();
    let mut padded = String::with_capacity(text.len() + raw.len());
    let mut starts = Vec::with_capacity(raw.len());
    for line in &raw {
        starts.push(padded.len());
        padded.push_str(if line.is_empty() { " " } else { line });
        padded.push('\n');
    }
    let classes = markup::classify(&padded);
    let mut comment = false;
    raw.iter()
        .zip(starts)
        .map(|(text, start)| {
            let blank = text.trim().is_empty();
            let rest = text.trim_start_matches(' ');
            let indent = text.len() - rest.len();
            let class = class_at(&classes, start + if blank { 0 } else { indent });
            let prose = matches!(class, Some(Class::Text | Class::Unsettled));
            if comment {
                comment = !text.contains("-->");
                return Line {
                    text,
                    paragraph_break: false,
                    heading: None,
                };
            }
            if class != Some(Class::Code) && indent <= 3 && rest.starts_with("<!--") {
                comment = !rest["<!--".len()..].contains("-->");
            }
            Line {
                text,
                paragraph_break: blank && prose,
                heading: if headings && prose {
                    heading(text)
                } else {
                    None
                },
            }
        })
        .collect()
}

/// The class of the byte at `offset`.
fn class_at(classes: &[(Range<usize>, Class)], offset: usize) -> Option<Class> {
    let index = classes.partition_point(|(range, _)| range.end <= offset);
    classes
        .get(index)
        .filter(|(range, _)| range.contains(&offset))
        .map(|(_, class)| *class)
}

/// The level and text of the ATX heading `line` is: at most three spaces, one to six `#`, then
/// a space, a tab or the line's end; its closing `#` run is dropped.
fn heading(line: &str) -> Option<(usize, String)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let level = rest.len() - rest.trim_start_matches('#').len();
    if !(1..=6).contains(&level) {
        return None;
    }
    let after = &rest[level..];
    if !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    let mut text = after.trim();
    let closed = text.trim_end_matches('#');
    if closed.is_empty() || closed.ends_with([' ', '\t']) {
        text = closed.trim_end();
    }
    Some((level, text.to_owned()))
}

/// The sections of `lines`: the text before the first heading, then one per heading, each with
/// the headings that enclose it and its own.
fn sections<'a>(lines: &[Line<'a>]) -> Vec<Section<'a>> {
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut out = vec![Section {
        path: Vec::new(),
        level: 0,
        lines: Vec::new(),
    }];
    for line in lines {
        if let Some((level, text)) = &line.heading {
            while stack.last().is_some_and(|(top, _)| top >= level) {
                stack.pop();
            }
            stack.push((*level, text.clone()));
            out.push(Section {
                path: stack.iter().map(|(_, text)| text.clone()).collect(),
                level: *level,
                lines: Vec::new(),
            });
        } else if let Some(section) = out.last_mut() {
            section.lines.push(Line {
                text: line.text,
                paragraph_break: line.paragraph_break,
                heading: None,
            });
        }
    }
    out
}

/// The paragraphs of `lines`, joined with blank lines and packed greedily into texts of at most
/// [`CAP`] characters; a paragraph longer than the cap is a text of its own.
fn pack(lines: &[Line<'_>]) -> Vec<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in lines {
        if line.paragraph_break {
            if !current.is_empty() {
                paragraphs.push(current.join("\n"));
                current.clear();
            }
        } else {
            current.push(line.text);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current.join("\n"));
    }
    let mut out: Vec<(String, usize)> = Vec::new();
    for paragraph in paragraphs {
        let length = paragraph.chars().count();
        match out.last_mut() {
            Some((text, used)) if *used + 2 + length <= CAP => {
                text.push_str("\n\n");
                text.push_str(&paragraph);
                *used += 2 + length;
            }
            _ => out.push((paragraph, length)),
        }
    }
    if out.is_empty() {
        out.push((String::new(), 0));
    }
    out.into_iter().map(|(text, _)| text).collect()
}
