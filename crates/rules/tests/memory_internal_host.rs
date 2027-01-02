//! The `internal-host` rule: internal host names and private or link-local addresses refused with
//! the reason `secret` wherever the secret rules scan, public names and addresses and file names
//! with an internal-looking suffix passing, and a refusal that quotes no host.

#![cfg(test)]

use mintswarm_domain::memory::{Created, Memory, Provenance, Scope};
use mintswarm_rules::memory::check::{Reason, Refusal, check};
use mintswarm_rules::memory::path_for;

/// `2026-12-07T10:00:00Z`.
const CREATED: u64 = 1_796_637_600;

/// The refusal of the `internal-host` rule.
const INTERNAL_HOST: Refusal = Refusal {
    reason: Reason::Secret,
    rule: "internal-host",
};

/// A memory of the project that breaks no rule.
fn clean_memory() -> Memory {
    Memory {
        title: "Reach the build cache".to_owned(),
        applies_when: Some("a stage reads the build cache".to_owned()),
        scope: Scope::Project,
        paths: vec!["crates/rules/src/memory.rs".to_owned()],
        evidence: Some("seen in a gate log".to_owned()),
        provenance: Provenance::Session,
        created: Created::from_unix_seconds(CREATED).expect("a four-digit year"),
        body: "The cache is shared.\n".to_owned(),
    }
}

/// The check of `memory` at its own path.
fn checked(memory: &Memory) -> Result<(), Refusal> {
    check(memory, &path_for(&memory.scope, "build-cache"))
}

/// The check of a clean memory whose body is `body`.
fn body_checked(body: &str) -> Result<(), Refusal> {
    let mut memory = clean_memory();
    memory.body = format!("{body}\n");
    checked(&memory)
}

#[test]
fn criterion_hosts_refused_and_public_passes() {
    for body in [
        "The cache is on build.internal.",
        "The cache is at 10.1.2.3.",
        "The metadata service is at 169.254.0.1.",
    ] {
        assert_eq!(body_checked(body), Err(INTERNAL_HOST), "{body}");
    }
    assert_eq!(body_checked("See example.com for the docs."), Ok(()));
}

#[test]
fn internal_names_refused() {
    for body in [
        "http://build.internal:8080/",
        "db.home.arpa",
        "printer.local",
        "CI.CORP",
        "nas.Lan",
        "git.example.internal.",
        "at (cache.internal), then",
        "user@mail.corp",
        "a_b-c.local",
    ] {
        assert_eq!(body_checked(body), Err(INTERNAL_HOST), "{body}");
    }
}

#[test]
fn internal_addresses_refused() {
    for body in [
        "10.0.0.1",
        "192.168.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "169.254.169.254",
        "http://10.1.2.3:8080/",
        "at 192.168.1.10.",
        "fe80::1",
        "[fe80::1%eth0]",
        "http://[fe80::abcd:1]/",
    ] {
        assert_eq!(body_checked(body), Err(INTERNAL_HOST), "{body}");
    }
}

#[test]
fn public_and_file_names_pass() {
    for body in [
        "settings.local.json",
        ".env.local",
        ".internal",
        "the .local suffix",
        "example.com and github.com",
        "internal and local words",
        "8.8.8.8",
        "172.32.0.1",
        "1.10.1.2.3",
        "version 10.1.2",
        "2001:db8::1",
        "::1",
        "cafe80::1",
        "internal.example.com",
    ] {
        assert_eq!(body_checked(body), Ok(()), "{body}");
    }
}

#[test]
fn every_scanned_text_is_checked() {
    let mut title = clean_memory();
    title.title = "Reach build.internal".to_owned();
    assert_eq!(checked(&title), Err(INTERNAL_HOST));

    let mut applies_when = clean_memory();
    applies_when.applies_when = Some("a stage reads 10.1.2.3".to_owned());
    assert_eq!(checked(&applies_when), Err(INTERNAL_HOST));

    let mut paths = clean_memory();
    paths.paths.push("hosts/build.internal".to_owned());
    assert_eq!(checked(&paths), Err(INTERNAL_HOST));

    let mut evidence = clean_memory();
    evidence.evidence = Some("seen at 169.254.0.1".to_owned());
    assert_eq!(checked(&evidence), Err(INTERNAL_HOST));

    let mut paths_local = clean_memory();
    paths_local.paths = vec![".claude/settings.local.json".to_owned()];
    assert_eq!(checked(&paths_local), Ok(()));
}

#[test]
fn refusal_quotes_no_host() {
    for host in ["build.internal", "10.1.2.3", "169.254.0.1", "fe80::1"] {
        let refusal = body_checked(&format!("reach {host} first")).unwrap_err();
        assert_eq!(refusal.to_string(), "secret: internal-host");
        let shown = format!("{refusal} {refusal:?}");
        assert!(!shown.contains(host), "{shown}");
    }
}
