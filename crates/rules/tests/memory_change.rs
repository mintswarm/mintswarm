//! Memory changes: the subject of each kind, the check of an add or an edit on its new text, and
//! the check of a remove on its path's scope shape alone.
//!
//! The token-shaped fixture is built at run time from pieces, so no token sits in the source.

#![cfg(test)]

use mintswarm_domain::memory::{ChangeKind, Created, Memory, MemoryChange, Provenance, Scope};
use mintswarm_rules::memory::check::{ChangeRefusal, Reason, Refusal, check_change, check_removal};
use mintswarm_rules::memory::write;
use sha2::{Digest as _, Sha256};

/// `2026-12-07T10:00:00Z`.
const CREATED: u64 = 1_796_637_600;

/// The path of the memories below.
const PATH: &str = "memories/component/rules/changes.md";

/// The lowercase hex sha256 of `text`, computed apart from the crate's helper.
fn sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The file of a memory of the `rules` component whose body is `body`, which breaks no rule
/// when the body is clean.
fn memory_text(body: &str) -> String {
    write(&Memory {
        title: "Check memory changes".to_owned(),
        applies_when: Some("a stage changes the memory store".to_owned()),
        scope: Scope::Component("rules".to_owned()),
        paths: Vec::new(),
        evidence: None,
        provenance: Provenance::Session,
        created: Created::from_unix_seconds(CREATED).expect("a four-digit year"),
        body: body.to_owned(),
    })
}

/// A GitHub token, built at run time.
fn github_token() -> String {
    format!("{}{}{}", "gh", "p_", "Ab3".repeat(12))
}

fn scope_refusal(rule: &'static str) -> ChangeRefusal {
    ChangeRefusal::Refused(Refusal {
        reason: Reason::Scope,
        rule,
    })
}

#[test]
fn kinds_as_text() {
    assert_eq!(ChangeKind::Add.as_str(), "add");
    assert_eq!(ChangeKind::Edit.as_str(), "edit");
    assert_eq!(ChangeKind::Remove.as_str(), "remove");
}

#[test]
fn subject_is_the_sha256_of_the_text() {
    let new = memory_text("The new text.\n");
    let base = memory_text("The text at the base.\n");
    for kind in [ChangeKind::Add, ChangeKind::Edit] {
        let change = MemoryChange::new(kind, PATH, &new);
        assert_eq!(change.kind, kind);
        assert_eq!(change.path, PATH);
        assert_eq!(change.subject, sha256(&new));
    }
    let removal = MemoryChange::new(ChangeKind::Remove, PATH, &base);
    assert_eq!(removal.subject, sha256(&base));
    assert_ne!(removal.subject, sha256(&new));
}

#[test]
fn add_and_edit_are_checked_on_their_text() {
    let clean = memory_text("The text.\n");
    let secret = memory_text(&format!("The token is {}.\n", github_token()));
    for kind in [ChangeKind::Add, ChangeKind::Edit] {
        assert_eq!(
            check_change(&MemoryChange::new(kind, PATH, &clean), &clean),
            Ok(())
        );
        assert_eq!(
            check_change(&MemoryChange::new(kind, PATH, &secret), &secret),
            Err(ChangeRefusal::Refused(Refusal {
                reason: Reason::Secret,
                rule: "github-token",
            }))
        );
        let elsewhere = "memories/component/runner/changes.md";
        assert_eq!(
            check_change(&MemoryChange::new(kind, elsewhere, &clean), &clean),
            Err(scope_refusal("scope-path"))
        );
        let unparsable = "no front matter\n";
        assert!(matches!(
            check_change(&MemoryChange::new(kind, PATH, unparsable), unparsable),
            Err(ChangeRefusal::Unparsable(_))
        ));
    }
}

#[test]
fn remove_is_checked_only_for_its_scope_shape() {
    for text in [
        "no front matter\n".to_owned(),
        memory_text("The cache is on build.internal.\n"),
        memory_text(&format!("The token is {}.\n", github_token())),
    ] {
        let removal = MemoryChange::new(ChangeKind::Remove, PATH, &text);
        assert_eq!(check_change(&removal, &text), Ok(()));
    }
    for path in [
        "memories/project/x.md",
        "memories/stage/plan/x.md",
        "memories/component/rules/x.md",
        "memories/stage/Bad Name/x.md",
    ] {
        assert_eq!(check_removal(path), Ok(()), "{path}");
    }
}

#[test]
fn remove_at_a_malformed_path_is_refused() {
    for path in [
        "notes/x.md",
        "memories/x.md",
        "memories/other/plan/x.md",
        "memories/project/a/x.md",
        "memories/project/x",
        "memories/project/.x.md",
        "memories/stage/plan/a/x.md",
        "memories/stage//x.md",
        "memories/component/rules/.md",
    ] {
        let removal = MemoryChange::new(ChangeKind::Remove, path, "");
        assert_eq!(
            check_change(&removal, ""),
            Err(scope_refusal("scope-path")),
            "{path}"
        );
    }
    for path in [
        "memories/stage/.hidden/x.md",
        "memories/component/.rules/x.md",
    ] {
        let removal = MemoryChange::new(ChangeKind::Remove, path, "");
        assert_eq!(
            check_change(&removal, ""),
            Err(scope_refusal("scope-name")),
            "{path}"
        );
    }
}

#[test]
fn refusal_text() {
    assert_eq!(scope_refusal("scope-path").to_string(), "scope: scope-path");
    let unparsable = "no front matter\n";
    let refusal = check_change(
        &MemoryChange::new(ChangeKind::Add, PATH, unparsable),
        unparsable,
    )
    .unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "the memory does not open with a `---` line"
    );
}
