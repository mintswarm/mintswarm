//! One gate's decision, its units and its expanded command, by the steps and unit rules the
//! module root describes.

use mintswarm_config::{Crates, LIB_PACKAGES, PACKAGES, RunGate};

use super::{
    Affected, Declarations, FALLBACK, FULL_RUN, Gate, Graph, Mode, NO_LIBRARY, NO_PATHS,
    NOT_AFFECTED, ROOT_MANIFEST, Unit,
};
use crate::glob::Glob;

/// What every gate of one selection is decided on.
pub(super) struct Context<'a> {
    /// The changed paths, sorted by bytes and deduplicated.
    pub changed: &'a [&'a str],
    /// The first changed path that is a shared input.
    pub shared: Option<&'a str>,
    /// The mode.
    pub mode: Mode,
    /// Whether the root `Cargo.toml` changed.
    pub root_changed: bool,
    /// The merge base's declarations.
    pub declarations: &'a Declarations,
    /// The merge base's graph, when the selection needs it.
    pub graph: Option<&'a Graph>,
    /// The affected crates, when there is a graph.
    pub affected: Option<Vec<Affected>>,
}

/// Whether a gate runs, why, and its units.
type Decision = (bool, String, Vec<Unit>);

impl Context<'_> {
    /// `gate`, read at the tree, with the rule's decision, units and expanded command.
    pub fn gate(&self, gate: &RunGate) -> Gate {
        let declared = self.declarations.crates.get(&gate.name);
        let lib_only = gate.command.contains(LIB_PACKAGES);
        let per_crate = lib_only || gate.command.contains(PACKAGES);
        let (run, reason, units) = self.decide(gate, declared, lib_only, per_crate);
        Gate {
            name: gate.name.clone(),
            command: expand(&gate.command, &units),
            timeout: gate.timeout,
            run,
            reason,
            units,
        }
    }

    /// `per_crate` says whether the command at the tree holds a placeholder: only then does a
    /// merge-base `crates: workspace` give a unit per crate.
    fn decide(
        &self,
        gate: &RunGate,
        declared: Option<&Crates>,
        lib_only: bool,
        per_crate: bool,
    ) -> Decision {
        match self.mode {
            Mode::All => return whole(FULL_RUN.to_owned()),
            Mode::Fallback => return whole(FALLBACK.to_owned()),
            Mode::Diff => {}
        }
        let workspace = match declared {
            Some(Crates::Workspace) if per_crate => self.graph,
            _ => None,
        };
        if let Some(path) = self.shared {
            return self.every(workspace, lib_only, format!("shared input changed: {path}"));
        }
        let globs = gate.paths.as_deref().unwrap_or_default();
        if globs.is_empty() && declared.is_none() {
            return whole(NO_PATHS.to_owned());
        }
        let compiled: Vec<Glob> = globs.iter().map(|glob| Glob::new(glob)).collect();
        for path in self.changed {
            if let Some(index) = compiled.iter().position(|glob| glob.matches_ci(path)) {
                let reason = format!("affected: {path} matches {}", globs[index]);
                return self.every(workspace, lib_only, reason);
            }
        }
        if let Some(decision) =
            declared.and_then(|crates| self.by_crates(crates, lib_only, per_crate))
        {
            return decision;
        }
        (false, NOT_AFFECTED.to_owned(), Vec::new())
    }

    /// Steps 2 and 4: every member, or every library member, of a `crates: workspace` gate with
    /// a placeholder, with the step's reason; one unit with no crate after a root `Cargo.toml`
    /// change or for any other gate. A `{lib_packages}` gate of a workspace with no library
    /// member does not run, whether or not the root `Cargo.toml` changed.
    fn every(&self, workspace: Option<&Graph>, lib_only: bool, reason: String) -> Decision {
        let Some(graph) = workspace else {
            return whole(reason);
        };
        if lib_only && !graph.members().iter().any(|member| member.lib) {
            return (false, NO_LIBRARY.to_owned(), Vec::new());
        }
        if self.root_changed {
            return whole(reason);
        }
        let units: Vec<Unit> = graph
            .members()
            .iter()
            .filter(|member| member.lib || !lib_only)
            .map(|member| Unit::new(Some(&member.name), &reason))
            .collect();
        if units.is_empty() {
            return (false, NO_LIBRARY.to_owned(), units);
        }
        (true, reason, units)
    }

    /// Step 5, and 5a: the affected crates that meet the merge-base `crates`, or `None` when none
    /// is affected. A `crates: workspace` gate without a placeholder (`per_crate` false) has one
    /// unit with no crate.
    fn by_crates(&self, crates: &Crates, lib_only: bool, per_crate: bool) -> Option<Decision> {
        let graph = self.graph?;
        let affected = self.affected.as_deref()?;
        let changed_root = || format!("changed: {ROOT_MANIFEST}");
        match crates {
            Crates::Workspace if self.root_changed => {
                let names: Vec<&str> = graph
                    .members()
                    .iter()
                    .filter(|member| member.lib || !lib_only)
                    .map(|member| member.name.as_str())
                    .collect();
                if names.is_empty() {
                    return Some((false, NO_LIBRARY.to_owned(), Vec::new()));
                }
                let units = vec![Unit::new(None, &changed_root())];
                Some((true, affected_crates(&names), units))
            }
            Crates::Workspace => {
                if affected.is_empty() {
                    return None;
                }
                let units: Vec<Unit> = affected
                    .iter()
                    .filter(|crate_| crate_.lib || !lib_only)
                    .map(|crate_| Unit::new(Some(&crate_.name), &crate_.reason))
                    .collect();
                if units.is_empty() {
                    return Some((false, NO_LIBRARY.to_owned(), units));
                }
                let names: Vec<&str> = units.iter().filter_map(|u| u.krate.as_deref()).collect();
                let reason = affected_crates(&names);
                if !per_crate {
                    let units = vec![Unit::new(None, &reason)];
                    return Some((true, reason, units));
                }
                Some((true, reason, units))
            }
            Crates::List(listed) => {
                let names: Vec<&str> = listed
                    .iter()
                    .filter(|name| {
                        self.root_changed || affected.iter().any(|crate_| crate_.name == **name)
                    })
                    .map(String::as_str)
                    .collect();
                if names.is_empty() {
                    return None;
                }
                let reason = affected_crates(&names);
                let unit = if self.root_changed {
                    changed_root()
                } else {
                    reason.clone()
                };
                Some((true, reason, vec![Unit::new(None, &unit)]))
            }
        }
    }
}

/// A running gate with one unit for the whole gate.
fn whole(reason: String) -> Decision {
    let units = vec![Unit::new(None, &reason)];
    (true, reason, units)
}

/// Step 5's reason.
fn affected_crates(names: &[&str]) -> String {
    format!("affected crates: {}", names.join(", "))
}

/// `command` with its placeholders expanded for `units`, the gate's units or, once marked, its
/// uncached units: `-p <name>` for each unit, or `--workspace` when a unit has no crate; `None`
/// when it holds a placeholder and there is no unit. A command without a placeholder is kept as
/// it is.
pub(super) fn expand(command: &str, units: &[Unit]) -> Option<String> {
    if !command.contains(PACKAGES) && !command.contains(LIB_PACKAGES) {
        return Some(command.to_owned());
    }
    if units.is_empty() {
        return None;
    }
    let packages = if units.iter().any(|unit| unit.krate.is_none()) {
        "--workspace".to_owned()
    } else {
        units
            .iter()
            .filter_map(|unit| unit.krate.as_deref())
            .map(|name| format!("-p {name}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    Some(
        command
            .replace(PACKAGES, &packages)
            .replace(LIB_PACKAGES, &packages),
    )
}
