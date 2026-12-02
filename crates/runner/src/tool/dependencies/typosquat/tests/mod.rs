//! The typosquat rule on the embedded list and on small lists of its own.

use super::{Ecosystem, NameList, NamesError, PopularNames, SHORT, distance, embedded};

/// The rule over `popular` and `exempt` for `ecosystem`.
fn list(ecosystem: Ecosystem, popular: &[&str], exempt: &[&str]) -> NameList {
    NameList::new(ecosystem, popular, exempt)
}

/// What the rule says of `name` against `popular` alone.
fn crate_of(name: &str, popular: &[&str]) -> Option<String> {
    list(Ecosystem::Crates, popular, &[]).typosquat_of(name)
}

/// What the rule says of `name` on the embedded list of `ecosystem`.
fn embedded_of(ecosystem: Ecosystem, name: &str) -> Option<String> {
    embedded()
        .expect("the embedded list parses")
        .for_ecosystem(ecosystem)
        .typosquat_of(name)
}

fn some(name: &str) -> Option<String> {
    Some(name.to_owned())
}

#[test]
fn flags_a_name_within_distance_of_an_embedded_popular_name() {
    assert_eq!(embedded_of(Ecosystem::Crates, "tokoi"), some("tokio"));
    assert_eq!(embedded_of(Ecosystem::Npm, "lodahs"), some("lodash"));
}

#[test]
fn does_not_flag_an_exact_embedded_popular_name() {
    assert_eq!(embedded_of(Ecosystem::Crates, "tokio"), None);
    assert_eq!(embedded_of(Ecosystem::Crates, "Tokio"), None);
    assert_eq!(embedded_of(Ecosystem::Npm, "lodash"), None);
}

#[test]
fn does_not_flag_a_distant_name() {
    assert_eq!(embedded_of(Ecosystem::Crates, "quantum-widget"), None);
    assert_eq!(embedded_of(Ecosystem::Npm, "quantum-widget"), None);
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
    assert_eq!(
        embedded_of(Ecosystem::Crates, "serdejson"),
        some("serde_json")
    );
    assert_eq!(embedded_of(Ecosystem::Crates, "serde-json"), None);
}

#[test]
fn flags_a_scope_close_to_an_embedded_popular_scope() {
    assert_eq!(embedded_of(Ecosystem::Npm, "@tipes/util"), some("@types/*"));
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

/// The known neighbours of popular names that `screen-selftest.py` checks.
const CRATES_NEIGHBOURS: &[(&str, &str)] = &[
    ("poem", "pem"),
    ("tide", "time"),
    ("curl", "url"),
    ("x25519-dalek", "ed25519-dalek"),
    ("k256", "p256"),
    ("gloo", "glob"),
    ("gix", "nix"),
    ("cbor", "ctor"),
];

const NPM_NEIGHBOURS: &[(&str, &str)] = &[
    ("msw", "ms"),
    ("nuxt", "next"),
    ("preact", "react"),
    ("h3", "he"),
];

/// Each neighbour is popular, is not flagged with the list's exemptions, and a name of
/// [`SHORT`] or more characters is flagged as its neighbour without them.
fn check_neighbours(ecosystem: Ecosystem, pairs: &[(&str, &str)]) {
    let names = embedded().expect("the embedded list parses");
    let bare = NameList::new(ecosystem, names.popular(ecosystem), &[] as &[&str]);
    for &(name, near) in pairs {
        assert!(
            names.popular(ecosystem).iter().any(|item| item == near),
            "{near} is popular"
        );
        assert_eq!(
            names.for_ecosystem(ecosystem).typosquat_of(name),
            None,
            "{name}"
        );
        let expected = (name.chars().count() >= SHORT).then(|| near.to_owned());
        assert_eq!(
            bare.typosquat_of(name),
            expected,
            "{name} without exemptions"
        );
    }
}

#[test]
fn known_crates_io_neighbours_are_not_flagged() {
    check_neighbours(Ecosystem::Crates, CRATES_NEIGHBOURS);
}

#[test]
fn known_npm_neighbours_are_not_flagged() {
    check_neighbours(Ecosystem::Npm, NPM_NEIGHBOURS);
}

#[test]
fn a_tie_goes_to_the_first_key_in_sorted_order() {
    assert_eq!(crate_of("abcdx", &["abcdz", "abcdy"]), some("abcdy"));
}

#[test]
fn compares_non_ascii_names_by_character() {
    assert_eq!(crate_of("tökio", &["tokio"]), some("tokio"));
    assert_eq!(embedded_of(Ecosystem::Crates, "tökio"), some("tokio"));
}

#[test]
fn the_embedded_list_has_both_ecosystems() {
    let names = embedded().expect("the embedded list parses");
    for ecosystem in [Ecosystem::Crates, Ecosystem::Npm] {
        assert!(!names.popular(ecosystem).is_empty());
        assert!(!names.exempt(ecosystem).is_empty());
    }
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
