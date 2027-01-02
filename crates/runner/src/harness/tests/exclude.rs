//! The exclude lines of [`crate::harness::exclude`]: anchoring and escaping, and adding and
//! dropping lines while every other line is kept.

use crate::harness::exclude::{line_for, with_lines, without_lines};

const AGENT: &[u8] = b".claude/agents/msw-job-j--plan.md";

#[test]
fn a_line_is_anchored_under_the_prefix() {
    assert_eq!(
        line_for(b"", AGENT).unwrap(),
        b"/.claude/agents/msw-job-j--plan.md"
    );
    assert_eq!(
        line_for(b"sub/dir/", AGENT).unwrap(),
        b"/sub/dir/.claude/agents/msw-job-j--plan.md"
    );
}

#[test]
fn pattern_characters_and_trailing_spaces_are_escaped() {
    assert_eq!(
        line_for(b"a*b/c?d/[e]/f\\g/", b"h i").unwrap(),
        b"/a\\*b/c\\?d/\\[e]/f\\\\g/h i".to_vec()
    );
    assert_eq!(line_for(b"", b"a b  ").unwrap(), b"/a b\\ \\ ".to_vec());
    assert_eq!(line_for(b"#x/", b"!y").unwrap(), b"/#x/!y".to_vec());
}

#[test]
fn a_line_end_is_refused() {
    assert_eq!(line_for(b"a\nb/", AGENT), None);
    assert_eq!(line_for(b"", b"a\rb"), None);
}

fn lines(lines: &[&str]) -> Vec<Vec<u8>> {
    lines.iter().map(|line| line.as_bytes().to_vec()).collect()
}

#[test]
fn with_lines_adds_a_missing_line_once_and_keeps_the_rest() {
    let wanted = lines(&["/a", "/b", "/a"]);
    let once = with_lines(b"# mine\n*.log\n", &wanted);
    assert_eq!(once, b"# mine\n*.log\n/a\n/b\n");
    assert_eq!(with_lines(&once, &wanted), once);
    assert_eq!(with_lines(b"", &lines(&["/a"])), b"/a\n");
    assert_eq!(with_lines(b"/b\n", &lines(&["/a", "/b"])), b"/b\n/a\n");
}

#[test]
fn with_lines_ends_a_last_line_without_a_newline_first() {
    assert_eq!(
        with_lines(b"# mine\n*.log", &lines(&["/a"])),
        b"# mine\n*.log\n/a\n"
    );
    assert_eq!(with_lines(b"# mine\n/a", &lines(&["/a"])), b"# mine\n/a");
}

#[test]
fn without_lines_drops_only_exact_matches() {
    let text = b"# mine\n/a\n/a/b\n /a\n/a \n/b\n/a";
    assert_eq!(
        without_lines(text, &lines(&["/a"])),
        b"# mine\n/a/b\n /a\n/a \n/b\n"
    );
    assert_eq!(without_lines(text, &lines(&["/c"])), text);
    assert_eq!(without_lines(b"", &lines(&["/a"])), b"");
}
