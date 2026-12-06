//! The output of `msw-tracker`, design #848 §11.
//!
//! **Search** prints a Markdown table `| Rank | Tracker | Number | Type | State | Score | Title |
//! Snippet |`, one row per item in rank order, or one line saying nothing matched. The type cell
//! follows the seed's conventions (the type or `none`, then `, ungroomed` for an Idea and
//! `, source` on a source tracker), the score has 4 decimals, and titles and snippets are escaped
//! for a table cell. A snippet is at most [`SNIPPET`] characters as printed.
//!
//! **View** prints the item's header lines, `# <title>` and its indexed body, then each indexed
//! comment under `## Comment <id> by <login> at <time>` and each artefact under
//! `## Artefact <kind>`. Output over [`VIEW_CAP`] bytes is cut at a line boundary and ends with a
//! note naming the bytes kept, the total and the section the cut falls in, the note included in
//! the cap.

use mintswarm_domain::corpus::{ItemType, Marks};

/// The most characters a snippet cell holds.
pub const SNIPPET: usize = 200;

/// The most bytes `view` prints, its cut note included.
pub const VIEW_CAP: usize = 40 * 1024;

/// One row of a search.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchRow {
    /// The row's rank, from 1.
    pub rank: usize,
    /// The item's tracker.
    pub tracker: String,
    /// The item's number.
    pub number: u64,
    /// The type cell, [`type_cell`].
    pub type_cell: String,
    /// The item's state.
    pub state: String,
    /// The fused score.
    pub score: f64,
    /// The item's title, unescaped.
    pub title: String,
    /// The snippet's source text, before [`snippet`].
    pub snippet: String,
}

/// The type cell of an item of `item_type` with `marks`: the type name or `none`, a Decision's
/// state in brackets when known, then each other mark after a comma.
pub fn type_cell(item_type: Option<ItemType>, marks: &Marks) -> String {
    let mut cell = item_type.map_or_else(|| "none".to_owned(), |item_type| item_type.to_string());
    if let Some(Some(state)) = marks.decision {
        cell.push_str(&format!(" ({state})"));
    }
    if marks.ungroomed {
        cell.push_str(", ungroomed");
    }
    if marks.source {
        cell.push_str(", source");
    }
    cell
}

/// One character as a table cell holds it: a backslash doubled, `|` escaped, a line break as a
/// space.
fn escape_char(c: char, out: &mut String) {
    match c {
        '\\' => out.push_str("\\\\"),
        '|' => out.push_str("\\|"),
        '\r' | '\n' => out.push(' '),
        c => out.push(c),
    }
}

/// `text` as one Markdown table cell: each backslash doubled, each `|` escaped, and each CRLF,
/// CR or LF folded into one space.
pub fn escape_cell(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            chars.next_if_eq(&'\n');
        }
        escape_char(c, &mut out);
    }
    out
}

/// `text` as a snippet cell: whitespace runs collapsed into one space, escaped for a table cell,
/// and at most [`SNIPPET`] characters, the last of them `…` when the text is longer. An escape is
/// never split.
pub fn snippet(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let units: Vec<String> = collapsed
        .chars()
        .map(|c| {
            let mut unit = String::new();
            escape_char(c, &mut unit);
            unit
        })
        .collect();
    let total: usize = units.iter().map(|unit| unit.chars().count()).sum();
    if total <= SNIPPET {
        return units.concat();
    }
    let mut out = String::new();
    let mut length = 0;
    for unit in units {
        let size = unit.chars().count();
        if length + size > SNIPPET - 1 {
            break;
        }
        out.push_str(&unit);
        length += size;
    }
    out.push('…');
    out
}

/// The search table, or the line saying nothing matched.
pub fn search(rows: &[SearchRow]) -> String {
    if rows.is_empty() {
        return "No items match.\n".to_owned();
    }
    let mut out = String::from(
        "| Rank | Tracker | Number | Type | State | Score | Title | Snippet |\n\
         | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for row in rows {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {:.4} | {} | {} |\n",
            row.rank,
            row.tracker,
            row.number,
            row.type_cell,
            row.state,
            row.score,
            escape_cell(&row.title),
            snippet(&row.snippet),
        ));
    }
    out
}

/// What `view` prints of one item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewItem {
    /// The tracker's key.
    pub tracker: String,
    /// The tracker's role.
    pub role: String,
    /// The item's number.
    pub number: u64,
    /// The type cell, [`type_cell`].
    pub type_cell: String,
    /// The item's state.
    pub state: String,
    /// Whether the item's author is trusted.
    pub author_trusted: bool,
    /// The milestone's title.
    pub milestone: Option<String>,
    /// The parent, as `key#N`.
    pub parent: Option<String>,
    /// The items it is blocked by, each as `key#N`.
    pub blocked_by: Vec<String>,
    /// The labels.
    pub labels: Vec<String>,
    /// The web URL.
    pub url: String,
    /// The title.
    pub title: String,
    /// The indexed body; empty when only the title is indexed.
    pub body: String,
    /// The indexed comments in order: id, author, time and text.
    pub comments: Vec<ViewComment>,
    /// The artefacts the corpus holds: kind and text.
    pub artefacts: Vec<(String, String)>,
}

/// One indexed comment of a viewed item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewComment {
    /// The comment's id.
    pub id: u64,
    /// The author's login, `None` when not stored.
    pub author: Option<String>,
    /// When it was created, `None` when not stored.
    pub created_at: Option<String>,
    /// Its indexed text.
    pub text: String,
}

/// `text` on one line: each line break as a space.
fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// `items` joined by `, `, or `none`.
fn list(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// The view of `item`, cut to [`VIEW_CAP`] bytes.
pub fn view(item: &ViewItem) -> String {
    let mut out = String::new();
    let mut sections: Vec<(usize, String)> = vec![(0, "the header".to_owned())];
    let none = || "none".to_owned();
    let labels: Vec<String> = item.labels.iter().map(|label| one_line(label)).collect();
    out.push_str(&format!("Tracker: {} ({})\n", item.tracker, item.role));
    out.push_str(&format!("Number: {}\n", item.number));
    out.push_str(&format!("Type: {}\n", item.type_cell));
    out.push_str(&format!("State: {}\n", item.state));
    out.push_str(&format!(
        "Author: {}\n",
        if item.author_trusted {
            "trusted"
        } else {
            "not trusted"
        }
    ));
    out.push_str(&format!(
        "Milestone: {}\n",
        item.milestone.as_deref().map_or_else(none, one_line)
    ));
    out.push_str(&format!(
        "Parent: {}\n",
        item.parent.clone().unwrap_or_else(none)
    ));
    out.push_str(&format!("Blocked by: {}\n", list(&item.blocked_by)));
    out.push_str(&format!("Labels: {}\n", list(&labels)));
    out.push_str(&format!("URL: {}\n", one_line(&item.url)));
    sections.push((out.len(), "the title and body".to_owned()));
    out.push_str(&format!("\n# {}\n", one_line(&item.title)));
    if !item.body.is_empty() {
        out.push_str(&format!("\n{}\n", item.body));
    }
    for comment in &item.comments {
        sections.push((out.len(), format!("comment {}", comment.id)));
        out.push_str(&format!(
            "\n## Comment {} by {} at {}\n\n{}\n",
            comment.id,
            comment
                .author
                .as_deref()
                .map_or_else(|| "unknown".to_owned(), one_line),
            comment
                .created_at
                .as_deref()
                .map_or_else(|| "unknown".to_owned(), one_line),
            comment.text
        ));
    }
    for (kind, text) in &item.artefacts {
        sections.push((out.len(), format!("artefact {kind}")));
        out.push_str(&format!("\n## Artefact {kind}\n\n{text}\n"));
    }
    cut(out, &sections)
}

/// The note that ends a cut view.
fn note(kept: usize, total: usize, section: &str) -> String {
    format!(
        "[msw-tracker cut this view at {VIEW_CAP} bytes: {kept} of {total} bytes shown; the cut \
         falls in {section}, and the rest is left out.]\n"
    )
}

/// `out` when it is at most [`VIEW_CAP`] bytes; otherwise its longest prefix ending at a line
/// boundary that leaves room for the note, then the note. `sections` are the byte offsets where
/// each named section starts, ascending; the note names the one holding the first byte left out.
/// A first line too long to keep any of it is cut at a character boundary and ended with a line
/// break.
pub fn cut(out: String, sections: &[(usize, String)]) -> String {
    let total = out.len();
    if total <= VIEW_CAP {
        return out;
    }
    let section_at = |offset: usize| {
        sections
            .iter()
            .rev()
            .find(|(start, _)| *start <= offset)
            .map_or("the header", |(_, name)| name.as_str())
    };
    let mut reserve = note(total, total, section_at(0)).len() + 1;
    for _ in 0..8 {
        let budget = VIEW_CAP.saturating_sub(reserve);
        let mut kept = out.as_bytes()[..budget.min(total)]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |index| index + 1);
        let mut text = out[..kept].to_owned();
        if kept == 0 {
            kept = (0..=budget)
                .rev()
                .find(|&i| out.is_char_boundary(i))
                .unwrap_or(0);
            text = out[..kept].to_owned();
            text.push('\n');
        }
        let ending = note(kept, total, section_at(kept));
        if text.len() + ending.len() <= VIEW_CAP {
            text.push_str(&ending);
            return text;
        }
        reserve = ending.len() + 1;
    }
    // unreachable for any section name shorter than the cap: keep the note alone
    note(0, total, section_at(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snippet_is_collapsed_escaped_and_cut() {
        assert_eq!(snippet("a  b\n\nc | d"), "a b c \\| d");
        let long = "word ".repeat(100);
        let cell = snippet(&long);
        assert_eq!(cell.chars().count(), SNIPPET);
        assert!(cell.ends_with('…'));
        let pipes = "|".repeat(150);
        let cell = snippet(&pipes);
        assert!(cell.chars().count() <= SNIPPET);
        assert!(cell.trim_end_matches('…').ends_with("\\|"));
        let exact = "x".repeat(SNIPPET);
        assert_eq!(snippet(&exact), exact);
    }

    #[test]
    fn the_type_cell_shows_the_marks() {
        let marks = Marks {
            ungroomed: true,
            decision: None,
            source: true,
        };
        assert_eq!(
            type_cell(Some(ItemType::Idea), &marks),
            "idea, ungroomed, source"
        );
        assert_eq!(type_cell(None, &Marks::default()), "none");
    }

    #[test]
    fn a_long_view_is_cut_at_a_line_with_a_note() {
        let item = ViewItem {
            title: "Big".to_owned(),
            body: "line of text\n".repeat(5000),
            comments: vec![ViewComment {
                id: 7,
                text: "after".to_owned(),
                ..ViewComment::default()
            }],
            ..ViewItem::default()
        };
        let out = view(&item);
        assert!(out.len() <= VIEW_CAP, "{}", out.len());
        let (kept, last) = out.trim_end().rsplit_once('\n').unwrap();
        assert!(last.contains("the title and body"), "{last}");
        assert!(last.contains(&format!("{} of", kept.len() + 1)), "{last}");
        assert!(kept.ends_with("line of text"));
    }

    #[test]
    fn a_line_longer_than_the_cap_is_cut_at_a_character() {
        let text = format!("é{}", "é".repeat(VIEW_CAP));
        let out = cut(text, &[(0, "the header".to_owned())]);
        assert!(out.len() <= VIEW_CAP);
        assert!(out.ends_with("left out.]\n"));
    }
}
