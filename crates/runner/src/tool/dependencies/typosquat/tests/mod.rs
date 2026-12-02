//! The typosquat rule on small lists of its own; `crate::popular_names` tests it on the embedded
//! list.

use super::{Ecosystem, NameList, NamesError, PopularNames, SHORT, distance};

/// The rule over `popular` and `exempt` for `ecosystem`.
fn list(ecosystem: Ecosystem, popular: &[&str], exempt: &[&str]) -> NameList {
    NameList::new(ecosystem, popular, exempt)
}

/// What the rule says of `name` against `popular` alone.
fn crate_of(name: &str, popular: &[&str]) -> Option<String> {
    list(Ecosystem::Crates, popular, &[]).typosquat_of(name)
}

fn some(name: &str) -> Option<String> {
    Some(name.to_owned())
}

#[test]
fn allows_two_edits_for_long_names() {
    assert_eq!(
        crate_of("serde-jsonn2", &["serde-json"]),
        some("serde-json")
    );
}

#[test]
fn two_edits_are_too_many_for_short_names() {
    assert_eq!(crate_of("tokxyo", &["tokio"]), None);
}

#[test]
fn a_short_name_is_not_close_by_one_substitution_deletion_or_insertion() {
    assert_eq!(crate_of("tide", &["time"]), None);
    assert_eq!(crate_of("poem", &["pem"]), None);
    assert_eq!(list(Ecosystem::Npm, &["ms"], &[]).typosquat_of("msw"), None);
}

#[test]
fn a_short_name_is_close_by_a_transposition() {
    assert_eq!(crate_of("tmie", &["time"]), some("time"));
}

#[test]
fn a_name_of_five_is_close_by_one_edit() {
    assert_eq!("serdr".chars().count(), SHORT);
    assert_eq!(crate_of("serdr", &["serde"]), some("serde"));
}

#[test]
fn exempt_names_are_never_flagged() {
    assert_eq!(
        list(Ecosystem::Crates, &["tokio"], &["tokoi"]).typosquat_of("tokoi"),
        None
    );
}

#[test]
fn exempt_names_are_never_imitated() {
    assert_eq!(
        list(Ecosystem::Crates, &[], &["tokio"]).typosquat_of("tokoi"),
        None
    );
}

#[test]
fn a_scope_an_exempt_name_uses_is_not_flagged() {
    let names = list(Ecosystem::Npm, &["@types/node"], &["@tipes/util"]);
    assert_eq!(names.typosquat_of("@tipes/other"), None);
}

#[test]
fn a_transposition_is_one_edit() {
    let a: Vec<char> = "tokio".chars().collect();
    let b: Vec<char> = "tokoi".chars().collect();
    assert_eq!(distance(&a, &b, 2), 1);
}

#[test]
fn npm_keeps_underscore_and_hyphen_apart() {
    let names = list(Ecosystem::Npm, &["string_decoder"], &[]);
    assert_eq!(names.typosquat_of("string-decoder"), some("string_decoder"));
}

#[test]
fn crates_io_folds_delimiters() {
    assert_eq!(crate_of("serdejson", &["serde_json"]), some("serde_json"));
}

#[test]
fn returns_the_normalised_scope() {
    let names = list(Ecosystem::Npm, &["@Types/node"], &[]);
    assert_eq!(names.typosquat_of("@Tipes/x"), some("@types/*"));
}

#[test]
fn compares_a_short_scope_by_distance() {
    let names = list(Ecosystem::Npm, &["@ac/yyyy"], &[]);
    assert_eq!(names.typosquat_of("@ab/x"), some("@ac/*"));
}

#[test]
fn a_tie_goes_to_the_first_key_in_sorted_order() {
    assert_eq!(crate_of("abcdx", &["abcdz", "abcdy"]), some("abcdy"));
}

#[test]
fn compares_non_ascii_names_by_character() {
    assert_eq!(crate_of("tökio", &["tokio"]), some("tokio"));
}

#[test]
fn parse_rejects_a_missing_list() {
    let text = r#"{"popular": {"crates.io": ["tokio"], "npm": ["lodash"]},
                   "exempt": {"crates.io": []}}"#;
    assert!(matches!(
        PopularNames::parse(text),
        Err(NamesError::NoList {
            kind: "exempt",
            ecosystem: "npm"
        })
    ));
}

#[test]
fn parse_rejects_a_name_that_is_not_a_string() {
    let text = r#"{"popular": {"crates.io": ["tokio", 1], "npm": []},
                   "exempt": {"crates.io": [], "npm": []}}"#;
    assert!(matches!(
        PopularNames::parse(text),
        Err(NamesError::NoList {
            kind: "popular",
            ecosystem: "crates.io"
        })
    ));
}

#[test]
fn parse_rejects_text_that_is_not_json() {
    assert!(matches!(
        PopularNames::parse("not json"),
        Err(NamesError::NotJson)
    ));
}
