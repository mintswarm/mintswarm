//! `contributions.cla`: the contributor licence agreement's versions, sign-off lines and exempt
//! identities, and the line match its document is checked with.

#![cfg(test)]

use mintswarm_config::{Error, document_holds_line, load_repo_config};

/// The sections every repository config needs.
const REST: &str = "
components:
  domain: { paths: [\"crates/**\"] }
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

const LINE: &str = "I have read the mintswarm CLA 1.0 and agree to its terms.";

/// A repository config with `contributions` set to `block`, indented under the key.
fn repo_config(block: &str) -> String {
    format!("contributions:\n{block}{REST}")
}

/// A `cla` block with `document` and the version entries `versions`, each `(version, line,
/// published_at)`.
fn cla(document: &str, versions: &[(&str, &str, &str)]) -> String {
    let mut block = format!("  cla:\n    document: {document:?}\n    versions:\n");
    for (version, line, published_at) in versions {
        block.push_str(&format!(
            "      - {{ version: {version:?}, line: {line:?}, published_at: {published_at:?} }}\n"
        ));
    }
    block
}

/// The path of the schema error loading `block` gives.
fn refused_at(block: &str) -> String {
    match load_repo_config(&repo_config(block)) {
        Err(error @ Error::Schema { .. }) => error.path().to_owned(),
        other => panic!("expected a schema error, got {other:?}"),
    }
}

#[test]
fn the_design_value_loads() {
    let block = format!(
        "{}    exempt:\n      logins: []\n      trailers: [noreply@anthropic.com]\n",
        cla("CLA.md", &[("1.0", LINE, "2026-12-07T00:00:00Z")])
    );
    let config = load_repo_config(&repo_config(&block)).unwrap();
    let cla = config.cla().expect("contributions.cla is set");
    assert_eq!(cla.document(), "CLA.md");
    assert_eq!(cla.versions().len(), 1);
    let newest = cla.newest();
    assert_eq!(newest.version(), "1.0");
    assert_eq!(newest.line(), LINE);
    assert_eq!(newest.published_at(), "2026-12-07T00:00:00Z");
    assert!(cla.exempt_logins().is_empty());
    assert_eq!(cla.exempt_trailers(), ["noreply@anthropic.com"]);
}

#[test]
fn versions_keep_their_order_and_the_newest_is_last() {
    let block = cla(
        "docs/CLA.md",
        &[
            ("1.0", LINE, "2026-12-07T00:00:00Z"),
            ("2.0", "I agree to CLA 2.0.", "2027-01-01T00:00:00Z"),
        ],
    );
    let config = load_repo_config(&repo_config(&block)).unwrap();
    let cla = config.cla().unwrap();
    let names: Vec<&str> = cla.versions().iter().map(|v| v.version()).collect();
    assert_eq!(names, ["1.0", "2.0"]);
    assert_eq!(cla.newest().version(), "2.0");
    assert!(cla.exempt_logins().is_empty());
    assert!(cla.exempt_trailers().is_empty());
}

#[test]
fn absent_or_empty_contributions_has_no_cla() {
    assert!(load_repo_config(REST).unwrap().cla().is_none());
    let config = load_repo_config(&format!("contributions:\n{REST}")).unwrap();
    assert!(config.cla().is_none());
    let config = load_repo_config(&format!("contributions: {{}}\n{REST}")).unwrap();
    assert!(config.cla().is_none());
}

#[test]
fn a_line_without_its_version_is_refused() {
    let block = cla(
        "CLA.md",
        &[("1.0", "I have read the CLA.", "2026-12-07T00:00:00Z")],
    );
    assert_eq!(refused_at(&block), "contributions.cla.versions[0].line");
}

#[test]
fn versions_out_of_published_order_are_refused() {
    for second in ["2026-12-06T00:00:00Z", "2026-12-07T00:00:00Z"] {
        let block = cla(
            "CLA.md",
            &[
                ("1.0", LINE, "2026-12-07T00:00:00Z"),
                ("1.1", "I agree to 1.1.", second),
            ],
        );
        assert_eq!(
            refused_at(&block),
            "contributions.cla.versions[1].published_at",
            "{second}"
        );
    }
}

#[test]
fn a_repeated_version_is_refused() {
    let block = cla(
        "CLA.md",
        &[
            ("1.0", LINE, "2026-12-07T00:00:00Z"),
            ("1.0", LINE, "2027-01-01T00:00:00Z"),
        ],
    );
    assert_eq!(refused_at(&block), "contributions.cla.versions[1].version");
}

#[test]
fn empty_or_missing_versions_are_refused() {
    let block = "  cla:\n    document: CLA.md\n    versions: []\n";
    assert_eq!(refused_at(block), "contributions.cla.versions");
    let block = "  cla:\n    document: CLA.md\n";
    assert_eq!(refused_at(block), "contributions.cla.versions");
}

#[test]
fn malformed_and_out_of_range_times_are_refused() {
    for time in [
        "2026-12-07T00:00:00+01:00",
        "2026-12-07T00:00:00",
        "2026-12-07",
        "2026-13-01T00:00:00Z",
        "2026-04-31T00:00:00Z",
        "2026-02-29T00:00:00Z",
        "1900-02-29T00:00:00Z",
        "2026-12-07T24:00:00Z",
        "2026-12-07T00:60:00Z",
    ] {
        let block = cla("CLA.md", &[("1.0", LINE, time)]);
        assert_eq!(
            refused_at(&block),
            "contributions.cla.versions[0].published_at",
            "{time}"
        );
    }
}

#[test]
fn leap_days_in_leap_years_load() {
    for time in ["2028-02-29T00:00:00Z", "2000-02-29T00:00:00Z"] {
        let block = cla("CLA.md", &[("1.0", LINE, time)]);
        assert!(load_repo_config(&repo_config(&block)).is_ok(), "{time}");
    }
}

#[test]
fn a_document_outside_the_root_is_refused() {
    for document in ["/CLA.md", "../CLA.md", "docs/../CLA.md", "./CLA.md", ""] {
        let block = cla(document, &[("1.0", LINE, "2026-12-07T00:00:00Z")]);
        assert_eq!(
            refused_at(&block),
            "contributions.cla.document",
            "{document}"
        );
    }
}

#[test]
fn a_line_with_a_break_or_surrounding_whitespace_is_refused() {
    for line in [
        "I agree to 1.0.\nTwice.",
        " I agree to 1.0.",
        "I agree to 1.0. ",
        "",
    ] {
        let block = cla("CLA.md", &[("1.0", line, "2026-12-07T00:00:00Z")]);
        assert_eq!(
            refused_at(&block),
            "contributions.cla.versions[0].line",
            "{line:?}"
        );
    }
}

#[test]
fn unknown_keys_are_refused_at_every_level() {
    assert_eq!(
        refused_at("  other: 1\n"),
        "contributions.other",
        "contributions"
    );
    let block = format!(
        "{}    signers: []\n",
        cla("CLA.md", &[("1.0", LINE, "2026-12-07T00:00:00Z")])
    );
    assert_eq!(refused_at(&block), "contributions.cla.signers");
    let block = format!(
        "{}    exempt: {{ bots: [] }}\n",
        cla("CLA.md", &[("1.0", LINE, "2026-12-07T00:00:00Z")])
    );
    assert_eq!(refused_at(&block), "contributions.cla.exempt.bots");
    let block = "  cla:\n    document: CLA.md\n    versions:\n      - { version: \"1.0\", \
                 line: \"I agree to 1.0.\", published_at: \"2026-12-07T00:00:00Z\", url: x }\n";
    assert_eq!(refused_at(block), "contributions.cla.versions[0].url");
}

#[test]
fn a_document_holds_a_line_trimmed_and_without_its_cr() {
    let text = format!("# CLA\n\n    {LINE}\r\nmore\n");
    assert!(document_holds_line(&text, LINE));
    assert!(document_holds_line(LINE, LINE));
    assert!(!document_holds_line(
        &format!("Quote: {LINE} and more\n"),
        LINE
    ));
    assert!(!document_holds_line("# CLA\n", LINE));
}
