//! The merge base's Cargo member graph and the crates a change affects in it.
//!
//! [`Graph::from_metadata`] reads the bytes `cargo metadata --format-version 1 --no-deps` prints.
//! Each workspace member has a name, a directory relative to `workspace_root`, a library flag,
//! set when one of its targets has the kind `lib`, `rlib` or `proc-macro`, and an edge to every
//! member that one of its dependencies names by `path`, whether a normal, build or dev
//! dependency.
//!
//! [`Graph::affected`] gives the affected crates of a change:
//!
//! - **Attribution.** A changed path goes to the member whose directory, matched as the glob
//!   `<dir>/**` case-insensitively, is the longest that matches it. A member whose directory is
//!   `workspace_root` itself matches as `**`, at the lowest precedence, so any other member's
//!   directory wins over it. A member's `Cargo.toml` is a path in its directory like any other.
//!   A changed path also goes to every member whose `crate_inputs` globs match it.
//! - **Closure.** Every member that reaches an attributed member over the edges is affected
//!   too, each once; a cycle of dev dependencies ends there.
//! - **Order.** Attributed members come first, by name; then the members one edge further,
//!   by name; and so on.
//! - **Reasons.** An attributed member's reason is `changed: <path>`, the first changed path in
//!   byte order in its directory, or otherwise `inputs: <path> matches <glob>`, the first path in
//!   byte order that one of its `crate_inputs` globs matches, with the first such glob in config
//!   order. Any other affected member's reason is `depends on <member>`, the first by name of its
//!   dependencies one edge closer to the change.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::Error;
use crate::glob::Glob;

/// The target kinds that make a library.
const LIBRARY_KINDS: [&str; 3] = ["lib", "rlib", "proc-macro"];

/// One workspace member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// The package name.
    pub name: String,
    /// Its directory relative to `workspace_root`, with `/` separators; empty for a package at
    /// the root.
    pub dir: String,
    /// Whether it has a library target.
    pub lib: bool,
    /// The names of the members it depends on, by name, each once.
    pub dependencies: Vec<String>,
}

/// One affected crate, with why it is affected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Affected {
    /// The member's name.
    pub name: String,
    /// Whether it has a library target.
    pub lib: bool,
    /// `changed: <path>`, `inputs: <path> matches <glob>` or `depends on <member>`.
    pub reason: String,
}

/// The workspace members of the merge base and their edges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    /// The members, by name.
    members: Vec<Member>,
    /// For each member, by index, the indices of the members that depend on it.
    dependents: Vec<Vec<usize>>,
}

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_members: Vec<String>,
    workspace_root: PathBuf,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    id: String,
    manifest_path: PathBuf,
    #[serde(default)]
    targets: Vec<Target>,
    #[serde(default)]
    dependencies: Vec<Dependency>,
}

#[derive(Deserialize)]
struct Target {
    #[serde(default)]
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct Dependency {
    #[serde(default)]
    path: Option<PathBuf>,
}

/// A metadata error.
fn malformed(detail: impl Into<String>) -> Error {
    Error::Metadata(detail.into())
}

impl Graph {
    /// The graph `cargo metadata --format-version 1 --no-deps` printed as `bytes`. JSON that is
    /// not such a document, a member listed twice or missing from `packages`, two members with
    /// one name, and a member outside `workspace_root` are errors.
    pub fn from_metadata(bytes: &[u8]) -> Result<Graph, Error> {
        let metadata: Metadata = serde_json::from_slice(bytes)
            .map_err(|_| malformed("cargo metadata did not print a metadata document"))?;
        let mut ids = BTreeSet::new();
        let mut found: Vec<(&Package, String, PathBuf)> = Vec::new();
        for id in &metadata.workspace_members {
            if !ids.insert(id.as_str()) {
                return Err(malformed(format!("workspace member {id} is listed twice")));
            }
            let package = metadata
                .packages
                .iter()
                .find(|package| package.id == *id)
                .ok_or_else(|| malformed(format!("workspace member {id} has no package")))?;
            let dir = package
                .manifest_path
                .parent()
                .ok_or_else(|| malformed(format!("{} has no manifest directory", package.name)))?;
            let relative = dir
                .strip_prefix(&metadata.workspace_root)
                .map_err(|_| {
                    malformed(format!(
                        "workspace member {} is outside the workspace root",
                        package.name
                    ))
                })?
                .to_str()
                .ok_or_else(|| {
                    malformed(format!("the directory of {} is not UTF-8", package.name))
                })?
                .to_owned();
            found.push((package, relative, dir.to_owned()));
        }
        found.sort_by(|a, b| a.0.name.cmp(&b.0.name));
        if let Some(pair) = found
            .windows(2)
            .find(|pair| pair[0].0.name == pair[1].0.name)
        {
            return Err(malformed(format!(
                "two workspace members are named {}",
                pair[0].0.name
            )));
        }

        let by_dir: BTreeMap<&Path, usize> = found
            .iter()
            .enumerate()
            .map(|(index, (_, _, dir))| (dir.as_path(), index))
            .collect();
        let mut dependents = vec![Vec::new(); found.len()];
        let mut members = Vec::with_capacity(found.len());
        for (index, (package, dir, _)) in found.iter().enumerate() {
            let mut dependencies = BTreeSet::new();
            for dependency in &package.dependencies {
                let Some(target) = dependency
                    .path
                    .as_deref()
                    .and_then(|path| by_dir.get(path).copied())
                else {
                    continue;
                };
                if target != index && dependencies.insert(target) {
                    dependents[target].push(index);
                }
            }
            members.push(Member {
                name: package.name.clone(),
                dir: dir.clone(),
                lib: package.targets.iter().any(|target| {
                    target
                        .kind
                        .iter()
                        .any(|kind| LIBRARY_KINDS.contains(&kind.as_str()))
                }),
                dependencies: dependencies
                    .into_iter()
                    .map(|target| found[target].0.name.clone())
                    .collect(),
            });
        }
        for list in &mut dependents {
            list.sort_unstable();
        }
        Ok(Graph {
            members,
            dependents,
        })
    }

    /// The members, by name.
    pub fn members(&self) -> &[Member] {
        &self.members
    }

    /// The member named `name`.
    pub fn member(&self, name: &str) -> Option<&Member> {
        self.index(name).map(|index| &self.members[index])
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.members
            .binary_search_by(|member| member.name.as_str().cmp(name))
            .ok()
    }

    /// The member a changed `path` belongs to by directory: the longest member directory that
    /// matches it, a root package last.
    fn owner(&self, path: &str, dirs: &[(usize, Glob)]) -> Option<usize> {
        dirs.iter()
            .find(|(_, glob)| glob.matches_ci(path))
            .map(|(index, _)| *index)
    }

    /// The crates the sorted, deduplicated `changed` paths affect, with `crate_inputs` read at
    /// the merge base, in the order and with the reasons the module describes. A `crate_inputs`
    /// name that is no member attributes nothing; the caller refuses it first.
    pub fn affected(
        &self,
        changed: &[&str],
        crate_inputs: &BTreeMap<String, Vec<String>>,
    ) -> Vec<Affected> {
        // Longest directory first; equal lengths cannot both match one path unless equal, and
        // members have distinct directories. The root package's empty directory sorts last.
        let mut dirs: Vec<(usize, Glob)> = self
            .members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                let pattern = if member.dir.is_empty() {
                    "**".to_owned()
                } else {
                    format!("{}/**", member.dir)
                };
                (index, Glob::new(&pattern))
            })
            .collect();
        dirs.sort_by_key(|(index, _)| std::cmp::Reverse(self.members[*index].dir.len()));

        let mut reasons: Vec<Option<String>> = vec![None; self.members.len()];
        for path in changed {
            if let Some(index) = self.owner(path, &dirs)
                && reasons[index].is_none()
            {
                reasons[index] = Some(format!("changed: {path}"));
            }
        }
        for (name, globs) in crate_inputs {
            let Some(index) = self.index(name) else {
                continue;
            };
            if reasons[index].is_some() {
                continue;
            }
            let compiled: Vec<Glob> = globs.iter().map(|glob| Glob::new(glob)).collect();
            reasons[index] = changed.iter().find_map(|path| {
                compiled
                    .iter()
                    .position(|glob| glob.matches_ci(path))
                    .map(|at| format!("inputs: {path} matches {}", globs[at]))
            });
        }

        let mut visited: Vec<bool> = reasons.iter().map(Option::is_some).collect();
        let mut level: Vec<usize> = (0..self.members.len())
            .filter(|&index| visited[index])
            .collect();
        let mut affected = Vec::new();
        while !level.is_empty() {
            for &index in &level {
                let member = &self.members[index];
                affected.push(Affected {
                    name: member.name.clone(),
                    lib: member.lib,
                    reason: reasons[index].take().unwrap_or_default(),
                });
            }
            let mut next = Vec::new();
            // `level` is by name, so the first member to reach a dependent is the first by name.
            for &index in &level {
                for &dependent in &self.dependents[index] {
                    if !visited[dependent] {
                        visited[dependent] = true;
                        reasons[dependent] =
                            Some(format!("depends on {}", self.members[index].name));
                        next.push(dependent);
                    }
                }
            }
            next.sort_unstable();
            level = next;
        }
        affected
    }
}
