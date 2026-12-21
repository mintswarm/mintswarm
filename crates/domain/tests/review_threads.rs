//! The readers of an inline finding over a whole comment as the session posts it. The skills
//! self-test checks that the fixture opens with the line `fmt-review.py` writes.

use mintswarm_domain::review_threads::{finding_of, round_of};

/// A posted inline finding F1 of round 2, whose claim names another finding and round.
const COMMENT: &str = include_str!("fixtures/inline-finding.md");

fn assert_reads_the_first_line(comment: &str) {
    assert_eq!(finding_of(comment).as_deref(), Some("F1"), "{comment}");
    assert_eq!(round_of(comment), Some(2), "{comment}");
}

#[test]
fn a_posted_inline_finding_names_its_finding_and_round_on_its_first_line() {
    let first = COMMENT
        .lines()
        .next()
        .expect("the fixture has a first line");
    assert_reads_the_first_line(first);
    assert!(COMMENT.contains("**F9 · nit** (round 8)"));
    assert_reads_the_first_line(COMMENT);
}

#[test]
fn a_finding_outside_the_diff_reads_the_same() {
    assert_reads_the_first_line(&format!("(line 12, outside the diff) {COMMENT}"));
}

#[test]
fn a_comment_with_its_claim_on_the_first_line_reads_the_same() {
    assert_reads_the_first_line(
        "🟠 **F1 · major** (round 2): The note repeats **F9 · nit** (round 8).\n\n*Evidence:* None.",
    );
}
