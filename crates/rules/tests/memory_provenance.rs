//! A person's provenance: the memory written and parsed back for each scope, the written shape,
//! the YAML flow form, the person maps that do not parse, and the check that never reads the
//! provenance.

#![cfg(test)]

use mintswarm_domain::memory::{Created, Memory, Provenance, Scope};
use mintswarm_rules::memory::check::check;
use mintswarm_rules::memory::{MemoryParseError, parse, path_for, write};

/// `2026-12-07T10:00:00Z`.
const CREATED: u64 = 1_796_637_600;

fn person(login: &str) -> Provenance {
    Provenance::Person {
        login: login.to_owned(),
    }
}

/// A memory of `scope` by the person `octocat` that breaks no rule.
fn person_memory(scope: Scope) -> Memory {
    Memory {
        title: "Run the rules tests with nextest".to_owned(),
        applies_when: Some("a stage runs the rules tests".to_owned()),
        scope,
        paths: vec!["crates/rules/tests/memory.rs".to_owned()],
        evidence: Some("cargo test runs every test in one process".to_owned()),
        provenance: person("octocat"),
        created: Created::from_unix_seconds(CREATED).expect("a four-digit year"),
        body: "Use `cargo nextest run -p mintswarm-rules`.\n".to_owned(),
    }
}

#[test]
fn person_round_trips_for_each_scope() {
    for scope in [
        Scope::Project,
        Scope::Stage("plan".to_owned()),
        Scope::Component("rules".to_owned()),
    ] {
        let memory = person_memory(scope);
        assert_eq!(parse(&write(&memory)).unwrap(), memory);
    }
}

#[test]
fn person_written_shape() {
    let text = write(&person_memory(Scope::Project));
    assert!(
        text.contains("\nprovenance:\n  person: \"octocat\"\ncreated:"),
        "{text}"
    );
}

#[test]
fn person_flow_form_parses() {
    let memory = person_memory(Scope::Project);
    let text = write(&memory).replacen(
        "provenance:\n  person: \"octocat\"\n",
        "provenance: { person: \"octocat\" }\n",
        1,
    );
    assert!(
        text.contains("provenance: { person: \"octocat\" }"),
        "{text}"
    );
    assert_eq!(parse(&text).unwrap(), memory);
}

#[test]
fn malformed_person_does_not_parse() {
    let text = write(&person_memory(Scope::Project));
    for replacement in [
        "provenance:\n  person: \"octocat\"\n  job: \"j-1\"\n",
        "provenance:\n  person: 12\n",
        "provenance:\n  person:\n    - \"octocat\"\n",
        "provenance:\n  someone: \"octocat\"\n",
    ] {
        let bad = text.replacen("provenance:\n  person: \"octocat\"\n", replacement, 1);
        assert!(
            matches!(
                parse(&bad),
                Err(MemoryParseError::Invalid {
                    key: "provenance",
                    ..
                })
            ),
            "{replacement}"
        );
    }
}

#[test]
fn check_never_reads_the_provenance() {
    for login in ["10.1.2.3", "build.internal", "/Users/x", ""] {
        let mut memory = person_memory(Scope::Project);
        memory.provenance = person(login);
        let path = path_for(&memory.scope, "use-nextest");
        assert_eq!(check(&memory, &path), Ok(()), "{login}");
    }
}
