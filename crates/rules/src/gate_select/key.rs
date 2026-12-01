//! The gate key of a unit, key rule [`KEY_RULE`]: `sha256:` followed by the hex SHA-256 of the
//! [`canonical`] JSON of the unit's command, its crate, its input set at the head, the object
//! format and the [`Toolchain`].
//!
//! Every rule reads the merge base's [`Declarations`]. A unit's input set is every head entry
//! whose path matches, case-insensitively as selection compares paths, one of three sources:
//!
//! 1. the gate's merge-base `paths`;
//! 2. for a crate unit, or a `crates: [list]` gate, the directory (`<dir>/**`) and the
//!    `crate_inputs` of every member in the merge-base forward closure of its crates;
//! 3. the merge base's `pipeline.gates.run_all`.
//!
//! [`CONFIG`] is kept only when source 1 matches it, so the config enters a key only through an
//! explicit `paths` declaration (N8). Blob ids are git's content hashes; no modification time is
//! read.
//!
//! A unit has no key when:
//!
//! - the mode is not `diff`;
//! - the tree's `run_all`, `crate_inputs` or `toolchain` differ from the merge base's;
//! - its gate's name is not at the merge base, or the gate is `cache: false` there;
//! - the gate declares neither `paths` nor `crates` there;
//! - the gate's tree `paths`, `crates` or `cache` differ from its merge-base entry;
//! - the tree command holds a placeholder and the unit has no crate (N9, a root `Cargo.toml`
//!   change, a full run);
//! - the merge base declares `crates: workspace` and the tree command holds no placeholder;
//! - the gate declares `crates` and the root `Cargo.toml` changed;
//! - a member in the unit's closure has a changed `<dir>/Cargo.toml`;
//! - its input set holds a symbolic link (mode `120000`): an entry `p` counts as matched when
//!   `p` or `p/` followed by a sentinel name matches a source glob, so a directory link reached
//!   through a glob such as `shared/**` is caught.
//!
//! Any change to [`canonical`]'s form, to [`probe_hash`]'s encoding or to these rules bumps
//! [`KEY_RULE`].

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_config::{Crates, LIB_PACKAGES, PACKAGES, RunGate};
use sha2::{Digest, Sha256};

use super::{Base, CONFIG, Declarations, Gates, Graph, Mode, ROOT_MANIFEST, Selection, Unit};
use crate::glob::Glob;

/// The version of the key rule, the canonical JSON's `key_rule`.
pub const KEY_RULE: u64 = 1;

/// The git mode of a symbolic link.
const SYMLINK: u32 = 0o120_000;

/// The name a symbolic link's path is extended with to see whether a glob reaches through it.
const SENTINEL: &str = ".msw-sentinel";

/// One entry of the head's tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    /// Its path, with `/` separators.
    pub path: String,
    /// Its git mode, for example `0o100644`.
    pub mode: u32,
    /// Its blob id, or a gitlink's commit id.
    pub blob: String,
}

/// How a toolchain probe ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeStatus {
    /// It exited with this code.
    Exited(i32),
    /// A signal ended it.
    Signalled,
    /// It did not split or did not start.
    NotStarted,
    /// It ran past its deadline.
    TimedOut,
    /// It printed more than its limit on stdout or stderr.
    OutputOverLimit,
    /// Reading its stdout or stderr failed.
    ReadFailed,
}

/// The toolchain part of every key: the host and each probe with its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    /// `<os>-<arch>`, for example `linux-x86_64`.
    pub host: String,
    /// Each probe command of the merge base's `pipeline.gates.toolchain`, in config order, with
    /// its [`probe_hash`].
    pub probes: Vec<(String, String)>,
}

/// What the keys are computed from, besides the merge base's declarations.
#[derive(Clone, Copy, Debug)]
pub struct Keying<'a> {
    /// Every entry of the head's tree.
    pub inputs: &'a [Input],
    /// The repository's object format, `sha1` or `sha256`.
    pub object_format: &'a str,
    /// The host and the merge base's probes with their hashes.
    pub toolchain: &'a Toolchain,
    /// `pipeline.gates.crate_inputs` at the tree.
    pub tree_crate_inputs: &'a BTreeMap<String, Vec<String>>,
    /// `pipeline.gates.toolchain` at the tree.
    pub tree_toolchain: &'a [String],
}

/// `sha256:` and the hex SHA-256 of `bytes`.
fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(7 + 2 * digest.len());
    text.push_str("sha256:");
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// A probe's hash: `sha256:` and the hex SHA-256 of `status <s>\n`, `stdout <len>\n`, the stdout
/// bytes, `stderr <len>\n` and the stderr bytes, where `<s>` is `exit N`, `signal`,
/// `not started`, `timed out`, `output over limit` or `read failed`. Both outputs are taken as
/// empty for the last four.
pub fn probe_hash(status: ProbeStatus, stdout: &[u8], stderr: &[u8]) -> String {
    let (status, stdout, stderr) = match status {
        ProbeStatus::Exited(code) => (format!("exit {code}"), stdout, stderr),
        ProbeStatus::Signalled => ("signal".to_owned(), stdout, stderr),
        ProbeStatus::NotStarted => ("not started".to_owned(), &[][..], &[][..]),
        ProbeStatus::TimedOut => ("timed out".to_owned(), &[][..], &[][..]),
        ProbeStatus::OutputOverLimit => ("output over limit".to_owned(), &[][..], &[][..]),
        ProbeStatus::ReadFailed => ("read failed".to_owned(), &[][..], &[][..]),
    };
    let mut bytes = format!("status {status}\nstdout {}\n", stdout.len()).into_bytes();
    bytes.extend_from_slice(stdout);
    bytes.extend_from_slice(format!("stderr {}\n", stderr.len()).as_bytes());
    bytes.extend_from_slice(stderr);
    sha256(&bytes)
}

/// `text` as a JSON string.
fn quoted(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// The canonical JSON of a unit: compact, keys in byte order, written by hand so that no serde
/// setting can change it:
///
/// `{"command":…,"inputs":[[path,"100644",blob],…],"key_rule":1,"object_format":…,`
/// `"toolchain":{"host":…,"probes":[[command,hash],…]},"unit":…}`
///
/// The inputs are sorted by path bytes and deduplicated by path, each mode written as a six-digit
/// octal string; the probes keep their order; `unit` is the crate name or `null`.
pub fn canonical(
    command: &str,
    unit: Option<&str>,
    inputs: &[&Input],
    object_format: &str,
    toolchain: &Toolchain,
) -> String {
    let mut inputs = inputs.to_vec();
    inputs.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    inputs.dedup_by(|a, b| a.path == b.path);
    let inputs: Vec<String> = inputs
        .iter()
        .map(|input| {
            format!(
                "[{},\"{:06o}\",{}]",
                quoted(&input.path),
                input.mode,
                quoted(&input.blob)
            )
        })
        .collect();
    let probes: Vec<String> = toolchain
        .probes
        .iter()
        .map(|(command, hash)| format!("[{},{}]", quoted(command), quoted(hash)))
        .collect();
    format!(
        "{{\"command\":{},\"inputs\":[{}],\"key_rule\":{KEY_RULE},\"object_format\":{},\"toolchain\":{{\"host\":{},\"probes\":[{}]}},\"unit\":{}}}",
        quoted(command),
        inputs.join(","),
        quoted(object_format),
        quoted(&toolchain.host),
        probes.join(","),
        unit.map_or_else(|| "null".to_owned(), quoted),
    )
}

/// The gate key of a unit's [`canonical`] JSON.
pub fn key(canonical: &str) -> String {
    sha256(canonical.as_bytes())
}

/// Sets the key of every unit of `selection`, which [`super::select_from`] gave for `config`,
/// `base`, `changed` and `mode`, by the rules the module describes; a unit that is not cacheable
/// keeps `None`.
pub(super) fn assign(
    selection: &mut Selection,
    config: Gates<'_>,
    base: Base<'_>,
    changed: &[String],
    mode: Mode,
    keying: &Keying<'_>,
) {
    let declarations = base.declarations;
    if mode != Mode::Diff
        || config.run_all != declarations.run_all.as_slice()
        || keying.tree_crate_inputs != &declarations.crate_inputs
        || keying.tree_toolchain != declarations.toolchain.as_slice()
    {
        return;
    }
    let root = Glob::new(ROOT_MANIFEST);
    let rules = Rules {
        declarations,
        graph: base.graph,
        changed,
        root_changed: changed.iter().any(|path| root.matches_ci(path)),
        run_all: declarations
            .run_all
            .iter()
            .map(|glob| Glob::new(glob))
            .collect(),
        config: Glob::new(CONFIG),
        keying,
    };
    for (gate, entry) in selection.gates.iter_mut().zip(config.run) {
        if !rules.cacheable(entry) {
            continue;
        }
        for unit in &mut gate.units {
            unit.key = rules.unit_key(entry, unit);
        }
    }
}

/// What every unit's key is decided on.
struct Rules<'a> {
    declarations: &'a Declarations,
    graph: Option<&'a Graph>,
    changed: &'a [String],
    root_changed: bool,
    run_all: Vec<Glob>,
    config: Glob,
    keying: &'a Keying<'a>,
}

impl Rules<'_> {
    /// Whether `gate`, read at the tree, may have keyed units: it is at the merge base, not
    /// `cache: false` there, declares `paths` or `crates` there, and its tree `paths`, `crates`
    /// and `cache` equal the merge base's.
    fn cacheable(&self, gate: &RunGate) -> bool {
        let declarations = self.declarations;
        let name = &gate.name;
        let paths = declarations.paths.get(name);
        let crates = declarations.crates.get(name);
        declarations.names.contains(name)
            && !declarations.uncached.contains(name)
            && (paths.is_some() || crates.is_some())
            && gate.paths.as_ref() == paths
            && gate.crates.as_ref() == crates
            && gate.cache
    }

    /// The key of `unit` of the cacheable `gate`, or `None` when the unit is not cacheable.
    fn unit_key(&self, gate: &RunGate, unit: &Unit) -> Option<String> {
        let placeholder = gate.command.contains(PACKAGES) || gate.command.contains(LIB_PACKAGES);
        let crates = self.declarations.crates.get(&gate.name);
        if placeholder && unit.krate.is_none() {
            return None;
        }
        if matches!(crates, Some(Crates::Workspace)) && !placeholder {
            return None;
        }
        if crates.is_some() && self.root_changed {
            return None;
        }
        let roots: Vec<&str> = match (unit.krate.as_deref(), crates) {
            (Some(krate), _) => vec![krate],
            (None, Some(Crates::List(names))) => names.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        };
        let closure = self.closure(&roots)?;

        let mut own: Vec<Glob> = Vec::new();
        if let Some(paths) = self.declarations.paths.get(&gate.name) {
            own.extend(paths.iter().map(|glob| Glob::new(glob)));
        }
        let mut implicit: Vec<Glob> = Vec::new();
        for dir in &closure {
            let manifest = if dir.is_empty() {
                ROOT_MANIFEST.to_owned()
            } else {
                format!("{dir}/{ROOT_MANIFEST}")
            };
            let manifest = Glob::new(&manifest);
            if self.changed.iter().any(|path| manifest.matches_ci(path)) {
                return None;
            }
            implicit.push(Glob::new(&if dir.is_empty() {
                "**".to_owned()
            } else {
                format!("{dir}/**")
            }));
        }
        let graph = self.graph;
        for name in closure_names(graph, &roots) {
            if let Some(globs) = self.declarations.crate_inputs.get(name) {
                implicit.extend(globs.iter().map(|glob| Glob::new(glob)));
            }
        }
        let matches = |globs: &[Glob], path: &str| globs.iter().any(|glob| glob.matches_ci(path));

        let mut inputs: Vec<&Input> = Vec::new();
        for input in self.keying.inputs {
            let path = input.path.as_str();
            let by_paths = matches(&own, path);
            let by_others = matches(&implicit, path) || matches(&self.run_all, path);
            if input.mode == SYMLINK {
                let below = format!("{path}/{SENTINEL}");
                let reached = |globs: &[Glob]| matches(globs, path) || matches(globs, &below);
                if reached(&own) || reached(&implicit) || reached(&self.run_all) {
                    return None;
                }
                continue;
            }
            if by_paths || (by_others && !self.config.matches_ci(path)) {
                inputs.push(input);
            }
        }

        let command = match unit.krate.as_deref() {
            Some(krate) => {
                let packages = format!("-p {krate}");
                gate.command
                    .replace(PACKAGES, &packages)
                    .replace(LIB_PACKAGES, &packages)
            }
            None => gate.command.clone(),
        };
        Some(key(&canonical(
            &command,
            unit.krate.as_deref(),
            &inputs,
            self.keying.object_format,
            self.keying.toolchain,
        )))
    }

    /// The directories of the members in the merge-base forward closure of `roots`, or `None`
    /// when `roots` name crates and there is no graph or a root is no member.
    fn closure(&self, roots: &[&str]) -> Option<Vec<String>> {
        if roots.is_empty() {
            return Some(Vec::new());
        }
        let graph = self.graph?;
        if roots.iter().any(|root| graph.member(root).is_none()) {
            return None;
        }
        Some(
            closure_names(Some(graph), roots)
                .into_iter()
                .filter_map(|name| graph.member(name).map(|member| member.dir.clone()))
                .collect(),
        )
    }
}

/// The names of the members `roots` reach over their dependencies in `graph`, `roots` included,
/// by name.
fn closure_names<'a>(graph: Option<&'a Graph>, roots: &[&str]) -> BTreeSet<&'a str> {
    let mut found = BTreeSet::new();
    let Some(graph) = graph else {
        return found;
    };
    let mut pending: Vec<&str> = roots.to_vec();
    while let Some(name) = pending.pop() {
        let Some(member) = graph.member(name) else {
            continue;
        };
        if found.insert(member.name.as_str()) {
            pending.extend(member.dependencies.iter().map(String::as_str));
        }
    }
    found
}
