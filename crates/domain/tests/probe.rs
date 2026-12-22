//! Probe namespaces, their serde shape, and the three-valued version check.

#![cfg(test)]

use mintswarm_domain::probe::{Check, Namespace, ProbeKind, Version, VersionRequirement};
use serde_json::json;

#[test]
fn namespaces_round_trip_as_their_string() {
    for (kind, id, text) in [
        (ProbeKind::Tool, "git", "tool.git"),
        (ProbeKind::Harness, "claude", "harness.claude"),
        (ProbeKind::Toolchain, "rust", "toolchain.rust"),
    ] {
        let namespace = Namespace::new(kind, id).unwrap();
        let written = serde_json::to_value(&namespace).unwrap();
        assert_eq!(written, json!(text));
        let read: Namespace = serde_json::from_value(written).unwrap();
        assert_eq!(read, namespace);
    }
}

#[test]
fn namespace_parsing() {
    let namespace: Namespace = "tool.git".parse().unwrap();
    assert_eq!(namespace, Namespace::new(ProbeKind::Tool, "git").unwrap());
    let namespace: Namespace = "toolchain.c.cpp".parse().unwrap();
    assert_eq!(namespace.id(), "c.cpp");
    for kind in ProbeKind::ALL {
        let namespace: Namespace = format!("{kind}.x").parse().unwrap();
        assert_eq!(namespace.kind(), kind);
    }
    for text in ["git", "bogus.git", "tool.", ".git", ""] {
        assert!(text.parse::<Namespace>().is_err(), "{text}");
    }
    let error =
        serde_json::from_value::<Namespace>(json!("bogus.git")).expect_err("an unknown kind");
    assert!(error.to_string().contains("bogus.git"), "{error}");
}

#[test]
fn namespace_rejects_an_empty_id() {
    let error = Namespace::new(ProbeKind::Tool, "").expect_err("an empty id");
    assert_eq!(error.message, "the id is empty");
    let namespace = Namespace::new(ProbeKind::Tool, "c.cpp").unwrap();
    let read: Namespace = namespace.to_string().parse().expect("reads back");
    assert_eq!(read, namespace);
}

#[test]
fn version_check_at_least_2_45() {
    let requirement = VersionRequirement::parse(">= 2.45").unwrap();
    assert_eq!(requirement.check(Some("2.45.0")), Check::Satisfied);
    assert_eq!(requirement.check(Some("2.47.1")), Check::Satisfied);
    assert_eq!(requirement.check(Some("2.44.2")), Check::Unsatisfied);
    // `unknown`.
    assert_eq!(requirement.check(None), Check::Unknown);
}

#[test]
fn version_check_without_a_version_is_unknown() {
    let requirement = VersionRequirement::parse(">=2.45").unwrap();
    // A known result with no version.
    assert_eq!(requirement.check(None), Check::Unknown);
    assert_eq!(requirement.check(Some("unreleased")), Check::Unknown);
}

#[test]
fn version_check_reads_the_numeric_prefix() {
    let requirement = VersionRequirement::parse(">= 2.45").unwrap();
    assert_eq!(
        requirement.check(Some("2.39.5 (Apple Git-154)")),
        Check::Unsatisfied
    );
    assert_eq!(requirement.check(Some("2.45")), Check::Satisfied);
    assert_eq!(requirement.check(Some("2.45.0-rc1")), Check::Satisfied);
    let rust = VersionRequirement::parse(">= 1.87").unwrap();
    assert_eq!(rust.check(Some("1.87.0-nightly")), Check::Satisfied);
}

#[test]
fn operators_and_ranges() {
    let version = |text: &str| Version::extract(text).unwrap();
    let cases = [
        ("> 2.45", "2.45.0", false),
        ("> 2.45", "2.45.1", true),
        ("<= 2.45", "2.45.0", true),
        ("<= 2.45", "2.45.1", false),
        ("< 3", "2.99", true),
        ("< 3", "3.0.0", false),
        ("= 2.45", "2.45.0", true),
        ("= 2.45", "2.45.1", false),
        (">= 2.45, < 3", "2.47.1", true),
        (">= 2.45, < 3", "3.1", false),
        (">=2.45,<3", "2.44", false),
    ];
    for (requirement, candidate, expected) in cases {
        let parsed = VersionRequirement::parse(requirement).unwrap();
        assert_eq!(
            parsed.matches(&version(candidate)),
            expected,
            "{requirement} over {candidate}"
        );
    }
    let parsed = VersionRequirement::parse(">=2.45,<3").unwrap();
    assert_eq!(parsed.to_string(), ">= 2.45, < 3");
}

#[test]
fn malformed_requirements_are_errors() {
    for text in [
        "", "  ", "2.45", "~> 2.45", ">=", ">= 2.45,", ">= 2.x", ">= 2.45.", ">= v2",
    ] {
        assert!(VersionRequirement::parse(text).is_err(), "{text:?}");
    }
    let error = VersionRequirement::parse(">= 2.x").unwrap_err();
    assert!(error.to_string().contains("2.x"), "{error}");
}

#[test]
fn versions_compare_with_missing_components_as_zero() {
    let version = |text: &str| Version::extract(text).unwrap();
    assert_eq!(version("2.45"), version("2.45.0"));
    assert!(version("2.45") < version("2.45.0.1"));
    assert!(version("2.9") < version("2.10"));
    assert_eq!(version("2.45").components(), [2, 45]);
}
