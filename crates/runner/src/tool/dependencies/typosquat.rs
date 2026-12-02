//! The typosquat rule both dependency screen modes apply, the port of `screen.py`'s
//! `typosquat_of`, over the reference list `defaults/dependencies/popular-names.json` embedded at
//! build time.
//!
//! A name is a likely typosquat when, compared after lower-casing and (for crates.io, where the
//! registry treats them alike) mapping `_` to `-`, it is within Damerau-Levenshtein distance 1 of
//! a popular name (2 for names of 8 or more characters), equals one with the delimiters `-`, `_`
//! and `.` removed, or is scoped with a scope within distance 1 of a popular scope. When either
//! name is shorter than [`SHORT`] characters, only a swap of two adjacent characters counts as
//! distance 1. Only popular names are imitated; a name on either list is itself exempt, and so is
//! a scope that either list already uses.
//!
//! The list comes from [`POPULAR_NAMES`] only: nothing here reads a file or runs a process.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use serde_json::Value;

use super::advisories::Ecosystem;

/// The text of `defaults/dependencies/popular-names.json`.
pub const POPULAR_NAMES: &str =
    include_str!("../../../../../defaults/dependencies/popular-names.json");

/// The length under which a name is close to another only by a swap of two adjacent characters.
pub const SHORT: usize = 5;

/// Why a typosquat reference list cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NamesError {
    /// The text is not JSON.
    #[error("the typosquat list is not JSON")]
    NotJson,
    /// The list for `kind` and `ecosystem` is missing or holds something other than strings.
    #[error("the typosquat list has no {kind} {ecosystem} name list")]
    NoList {
        /// `popular` or `exempt`.
        kind: &'static str,
        /// The ecosystem's name in the list.
        ecosystem: &'static str,
    },
}

/// One popular name, normalised, with what the rule compares it by.
#[derive(Clone, Debug)]
struct Entry {
    /// The first spelling of the name in the popular list.
    original: String,
    /// The normalised name, as characters.
    chars: Vec<char>,
    /// The normalised name without delimiters.
    bare: String,
}

/// One ecosystem's popular and exempt names, ready for [`NameList::typosquat_of`].
#[derive(Clone, Debug)]
pub struct NameList {
    ecosystem: Ecosystem,
    /// The popular names, in the sorted order of their normalised keys.
    entries: Vec<Entry>,
    /// The normalised popular and exempt names.
    known: BTreeSet<String>,
    /// The scopes of the known names.
    known_scopes: BTreeSet<String>,
    /// The scopes of the popular names, sorted.
    popular_scopes: BTreeSet<String>,
}

impl NameList {
    /// The list for `ecosystem` over its `popular` names, the ones imitated, and its `exempt`
    /// names, which are never flagged.
    pub fn new(
        ecosystem: Ecosystem,
        popular: &[impl AsRef<str>],
        exempt: &[impl AsRef<str>],
    ) -> Self {
        let mut table = BTreeMap::new();
        for item in popular {
            let item = item.as_ref();
            table
                .entry(normal(item, ecosystem))
                .or_insert_with(|| item.to_owned());
        }
        let mut known: BTreeSet<String> = table.keys().cloned().collect();
        known.extend(exempt.iter().map(|item| normal(item.as_ref(), ecosystem)));
        let known_scopes = known
            .iter()
            .filter_map(|key| scope(key))
            .map(str::to_owned)
            .collect();
        let popular_scopes = table
            .keys()
            .filter_map(|key| scope(key))
            .map(str::to_owned)
            .collect();
        let entries = table
            .into_iter()
            .map(|(key, original)| Entry {
                original,
                chars: key.chars().collect(),
                bare: bare(&key),
            })
            .collect();
        NameList {
            ecosystem,
            entries,
            known,
            known_scopes,
            popular_scopes,
        }
    }

    /// The popular name, or `@scope/*`, that `name` likely imitates, or `None`.
    pub fn typosquat_of(&self, name: &str) -> Option<String> {
        let wanted = normal(name, self.ecosystem);
        if self.known.contains(&wanted) {
            return None;
        }
        let wanted_bare = bare(&wanted);
        if let Some(entry) = self.entries.iter().find(|entry| entry.bare == wanted_bare) {
            return Some(entry.original.clone());
        }
        let chars: Vec<char> = wanted.chars().collect();
        let mut best: Option<(usize, &Entry)> = None;
        for entry in &self.entries {
            if let Some(found) = close(&chars, &entry.chars)
                && best.is_none_or(|(least, _)| found < least)
            {
                best = Some((found, entry));
            }
        }
        if let Some((_, entry)) = best {
            return Some(entry.original.clone());
        }
        let own = scope(&wanted)?;
        if self.known_scopes.contains(own) {
            return None;
        }
        let own: Vec<char> = own.chars().collect();
        self.popular_scopes
            .iter()
            .find(|other| distance(&own, &other.chars().collect::<Vec<_>>(), 1) <= 1)
            .map(|other| format!("@{other}/*"))
    }
}

/// One ecosystem's raw lists and the rule over them.
#[derive(Clone, Debug)]
struct Lists {
    popular: Vec<String>,
    exempt: Vec<String>,
    names: NameList,
}

/// The typosquat reference list: the popular and exempt names of crates.io and npm.
#[derive(Clone, Debug)]
pub struct PopularNames {
    crates: Lists,
    npm: Lists,
}

impl PopularNames {
    /// The list from its JSON `text`, `{"popular": {"crates.io": [...], "npm": [...]}, "exempt":
    /// {...}}`; other keys are ignored.
    pub fn parse(text: &str) -> Result<Self, NamesError> {
        let data: Value = serde_json::from_str(text).map_err(|_| NamesError::NotJson)?;
        let lists = |ecosystem: Ecosystem| -> Result<Lists, NamesError> {
            let popular = names(&data, "popular", ecosystem)?;
            let exempt = names(&data, "exempt", ecosystem)?;
            let names = NameList::new(ecosystem, &popular, &exempt);
            Ok(Lists {
                popular,
                exempt,
                names,
            })
        };
        Ok(PopularNames {
            crates: lists(Ecosystem::Crates)?,
            npm: lists(Ecosystem::Npm)?,
        })
    }

    /// The rule over `ecosystem`'s popular and exempt names.
    pub fn for_ecosystem(&self, ecosystem: Ecosystem) -> &NameList {
        &self.lists(ecosystem).names
    }

    /// `ecosystem`'s popular names, as the list has them.
    pub fn popular(&self, ecosystem: Ecosystem) -> &[String] {
        &self.lists(ecosystem).popular
    }

    /// `ecosystem`'s exempt names, as the list has them.
    pub fn exempt(&self, ecosystem: Ecosystem) -> &[String] {
        &self.lists(ecosystem).exempt
    }

    fn lists(&self, ecosystem: Ecosystem) -> &Lists {
        match ecosystem {
            Ecosystem::Crates => &self.crates,
            Ecosystem::Npm => &self.npm,
        }
    }
}

/// The embedded list, parsed on first use.
static EMBEDDED: LazyLock<Result<PopularNames, NamesError>> =
    LazyLock::new(|| PopularNames::parse(POPULAR_NAMES));

/// The list embedded from [`POPULAR_NAMES`], or why it cannot be used.
pub fn embedded() -> Result<&'static PopularNames, NamesError> {
    EMBEDDED.as_ref().map_err(Clone::clone)
}

/// The `kind` list of `ecosystem` in `data`.
fn names(
    data: &Value,
    kind: &'static str,
    ecosystem: Ecosystem,
) -> Result<Vec<String>, NamesError> {
    let missing = || NamesError::NoList {
        kind,
        ecosystem: ecosystem.name(),
    };
    let found = data
        .get(kind)
        .and_then(|group| group.get(ecosystem.name()))
        .and_then(Value::as_array)
        .ok_or_else(missing)?;
    found
        .iter()
        .map(|name| name.as_str().map(str::to_owned).ok_or_else(missing))
        .collect()
}

/// `name` lower-cased, with `_` mapped to `-` for crates.io.
fn normal(name: &str, ecosystem: Ecosystem) -> String {
    let name = name.to_lowercase();
    match ecosystem {
        Ecosystem::Crates => name.replace('_', "-"),
        Ecosystem::Npm => name,
    }
}

/// `name` lower-cased without the delimiters `-`, `_` and `.`.
fn bare(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | '.'))
        .collect()
}

/// The Damerau-Levenshtein (optimal string alignment) distance of `a` and `b`, or `limit + 1`
/// when it is over `limit`.
fn distance(a: &[char], b: &[char], limit: usize) -> usize {
    if a.len().abs_diff(b.len()) > limit {
        return limit + 1;
    }
    let mut before: Vec<usize> = Vec::new();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut current = vec![0; b.len() + 1];
        current[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            current[j] = (row[j] + 1).min(current[j - 1] + 1).min(row[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                current[j] = current[j].min(before[j - 2] + 1);
            }
        }
        if current.iter().min().is_some_and(|&least| least > limit) {
            return limit + 1;
        }
        before = row;
        row = current;
    }
    let last = row[b.len()];
    if last <= limit { last } else { limit + 1 }
}

/// The scope of a scoped name, `@scope/rest`, or `None`.
fn scope(name: &str) -> Option<&str> {
    let rest = name.strip_prefix('@')?;
    rest.split_once('/').map(|(scope, _)| scope)
}

/// Whether `b` is `a` with exactly one pair of adjacent characters swapped.
fn transposed(a: &[char], b: &[char]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let apart: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
    matches!(apart[..], [first, second]
        if second == first + 1 && a[first] == b[second] && a[second] == b[first])
}

/// The edit distance of `wanted` from `key` when the rule counts it as close, or `None`.
fn close(wanted: &[char], key: &[char]) -> Option<usize> {
    if wanted.len().min(key.len()) < SHORT {
        return transposed(wanted, key).then_some(1);
    }
    let limit = if wanted.len() >= 8 { 2 } else { 1 };
    let found = distance(wanted, key, limit);
    (found <= limit).then_some(found)
}

#[cfg(test)]
mod tests;
