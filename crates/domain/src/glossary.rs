//! The glossary: the project's vocabulary, which mintswarm maintains because its own work depends
//! on it. A small project keeps it in [`FILE`]; a large domain splits it into the `*.yaml` files
//! under [`DIR`]. Each file is a [`Glossary`], and the entries of all of them form one glossary.
//!
//! The glossary defines terms; it doesn't explain them. Longer explanations stay in the given
//! material an entry's `refs` point to. The rules that span entries (a name belongs to one
//! entry, `see`, `not` and `replaces` resolve, repository `refs` exist) are checked by [`check`];
//! the types check each entry's own shape.
//!
//! [`Changes`] are the glossary changes a stage proposes or commits: the `glossary` key of an
//! analysis, a design or a plan, and the changes file `mintswarm-runner tool glossary propose
//! --changes` reads.

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::question::null_as_default;
use crate::tenets::Line;

/// The glossary of a project that keeps one file, relative to the repository root.
pub const FILE: &str = ".mintswarm/glossary.yaml";
/// The directory of a glossary split into several files, relative to the repository root.
pub const DIR: &str = ".mintswarm/glossary";

/// Whose word a term is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum TermKind {
    /// The problem's: a word the domain uses, whatever the system.
    Domain,
    /// The system's own: a word this project coined or uses in its own sense.
    Project,
}

/// One term.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The term as it is written, in its canonical spelling and case.
    pub term: Line,
    /// Other spellings that mean the same term. Matching ignores case, so an alias that differs
    /// from the term only in case is redundant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<Line>,
    /// What it means here: a sentence or a short paragraph, never empty.
    #[schemars(length(min = 1))]
    pub definition: String,
    /// Whose word it is.
    pub kind: TermKind,
    /// Related terms, each the term or an alias of another entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub see: Vec<Line>,
    /// Terms it is easily confused with, each the term or an alias of another entry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not: Vec<Line>,
    /// Given material to read on demand: a repository path, optionally with a `#section`, or an
    /// `https://` URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    /// Names of the code that implements the concept, never locations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<String>,
    /// Retired names this term replaced. They are flagged wherever they reappear, and no entry
    /// may use one as its term or an alias.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<Line>,
}

/// One glossary file: `.mintswarm/glossary.yaml` or a file under `.mintswarm/glossary/`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Glossary")]
pub struct Glossary {
    /// The entries, in any order.
    pub terms: Vec<Entry>,
}

/// Glossary changes: entries to add or replace and terms to remove. Each list may be absent or
/// `null`, which reads as empty, as the frontmatter schema allows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    /// Entries to add, or to replace the entry with the same term.
    #[serde(default, deserialize_with = "null_as_default")]
    pub terms: Vec<Entry>,
    /// Terms to delete.
    #[serde(default, deserialize_with = "null_as_default")]
    pub remove: Vec<Line>,
}

impl Changes {
    /// Whether the changes add, replace and remove nothing.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.remove.is_empty()
    }

    /// Why the changes are unusable where the glossary schema's `minLength` refuses them: an
    /// entry with an empty definition; `None` when they are usable.
    pub fn problem(&self) -> Option<String> {
        self.terms
            .iter()
            .find(|entry| entry.definition.is_empty())
            .map(|entry| {
                format!(
                    "the glossary entry {:?} has an empty definition",
                    entry.term.as_str()
                )
            })
    }
}

/// A glossary problem: the file, the entry's term when it concerns one, and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The file, relative to the repository root.
    pub file: String,
    /// The entry's term, when the problem is an entry's.
    pub term: Option<String>,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.term {
            Some(term) => write!(f, "{}: {term}: {}", self.file, self.message),
            None => write!(f, "{}: {}", self.file, self.message),
        }
    }
}

/// A name as matching compares it: lower case.
pub fn key(name: &str) -> String {
    name.to_lowercase()
}

/// Whether a ref is a URL rather than a repository path.
fn is_url(reference: &str) -> bool {
    reference.starts_with("https://") || reference.starts_with("http://")
}

/// Whether a repository path stays inside the repository: relative, without `..`.
fn inside(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && path.split('/').all(|part| part != ".." && !part.is_empty())
}

/// What a name is in the glossary: an entry's term or alias, or a retired name an entry replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Name,
    Retired,
}

/// Checks the rules that span entries, across every file: `files` holds each file's path and
/// glossary, and `exists` says whether a repository path exists.
///
/// - Every term, alias and retired name belongs to one entry, compared ignoring case.
/// - An alias is not the entry's own term, and a retired name is no entry's term or alias.
/// - `see` and `not` each name another entry, by its term or an alias, and never a retired name.
/// - A definition is not blank.
/// - A repository `ref` (without its `#section`) is inside the repository and exists; URLs are
///   given material and are not fetched.
pub fn check(files: &[(String, Glossary)], exists: impl Fn(&str) -> bool) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut owner: BTreeMap<String, (usize, usize, Role)> = BTreeMap::new();
    let entries: Vec<(usize, usize, &Entry)> = files
        .iter()
        .enumerate()
        .flat_map(|(f, (_, glossary))| {
            glossary
                .terms
                .iter()
                .enumerate()
                .map(move |(e, entry)| (f, e, entry))
        })
        .collect();
    let report = |problems: &mut Vec<Problem>, f: usize, entry: &Entry, message: String| {
        problems.push(Problem {
            file: files[f].0.clone(),
            term: Some(entry.term.as_str().to_owned()),
            message,
        });
    };
    for &(f, e, entry) in &entries {
        let names = std::iter::once((entry.term.as_str(), Role::Name))
            .chain(entry.aliases.iter().map(|a| (a.as_str(), Role::Name)))
            .chain(entry.replaces.iter().map(|r| (r.as_str(), Role::Retired)));
        for (name, role) in names {
            match owner.get(&key(name)) {
                Some(&(of, oe, _)) if (of, oe) == (f, e) => {
                    report(&mut problems, f, entry, format!("names {name:?} twice"));
                }
                Some(&(of, oe, other_role)) => {
                    let other = files[of].1.terms[oe].term.as_str();
                    let message = match (role, other_role) {
                        (Role::Retired, Role::Name) | (Role::Name, Role::Retired) => format!(
                            "{name:?} is both a current name and a retired one (of {other})"
                        ),
                        _ => format!("{name:?} also belongs to {other}"),
                    };
                    report(&mut problems, f, entry, message);
                }
                None => {
                    owner.insert(key(name), (f, e, role));
                }
            }
        }
        if entry.definition.trim().is_empty() {
            report(&mut problems, f, entry, "has a blank definition".to_owned());
        }
    }
    for &(f, e, entry) in &entries {
        for (field, names) in [("see", &entry.see), ("not", &entry.not)] {
            for name in names {
                match owner.get(&key(name.as_str())) {
                    None => report(
                        &mut problems,
                        f,
                        entry,
                        format!(
                            "{field} names {}, which is no entry's term or alias",
                            name.as_str()
                        ),
                    ),
                    Some(&(of, oe, _)) if (of, oe) == (f, e) => report(
                        &mut problems,
                        f,
                        entry,
                        format!(
                            "{field} names {}, which is this entry itself",
                            name.as_str()
                        ),
                    ),
                    Some(&(_, _, Role::Retired)) => report(
                        &mut problems,
                        f,
                        entry,
                        format!("{field} names {}, a retired name", name.as_str()),
                    ),
                    Some(_) => {}
                }
            }
        }
        for reference in &entry.refs {
            if is_url(reference) {
                continue;
            }
            let path = reference.split('#').next().unwrap_or_default();
            if !inside(path) {
                report(
                    &mut problems,
                    f,
                    entry,
                    format!(
                        "ref {reference} is neither an https:// URL nor a path inside the repository"
                    ),
                );
            } else if !exists(path) {
                report(
                    &mut problems,
                    f,
                    entry,
                    format!("ref {reference} does not exist"),
                );
            }
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Line {
        Line::try_from(text.to_owned()).expect("a line")
    }

    fn entry(term: &str) -> Entry {
        Entry {
            term: line(term),
            aliases: Vec::new(),
            definition: format!("What {term} means."),
            kind: TermKind::Project,
            see: Vec::new(),
            not: Vec::new(),
            refs: Vec::new(),
            symbols: Vec::new(),
            replaces: Vec::new(),
        }
    }

    fn messages(terms: Vec<Entry>) -> Vec<String> {
        check(&[("g.yaml".to_owned(), Glossary { terms })], |path| {
            path == "docs/x.md"
        })
        .iter()
        .map(ToString::to_string)
        .collect()
    }

    #[test]
    fn absent_or_null_change_lists_read_as_empty() {
        for value in [
            serde_json::json!({}),
            serde_json::json!({ "terms": null, "remove": null }),
        ] {
            let changes: Changes = serde_json::from_value(value).expect("the changes read");
            assert!(changes.is_empty());
            assert_eq!(changes.problem(), None);
        }
    }

    #[test]
    fn changes_refuse_an_unknown_key_and_an_empty_definition() {
        assert!(serde_json::from_value::<Changes>(serde_json::json!({ "add": [] })).is_err());
        let mut empty = entry("bee");
        empty.definition = String::new();
        let changes = Changes {
            terms: vec![entry("keeper"), empty],
            remove: vec![line("steward")],
        };
        assert!(!changes.is_empty());
        assert_eq!(
            changes.problem().as_deref(),
            Some("the glossary entry \"bee\" has an empty definition")
        );
    }

    #[test]
    fn a_clean_glossary_has_no_problems() {
        let mut keeper = entry("keeper");
        keeper.replaces = vec![line("steward")];
        keeper.see = vec![line("Bee")];
        keeper.refs = vec![
            "docs/x.md#landing".to_owned(),
            "https://example.com/k".to_owned(),
        ];
        let mut bee = entry("bee");
        bee.not = vec![line("keeper")];
        assert!(messages(vec![keeper, bee]).is_empty());
    }

    #[test]
    fn a_name_belongs_to_one_entry() {
        let mut a = entry("plane");
        a.aliases = vec![line("control plane")];
        let b = entry("Control Plane");
        assert_eq!(
            messages(vec![a, b]),
            ["g.yaml: Control Plane: \"Control Plane\" also belongs to plane"]
        );
    }

    #[test]
    fn retired_names_are_never_current() {
        let mut keeper = entry("keeper");
        keeper.replaces = vec![line("steward")];
        let steward = entry("steward");
        let mut other = entry("other");
        other.see = vec![line("steward")];
        assert_eq!(
            messages(vec![keeper, steward, other]),
            [
                "g.yaml: steward: \"steward\" is both a current name and a retired one (of keeper)",
                "g.yaml: other: see names steward, a retired name",
            ]
        );
    }

    #[test]
    fn see_and_not_resolve_to_other_entries() {
        let mut a = entry("floor");
        a.see = vec![line("nowhere")];
        a.not = vec![line("FLOOR")];
        let found = messages(vec![a]);
        assert_eq!(
            found,
            [
                "g.yaml: floor: see names nowhere, which is no entry's term or alias",
                "g.yaml: floor: not names FLOOR, which is this entry itself",
            ]
        );
    }

    #[test]
    fn repository_refs_exist_and_stay_inside() {
        let mut a = entry("tenet");
        a.refs = vec!["docs/missing.md".to_owned(), "../outside.md".to_owned()];
        let found = messages(vec![a]);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("docs/missing.md does not exist"));
        assert!(found[1].contains("neither an https:// URL nor a path inside"));
    }

    #[test]
    fn blank_definitions_and_repeated_names_are_problems() {
        let mut a = entry("stage");
        a.definition = "  ".to_owned();
        a.aliases = vec![line("Stage")];
        let found = messages(vec![a]);
        assert_eq!(
            found,
            [
                "g.yaml: stage: names \"Stage\" twice",
                "g.yaml: stage: has a blank definition",
            ]
        );
    }
}
