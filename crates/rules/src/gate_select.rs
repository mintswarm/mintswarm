//! The gate selection rule: which `pipeline.gates.run` entries a change can affect, which crates
//! each Rust gate runs for, and the gates.json document that carries the selection.
//!
//! [`select_from`] reads the gate list, the commands and each gate's `paths` from the config at
//! the tree, and each gate's `crates` and `pipeline.gates.crate_inputs` from the config at the
//! merge base, the [`Declarations`], with the merge base's member [`Graph`]. It decides each gate
//! by the first of six steps that applies, and gives one reason for it:
//!
//! 1. a full run was requested: `full run requested`; or, in the fallback a caller takes when the
//!    merge base has no compatible gate selection, every gate runs with [`FALLBACK`];
//! 2. a changed path matches `pipeline.gates.run_all` or is a source document of the config,
//!    one of [`Gates::sources`]: `shared input changed: <path>`;
//! 3. the gate declares no `paths` at the tree and no `crates` at the merge base:
//!    `no paths declared`;
//! 4. a changed path matches one of the gate's `paths`: `affected: <path> matches <glob>`;
//! 5. an affected crate meets the gate's merge-base `crates`: `affected crates: <names>`;
//!    - 5a. for a `{lib_packages}` command, when crates are affected but none has a library
//!      target, the gate does not run: `not affected: no affected crate has a library target`;
//! 6. otherwise the gate does not run: `not affected: no changed path or crate selects it`.
//!
//! Paths match globs case-insensitively. The changed paths are sorted by bytes and deduplicated
//! first, so the path a reason names is the first sorted one that matches, and the glob is the
//! gate's first in config order that matches it, whatever order the caller lists the paths in.
//! The affected crates and their reasons are [`Graph::affected`]'s.
//!
//! Each gate carries its [`Unit`]s, the parts that run and are reported on their own:
//!
//! - a gate with `crates: workspace` at the merge base and a placeholder at the tree has one unit
//!   per affected crate at step 5, or per affected crate with a library target for
//!   `{lib_packages}`, in [`Graph::affected`]'s order; at steps 2 and 4 it has one per member, or
//!   per library member, each with the step's reason;
//! - every other gate that runs has one unit with no crate and the gate's reason, and a gate
//!   that does not run has none;
//! - when the root `Cargo.toml` changed, a full run was requested, the selection is the
//!   fallback, or the gate holds a placeholder without `crates: workspace` at the merge base, a
//!   running gate has one unit with no crate. A root `Cargo.toml` change at step 5 makes every
//!   member, or every listed crate, affected, with the unit's reason `changed: Cargo.toml`.
//!
//! `{packages}` and `{lib_packages}` expand at every occurrence to `-p <name>` for each uncached
//! unit, or to `--workspace` when the unit has no crate. A gate with a placeholder and no unit has
//! no command; every other gate keeps its command as the tree has it.
//!
//! [`select_from`] and [`select`] compute no keys: every unit has none and is not cached.
//! [`select_keyed`] also gives every unit its gate key, or none when the unit is not cacheable,
//! by the rules [`key`] describes, reading every key rule from the merge base's declarations.
//! After the caller has looked the keys up, [`mark`] sets `cached` and `pass` on each unit a
//! recorded pass covers, and expands each command for the uncached units only; a running gate
//! whose units are all cached has no command (N11).
//!
//! The graph decides only in diff mode and only when the merge base declares any `crates` or
//! `crate_inputs` ([`needs_graph`]); then a missing graph, and a declared crate name that is no
//! member, are errors. A selection in which no gate runs is an error.
//!
//! The rule does no I/O: callers read the configs, the changed paths and the metadata, and print
//! the [`Document`].

mod expand;
mod graph;
pub mod key;

pub use graph::{Affected, Graph, Member};
pub use key::{Input, KEY_RULE, Keying, ProbeStatus, Toolchain};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use mintswarm_config::{Crates, Error as ConfigError, RepoConfig, RunGate, load_repo_config};
use serde::{Deserialize, Serialize};

use crate::exit::Unusable;
use crate::glob::Glob;

/// The version of the gates.json `selection` block.
pub const PROTOCOL: u64 = 2;
/// The reason of every gate in a full run.
pub const FULL_RUN: &str = "full run requested";
/// The reason of every gate in the fallback: the merge base has no gate selection the caller
/// can run.
pub const FALLBACK: &str = "full run: the merge base has no compatible gate selection";
/// The reason of a gate that declares no `paths`.
pub const NO_PATHS: &str = "no paths declared";
/// The reason of a gate no changed path or crate selects: step 6.
pub const NOT_AFFECTED: &str = "not affected: no changed path or crate selects it";
/// The reason of a `{lib_packages}` gate whose affected crates have no library target: step 5a.
pub const NO_LIBRARY: &str = "not affected: no affected crate has a library target";
/// The root manifest, whose change runs every `crates` gate over the whole workspace.
pub const ROOT_MANIFEST: &str = "Cargo.toml";

/// Whether the selection follows the diff or runs every gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Gates are selected by the changed paths.
    Diff,
    /// Every gate runs.
    All,
    /// Every gate runs, because the merge base has no compatible gate selection.
    Fallback,
}

/// The parts of the config the rule reads.
#[derive(Clone, Copy, Debug)]
pub struct Gates<'a> {
    /// `pipeline.gates.run`, in config order.
    pub run: &'a [RunGate],
    /// `pipeline.gates.run_all`.
    pub run_all: &'a [String],
    /// The paths of the config's source documents, whose change runs every gate whether or not
    /// `pipeline.gates.run_all` lists them.
    pub sources: &'a [String],
}

impl<'a> Gates<'a> {
    /// The parts of `config` the rule reads, with the paths of its source documents `sources`.
    pub fn new(config: &'a RepoConfig, sources: &'a [String]) -> Self {
        Gates {
            run: config.gates(),
            run_all: config.run_all(),
            sources,
        }
    }
}

/// What the merge base declares: for the crate graph, each gate's `crates`, by gate name, and
/// `pipeline.gates.crate_inputs`; for the gate keys, each gate's `paths`, the gate names, the
/// `cache: false` gates, `pipeline.gates.run_all` and `pipeline.gates.toolchain`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declarations {
    /// `pipeline.gates.run[].crates`, by gate name, for the gates that declare it.
    pub crates: BTreeMap<String, Crates>,
    /// `pipeline.gates.crate_inputs`, by crate name.
    pub crate_inputs: BTreeMap<String, Vec<String>>,
    /// `pipeline.gates.run[].paths`, by gate name, for the gates that declare it.
    pub paths: BTreeMap<String, Vec<String>>,
    /// The name of every `pipeline.gates.run` entry.
    pub names: BTreeSet<String>,
    /// The names of the `pipeline.gates.run` entries with `cache: false`.
    pub uncached: BTreeSet<String>,
    /// `pipeline.gates.run_all`.
    pub run_all: Vec<String>,
    /// `pipeline.gates.toolchain`, the toolchain probe commands in config order.
    pub toolchain: Vec<String>,
}

impl From<&RepoConfig> for Declarations {
    fn from(config: &RepoConfig) -> Self {
        let gates = config.gates();
        Declarations {
            crates: gates
                .iter()
                .filter_map(|gate| Some((gate.name.clone(), gate.crates.clone()?)))
                .collect(),
            crate_inputs: config.crate_inputs().clone(),
            paths: gates
                .iter()
                .filter_map(|gate| Some((gate.name.clone(), gate.paths.clone()?)))
                .collect(),
            names: gates.iter().map(|gate| gate.name.clone()).collect(),
            uncached: gates
                .iter()
                .filter(|gate| !gate.cache)
                .map(|gate| gate.name.clone())
                .collect(),
            run_all: config.run_all().to_vec(),
            toolchain: config.toolchain().to_vec(),
        }
    }
}

impl Declarations {
    /// Whether nothing is declared for the crate graph: no `crates` and no `crate_inputs`,
    /// whatever else is declared.
    pub fn is_empty(&self) -> bool {
        self.crates.is_empty() && self.crate_inputs.is_empty()
    }
}

/// What the rule reads at the merge base: the declarations and, when they need it, the graph.
#[derive(Clone, Copy, Debug)]
pub struct Base<'a> {
    /// The merge base's declarations.
    pub declarations: &'a Declarations,
    /// The merge base's member graph, when it was read.
    pub graph: Option<&'a Graph>,
}

/// A recorded pass: the head it was recorded at and when.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pass {
    /// The head commit the pass was recorded at.
    pub head: String,
    /// When it was recorded, `YYYY-MM-DDTHH:MM:SSZ`.
    pub recorded_at: String,
}

/// One part of a gate that runs and is reported on its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// The crate the unit runs for, or `None` for the whole gate.
    #[serde(rename = "crate")]
    pub krate: Option<String>,
    /// Why the unit runs.
    pub reason: String,
    /// The unit's gate key, or `None` when the unit is not cacheable or no `--cache` was given.
    pub key: Option<String>,
    /// Whether a recorded pass covers the unit, which then carries it in `pass`.
    pub cached: bool,
    /// The recorded pass that covers the unit; absent when none does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass: Option<Pass>,
}

impl Unit {
    /// An uncached unit for `krate`, or for the whole gate.
    fn new(krate: Option<&str>, reason: &str) -> Unit {
        Unit {
            krate: krate.map(str::to_owned),
            reason: reason.to_owned(),
            key: None,
            cached: false,
            pass: None,
        }
    }
}

/// One `pipeline.gates.run` entry with the rule's decision on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gate {
    /// The gate's name.
    pub name: String,
    /// The gate's command, its placeholders expanded; `None` when it holds a placeholder and has
    /// no unit to run.
    pub command: Option<String>,
    /// The gate's timeout, in seconds.
    pub timeout: u64,
    /// Whether the gate runs.
    pub run: bool,
    /// Why it runs or does not.
    pub reason: String,
    /// The units that run, none when the gate does not.
    pub units: Vec<Unit>,
}

/// Every `pipeline.gates.run` entry, in config order, with the rule's decision on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    /// The gates.
    pub gates: Vec<Gate>,
}

/// The gates.json `selection` block: what the selection was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    /// [`PROTOCOL`].
    pub protocol: u64,
    /// The base commit.
    pub base: String,
    /// The merge base of base and head.
    pub merge_base: String,
    /// The head commit.
    pub head: String,
    /// The commit the config was read at.
    pub tree: String,
    /// The mode.
    pub mode: Mode,
    /// The number of distinct changed paths.
    pub changed: u64,
    /// `used`, or `off: <reason>`.
    pub cache: String,
}

/// The gates.json document: the gates and the `selection` block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    /// Every `pipeline.gates.run` entry, in config order, with the rule's decision.
    pub gates: Vec<Gate>,
    /// What the selection was made from.
    pub selection: Header,
}

/// Why the rule gives no selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The config at the tree does not load.
    Config(Unusable),
    /// No gate runs.
    NoGateSelected,
    /// The merge base declares crates in diff mode, and no graph was read.
    CheckoutNeeded,
    /// A merge-base declaration names a crate that is no member of the merge base's workspace.
    UnknownCrate {
        /// The crate name.
        name: String,
        /// Where it is declared: `pipeline.gates.run <gate> crates` or
        /// `pipeline.gates.crate_inputs`.
        place: String,
    },
    /// The metadata does not give a member graph.
    Metadata(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Config(unusable) => write!(f, "{unusable}"),
            Error::NoGateSelected => f.write_str("no gate selected"),
            Error::CheckoutNeeded => {
                f.write_str("the merge base declares crates, so the selection needs --checkout")
            }
            Error::UnknownCrate { name, place } => write!(
                f,
                "{place} at the merge base names {name}, which is no member of its workspace"
            ),
            Error::Metadata(detail) => write!(f, "metadata: {detail}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<Error> for Unusable {
    fn from(error: Error) -> Self {
        match error {
            Error::Config(unusable) => unusable,
            other => Unusable::new(other.to_string()),
        }
    }
}

/// The config `bytes` read from `path` at the tree, loaded with `mintswarm_config`'s loader. A
/// YAML failure is worded from its class alone, since its message may carry the parser's own
/// text; a schema failure names the place and keeps the loader's wording after it.
pub fn load(path: &str, bytes: &[u8]) -> Result<RepoConfig, Error> {
    load_at(path, bytes, "the tree")
}

/// The declarations of the config `bytes` read from `path` at the merge base, or none when the
/// merge base has no config. A config that does not load is an error worded as [`load`] words
/// it, naming the merge base.
pub fn load_at_merge_base(path: &str, bytes: Option<&[u8]>) -> Result<Declarations, Error> {
    match bytes {
        None => Ok(Declarations::default()),
        Some(bytes) => Ok(Declarations::from(&load_at(path, bytes, "the merge base")?)),
    }
}

fn load_at(path: &str, bytes: &[u8], at: &str) -> Result<RepoConfig, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        Error::Config(Unusable::new(format!(
            "config: {path} at {at} is not UTF-8"
        )))
    })?;
    load_repo_config(text).map_err(|error| {
        Error::Config(Unusable::new(match error {
            ConfigError::Yaml { .. } => format!("config: {path} at {at} is not valid YAML"),
            ConfigError::Schema { .. } => format!("config: {path} at {at}: {error}"),
        }))
    })
}

/// Whether the selection in `mode` needs the merge base's graph: in diff mode, when the merge
/// base declares any `crates` or `crate_inputs`.
pub fn needs_graph(declarations: &Declarations, mode: Mode) -> bool {
    mode == Mode::Diff && !declarations.is_empty()
}

/// The selection `config` gives for the `changed` paths in `mode`, with nothing declared at the
/// merge base.
pub fn select(config: Gates<'_>, changed: &[String], mode: Mode) -> Result<Selection, Error> {
    let declarations = Declarations::default();
    select_from(
        config,
        Base {
            declarations: &declarations,
            graph: None,
        },
        changed,
        mode,
    )
}

/// The selection `config`, read at the tree, gives with `base`, read at the merge base, for the
/// `changed` paths in `mode`.
pub fn select_from(
    config: Gates<'_>,
    base: Base<'_>,
    changed: &[String],
    mode: Mode,
) -> Result<Selection, Error> {
    let graph = if needs_graph(base.declarations, mode) {
        let graph = base.graph.ok_or(Error::CheckoutNeeded)?;
        check_names(base.declarations, graph)?;
        Some(graph)
    } else {
        None
    };
    let mut changed: Vec<&str> = changed.iter().map(String::as_str).collect();
    changed.sort_unstable();
    changed.dedup();

    let shared: Vec<Glob> = config
        .run_all
        .iter()
        .chain(config.sources)
        .map(|glob| Glob::new(glob))
        .collect();
    let shared = changed
        .iter()
        .find(|path| shared.iter().any(|glob| glob.matches_ci(path)));
    let root = Glob::new(ROOT_MANIFEST);
    let context = expand::Context {
        changed: &changed,
        shared: shared.copied(),
        mode,
        root_changed: changed.iter().any(|path| root.matches_ci(path)),
        declarations: base.declarations,
        graph,
        affected: graph.map(|graph| graph.affected(&changed, &base.declarations.crate_inputs)),
    };

    let gates: Vec<Gate> = config.run.iter().map(|gate| context.gate(gate)).collect();
    if !gates.iter().any(|gate| gate.run) {
        return Err(Error::NoGateSelected);
    }
    Ok(Selection { gates })
}

/// The selection [`select_from`] gives, with every unit's gate key, or `None` where the unit is
/// not cacheable, from `keying`, by the rules [`key`] describes.
pub fn select_keyed(
    config: Gates<'_>,
    base: Base<'_>,
    changed: &[String],
    mode: Mode,
    keying: &Keying<'_>,
) -> Result<Selection, Error> {
    let mut selection = select_from(config, base, changed, mode)?;
    key::assign(&mut selection, config, base, changed, mode, keying);
    Ok(selection)
}

/// Marks each unit of `selection` whose key has a recorded pass in `passes` as cached, with
/// that pass, and expands each gate's command, read at the tree in `config`, for its uncached
/// units only. A running gate whose units are all cached has no command (N11). `selection` is
/// the one [`select_keyed`] gave for `config`.
pub fn mark(selection: &mut Selection, config: Gates<'_>, passes: &BTreeMap<String, Pass>) {
    for (gate, entry) in selection.gates.iter_mut().zip(config.run) {
        for unit in &mut gate.units {
            if let Some(pass) = unit.key.as_ref().and_then(|key| passes.get(key)) {
                unit.cached = true;
                unit.pass = Some(pass.clone());
            }
        }
        if !gate.units.iter().any(|unit| unit.cached) {
            continue;
        }
        let uncached: Vec<Unit> = gate
            .units
            .iter()
            .filter(|unit| !unit.cached)
            .cloned()
            .collect();
        gate.command = if gate.run && uncached.is_empty() {
            None
        } else {
            expand::expand(&entry.command, &uncached)
        };
    }
}

/// Every crate name the merge base declares names a member of `graph`.
fn check_names(declarations: &Declarations, graph: &Graph) -> Result<(), Error> {
    for (gate, crates) in &declarations.crates {
        if let Crates::List(names) = crates
            && let Some(name) = names.iter().find(|name| graph.member(name).is_none())
        {
            return Err(Error::UnknownCrate {
                name: name.clone(),
                place: format!("pipeline.gates.run {gate} crates"),
            });
        }
    }
    if let Some(name) = declarations
        .crate_inputs
        .keys()
        .find(|name| graph.member(name).is_none())
    {
        return Err(Error::UnknownCrate {
            name: name.clone(),
            place: "pipeline.gates.crate_inputs".to_owned(),
        });
    }
    Ok(())
}
