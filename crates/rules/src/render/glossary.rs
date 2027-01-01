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

/// The name of `kind` as the glossary writes it: `domain` or `project`.
pub fn kind_name(kind: TermKind) -> &'static str {
    match kind {
        TermKind::Domain => "domain",
        TermKind::Project => "project",
    }
}

/// `items` as code spans, comma-separated.
fn spans<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items.map(span).collect::<Vec<_>>().join(", ")
}

/// The items of `new` that `old` lacks, in their order.
fn gained<'a>(new: &'a [Line], old: &[Line]) -> Vec<&'a str> {
    new.iter()
        .filter(|item| !old.contains(item))
        .map(Line::as_str)
        .collect()
}

/// A plan's glossary changes against the glossary at the base commit, as the auto-approval
/// comment and the approval packages list them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listing {
    /// The plan's frontmatter does not read.
    UnusablePlan,
    /// The plan proposes no change: its `glossary` key lists nothing, or is absent on a failed
    /// plan.
    NoChanges,
    /// The glossary at the base commit cannot be read.
    UnusableGlossary,
    /// The rows of the changes, each group in the order the plan gives it.
    Changes {
        /// The entries whose term the glossary does not hold, in the order of `terms`.
        adds: Vec<Entry>,
        /// The entries that replace one the glossary holds, in the order of `terms`.
        changes: Vec<Change>,
        /// The terms to delete, in the order of `remove`.
        removes: Vec<Removal>,
    },
}

/// An entry of the plan that replaces one the glossary holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The plan's entry.
    pub entry: Entry,
    /// The entry it replaces, the first the glossary holds under the same term, ignoring case.
    pub old: Entry,
}

impl Change {
    /// For each list a change compares, `aliases`, `see`, `not` and `replaces` in that order,
    /// its name, the items the entry gains and the items it loses, each in their order.
    pub fn lists(&self) -> [(&'static str, Vec<&str>, Vec<&str>); 4] {
        let (new, old) = (&self.entry, &self.old);
        [
            ("aliases", &new.aliases, &old.aliases),
            ("see", &new.see, &old.see),
            ("not", &new.not, &old.not),
            ("replaces", &new.replaces, &old.replaces),
        ]
        .map(|(name, new, old)| (name, gained(new, old), gained(old, new)))
    }
}

/// A term the plan deletes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Removal {
    /// The term as the plan writes it.
    pub term: Line,
    /// The entry it deletes, or `None` when the glossary does not hold the term.
    pub old: Option<Entry>,
}

/// The listing of the glossary changes of the stage artefact `document` (a plan, an analysis or a
/// design) against the glossary files at the base commit, `None` when they could not be read.
/// The frontmatter is read first, then the changes, then the glossary, so a plan that proposes
/// nothing never needs the glossary.
pub fn listing(document: &[u8], base: Option<&[Item]>) -> Listing {
    let Some(document) = std::str::from_utf8(document)
        .ok()
        .and_then(|text| crate::frontmatter::read(text).ok())
    else {
        return Listing::UnusablePlan;
    };
    let Some(changes) = document
        .frontmatter
        .glossary()
        .filter(|changes| !changes.is_empty())
    else {
        return Listing::NoChanges;
    };
    let Some(entries) = base.and_then(base_entries) else {
        return Listing::UnusableGlossary;
    };
    let find = |term: &str| {
        entries
            .iter()
            .find(|entry| key(entry.term.as_str()) == key(term))
            .cloned()
    };
    let mut adds = Vec::new();
    let mut changed = Vec::new();
    for entry in &changes.terms {
        match find(entry.term.as_str()) {
            None => adds.push(entry.clone()),
            Some(old) => changed.push(Change {
                entry: entry.clone(),
                old,
            }),
        }
    }
    let removes = changes
        .remove
        .iter()
        .map(|term| Removal {
            term: term.clone(),
            old: find(term.as_str()),
        })
        .collect();
    Listing::Changes {
        adds,
        changes: changed,
        removes,
    }
}

/// The Changes row of `change`.
fn change_row(change: &Change) -> String {
    let (entry, old) = (&change.entry, &change.old);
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
    for (name, gained, lost) in change.lists() {
        if !gained.is_empty() {
            row.push_str(&format!("; gains {name} {}", spans(gained.into_iter())));
        }
        if !lost.is_empty() {
            row.push_str(&format!("; loses {name} {}", spans(lost.into_iter())));
        }
    }
    row
}

/// The glossary part of the auto-approval comment for the plan `plan`, against the glossary
/// files at the base commit, `None` when they could not be read, rendered from its
/// [`listing`]: [`NO_CHANGES`], [`UNUSABLE_PLAN`], [`UNUSABLE_GLOSSARY`], or [`HEADING`], a
/// blank line and one row per change. The rows are the Adds in the order of `terms`, then the
/// Changes, then the Removes in the order of `remove`; model text in them is in code spans.
pub fn glossary_part(plan: &[u8], base: Option<&[Item]>) -> Vec<String> {
    let one = |line: &str| vec![line.to_owned()];
    let (adds, changes, removes) = match listing(plan, base) {
        Listing::UnusablePlan => return one(UNUSABLE_PLAN),
        Listing::NoChanges => return one(NO_CHANGES),
        Listing::UnusableGlossary => return one(UNUSABLE_GLOSSARY),
        Listing::Changes {
            adds,
            changes,
            removes,
        } => (adds, changes, removes),
    };
    let mut lines = vec![HEADING.to_owned(), String::new()];
    lines.extend(adds.iter().map(|entry| {
        format!(
            "- **Adds:** {} ({}): {}",
            span(entry.term.as_str()),
            kind_name(entry.kind),
            span(&entry.definition)
        )
    }));
    lines.extend(changes.iter().map(change_row));
    lines.extend(removes.iter().map(|removal| match &removal.old {
        Some(old) => format!(
            "- **Removes:** {}: {}",
            span(removal.term.as_str()),
            span(&old.definition)
        ),
        None => format!(
            "- **Removes:** {}: not in the glossary at the base commit",
            span(removal.term.as_str())
        ),
    }));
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

    #[test]
    fn the_listing_holds_the_rows_the_part_renders() {
        let plan = plan_with(
            "{terms: [{term: Bee, definition: Pushes branches., kind: domain, aliases: [the bee], \
             see: [keeper]}], remove: [steward]}",
        );
        let base = vec![Item::new(
            FILE,
            b"terms:\n  - {term: bee, definition: Pushes., kind: project, see: [floor]}\n".to_vec(),
        )];
        let Listing::Changes {
            adds,
            changes,
            removes,
        } = listing(plan.as_bytes(), Some(&base))
        else {
            panic!("not a listing of changes");
        };
        assert!(adds.is_empty());
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].old.definition, "Pushes.");
        let lists = changes[0].lists();
        assert_eq!(lists[0], ("aliases", vec!["the bee"], vec![]));
        assert_eq!(lists[1], ("see", vec!["keeper"], vec!["floor"]));
        assert_eq!(removes.len(), 1);
        assert_eq!(removes[0].term.as_str(), "steward");
        assert!(removes[0].old.is_none());
        assert_eq!(listing(plan.as_bytes(), None), Listing::UnusableGlossary);
    }
}
