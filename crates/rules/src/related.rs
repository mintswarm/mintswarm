//! The relation stop rule: a `duplicate` or `contradicts` row of an artefact's related list stops
//! the item at its first approval unless a `must_decide` question names its item.
//!
//! The plan floor reports each finding as a `blocking-questions` reason, the decomposition floor
//! under its `related-questions` rule and `tool related check` bare; all three word it as
//! [`unquestioned`] does, and `.mintswarm/dogfood/plan-approval/floor.py`'s `related_reasons`
//! words it the same way.
//!
//! A question names an item when the item occurs in the question's text exactly as the row
//! writes it, with no ASCII letter, digit, `_`, `-`, `.` or `/` just before it and no ASCII
//! letter, digit or `_` just after it: `#12` is named by `about #12?` and `(#12)`, never by
//! `#123`, `#12x` or `owner/repo#12`. An empty item is never named.

use mintswarm_domain::{RelatedItem, Relation};

use crate::py::flat;

/// Whether `relation` stops the item at its first approval: `duplicate` and `contradicts`.
pub fn is_stop(relation: Relation) -> bool {
    matches!(relation, Relation::Duplicate | Relation::Contradicts)
}

/// Whether `c` may not come just before a named item.
fn joins_before(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/')
}

/// Whether `c` may not come just after a named item.
fn joins_after(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Whether `question` names `item`, as the module doc describes.
pub fn names_item(question: &str, item: &str) -> bool {
    if item.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(found) = question.get(from..).and_then(|rest| rest.find(item)) {
        let at = from + found;
        let end = at + item.len();
        let before = question[..at].chars().next_back();
        let after = question[end..].chars().next();
        if !before.is_some_and(joins_before) && !after.is_some_and(joins_after) {
            return true;
        }
        from = at + question[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// The findings of `rows` against the texts of the artefact's `must_decide` questions: one per
/// `duplicate` or `contradicts` row that no question names, in the list's order, worded
/// `<relation> <item>: no must_decide question names it` with the item on one line.
pub fn unquestioned(rows: &[RelatedItem], must_decide: &[&str]) -> Vec<String> {
    rows.iter()
        .filter(|row| is_stop(row.relation))
        .filter(|row| {
            !must_decide
                .iter()
                .any(|question| names_item(question, &row.item))
        })
        .map(|row| {
            format!(
                "{} {}: no must_decide question names it",
                row.relation.as_str(),
                flat(&row.item)
            )
        })
        .collect()
}
