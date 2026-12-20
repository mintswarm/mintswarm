//! The floor's view of the repository config: what `validate_config` in
//! `.mintswarm/dogfood/plan-approval/floor.py` returns, built on `mintswarm_config`'s loader,
//! which validates what `validate_config` validates.
//!
//! [`load`] and [`layout`] are shared with [`crate::pr_labels`], which reads the components and
//! `shared` the same way.

use std::collections::BTreeMap;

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

/// The words that can name a file in one command's split `words`: each word without its
/// leading `./`s, and, after a `cd ARG`, also joined to the directories of every earlier `cd`.
pub fn command_words(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut directory: Vec<String> = Vec::new();
    for (index, original) in words.iter().enumerate() {
        let mut word = original.as_str();
        while let Some(rest) = word.strip_prefix("./") {
            word = rest;
        }
        out.push(word.to_owned());
        if !directory.is_empty() {
            out.push(format!("{}/{word}", directory.join("/")));
        }
        if index > 0 && words[index - 1] == "cd" {
            directory.extend(
                word.split('/')
                    .filter(|segment| !matches!(*segment, "" | "."))
                    .map(str::to_owned),
            );
        }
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

    #[test]
    fn cd_directories_join_later_words() {
        let words = split("cd ./web && cd ./apps && bash y.sh");
        assert_eq!(
            command_words(&words),
            [
                "cd",
                "web",
                "&&",
                "web/&&",
                "cd",
                "web/cd",
                "apps",
                "web/apps",
                "&&",
                "web/apps/&&",
                "bash",
                "web/apps/bash",
                "y.sh",
                "web/apps/y.sh",
            ]
        );
    }
}
