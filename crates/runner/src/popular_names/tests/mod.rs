//! The typosquat rule on the embedded list.

use super::embedded;
use crate::tool::dependencies::advisories::Ecosystem;
use crate::tool::dependencies::typosquat::{NameList, SHORT};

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
fn folds_delimiters_on_the_embedded_crates_io_list() {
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
fn compares_a_non_ascii_name_by_character() {
    assert_eq!(embedded_of(Ecosystem::Crates, "tökio"), some("tokio"));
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
fn the_embedded_list_has_both_ecosystems() {
    let names = embedded().expect("the embedded list parses");
    for ecosystem in [Ecosystem::Crates, Ecosystem::Npm] {
        assert!(!names.popular(ecosystem).is_empty());
        assert!(!names.exempt(ecosystem).is_empty());
    }
}
