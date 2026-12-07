//! The glossary changes a judged plan approval commits, as the auto-approval comment lists them:
//! "Glossary changes in a package" in `plan-approval/README.md`, and `decision.py`'s
//! `glossary_part`.
//!
//! The plan's `glossary` frontmatter key is read through [`crate::frontmatter::read`], the
//! reader `tool glossary --worktree DIR propose --changes-from` commits from, and is listed
//! against the glossary at the base commit: [`FILE`], or the `*.yaml` files right under [`DIR`].

use mintswarm_domain::glossary::{DIR, Entry, FILE, TermKind, key};
use mintswarm_domain::tenets::Line;

use super::span;
use crate::plan_floor::Item;

/// The part when the plan proposes no change: its `glossary` key lists nothing, or is absent on
/// a failed plan.
pub const NO_CHANGES: &str = "No glossary changes.";

/// The part when the plan's frontmatter does not read.
pub const UNUSABLE_PLAN: &str = "The plan's frontmatter does not read, so `propose` would refuse \
                                 it; none of its glossary changes are listed here.";

/// The part when the glossary at the base commit cannot be read.
pub const UNUSABLE_GLOSSARY: &str = "The glossary at the base commit is unusable, so the plan's \
                                     glossary changes are not listed here.";

/// The line before the rows of a plan's changes.
pub const HEADING: &str = "Glossary changes this approval commits, against the glossary at the \
                           base commit:";

/// Whether `path` names a glossary file: [`FILE`], or a `*.yaml` file right under [`DIR`].
pub fn is_glossary_path(path: &str) -> bool {
    path == FILE
        || path
            .strip_prefix(DIR)
            .and_then(|rest| rest.strip_prefix('/'))
            .is_some_and(|name| !name.contains('/') && name.ends_with(".yaml"))
}

/// The entries of the glossary in `files`, [`FILE`] first and then the others in path order;
/// `None` when both [`FILE`] and files under [`DIR`] are there, or a file is not a glossary.
fn base_entries(files: &[Item]) -> Option<Vec<Entry>> {
    let mut files: Vec<&Item> = files.iter().collect();
    files.sort_by(|a, b| (a.path != FILE, &a.path).cmp(&(b.path != FILE, &b.path)));
    let single = files.iter().any(|file| file.path == FILE);
    if single && files.len() > 1 {
        return None;
    }
    let mut entries = Vec::new();
    for file in files {
        let text = std::str::from_utf8(&file.bytes).ok()?;
        entries.extend(mintswarm_glossary::parse(text).ok()?.terms);
    }
    Some(entries)
}

fn kind_name(kind: TermKind) -> &'static str {
    match kind {
        TermKind::Domain => "domain",
        TermKind::Project => "project",
    }
}

/// `items` as code spans, comma-separated.
fn spans<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(span).collect::<Vec<_>>().join(", ")
}

/// What a changed entry gains and loses in one list: `; gains <name> …` and `; loses <name> …`,
/// each left out when empty.
fn gained_and_lost(name: &str, new: &[Line], old: &[Line]) -> String {
    let mut out = String::new();
    let gained: Vec<&str> = new
        .iter()
        .filter(|item| !old.contains(item))
        .map(Line::as_str)
        .collect();
    let lost: Vec<&str> = old
        .iter()
        .filter(|item| !new.contains(item))
        .map(Line::as_str)
        .collect();
    if !gained.is_empty() {
        out.push_str(&format!("; gains {name} {}", spans(gained.into_iter())));
    }
    if !lost.is_empty() {
        out.push_str(&format!("; loses {name} {}", spans(lost.into_iter())));
    }
    out
}

/// The Changes row of `entry`, which replaces `old`.
fn change_row(entry: &Entry, old: &Entry) -> String {
    let mut row = format!(
        "- **Changes:** {} ({}): {}; was {}",
        span(entry.term.as_str()),
        kind_name(entry.kind),
        span(&entry.definition),
        span(&old.definition)
    );
    if entry.kind != old.kind {
        row.push_str(&format!("; kind was {}", kind_name(old.kind)));
    }
    for (name, new, previous) in [
        ("aliases", &entry.aliases, &old.aliases),
        ("see", &entry.see, &old.see),
        ("not", &entry.not, &old.not),
        ("replaces", &entry.replaces, &old.replaces),
    ] {
        row.push_str(&gained_and_lost(name, new, previous));
    }
    row
}

/// The glossary part of the auto-approval comment for the plan `plan`, against the glossary
/// files at the base commit, `None` when they could not be read: [`NO_CHANGES`],
/// [`UNUSABLE_PLAN`], [`UNUSABLE_GLOSSARY`], or [`HEADING`], a blank line and one row per
/// change. The rows are the Adds in the order of `terms`, then the Changes, then the Removes in
/// the order of `remove`; model text in them is in code spans.
pub fn glossary_part(plan: &[u8], base: Option<&[Item]>) -> Vec<String> {
    let one = |line: &str| vec![line.to_owned()];
    let Some(document) = std::str::from_utf8(plan)
        .ok()
        .and_then(|text| crate::frontmatter::read(text).ok())
    else {
        return one(UNUSABLE_PLAN);
    };
    let Some(changes) = document
        .frontmatter
        .glossary()
        .filter(|changes| !changes.is_empty())
    else {
        return one(NO_CHANGES);
    };
    let Some(entries) = base.and_then(base_entries) else {
        return one(UNUSABLE_GLOSSARY);
    };
    let find = |term: &str| {
        entries
            .iter()
            .find(|entry| key(entry.term.as_str()) == key(term))
    };
    let mut adds = Vec::new();
    let mut changed = Vec::new();
    for entry in &changes.terms {
        match find(entry.term.as_str()) {
            None => adds.push(format!(
                "- **Adds:** {} ({}): {}",
                span(entry.term.as_str()),
                kind_name(entry.kind),
                span(&entry.definition)
            )),
            Some(old) => changed.push(change_row(entry, old)),
        }
    }
    let removes = changes.remove.iter().map(|term| match find(term.as_str()) {
        Some(old) => format!(
            "- **Removes:** {}: {}",
            span(term.as_str()),
            span(&old.definition)
        ),
        None => format!(
            "- **Removes:** {}: not in the glossary at the base commit",
            span(term.as_str())
        ),
    });
    let mut lines = vec![HEADING.to_owned(), String::new()];
    lines.extend(adds);
    lines.extend(changed);
    lines.extend(removes);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glossary_paths_are_the_file_and_yaml_files_right_under_the_directory() {
        assert!(is_glossary_path(".mintswarm/glossary.yaml"));
        assert!(is_glossary_path(".mintswarm/glossary/core.yaml"));
        for path in [
            ".mintswarm/glossary/core.yml",
            ".mintswarm/glossary/sub/core.yaml",
            ".mintswarm/glossaryx/core.yaml",
            ".mintswarm/glossary",
            "glossary.yaml",
        ] {
            assert!(!is_glossary_path(path), "{path}");
        }
    }

    #[test]
    fn a_file_and_a_directory_is_an_unusable_glossary() {
        let file = Item::new(FILE, b"terms: []\n".to_vec());
        let other = Item::new(format!("{DIR}/a.yaml"), b"terms: []\n".to_vec());
        assert_eq!(base_entries(std::slice::from_ref(&file)), Some(Vec::new()));
        assert_eq!(base_entries(&[file, other]), None);
        assert_eq!(
            glossary_part(plan_with("{terms: [], remove: [x]}").as_bytes(), None),
            [UNUSABLE_GLOSSARY]
        );
    }

    /// A plan whose `glossary` key is `glossary`.
    fn plan_with(glossary: &str) -> String {
        format!(
            "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n\
             footprint: {{files: [a.md], estimated_lines: 1, production_lines: 1}}\n\
             size: {{value: XS, reasons: [One line.]}}\nglossary: {glossary}\n---\n# Plan: x\n"
        )
    }

    /// The base glossary: `bee` and `keeper`.
    fn base() -> Vec<Item> {
        vec![Item::new(
            FILE,
            b"terms:\n  - {term: bee, definition: Pushes., kind: project}\n  - {term: keeper, definition: Merges., kind: project}\n"
                .to_vec(),
        )]
    }

    #[test]
    fn empty_changes_are_no_changes() {
        for glossary in ["{terms: [], remove: []}", "{}", "{terms: null}"] {
            assert_eq!(
                glossary_part(plan_with(glossary).as_bytes(), Some(&base())),
                [NO_CHANGES],
                "{glossary}"
            );
        }
    }

    #[test]
    fn a_failed_plan_without_the_key_has_no_changes() {
        let plan = "---\nstatus: failed\nartefact: plan\nreason: An input is missing.\n---\n";
        assert_eq!(glossary_part(plan.as_bytes(), Some(&base())), [NO_CHANGES]);
    }

    #[test]
    fn a_plan_whose_frontmatter_does_not_read_is_unusable() {
        for plan in [
            "# Plan: x\n\n## Glossary\n\nNone.\n".to_owned(),
            plan_with("{terms: [{term: x}]}"),
            plan_with("{add: []}"),
            plan_with("{terms: [], remove: []}").replace("glossary: {terms: [], remove: []}\n", ""),
        ] {
            assert_eq!(
                glossary_part(plan.as_bytes(), Some(&base())),
                [UNUSABLE_PLAN],
                "{plan}"
            );
        }
        assert_eq!(glossary_part(&[0xff, 0xfe], Some(&base())), [UNUSABLE_PLAN]);
    }

    #[test]
    fn the_changes_are_listed_as_adds_changes_and_removes() {
        let plan = plan_with(
            "{terms: [{term: floor, definition: The rules., kind: domain}, \
             {term: Bee, definition: Pushes branches., kind: project, aliases: [the bee]}], \
             remove: [keeper, steward]}",
        );
        assert_eq!(
            glossary_part(plan.as_bytes(), Some(&base())),
            [
                HEADING,
                "",
                "- **Adds:** `floor` (domain): `The rules.`",
                "- **Changes:** `Bee` (project): `Pushes branches.`; was `Pushes.`; gains aliases `the bee`",
                "- **Removes:** `keeper`: `Merges.`",
                "- **Removes:** `steward`: not in the glossary at the base commit",
            ]
        );
    }
}
