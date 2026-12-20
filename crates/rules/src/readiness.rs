//! The readiness check: which pipeline features a repository is missing at one commit, the pure
//! part of `.mintswarm/dogfood/readiness/check.py`.
//!
//! [`evaluate`] gives the 24 static signals of [`SIGNALS`], in order, over a [`Tree`] built from
//! the commit's file list, the config as the [`Value`] `mintswarm_config::parse_yaml` gives, and a
//! [`Reads`] the caller implements for blob bytes, the tools on `PATH` and the agents-drift render.
//! A signal marked as reading the config fails with `no <config path> at <commit>` ([`no_config`])
//! when the commit has none, the config path being the caller's. The config is never put through
//! the strict loader: the five signals that delegate to a section check call `mintswarm_config`'s
//! public section checks, so a malformed section fails only the signals that read it.
//!
//! - [`grammar`]: the gate-command reader, an allow-list grammar over a command's raw text;
//! - [`signals`]: the signals themselves.
//!
//! [`verdict`] and [`lines`] give the verdict document and the printed lines, which hold no time,
//! duration, temporary path or environment value, so two runs on the same commit in the same
//! environment give the same bytes. Running the gates belongs to the caller.

pub mod grammar;
pub mod signals;

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_config::shlex_split;
use mintswarm_domain::records::Json;
use serde_json::{Map, Value};

use crate::exit::Unusable;
use crate::json::{self, Style};
use crate::plan_floor::config::command_words;

/// The tool name the verdict carries.
pub const TOOL: &str = "mintswarm-readiness";

/// The verdict's version.
pub const VERSION: u64 = 1;

/// The renderer whose presence makes agents-drift applicable.
pub const RENDERER: &str = ".mintswarm/dogfood/render-agents.py";

/// The stage sources.
pub const STAGE_SOURCES: &str = ".mintswarm/pipelines/agents/";

/// The stage fragments.
pub const STAGE_FRAGMENTS: &str = ".mintswarm/pipelines/fragments/";

/// The rendered agents.
pub const RENDERED_AGENTS: &str = ".claude/agents/";

/// The stage contract file.
pub const STAGES_FILE: &str = ".mintswarm/stages.md";

/// The architecture documents.
pub const ARCHITECTURE: &str = "docs/architecture/";

/// The modes of a regular file.
pub const REGULAR: [u32; 2] = [0o100_644, 0o100_755];

/// The mode of a symbolic link.
pub const SYMLINK: u32 = 0o120_000;

/// The mode of a gitlink, which is no blob.
pub const GITLINK: u32 = 0o160_000;

/// The CODEOWNERS locations, in the order GitHub reads them.
pub const CODEOWNERS: [&str; 3] = [".github/CODEOWNERS", "CODEOWNERS", "docs/CODEOWNERS"];

/// The base names of test files, besides any file under a directory named `tests`.
pub const TEST_NAMES: [&str; 5] = [
    "*selftest*",
    "test_*.py",
    "*_test.*",
    "*.test.*",
    "*.spec.*",
];

/// The component whose paths need no tests.
pub const DOCS: &str = "docs";

/// The gate signals' feature.
pub const GATES: &str = "gates";

/// The signals, in the order they are evaluated and reported: feature, signal and whether it
/// reads the config.
pub const SIGNALS: [(&str, &str, bool); 24] = [
    ("tracker", "tracker-kinds", true),
    ("ingest", "trusted-ingest", true),
    ("components", "components-cover", true),
    ("review", "codeowners", false),
    ("review", "reviewers", true),
    ("review", "review-config", true),
    ("agent-instructions", "agents-md", false),
    ("agent-instructions", "claude-md", false),
    ("agent-instructions", "contributing", false),
    ("agent-instructions", "architecture-docs", false),
    ("agent-instructions", "agents-drift", false),
    ("gates", "gates-run", true),
    ("gates", "gate-scripts-named", true),
    ("gates", "gate-tools", true),
    ("gates", "tests-gated", true),
    ("gate-reports", "report-formats", true),
    ("plan-approval", "plan-approval-config", true),
    ("plan-approval", "docs-component", true),
    ("plan-approval", "tests-exist", false),
    ("plan-approval", "tests-declared", true),
    ("plan-approval", "require-human-plan", true),
    ("plan-approval", "assess-model", true),
    ("landing", "landing-config", true),
    ("landing", "require-human-landing", true),
];

/// One entry of the commit's tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The path, root-relative.
    pub path: String,
    /// The git file mode, for example `0o100644`.
    pub mode: u32,
}

/// The commit's file list and what the signals derive from it.
#[derive(Debug, Clone, Default)]
pub struct Tree {
    /// Every path, in tree order.
    pub paths: Vec<String>,
    /// The mode of each path.
    pub modes: BTreeMap<String, u32>,
    /// The paths that are blobs: regular files and symbolic links.
    pub blobs: BTreeSet<String>,
    /// The paths that are regular files.
    pub regular_files: BTreeSet<String>,
    /// The root, empty, and every directory that holds a blob.
    pub directories: BTreeSet<String>,
    /// The test files, in tree order.
    pub tests: Vec<String>,
}

impl Tree {
    /// The tree of `entries`, in tree order.
    pub fn new(entries: Vec<Entry>) -> Self {
        let mut tree = Tree::default();
        tree.directories.insert(String::new());
        for Entry { path, mode } in entries {
            if mode != GITLINK {
                tree.blobs.insert(path.clone());
                if REGULAR.contains(&mode) {
                    tree.regular_files.insert(path.clone());
                }
                for (i, c) in path.char_indices() {
                    if c == '/' {
                        tree.directories.insert(path[..i].to_owned());
                    }
                }
            }
            tree.modes.insert(path.clone(), mode);
            tree.paths.push(path);
        }
        tree.tests = tree
            .paths
            .iter()
            .filter(|path| tree.blobs.contains(*path) && is_test(path))
            .cloned()
            .collect();
        tree
    }

    /// Whether `path` is a regular file.
    pub fn regular(&self, path: &str) -> bool {
        self.regular_files.contains(path)
    }

    /// The agent instructions: `AGENTS.md`, `CLAUDE.md` and the tracked paths that are
    /// `.mintswarm/stages.md` or under `.claude/agents/`, `.mintswarm/pipelines/agents/` or
    /// `.mintswarm/pipelines/fragments/`.
    pub fn instructions(&self) -> Vec<String> {
        let mut found = vec!["AGENTS.md".to_owned(), "CLAUDE.md".to_owned()];
        found.extend(
            self.paths
                .iter()
                .filter(|path| {
                    *path == STAGES_FILE
                        || path.starts_with(RENDERED_AGENTS)
                        || path.starts_with(STAGE_SOURCES)
                        || path.starts_with(STAGE_FRAGMENTS)
                })
                .cloned(),
        );
        found
    }
}

/// Whether `text` matches `pattern`, whose only wildcard is `*`, matching any run of characters.
pub fn star_match(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

/// Whether `path` is a test file: its base name matches one of [`TEST_NAMES`], or it is under a
/// directory named `tests`.
pub fn is_test(path: &str) -> bool {
    let segments: Vec<&str> = path.split('/').collect();
    let (name, directories) = segments.split_last().unwrap_or((&"", &[]));
    directories.contains(&"tests") || TEST_NAMES.iter().any(|pattern| star_match(pattern, name))
}

/// What the agents-drift render over a copy of the renderer's files comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Drift {
    /// The `missing:`, `differs:` and `orphan:` lines, empty when the agents are up to date.
    Lines(Vec<String>),
    /// A source error, such as a fragment no stage includes, in the renderer's words.
    SourceError(String),
}

/// What the signals read beyond the tree and the config, which the caller implements.
pub trait Reads {
    /// The bytes of the blob at `path`, which is a blob of the tree.
    fn blob(&self, path: &str) -> Result<Vec<u8>, Unusable>;

    /// Whether `tool` is found on `PATH`.
    fn on_path(&self, tool: &str) -> bool;

    /// The renderer run over a temporary copy of the blobs at `selected`.
    fn render(&self, selected: &[String]) -> Result<Drift, Unusable>;
}

/// One signal's outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    /// The pipeline feature it blocks.
    pub feature: String,
    /// The signal's name.
    pub signal: String,
    /// Whether it passes.
    pub pass: bool,
    /// Why it fails, or notes on a pass.
    pub reasons: Vec<String>,
}

impl Signal {
    /// A signal that fails exactly when `reasons` is not empty.
    pub fn from_reasons(feature: &str, signal: &str, reasons: Vec<String>) -> Self {
        Signal {
            feature: feature.to_owned(),
            signal: signal.to_owned(),
            pass: reasons.is_empty(),
            reasons,
        }
    }

    /// `pass` or `fail`.
    pub fn result(&self) -> &'static str {
        if self.pass { "pass" } else { "fail" }
    }
}

/// What a signal reads: the commit, its tree, its config and the caller's reads.
pub struct Context<'a> {
    /// The commit's full id.
    pub commit: &'a str,
    /// The tree.
    pub tree: &'a Tree,
    /// The config's path in the tree.
    pub config_path: &'a str,
    /// The config, a mapping at the top.
    pub config: &'a Value,
    /// The caller's reads.
    pub reads: &'a dyn Reads,
}

/// The reason of a signal that reads the config at `path` when `commit` has none.
pub fn no_config(path: &str, commit: &str) -> String {
    format!("no {path} at {commit}")
}

/// The static signals, in [`SIGNALS`] order, for the config at `config_path`; `config` is `None`
/// when the commit has none, and otherwise a mapping at the top.
pub fn evaluate(
    commit: &str,
    tree: &Tree,
    config_path: &str,
    config: Option<&Value>,
    reads: &dyn Reads,
) -> Result<Vec<Signal>, Unusable> {
    let empty = Value::Object(Map::new());
    let context = Context {
        commit,
        tree,
        config_path,
        config: config.unwrap_or(&empty),
        reads,
    };
    let mut out = Vec::with_capacity(SIGNALS.len());
    for (feature, name, reads_config) in SIGNALS {
        let (pass, reasons) = if reads_config && config.is_none() {
            (false, vec![no_config(config_path, commit)])
        } else {
            signals::check(name, &context)?
        };
        out.push(Signal {
            feature: feature.to_owned(),
            signal: name.to_owned(),
            pass,
            reasons,
        });
    }
    Ok(out)
}

/// The value at `key` of a mapping, `None` when it is absent or null, as Python's `dict.get`
/// reads JSON, or when `value` is not a mapping.
pub fn get<'v>(value: &'v Value, key: &str) -> Option<&'v Value> {
    value.as_object()?.get(key).filter(|v| !v.is_null())
}

/// The value at `keys` in nested mappings, `None` when a level is missing, null or not a
/// mapping.
pub fn dig<'v>(value: &'v Value, keys: &[&str]) -> Option<&'v Value> {
    keys.iter().try_fold(value, |value, key| get(value, key))
}

/// A non-empty string.
pub fn text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The strings of a list of strings, `None` when it is not one.
pub fn string_list(value: &Value) -> Option<Vec<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

/// `json.dumps(value, ensure_ascii=False)` cut to 57 characters and `...` when over 60, as the
/// landing floor's `brief` writes it; `null` for an absent value. Mapping keys are in sorted
/// order.
pub fn brief(value: Option<&Value>) -> String {
    let json = value.map(|value| json::to_json(value).unwrap_or(Json::Null));
    crate::landing_floor::policy::brief(json.as_ref())
}

/// `pipeline.gates.run` as a list (empty when it or `pipeline.gates` is absent), or why it is
/// not one.
pub fn gate_list(config: &Value) -> Result<&[Value], String> {
    let Some(gates) = dig(config, &["pipeline", "gates"]) else {
        return Ok(&[]);
    };
    if !gates.is_object() {
        return Err(format!(
            "pipeline.gates is {}, not a mapping",
            brief(Some(gates))
        ));
    }
    match get(gates, "run") {
        None => Ok(&[]),
        Some(Value::Array(run)) => Ok(run),
        Some(run) => Err(format!(
            "pipeline.gates.run is {}, not a list",
            brief(Some(run))
        )),
    }
}

/// `(label, command)` for every gate with a command string, the label its non-empty name or
/// `pipeline.gates.run[<index>]`; or why `pipeline.gates.run` cannot be read.
pub fn gate_commands(config: &Value) -> Result<Vec<(String, &str)>, String> {
    let run = gate_list(config)?;
    Ok(run
        .iter()
        .enumerate()
        .filter_map(|(index, gate)| {
            let command = get(gate, "command")?.as_str()?;
            let label = text(get(gate, "name"))
                .map_or_else(|| format!("pipeline.gates.run[{index}]"), str::to_owned);
            Some((label, command))
        })
        .collect())
}

/// A gate the gates-run signal accepts.
#[derive(Debug, Clone, PartialEq)]
pub struct RunnableGate {
    /// The gate's name.
    pub name: String,
    /// The gate's command.
    pub command: String,
    /// The gate's `timeout` when it is a positive integer.
    pub timeout: Option<u64>,
}

/// The gates gates-run accepts, in order: mappings with non-empty name and command strings, the
/// first of each name.
pub fn runnable_gates(config: &Value) -> Vec<RunnableGate> {
    let mut seen = BTreeSet::new();
    let mut gates = Vec::new();
    for gate in gate_list(config).unwrap_or(&[]) {
        if !gate.is_object() {
            continue;
        }
        let (Some(name), Some(command)) = (text(get(gate, "name")), text(get(gate, "command")))
        else {
            continue;
        };
        if seen.insert(name.to_owned()) {
            gates.push(RunnableGate {
                name: name.to_owned(),
                command: command.to_owned(),
                timeout: get(gate, "timeout")
                    .and_then(Value::as_u64)
                    .filter(|t| *t > 0),
            });
        }
    }
    gates
}

/// The plan floor's gate words: the shlex words of every gate command, a leading `./` dropped,
/// each also joined to the directory of every earlier `cd ARG` in the same command. A command
/// shlex cannot split gives none.
pub fn gate_words(config: &Value) -> Vec<String> {
    gate_commands(config)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(_, command)| shlex_split(command).ok())
        .flat_map(|words| command_words(&words))
        .collect()
}

/// `text` with every control character and line or paragraph separator escaped as
/// `json.dumps` escapes it, so a printed reason stays on its line.
pub fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{7f}' => out.push(c),
            c if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

/// Whether every signal passes.
pub fn ready(signals: &[Signal]) -> bool {
    signals.iter().all(|signal| signal.pass)
}

/// The verdict document: `tool`, `version`, `ref` (the ref as given and the full commit id),
/// `config` (its path `config`, or null when the commit has none), `verdict` (`ready` or `gaps`)
/// and `signals`, in that order, as the file's text with its final newline.
pub fn verdict(reference: &str, commit: &str, config: Option<&str>, signals: &[Signal]) -> String {
    let string = |s: &str| Json::String(s.to_owned());
    let outcome = if ready(signals) { "ready" } else { "gaps" };
    let signals = signals
        .iter()
        .map(|signal| {
            Json::Object(vec![
                ("feature".to_owned(), string(&signal.feature)),
                ("signal".to_owned(), string(&signal.signal)),
                ("result".to_owned(), string(signal.result())),
                (
                    "reasons".to_owned(),
                    Json::Array(signal.reasons.iter().map(|r| string(r)).collect()),
                ),
            ])
        })
        .collect();
    let config = config.map_or(Json::Null, string);
    let document = Json::Object(vec![
        ("tool".to_owned(), string(TOOL)),
        ("version".to_owned(), Json::UInt(VERSION)),
        (
            "ref".to_owned(),
            Json::Object(vec![
                ("ref".to_owned(), string(reference)),
                ("commit".to_owned(), string(commit)),
            ]),
        ),
        ("config".to_owned(), config),
        ("verdict".to_owned(), string(outcome)),
        ("signals".to_owned(), Json::Array(signals)),
    ]);
    json::to_file_text(&document, Style::DISK)
}

/// The printed lines: one per signal, `<result> <feature> <signal>`, the result padded to 7
/// characters, then `: ` and its first reason made [`printable`] when it has one; then
/// `readiness: ready` or `readiness: gaps`. Each line ends in a newline.
pub fn lines(signals: &[Signal]) -> String {
    let mut out = String::new();
    for signal in signals {
        out.push_str(&format!(
            "{:7} {} {}",
            signal.result(),
            signal.feature,
            signal.signal
        ));
        if let Some(first) = signal.reasons.first() {
            out.push_str(": ");
            out.push_str(&printable(first));
        }
        out.push('\n');
    }
    out.push_str(if ready(signals) {
        "readiness: ready\n"
    } else {
        "readiness: gaps\n"
    });
    out
}
