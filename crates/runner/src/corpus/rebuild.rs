//! An item's text rebuilt from its stored chunks, design #848 §10: the corpus keeps no document
//! text, so the seed takes the issue's body and indexed comments back from the chunks the domain
//! model cut them into (`mintswarm_domain::corpus::chunk`).
//!
//! Every chunk starts with `#<number> <title>`. A chunk of the item document after the title
//! chunk then has its heading-path line when its section has one, a blank line and its text; a
//! comment chunk has a blank line and its text. The rebuild strips the `#<number> <title>` line,
//! and of an item chunk keeps the path line, followed by a blank line, so a mention in a heading
//! is still found. A chunk without the expected prefix, as when a sync in progress has changed
//! the title, is used whole. `msw-tracker` rebuilds one chunk's text for a snippet, and an item's
//! artefact documents for `view`, the same way (§11).

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::corpus::Part;
use mintswarm_domain::ids::IssueNumber;

use super::stored::StoredChunk;

/// An item's text, as rebuilt from its chunks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemTexts {
    /// The body: each item chunk after the title chunk, path line kept, joined by blank lines in
    /// ordinal order; empty when the item document is its title alone.
    pub body: String,
    /// The body's first paragraph: the first body chunk's text, without its path line, up to its
    /// first blank line.
    pub first_paragraph: String,
    /// The indexed comments by id, each its chunks' texts joined by blank lines in ordinal order.
    pub comments: Vec<(u64, String)>,
}

/// The text of item `number` titled `title` rebuilt from `chunks`, in the order
/// [`super::store::CorpusReader::item_chunks`] gives them. Artefact chunks are left out.
pub fn item_texts(number: &IssueNumber, title: &str, chunks: &[StoredChunk]) -> ItemTexts {
    let head = format!("#{} {title}", number.0);
    let mut body: Vec<String> = Vec::new();
    let mut first_paragraph: Option<String> = None;
    let mut comments: Vec<(u64, Vec<String>)> = Vec::new();
    for chunk in chunks {
        match chunk.part {
            Part::Item if chunk.ordinal == 0 => {}
            Part::Item => {
                let (path, text) = item_piece(&head, &chunk.text);
                if first_paragraph.is_none() {
                    let paragraph = text.split("\n\n").next().unwrap_or_default();
                    first_paragraph = Some(paragraph.to_owned());
                }
                let piece = match (path, text.is_empty()) {
                    (Some(path), true) => path.to_owned(),
                    (Some(path), false) => format!("{path}\n\n{text}"),
                    (None, _) => text.to_owned(),
                };
                if !piece.is_empty() {
                    body.push(piece);
                }
            }
            Part::Comment(id) => {
                let text = comment_piece(&head, &chunk.text);
                match comments.last_mut() {
                    Some((last, pieces)) if *last == id => pieces.push(text.to_owned()),
                    _ => comments.push((id, vec![text.to_owned()])),
                }
            }
            Part::Artefact(_) => {}
        }
    }
    ItemTexts {
        body: body.join("\n\n"),
        first_paragraph: first_paragraph.unwrap_or_default(),
        comments: comments
            .into_iter()
            .map(|(id, pieces)| (id, pieces.join("\n\n")))
            .collect(),
    }
}

/// One chunk's text without its `#<number> <title>` line and, for an item chunk, its path line:
/// empty for the title chunk, the whole chunk when it lacks the expected prefix.
pub(crate) fn chunk_text(number: &IssueNumber, title: &str, chunk: &StoredChunk) -> String {
    let head = format!("#{} {title}", number.0);
    match chunk.part {
        Part::Item if chunk.ordinal == 0 => String::new(),
        Part::Item => item_piece(&head, &chunk.text).1.to_owned(),
        Part::Comment(_) | Part::Artefact(_) => comment_piece(&head, &chunk.text).to_owned(),
    }
}

/// The artefact documents of item `number` titled `title` rebuilt from `chunks`, in the order
/// [`super::store::CorpusReader::item_chunks`] gives them: by kind, each its chunks' texts joined
/// by blank lines in ordinal order.
pub fn artefact_texts(
    number: &IssueNumber,
    title: &str,
    chunks: &[StoredChunk],
) -> Vec<(ArtefactKind, String)> {
    let head = format!("#{} {title}", number.0);
    let mut artefacts: Vec<(ArtefactKind, Vec<&str>)> = Vec::new();
    for chunk in chunks {
        let Part::Artefact(kind) = chunk.part else {
            continue;
        };
        let text = comment_piece(&head, &chunk.text);
        match artefacts.last_mut() {
            Some((last, pieces)) if *last == kind => pieces.push(text),
            _ => artefacts.push((kind, vec![text])),
        }
    }
    artefacts
        .into_iter()
        .map(|(kind, pieces)| (kind, pieces.join("\n\n")))
        .collect()
}

/// An item chunk's heading path, when it has one, and its text; the whole chunk as text when it
/// lacks the `head` line.
fn item_piece<'a>(head: &str, chunk: &'a str) -> (Option<&'a str>, &'a str) {
    let Some(rest) = chunk
        .strip_prefix(head)
        .and_then(|rest| rest.strip_prefix('\n'))
    else {
        return (None, chunk);
    };
    if let Some(text) = rest.strip_prefix('\n') {
        return (None, text);
    }
    match rest.split_once('\n') {
        Some((path, text)) => (Some(path), text.strip_prefix('\n').unwrap_or(text)),
        None => (Some(rest), ""),
    }
}

/// A comment chunk's text; the whole chunk when it lacks the `head` line and blank line.
fn comment_piece<'a>(head: &str, chunk: &'a str) -> &'a str {
    chunk
        .strip_prefix(head)
        .and_then(|rest| rest.strip_prefix("\n\n"))
        .unwrap_or(chunk)
}
