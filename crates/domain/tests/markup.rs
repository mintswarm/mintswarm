//! The whole-text Markdown classifier: code spans by CommonMark rules within each paragraph or
//! table cell, fenced and indented code, HTML comments, and block groups left unsettled where
//! GitHub may pair backtick runs differently.

#![cfg(test)]

use mintswarm_domain::markup::{Class, MarkupLexer, classify};

/// The class of each character of `text`, one letter each: `t` text, `c` code, `m` comment and
/// `u` unsettled; line endings show as `t`.
fn marks(text: &str) -> String {
    let ranges = classify(text);
    let mut at = 0;
    for (range, _) in &ranges {
        assert_eq!(range.start, at, "the ranges of {text:?} are contiguous");
        at = range.end;
    }
    assert_eq!(at, text.len(), "the ranges of {text:?} cover it");
    text.char_indices()
        .map(|(i, _)| {
            let (_, class) = ranges
                .iter()
                .find(|(range, _)| range.contains(&i))
                .expect("every byte is classified");
            match class {
                Class::Text => 't',
                Class::Code => 'c',
                Class::Comment => 'm',
                Class::Unsettled => 'u',
            }
        })
        .collect()
}

/// Asserts the marks of the lines of `text`, given line by line, each without its `\n`.
fn assert_marks(lines: &[&str], expected: &[&str]) {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let want: String = expected.iter().map(|line| format!("{line}t")).collect();
    assert_eq!(marks(&text), want, "{text:?}");
}

#[test]
fn empty_text_has_no_ranges() {
    assert!(classify("").is_empty());
}

#[test]
fn code_spans() {
    assert_marks(&["a `b` c"], &["ttccctt"]);
    assert_marks(&["a ``b ` c`` d"], &["ttccccccccctt"]);
    assert_marks(&["a `b", "c` d"], &["ttcc", "cctt"]);
}

#[test]
fn unmatched_runs_unsettle_the_group() {
    assert_marks(&["a ` b x"], &["uuuuuuu"]);
    assert_marks(&["a ``b` c"], &["uuuuuuuu"]);
}

#[test]
fn block_limits_split_paragraphs() {
    // Each pair of runs would match in one paragraph, but the second line starts a new one.
    assert_marks(&["a ` x", "## T `"], &["uuuuu", "uuuuuu"]);
    assert_marks(&["a ` x", "---", "b `"], &["uuuuu", "uuu", "uuu"]);
    assert_marks(&["> a ` x", "b `"], &["uuuuuuu", "uuu"]);
    assert_marks(&["a ` x", "- [ ] y `"], &["uuuuu", "uuuuuuuuu"]);
    assert_marks(&["a ` x", "<span>y `"], &["uuuuu", "uuuuuuuuu"]);
    // A paragraph continuation keeps the span.
    assert_marks(&["a ` x", "y ` z"], &["ttccc", "ccctt"]);
}

#[test]
fn table_cells() {
    // Backticks in two cells of a leading-pipe row are two unmatched runs.
    assert_marks(
        &["| a | b |", "| - | - |", "| x ` y | z ` |"],
        &["uuuuuuuuu", "uuuuuuuuu", "uuuuuuuuuuuuuuu"],
    );
    // A code span within one cell.
    assert_marks(
        &["| a | b |", "| - | - |", "| `x` | y |"],
        &["ttttttttt", "ttttttttt", "ttccctttttt"],
    );
}

#[test]
fn tables_without_leading_pipes() {
    assert_marks(
        &["a | b", "--|--", "x ` owner/source#1 | y `"],
        &["uuuuu", "uuuuu", "uuuuuuuuuuuuuuuuuuuuuuuu"],
    );
    assert_marks(
        &["a | b", "--|--", "x `owner/source#1` | y"],
        &["ttttt", "ttttt", "ttcccccccccccccccctttt"],
    );
    // An escaped pipe does not split the cell, so the span holds.
    assert_marks(
        &["a | b", "--|--", "x `a \\| b` | y"],
        &["ttttt", "ttttt", "ttcccccccctttt"],
    );
}

#[test]
fn pipes_without_a_delimiter_row_unsettle_the_group() {
    assert_marks(&["a | `b` c"], &["uuuuuuuuu"]);
    assert_marks(&["| a | `b` |"], &["uuuuuuuuuuu"]);
}

#[test]
fn a_blank_line_bounds_the_group() {
    assert_marks(&["a ` x", "", "`b`"], &["uuuuu", "", "ccc"]);
}

#[test]
fn code_blocks() {
    assert_marks(&["```", "a `b", "```", "x"], &["ccc", "cccc", "ccc", "t"]);
    assert_marks(&["~~~ rust", "a", "~~~"], &["cccccccc", "c", "ccc"]);
    assert_marks(
        &["- a", "  ```", "  b", "  ```"],
        &["ttt", "ccccc", "ccc", "ccccc"],
    );
    assert_marks(&["> ```", "> b `", "> ```"], &["ttccc", "ttccc", "ttccc"]);
    assert_marks(&["a", "", "    b `x", "c"], &["t", "", "cccccccc", "t"]);
}

#[test]
fn comments() {
    assert_marks(&["a <!-- b --> c"], &["ttmmmmmmmmmmtt"]);
    assert_marks(
        &["```", "<!-- a", "```", "b"],
        &["ccc", "cccccc", "ccc", "t"],
    );
    // A fence opener ends an open inline comment and opens the fence.
    assert_marks(
        &["a <!-- b", "```", "c -->", "```"],
        &["ttmmmmmm", "ccc", "ccccc", "ccc"],
    );
    // A comment inside a code span is code, and a backtick inside a comment is not a span.
    assert_marks(&["`<!--` a"], &["cccccctt"]);
    assert_marks(&["<!-- ` --> a"], &["mmmmmmmmmmtt"]);
}

#[test]
fn crlf_endings_are_text() {
    let ranges = classify("`a`\r\nb\r\n");
    assert_eq!(ranges, vec![(0..3, Class::Code), (3..8, Class::Text)]);
}

#[test]
fn the_lexer_keeps_the_comment_rule_open_span() {
    let mut lexer = MarkupLexer::new(true);
    let mut out = Vec::new();
    lexer.line(&"a ` b".chars().collect::<Vec<_>>(), &mut out);
    lexer.line(&"<!-- c -->".chars().collect::<Vec<_>>(), &mut out);
    let code = Class::Code;
    let text = Class::Text;
    assert_eq!(&out[..5], [text, text, code, code, code]);
    assert!(out[5..].iter().all(|class| *class == code));
}
