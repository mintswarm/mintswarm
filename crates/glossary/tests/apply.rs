//! Applying glossary changes to an in-memory glossary, and the title and body of a glossary PR:
//! the bytes `mintswarm-runner tool glossary propose` commits and sends.

#![cfg(test)]

use mintswarm_config::parse_yaml;
use mintswarm_domain::glossary::{self, Changes, Entry, FILE};
use mintswarm_glossary::{MARKER, Summary, apply, body, decode, entry_block, title};

const SEED: &str = "# The vocabulary.\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n\n  - term: \"keeper\"\n    definition: >-\n      Merges.\n    kind: \"project\"\n    replaces: [\"steward\"]\n";

fn changes(text: &str) -> Changes {
    serde_json::from_value(parse_yaml(text).expect("YAML")).expect("changes")
}

#[test]
fn changes_edit_only_their_own_entries() {
    let (out, summary) = apply(
        SEED,
        &changes("terms:\n  - { term: \"Keeper\", definition: \"Merges at the approved head.\", kind: \"project\", replaces: [\"steward\"] }\n  - { term: \"decision\", definition: \"A standing choice.\", kind: \"project\", see: [\"keeper\"] }\n"),
    )
    .expect("applied");
    assert_eq!(summary.changed, ["Keeper"]);
    assert_eq!(summary.added, ["decision"]);
    assert!(
        out.starts_with(
            "# The vocabulary.\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n"
        ),
        "{out}"
    );
    assert!(out.contains("  - term: \"Keeper\"\n    definition: >-\n      Merges at the approved head.\n    kind: \"project\"\n    replaces: [\"steward\"]\n"), "{out}");
    assert!(out.ends_with("  - term: \"decision\"\n    definition: >-\n      A standing choice.\n    kind: \"project\"\n    see: [\"keeper\"]\n"), "{out}");
    let parsed = decode(&out).expect("still a glossary");
    assert_eq!(parsed.terms.len(), 3);
    assert!(glossary::check(&[(FILE.to_owned(), parsed)], |_| true).is_empty());
}

#[test]
fn removals_delete_their_block() {
    let (out, summary) = apply(SEED, &changes("remove: [\"BEE\"]\n")).expect("applied");
    assert_eq!(summary.removed, ["BEE"]);
    assert!(!out.contains("\"bee\""), "{out}");
    assert_eq!(decode(&out).expect("a glossary").terms.len(), 1);
    assert!(apply(SEED, &changes("remove: [\"nobody\"]\n")).is_err());
}

#[test]
fn long_definitions_are_folded_at_96_columns() {
    let words = "word ".repeat(40);
    let entry: Entry = serde_json::from_value(serde_json::json!({
        "term": "long", "definition": words.trim(), "kind": "domain"
    }))
    .expect("an entry");
    let block = entry_block(&entry);
    assert!(block.lines().all(|line| line.len() <= 96), "{block}");
    let reparsed = decode(&format!("terms:\n{block}")).expect("a glossary");
    assert_eq!(reparsed.terms[0].definition, words.trim());
}

#[test]
fn titles_and_bodies_say_what_changed_and_cite_the_source() {
    let summary = Summary {
        added: vec!["decision".to_owned()],
        changed: vec!["keeper".to_owned()],
        removed: Vec::new(),
    };
    assert_eq!(
        title(&summary),
        "docs(agents): glossary: add decision; change keeper"
    );
    let text = body(
        &summary,
        "https://github.com/acme/w/issues/7#issuecomment-1",
    );
    assert!(text.starts_with(MARKER), "{text}");
    assert!(text.contains("Source: https://github.com/acme/w/issues/7#issuecomment-1"));
}

/// The complete bytes `apply`, `entry_block`, `title` and `body` give, for the inputs of the
/// tests above and for inputs that use every field of an entry. The literals are the output
/// of the code as it was before it moved into `mintswarm-glossary`.
#[test]
fn apply_title_and_body_give_these_exact_bytes() {
    let summary = |added: &[&str], changed: &[&str], removed: &[&str]| Summary {
        added: added.iter().map(|t| (*t).to_owned()).collect(),
        changed: changed.iter().map(|t| (*t).to_owned()).collect(),
        removed: removed.iter().map(|t| (*t).to_owned()).collect(),
    };

    let (out, done) = apply(
        SEED,
        &changes("terms:\n  - { term: \"Keeper\", definition: \"Merges at the approved head.\", kind: \"project\", replaces: [\"steward\"] }\n  - { term: \"decision\", definition: \"A standing choice.\", kind: \"project\", see: [\"keeper\"] }\n"),
    )
    .expect("applied");
    assert_eq!(
        out,
        "# The vocabulary.\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n\n  - term: \"Keeper\"\n    definition: >-\n      Merges at the approved head.\n    kind: \"project\"\n    replaces: [\"steward\"]\n\n  - term: \"decision\"\n    definition: >-\n      A standing choice.\n    kind: \"project\"\n    see: [\"keeper\"]\n"
    );
    assert_eq!(done, summary(&["decision"], &["Keeper"], &[]));

    let (out, done) = apply(SEED, &changes("remove: [\"BEE\"]\n")).expect("applied");
    assert_eq!(
        out,
        "# The vocabulary.\nterms:\n  - term: \"keeper\"\n    definition: >-\n      Merges.\n    kind: \"project\"\n    replaces: [\"steward\"]\n"
    );
    assert_eq!(done, summary(&[], &[], &["BEE"]));

    let words = "word ".repeat(40);
    let entry: Entry = serde_json::from_value(serde_json::json!({
        "term": "long", "definition": words.trim(), "kind": "domain"
    }))
    .expect("an entry");
    assert_eq!(
        entry_block(&entry),
        "  - term: \"long\"\n    definition: >-\n      word word word word word word word word word word word word word word word word word word\n      word word word word word word word word word word word word word word word word word word\n      word word word word\n    kind: \"domain\"\n"
    );

    let done = summary(&["decision"], &["keeper"], &[]);
    assert_eq!(
        title(&done),
        "docs(agents): glossary: add decision; change keeper"
    );
    assert_eq!(
        body(&done, "https://github.com/acme/w/issues/7#issuecomment-1"),
        "<!-- mintswarm: glossary -->\nGlossary changes, proposed by `mintswarm-runner tool glossary propose`.\n\n- **Adds:** `decision`\n- **Changes:** `keeper`\n\nSource: https://github.com/acme/w/issues/7#issuecomment-1\n"
    );

    let (out, done) = apply(
        SEED,
        &changes("remove: [\"bee\"]\nterms:\n  - { term: \"Keeper\", definition: \"Merges at the approved head.\", kind: \"project\", replaces: [\"steward\"] }\n  - { term: \"worker\", aliases: [\"hand\", \"Workers\"], definition: \"A process that takes one job at a time from the queue, runs its stage in a fresh worktree, and reports the outcome back to the plane.\", kind: \"domain\", see: [\"keeper\"], not: [\"bee\"], refs: [\"docs/architecture/runner.md\"], symbols: [\"Worker\", \"run_job\"], replaces: [\"drone\"] }\n"),
    )
    .expect("applied");
    assert_eq!(
        out,
        "# The vocabulary.\nterms:\n  - term: \"Keeper\"\n    definition: >-\n      Merges at the approved head.\n    kind: \"project\"\n    replaces: [\"steward\"]\n\n  - term: \"worker\"\n    aliases: [\"hand\", \"Workers\"]\n    definition: >-\n      A process that takes one job at a time from the queue, runs its stage in a fresh worktree,\n      and reports the outcome back to the plane.\n    kind: \"domain\"\n    see: [\"keeper\"]\n    not: [\"bee\"]\n    refs: [\"docs/architecture/runner.md\"]\n    symbols: [\"Worker\", \"run_job\"]\n    replaces: [\"drone\"]\n"
    );
    assert_eq!(done, summary(&["worker"], &["Keeper"], &["bee"]));
    assert_eq!(
        title(&done),
        "docs(agents): glossary: add worker; change Keeper; remove bee"
    );
    assert_eq!(
        body(&done, "https://github.com/acme/w/issues/9#issuecomment-2"),
        "<!-- mintswarm: glossary -->\nGlossary changes, proposed by `mintswarm-runner tool glossary propose`.\n\n- **Adds:** `worker`\n- **Changes:** `Keeper`\n- **Removes:** `bee`\n\nSource: https://github.com/acme/w/issues/9#issuecomment-2\n"
    );

    let add =
        changes("terms:\n  - { term: \"bee\", definition: \"Pushes.\", kind: \"project\" }\n");
    assert!(apply("", &add).is_err());
    let (out, done) = apply("# Nothing yet.\nterms : []\n", &add).expect("applied");
    assert_eq!(
        out,
        "# Nothing yet.\nterms : []\nterms:\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n"
    );
    assert_eq!(done, summary(&["bee"], &[], &[]));

    let (out, done) = apply("# Nothing yet.\nterms: []", &add).expect("applied");
    assert_eq!(
        out,
        "# Nothing yet.\nterms: []\n  - term: \"bee\"\n    definition: >-\n      Pushes.\n    kind: \"project\"\n"
    );
    assert_eq!(done, summary(&["bee"], &[], &[]));
}
