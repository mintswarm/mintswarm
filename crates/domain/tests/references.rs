//! The reference finder, design #848 §10: every reference form to any GitHub repository, bare
//! numbers on the home repository, and nothing in code or HTML comments.

#![cfg(test)]

use mintswarm_domain::markup::Class;
use mintswarm_domain::source_ref::{Item, RepoLocator, references};

fn repo(text: &str) -> RepoLocator {
    RepoLocator::parse(text).unwrap()
}

fn home() -> RepoLocator {
    repo("acme/tracker")
}

/// The references in `text` as (matched text, repository, number).
fn found(text: &str) -> Vec<(String, String, u64)> {
    references(text, &home())
        .into_iter()
        .map(|r| {
            (
                text[r.range].to_owned(),
                r.item.repository.to_string(),
                r.item.number,
            )
        })
        .collect()
}

fn one(matched: &str, repository: &str, number: u64) -> Vec<(String, String, u64)> {
    vec![(matched.to_owned(), repository.to_owned(), number)]
}

#[test]
fn bare_hash_number_is_on_the_home_repository() {
    assert_eq!(found("see #12 here"), one("#12", "acme/tracker", 12));
}

#[test]
fn gh_number_is_on_the_home_repository_in_any_case() {
    assert_eq!(found("see GH-7."), one("GH-7", "acme/tracker", 7));
    assert_eq!(found("see gh-7."), one("gh-7", "acme/tracker", 7));
}

#[test]
fn qualified_reference_names_any_repository() {
    assert_eq!(
        found("after other/lib#34, done"),
        one("other/lib#34", "other/lib", 34)
    );
}

#[test]
fn bare_issue_and_pull_urls() {
    assert_eq!(
        found("https://github.com/other/lib/issues/5 and"),
        one("https://github.com/other/lib/issues/5", "other/lib", 5)
    );
    assert_eq!(
        found("at https://www.github.com/Other/Lib/pull/6"),
        one("https://www.github.com/Other/Lib/pull/6", "Other/Lib", 6)
    );
    assert_eq!(
        found("HTTPS://GITHUB.COM/other/lib/Issues/8"),
        one("HTTPS://GITHUB.COM/other/lib/Issues/8", "other/lib", 8)
    );
}

#[test]
fn autolinked_url() {
    assert_eq!(
        found("see <https://github.com/acme/tracker/issues/9>."),
        one(
            "<https://github.com/acme/tracker/issues/9>",
            "acme/tracker",
            9
        )
    );
}

#[test]
fn link_destination_then_its_text() {
    let text = "the [parent #3](https://github.com/acme/tracker/pull/4) here";
    assert_eq!(
        found(text),
        vec![
            (
                "[parent #3](https://github.com/acme/tracker/pull/4)".to_owned(),
                "acme/tracker".to_owned(),
                4
            ),
            ("#3".to_owned(), "acme/tracker".to_owned(), 3),
        ]
    );
}

#[test]
fn references_come_in_text_order() {
    let numbers: Vec<u64> = found("#3, other/lib#1 and GH-2 then https://github.com/a/b/issues/9")
        .into_iter()
        .map(|(_, _, n)| n)
        .collect();
    assert_eq!(numbers, vec![3, 1, 2, 9]);
}

#[test]
fn item_is_reported_whole() {
    let refs = references("other/lib#34", &home());
    assert_eq!(refs.len(), 1);
    assert_eq!(
        refs[0].item,
        Item {
            repository: repo("other/lib"),
            number: 34
        }
    );
    assert_eq!(refs[0].class, Class::Text);
}

#[test]
fn non_github_url_yields_nothing() {
    assert!(found("https://example.com/#12").is_empty());
    assert!(found("https://example.com/issues/12").is_empty());
}

#[test]
fn github_url_that_is_no_issue_or_pull_yields_nothing() {
    assert!(found("https://github.com/acme/tracker/blob/main/x.rs#12").is_empty());
    assert!(found("https://github.com/acme/tracker/issues").is_empty());
}

#[test]
fn numbers_inside_words_yield_nothing() {
    assert!(found("abc#12 xgh-3 a/b#c").is_empty());
}

#[test]
fn inline_code_yields_nothing() {
    assert!(found("use `#12` and `other/lib#3` and `https://github.com/a/b/issues/1`").is_empty());
}

#[test]
fn fenced_block_yields_nothing() {
    let text = "before\n\n```\n#12 other/lib#3\nhttps://github.com/a/b/pull/1\n```\n\nafter #4\n";
    assert_eq!(found(text), one("#4", "acme/tracker", 4));
}

#[test]
fn indented_code_block_yields_nothing() {
    let text = "para\n\n    #12 other/lib#3\n\nafter GH-5\n";
    assert_eq!(found(text), one("GH-5", "acme/tracker", 5));
}

#[test]
fn html_comment_yields_nothing() {
    let text = "<!-- #12 other/lib#3 -->\n\nthen #6\n";
    assert_eq!(found(text), one("#6", "acme/tracker", 6));
}

#[test]
fn unsettled_text_still_yields() {
    // An unclosed backtick run leaves how GitHub pairs it unsettled.
    let text = "a `` b #12";
    let refs = references(text, &home());
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].item.number, 12);
    assert_eq!(refs[0].class, Class::Unsettled);
}

#[test]
fn escaped_and_encoded_forms_are_read_as_rendered() {
    assert_eq!(found("see &#35;12 now"), one("&#35;12", "acme/tracker", 12));
    assert_eq!(
        found("see other/lib\\#7 now"),
        one("other/lib\\#7", "other/lib", 7)
    );
}

#[test]
fn empty_text_yields_nothing() {
    assert!(found("").is_empty());
}
