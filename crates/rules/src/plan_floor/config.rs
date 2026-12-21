//! The floor's view of the repository config: what `validate_config` in
//! `.mintswarm/dogfood/plan-approval/floor.py` returns, built on `mintswarm_config`'s loader,
//! which validates what `validate_config` validates.
//!
//! [`load`] and [`layout`] are shared with [`crate::pr_labels`], which reads the components and
//! `shared` the same way.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_config::{Error as ConfigError, RepoConfig, load_repo_config, shlex_split};
use mintswarm_domain::records::{ExpectedJudge, Mode};
use serde_json::Value;

use crate::exit::Unusable;
use crate::py::repr_str;

/// The floor's view of the config at the base, for the issue's components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    /// `components.<name>.paths` of every component, empty when absent.
    pub paths: BTreeMap<String, Vec<String>>,
    /// `pipeline.plan.approval.mode`.
    pub mode: Mode,
    /// `pipeline.plan.approval.min_confidence`, 90 when absent.
    pub min_confidence: u64,
    /// The assess harness and model the config names: `pipeline.assess.agent` over
    /// `pipeline.agent`, as `decision.py`'s `expected_judge` reads them.
    pub expected_judge: ExpectedJudge,
    /// `pipeline.non_production`, the floor's built-in globs when absent.
    pub non_production: Vec<String>,
    /// `pipeline.gates.tests`.
    pub tests: Option<String>,
    /// The config's warnings, [`RepoConfig::warnings`].
    pub warnings: Vec<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// `pipeline.assess.agent` over `pipeline.agent`: for each of the harness and the model, the
/// stage's key when it has one, else the default's; `None` for a missing key or a value that is not
/// a string. A section that is not a mapping counts as an empty one.
pub fn expected_judge(value: &Value) -> ExpectedJudge {
    let pipeline = value.get("pipeline").filter(|v| v.is_object());
    let default = pipeline
        .and_then(|p| p.get("agent"))
        .filter(|v| v.is_object());
    let assess = pipeline
        .and_then(|p| p.get("assess"))
        .filter(|v| v.is_object())
        .and_then(|s| s.get("agent"))
        .filter(|v| v.is_object());
    let pick = |key: &str| {
        let value = match assess.and_then(|a| a.get(key)) {
            Some(value) => Some(value),
            None => default.and_then(|d| d.get(key)),
        };
        value.and_then(Value::as_str).map(str::to_owned)
    };
    ExpectedJudge {
        harness: pick("harness"),
        model: pick("model"),
    }
}

/// The unusable-input message for a config that does not load. A YAML failure is worded from its
/// class alone, with no key path: its message may carry the YAML parser's own text, and
/// `floor.py`, which sees only whether yq converts the config and whether the JSON it gives is
/// strict, can name no key path for any of them. A schema failure keeps `mintswarm_config`'s own
/// wording.
fn load_message(path: &str, error: &ConfigError) -> String {
    match error {
        ConfigError::Yaml { .. } => format!("config: {path} at the base is not valid YAML"),
        ConfigError::Schema { .. } => format!("config: {error}"),
    }
}

/// The config `bytes` at the base, read from the source document at `path`, loaded with
/// `mintswarm_config`'s loader; unusable, naming `path`, when the bytes are not UTF-8 or the
/// config does not load.
pub fn load(path: &str, bytes: &[u8]) -> Result<RepoConfig, Unusable> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| Unusable::new(format!("config: {path} at the base is not UTF-8")))?;
    load_repo_config(text).map_err(|error| Unusable::new(load_message(path, &error)))
}

/// The repository layout a loaded config `value` gives: `components.<name>.paths` of every
/// component, empty when absent, and `shared`, empty when absent.
pub fn layout(value: &Value) -> (BTreeMap<String, Vec<String>>, Vec<String>) {
    let mut paths = BTreeMap::new();
    if let Some(Value::Object(components)) = value.get("components") {
        for (name, spec) in components {
            paths.insert(name.clone(), strings(spec.get("paths")));
        }
    }
    (paths, strings(value.get("shared")))
}

/// The floor's view of the config `bytes` at the base, read from the source document at `path`, for
/// the issue's `components`; unusable when the bytes are not UTF-8, the config does not load, a
/// gate command does not split, there are no `components`, or a name in them is empty, given twice
/// or not a defined component, checked in that order.
pub fn view(path: &str, bytes: &[u8], components: &[String]) -> Result<View, Unusable> {
    view_of(&load(path, bytes)?, components)
}

/// The floor's view of a `config` [`load`] has loaded, for the issue's `components`; unusable
/// when a gate command does not split, there are no `components`, or a name in them is empty,
/// given twice or not a defined component, checked in that order. The landing floor reads the
/// same loaded config for `pipeline.landing`, so the config is loaded once.
pub fn view_of(config: &RepoConfig, components: &[String]) -> Result<View, Unusable> {
    let value = config.value();
    let (paths, _) = layout(value);
    let gates = value
        .get("pipeline")
        .and_then(|pipeline| pipeline.get("gates"));
    let tests = gates
        .and_then(|gates| gates.get("tests"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(Value::Array(run)) = gates.and_then(|gates| gates.get("run")) {
        for (index, gate) in run.iter().enumerate() {
            let command = gate.get("command").and_then(Value::as_str).unwrap_or("");
            shlex_split(command).map_err(|error| {
                Unusable::new(format!(
                    "config: pipeline.gates.run[{index}].command: does not split: {error}"
                ))
            })?;
        }
    }
    check_names(components, &paths)?;
    let approval = config.plan_approval();
    Ok(View {
        paths,
        mode: approval.mode,
        min_confidence: approval.min_confidence,
        expected_judge: expected_judge(value),
        non_production: config.non_production().to_vec(),
        tests,
        warnings: config.warnings(),
    })
}

/// The `--components` checks of `validate_config`: no empty name, no name twice, every name a
/// defined component, in that order. No components at all reads as one empty name, as Python
/// splits an empty `--components` into `['']`.
fn check_names(
    components: &[String],
    paths: &BTreeMap<String, Vec<String>>,
) -> Result<(), Unusable> {
    if components.is_empty() || components.iter().any(String::is_empty) {
        return Err(Unusable::new("--components has an empty name"));
    }
    for (index, name) in components.iter().enumerate() {
        if components[..index].contains(name) {
            return Err(Unusable::new(format!(
                "--components names {} twice",
                repr_str(name)
            )));
        }
    }
    if let Some(name) = components.iter().find(|name| !paths.contains_key(*name)) {
        return Err(Unusable::new(format!(
            "--components {} is not a component in the config",
            repr_str(name)
        )));
    }
    Ok(())
}

/// One path a gate command may name, from [`command_paths`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandPath {
    /// The index of the word it comes from.
    pub word: usize,
    /// Whether the name it comes from, the word or its part after the first `=`, starts with `/`.
    pub absolute: bool,
    /// The path, its segments joined with `/`: empty at the root, and starting with `..` when it
    /// climbs above the root.
    pub path: String,
}

/// What one gate command may name, from [`command_paths`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandPaths {
    /// Every path, in word order.
    pub paths: Vec<CommandPath>,
    /// Every directory the command may be in, joined with `/`: the root, empty, first, then the
    /// others in the order a word first leads to them, sorted among those one word gives.
    pub dirs: Vec<String>,
}

/// The shell punctuation that [`mintswarm_config::shell_words`] puts in words of its own.
fn is_punctuation(word: &str) -> bool {
    word.chars()
        .all(|c| matches!(c, '(' | ')' | ';' | '<' | '>' | '|' | '&'))
}

/// `floor.py`'s `path_steps`: the segments of `path` taken from `directory`, `.` and empty
/// segments dropped and `..` dropping one segment, unless there is none or the last is `..`, so a
/// path that climbs above the root keeps its `..`.
pub fn path_steps(directory: &[String], path: &str) -> Vec<String> {
    let mut steps = directory.to_vec();
    for segment in path.split('/') {
        if segment == ".." && steps.last().is_some_and(|last| last != "..") {
            steps.pop();
        } else if !matches!(segment, "" | ".") {
            steps.push(segment.to_owned());
        }
    }
    steps
}

/// The paths one command may name, read from its `words`, split by
/// [`mintswarm_config::shell_words`], as `floor.py`'s `gate_words` reads them: each word, and the
/// part after its first `=` (empty when it has none), taken by [`path_steps`] from the root and
/// from each directory the command may be in. The word after a `cd` moves every such directory.
/// A word of shell punctuation widens them instead: a parenthesis may be quoted or end a case
/// pattern, so after a `)` the command may still be where it is, or in any directory it was in
/// at a `(`.
pub fn command_paths(words: &[String]) -> CommandPaths {
    let root: Vec<String> = Vec::new();
    let mut directories: BTreeSet<Vec<String>> = BTreeSet::from([root.clone()]);
    let mut opened: BTreeSet<Vec<String>> = BTreeSet::new();
    let mut seen: BTreeSet<Vec<String>> = BTreeSet::from([root.clone()]);
    let mut out = CommandPaths {
        paths: Vec::new(),
        dirs: vec![String::new()],
    };
    let mut previous: Option<&str> = None;
    for (index, word) in words.iter().enumerate() {
        let value = word.split_once('=').map_or("", |(_, value)| value);
        for name in [word.as_str(), value] {
            let bases = std::iter::once(&root).chain(directories.iter().filter(|d| **d != root));
            for base in bases {
                out.paths.push(CommandPath {
                    word: index,
                    absolute: name.starts_with('/'),
                    path: path_steps(base, name).join("/"),
                });
            }
        }
        if is_punctuation(word) {
            for c in word.chars() {
                if c == '(' {
                    opened.extend(directories.iter().cloned());
                } else if c == ')' {
                    directories.extend(opened.iter().cloned());
                }
            }
        } else if previous == Some("cd") {
            directories = directories
                .iter()
                .map(|directory| path_steps(directory, word))
                .collect();
        }
        for directory in &directories {
            if seen.insert(directory.clone()) {
                out.dirs.push(directory.join("/"));
            }
        }
        previous = Some(word);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source path other than the in-tree default, so the lines are seen to take the path.
    const PATH: &str = "factory/config.yaml";

    fn split(text: &str) -> Vec<String> {
        shlex_split(text).unwrap_or_default()
    }

    #[test]
    fn a_yaml_failure_is_worded_by_its_class_alone() {
        let unbalanced = view(PATH, b"a: [1\n", &["core".to_owned()])
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            unbalanced.message(),
            "config: factory/config.yaml at the base is not valid YAML"
        );
        let duplicate = view(PATH, b"a: 1\na: 2\n", &["core".to_owned()])
            .map(|_| ())
            .unwrap_err();
        assert_eq!(
            duplicate.message(),
            "config: factory/config.yaml at the base is not valid YAML"
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_are_worded_with_the_path() {
        let error = load(PATH, b"\xff\n").map(|_| ()).unwrap_err();
        assert_eq!(
            error.message(),
            "config: factory/config.yaml at the base is not UTF-8"
        );
    }

    /// The paths of `command`, split by `shell_words`, as `word: path` lines.
    fn paths(command: &str) -> Vec<String> {
        let words = mintswarm_config::shell_words(command).unwrap_or_default();
        command_paths(&words)
            .paths
            .into_iter()
            .map(|p| format!("{}: {}", p.word, p.path))
            .collect()
    }

    #[test]
    fn cd_directories_join_later_words() {
        let words = split("cd ./web && cd ./apps && bash y.sh");
        let read = command_paths(&words);
        let paths: Vec<String> = read
            .paths
            .iter()
            .map(|p| format!("{}: {}", p.word, p.path))
            .collect();
        assert_eq!(
            paths,
            [
                "0: cd",
                "0: ",
                "1: web",
                "1: ",
                "2: &&",
                "2: web/&&",
                "2: ",
                "2: web",
                "3: cd",
                "3: web/cd",
                "3: ",
                "3: web",
                "4: apps",
                "4: web/apps",
                "4: ",
                "4: web",
                "5: &&",
                "5: web/apps/&&",
                "5: ",
                "5: web/apps",
                "6: bash",
                "6: web/apps/bash",
                "6: ",
                "6: web/apps",
                "7: y.sh",
                "7: web/apps/y.sh",
                "7: ",
                "7: web/apps",
            ]
        );
        assert_eq!(read.dirs, ["", "web", "web/apps"]);
        assert!(read.paths.iter().all(|p| !p.absolute));
    }

    #[test]
    fn subshells_and_semicolons_keep_every_directory() {
        let read = paths("(cd web; node a.mjs) && node ../b.mjs --x=/c");
        for want in [
            "2: web",
            "4: web/node",
            "5: web/a.mjs",
            "9: b.mjs",
            "9: ../b.mjs",
            "10: --x=/c",
            "10: c",
            "10: web/c",
        ] {
            assert!(read.contains(&want.to_owned()), "{want} in {read:?}");
        }
        let words = mintswarm_config::shell_words("(cd web; node a.mjs) && node ../b.mjs --x=/c")
            .unwrap_or_default();
        let read = command_paths(&words);
        assert_eq!(read.dirs, ["", "web"]);
        assert!(
            read.paths
                .iter()
                .any(|p| p.word == 10 && p.absolute && p.path == "c")
        );
    }
}
