//! The gate selection rule: which `pipeline.gates.run` entries a change can affect, and the
//! gates.json document that carries the selection.
//!
//! [`select`] decides each gate by the first of five steps that applies, and gives one reason
//! for it:
//!
//! 1. a full run was requested: `full run requested`;
//! 2. a changed path matches `pipeline.gates.run_all` or is `.mintswarm/config.yaml`:
//!    `shared input changed: <path>`;
//! 3. the gate declares no `paths`: `no paths declared`;
//! 4. a changed path matches one of the gate's `paths`: `affected: <path> matches <glob>`;
//! 5. otherwise the gate does not run: `not affected: no changed path matches its paths`.
//!
//! Paths match globs case-insensitively. The changed paths are sorted by bytes and deduplicated
//! first, so the path a reason names is the first sorted one that matches, and the glob is the
//! gate's first in config order that matches it, whatever order the caller lists the paths in.
//! A selection in which no gate runs is an error.
//!
//! The rule does no I/O: callers read the config and the changed paths, and print the
//! [`Document`].

use std::fmt;

use mintswarm_config::{Error as ConfigError, RepoConfig, RunGate, load_repo_config};
use serde::{Deserialize, Serialize};

use crate::exit::Unusable;
use crate::glob::Glob;

/// The version of the gates.json `selection` block.
pub const PROTOCOL: u64 = 1;
/// The config whose change runs every gate, whether or not `pipeline.gates.run_all` lists it.
pub const CONFIG: &str = ".mintswarm/config.yaml";
/// The reason of every gate in a full run.
pub const FULL_RUN: &str = "full run requested";
/// The reason of a gate that declares no `paths`.
pub const NO_PATHS: &str = "no paths declared";
/// The reason of a gate no changed path selects.
pub const NOT_AFFECTED: &str = "not affected: no changed path matches its paths";

/// Whether the selection follows the diff or runs every gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Gates are selected by the changed paths.
    Diff,
    /// Every gate runs.
    All,
}

/// The parts of the config the rule reads.
#[derive(Clone, Copy, Debug)]
pub struct Gates<'a> {
    /// `pipeline.gates.run`, in config order.
    pub run: &'a [RunGate],
    /// `pipeline.gates.run_all`.
    pub run_all: &'a [String],
}

impl<'a> From<&'a RepoConfig> for Gates<'a> {
    fn from(config: &'a RepoConfig) -> Self {
        Gates {
            run: config.gates(),
            run_all: config.run_all(),
        }
    }
}

/// One `pipeline.gates.run` entry with the rule's decision on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gate {
    /// The gate's name.
    pub name: String,
    /// The gate's command.
    pub command: String,
    /// The gate's timeout, in seconds.
    pub timeout: u64,
    /// Whether the gate runs.
    pub run: bool,
    /// Why it runs or does not.
    pub reason: String,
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
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Config(unusable) => write!(f, "{unusable}"),
            Error::NoGateSelected => f.write_str("no gate selected"),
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

/// The config `bytes` read at the tree, loaded with `mintswarm_config`'s loader. A YAML failure
/// is worded from its class alone, since its message may carry the parser's own text; a schema
/// failure keeps the loader's wording.
pub fn load(bytes: &[u8]) -> Result<RepoConfig, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        Error::Config(Unusable::new(format!(
            "config: {CONFIG} at the tree is not UTF-8"
        )))
    })?;
    load_repo_config(text).map_err(|error| {
        Error::Config(Unusable::new(match error {
            ConfigError::Yaml { .. } => format!("config: {CONFIG} at the tree is not valid YAML"),
            ConfigError::Schema { .. } => format!("config: {error}"),
        }))
    })
}

/// The selection `config` gives for the `changed` paths in `mode`.
pub fn select(config: Gates<'_>, changed: &[String], mode: Mode) -> Result<Selection, Error> {
    let mut changed: Vec<&str> = changed.iter().map(String::as_str).collect();
    changed.sort_unstable();
    changed.dedup();

    let shared: Vec<Glob> = config
        .run_all
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(CONFIG))
        .map(Glob::new)
        .collect();
    let shared = changed
        .iter()
        .find(|path| shared.iter().any(|glob| glob.matches_ci(path)));

    let gates: Vec<Gate> = config
        .run
        .iter()
        .map(|gate| {
            let (run, reason) = decide(gate, &changed, shared.copied(), mode);
            Gate {
                name: gate.name.clone(),
                command: gate.command.clone(),
                timeout: gate.timeout,
                run,
                reason,
            }
        })
        .collect();
    if !gates.iter().any(|gate| gate.run) {
        return Err(Error::NoGateSelected);
    }
    Ok(Selection { gates })
}

/// Whether `gate` runs and why, given the sorted `changed` paths and the first of them that is a
/// shared input.
fn decide(gate: &RunGate, changed: &[&str], shared: Option<&str>, mode: Mode) -> (bool, String) {
    if mode == Mode::All {
        return (true, FULL_RUN.to_owned());
    }
    if let Some(path) = shared {
        return (true, format!("shared input changed: {path}"));
    }
    let globs = match gate.paths.as_deref() {
        None | Some([]) => return (true, NO_PATHS.to_owned()),
        Some(globs) => globs,
    };
    let compiled: Vec<Glob> = globs.iter().map(|glob| Glob::new(glob)).collect();
    for path in changed {
        if let Some(index) = compiled.iter().position(|glob| glob.matches_ci(path)) {
            return (true, format!("affected: {path} matches {}", globs[index]));
        }
    }
    (false, NOT_AFFECTED.to_owned())
}
