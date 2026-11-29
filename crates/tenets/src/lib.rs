//! Tenets: validating the packs a repository exports and the packs it imports, printing their
//! schemas ([`schemas`]), and rendering the tenets a stage follows ([`render`]).
//!
//! The format is defined by the types in `mintswarm_domain::tenets`, which also give the
//! schemas. This crate checks what a single document's type can't: the rules that span
//! documents. It is a library linked by `mintswarm-tenets` and by `mintswarm-runner`.
//!
//! [`validate`] reads a repository's export manifest, `.mintswarm/tenets.yaml`, and for each
//! pack it declares, the pack's `pack.yaml` and every `tenets/<slug>.md`. It then reads the
//! `tenets` section of `.mintswarm/config.yaml`, the imports, when there is one. A document that
//! fails to parse is reported, and its cross-checks are skipped, since they assume the shape its
//! type guarantees.

pub mod render;
pub mod schemas;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;
use std::path::{Component, Path};

use mintswarm_config::parse_yaml;
use mintswarm_domain::tenets::names::Slug;
use mintswarm_domain::tenets::{
    ExportedPack, FrontMatter, Manifest, Origin, Pack, ParameterType, Pin, Run, Scalar, Settings,
    Tool,
};
use serde_json::Value;

use crate::render::{GitTree, Tree, WorkTree};

/// The export manifest's path in every tenet source.
pub const MANIFEST: &str = ".mintswarm/tenets.yaml";
/// The repository config, whose `tenets` section is the import configuration.
pub const CONFIG: &str = ".mintswarm/config.yaml";
/// The sections every tenet's body has.
pub const REQUIRED_SECTIONS: [&str; 3] = ["Rationale", "Compliant", "Contradicting"];

/// One problem, at a path relative to the repository root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The file it is in.
    pub path: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// Collects problems at one path.
struct At<'a> {
    path: String,
    problems: &'a mut Vec<Problem>,
}

impl At<'_> {
    fn report(&mut self, message: impl Into<String>) {
        self.problems.push(Problem {
            path: self.path.clone(),
            message: message.into(),
        });
    }
}

fn at<'a>(path: impl Into<String>, problems: &'a mut Vec<Problem>) -> At<'a> {
    At {
        path: path.into(),
        problems,
    }
}

/// Reads and parses a YAML file into `T`, reporting why it couldn't.
fn read<T: serde::de::DeserializeOwned>(
    root: &Path,
    relative: &str,
    problems: &mut Vec<Problem>,
) -> Option<T> {
    let text = match std::fs::read_to_string(root.join(relative)) {
        Ok(text) => text,
        Err(error) => {
            at(relative, problems).report(format!("cannot read: {error}"));
            return None;
        }
    };
    parse(&text, relative, problems)
}

fn parse<T: serde::de::DeserializeOwned>(
    text: &str,
    relative: &str,
    problems: &mut Vec<Problem>,
) -> Option<T> {
    let value = match parse_yaml(text) {
        Ok(value) => value,
        Err(error) => {
            at(relative, problems).report(format!("not YAML: {error}"));
            return None;
        }
    };
    decode(value, relative, problems)
}

fn decode<T: serde::de::DeserializeOwned>(
    value: Value,
    relative: &str,
    problems: &mut Vec<Problem>,
) -> Option<T> {
    // serde lets a struct deserialise from a list, field by field; every document here is a
    // mapping, so refuse anything else before decoding it.
    if !value.is_object() {
        at(relative, problems).report(format!("must be a mapping, not {}", kind(&value)));
        return None;
    }
    match serde_json::from_value(value) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            at(relative, problems).report(error.to_string());
            None
        }
    }
}

fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a bool",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a mapping",
    }
}

/// Whether a relative path stays inside the repository: no root, no `..`.
fn inside(path: &str) -> bool {
    let path = Path::new(path);
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// The `{{ name }}` parameters a text uses.
fn parameters_used(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else { break };
        let name = after[..end].trim();
        if !name.is_empty() {
            names.push(name);
        }
        rest = &after[end + 2..];
    }
    names
}

fn of_type(value: &Scalar, kind: ParameterType) -> bool {
    matches!(
        (value, kind),
        (Scalar::String(_), ParameterType::String)
            | (Scalar::Integer(_), ParameterType::Integer)
            | (Scalar::Bool(_), ParameterType::Boolean)
    )
}

fn type_name(kind: ParameterType) -> &'static str {
    match kind {
        ParameterType::String => "string",
        ParameterType::Integer => "integer",
        ParameterType::Boolean => "boolean",
    }
}

/// The rules that span a pack's own description: tools, gates, parameters and context.
/// Returns the pack's gate ids and parameter names, for its tenets' checks.
fn check_pack(pack: &Pack, name: &Slug, at: &mut At<'_>) -> (BTreeSet<Slug>, BTreeSet<String>) {
    if &pack.id != name {
        at.report(format!(
            "id {} is not its key in {MANIFEST}, {name}",
            pack.id
        ));
    }
    let mut tools: BTreeMap<&Slug, &Tool> = BTreeMap::new();
    for tool in &pack.tools {
        if tools.insert(tool.id(), tool).is_some() {
            at.report(format!("tool {} is declared twice", tool.id()));
        }
    }
    let mut gates = BTreeSet::new();
    for gate in &pack.gates {
        if !gates.insert(gate.id.clone()) {
            at.report(format!("gate {} is declared twice", gate.id));
        }
        let uses = gate.uses.as_deref().unwrap_or_default();
        for used in uses {
            if !tools.contains_key(used) {
                at.report(format!(
                    "gate {} uses tool {used}, which the pack does not declare",
                    gate.id
                ));
            }
        }
        let roles: Vec<_> = uses
            .iter()
            .filter_map(|u| match tools.get(u) {
                Some(Tool::Role(role)) => Some(role),
                _ => None,
            })
            .collect();
        match &gate.run {
            Run::PerChoice(commands) => match roles.as_slice() {
                [role] => {
                    let have: Vec<_> = commands.keys().collect();
                    let want: Vec<_> = role.choices.keys().collect();
                    if have != want {
                        at.report(format!(
                            "gate {} has commands for {have:?}, but its role has the choices {want:?}",
                            gate.id
                        ));
                    }
                }
                _ => at.report(format!(
                    "gate {} has a command per choice, so it uses exactly one role",
                    gate.id
                )),
            },
            Run::Command(_) if !roles.is_empty() => at.report(format!(
                "gate {} uses a role, so it gives one command per choice, not a single command",
                gate.id
            )),
            Run::Command(_) => {}
        }
        if gate.report.is_some() && gate.output != mintswarm_domain::tenets::Output::Sarif {
            at.report(format!(
                "gate {} names a report, which only a sarif gate writes",
                gate.id
            ));
        }
    }
    let mut parameters = BTreeSet::new();
    for parameter in &pack.parameters {
        let pname = parameter.name.as_str();
        if !parameters.insert(pname.to_owned()) {
            at.report(format!("parameter {pname} is declared twice"));
        }
        let kind = parameter.kind;
        for choice in parameter.choices.as_deref().unwrap_or_default() {
            if !of_type(choice, kind) {
                at.report(format!(
                    "parameter {pname} has the choice {choice:?}, which is not of type {}",
                    type_name(kind)
                ));
            }
        }
        if let Some(default) = &parameter.default {
            if !of_type(default, kind) {
                at.report(format!(
                    "parameter {pname} has the default {default:?}, which is not of type {}",
                    type_name(kind)
                ));
            } else if let Some(choices) = &parameter.choices
                && !choices.contains(default)
            {
                at.report(format!(
                    "parameter {pname} has the default {default:?}, which is not one of its choices"
                ));
            }
        }
    }
    for line in &pack.context {
        for used in parameters_used(line.as_str()) {
            if !parameters.contains(used) {
                at.report(format!("context uses undeclared parameter {used}"));
            }
        }
    }
    (gates, parameters)
}

/// A tenet's `applies` replaces its pack's field by field, and must be narrower.
fn check_narrowing(tenet: &FrontMatter, pack: &Pack, at: &mut At<'_>) {
    let (Some(outer), Some(inner)) = (&pack.applies, &tenet.applies) else {
        return;
    };
    if let (Some(outer), Some(inner)) = (&outer.kind, &inner.kind) {
        let wider: Vec<_> = inner.iter().filter(|k| !outer.contains(k)).collect();
        if !wider.is_empty() {
            at.report(format!(
                "applies.kind adds {wider:?}, outside its pack's {outer:?}"
            ));
        }
    }
    if let (Some(outer), Some(inner)) = (&outer.system, &inner.system) {
        for (dimension, values) in inner {
            if let Some(allowed) = outer.get(dimension) {
                let wider: Vec<_> = values
                    .iter()
                    .filter(|v| !allowed.contains(v))
                    .map(|v| v.as_str())
                    .collect();
                if !wider.is_empty() {
                    at.report(format!(
                        "applies.system.{dimension} adds {wider:?}, outside its pack's"
                    ));
                }
            }
        }
    }
}

/// Splits a tenet file into its front matter and its body.
fn split_front_matter(text: &str) -> Option<(&str, &str)> {
    text.strip_prefix("---\n")?.split_once("\n---\n")
}

fn check_tenet(
    text: &str,
    expected_id: &str,
    pack: &Pack,
    gates: &BTreeSet<Slug>,
    parameters: &BTreeSet<String>,
    relative: &str,
    problems: &mut Vec<Problem>,
) {
    let Some((front, body)) = split_front_matter(text) else {
        at(relative, problems).report("no YAML front matter between --- lines");
        return;
    };
    let Some(tenet) = parse::<FrontMatter>(front, relative, problems) else {
        return;
    };
    let mut here = at(relative, problems);
    if tenet.id.as_str() != expected_id {
        here.report(format!("id {} should be {expected_id}", tenet.id));
    }
    if let Some(check) = &tenet.check
        && !gates.contains(&check.gate)
    {
        here.report(format!(
            "check names gate {}, which pack.yaml does not declare",
            check.gate
        ));
    }
    for used in parameters_used(tenet.statement.as_str()) {
        if !parameters.contains(used) {
            here.report(format!("statement uses undeclared parameter {used}"));
        }
    }
    check_narrowing(&tenet, pack, &mut here);
    let sections: BTreeSet<&str> = body
        .lines()
        .filter_map(|l| l.strip_prefix("## "))
        .map(str::trim)
        .collect();
    for section in REQUIRED_SECTIONS {
        if !sections.contains(section) {
            here.report(format!("no '## {section}' section"));
        }
    }
}

/// Checks one exported pack, `<namespace>:<name>` at `entry`, as read from `tree`. Problems are
/// reported at `<prefix><path>`, where the prefix names the tree when it isn't the repository
/// being validated.
fn check_export(
    tree: &dyn Tree,
    namespace: &str,
    name: &Slug,
    entry: &ExportedPack,
    prefix: &str,
    problems: &mut Vec<Problem>,
) {
    let shown_manifest = format!("{prefix}{MANIFEST}");
    if !inside(&entry.path) {
        at(shown_manifest, problems).report(format!(
            "pack {name} path {} is outside the repository",
            entry.path
        ));
        return;
    }
    let dir = entry.path.trim_end_matches('/');
    let pack_file = format!("{dir}/pack.yaml");
    let text = match tree.read(&pack_file) {
        Ok(Some(text)) => text,
        Ok(None) => {
            at(shown_manifest, problems).report(format!("pack {name} has no {pack_file}"));
            return;
        }
        Err(error) => {
            at(format!("{prefix}{pack_file}"), problems).report(error);
            return;
        }
    };
    let shown_pack = format!("{prefix}{pack_file}");
    let Some(pack) = parse::<Pack>(&text, &shown_pack, problems) else {
        return;
    };
    let (gates, parameters) = check_pack(&pack, name, &mut at(shown_pack, problems));
    let tenets_dir = format!("{dir}/tenets");
    let files = match tree.list(&tenets_dir) {
        Ok(files) => files,
        Err(error) => {
            at(format!("{prefix}{tenets_dir}"), problems).report(error);
            return;
        }
    };
    for file in files.iter().filter(|f| f.ends_with(".md")) {
        let stem = file.trim_end_matches(".md");
        let relative = format!("{tenets_dir}/{file}");
        let shown = format!("{prefix}{relative}");
        match tree.read(&relative) {
            Ok(Some(text)) => check_tenet(
                &text,
                &format!("{namespace}:{name}/{stem}"),
                &pack,
                &gates,
                &parameters,
                &shown,
                problems,
            ),
            Ok(None) => {}
            Err(error) => at(shown, problems).report(format!("cannot read: {error}")),
        }
    }
}

/// Validates the repository at `root`: the packs it exports and the packs it imports from
/// itself. Packs imported from other repositories are checked by [`validate_imports`].
pub fn validate(root: &Path) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut exported = BTreeSet::new();
    let tree = WorkTree(root.to_path_buf());
    if root.join(MANIFEST).is_file()
        && let Some(manifest) = read::<Manifest>(root, MANIFEST, &mut problems)
    {
        for (name, entry) in &manifest.packs {
            if inside(&entry.path) {
                exported.insert(format!("{}:{name}", manifest.namespace));
            }
            check_export(
                &tree,
                manifest.namespace.as_str(),
                name,
                entry,
                "",
                &mut problems,
            );
        }
    }
    if root.join(CONFIG).is_file()
        && let Ok(text) = std::fs::read_to_string(root.join(CONFIG))
    {
        match parse_yaml(&text) {
            Err(error) => at(CONFIG, &mut problems).report(format!("not YAML: {error}")),
            Ok(config) => {
                if let Some(section) = config.get("tenets").cloned()
                    && let Some(settings) = decode::<Settings>(section, CONFIG, &mut problems)
                {
                    for (index, source) in settings.sources.iter().enumerate() {
                        if source.origin == Origin::SelfRepo
                            && !exported.contains(source.pack.as_str())
                        {
                            at(CONFIG, &mut problems).report(format!(
                                "tenets.sources[{index}]: {} is imported from self, but {MANIFEST} does not export it",
                                source.pack
                            ));
                        }
                    }
                }
            }
        }
    }
    problems
}

/// Validates each pack the repository at `repo` imports from another repository, as that
/// repository holds it at the pinned tag or hash, with the rules [`validate`] applies to a
/// repository's own packs. `clones` maps each import URL to a local clone that has the pin;
/// fetching it is the caller's job. Problems are reported at `<url>@<pin>: <path>`.
pub fn validate_imports(repo: &dyn Tree, clones: &BTreeMap<String, PathBuf>) -> Vec<Problem> {
    let mut problems = Vec::new();
    let settings = match repo.read(CONFIG) {
        Ok(Some(text)) => match parse_yaml(&text) {
            Ok(config) => match config.get("tenets").cloned() {
                Some(section) => match decode::<Settings>(section, CONFIG, &mut problems) {
                    Some(settings) => settings,
                    None => return problems,
                },
                None => return problems,
            },
            Err(error) => {
                at(CONFIG, &mut problems).report(format!("not YAML: {error}"));
                return problems;
            }
        },
        Ok(None) => return problems,
        Err(error) => {
            at(CONFIG, &mut problems).report(error);
            return problems;
        }
    };
    for (index, source) in settings.sources.iter().enumerate() {
        let Origin::External { url, pin } = &source.origin else {
            continue;
        };
        let at_source = format!("{CONFIG}: tenets.sources[{index}]");
        let revision = match pin {
            Pin::Tag(tag) => tag,
            Pin::Hash(hash) if hash.starts_with("sha256:") => {
                at(at_source, &mut problems).report(format!(
                    "{} is pinned to an archive digest, which can't be validated yet",
                    source.pack
                ));
                continue;
            }
            Pin::Hash(hash) => hash,
        };
        let Some(clone) = clones.get(url) else {
            at(at_source, &mut problems).report(format!(
                "{} is imported from {url}, which has no local clone",
                source.pack
            ));
            continue;
        };
        let tree = match GitTree::at(clone, revision) {
            Ok(tree) => tree,
            Err(error) => {
                at(at_source, &mut problems).report(format!("{}: {error}", source.pack));
                continue;
            }
        };
        let prefix = format!("{url}@{revision}: ");
        let shown_manifest = format!("{prefix}{MANIFEST}");
        let manifest = match tree.read(MANIFEST) {
            Ok(Some(text)) => parse::<Manifest>(&text, &shown_manifest, &mut problems),
            Ok(None) => {
                at(shown_manifest.clone(), &mut problems).report("no such file");
                None
            }
            Err(error) => {
                at(shown_manifest.clone(), &mut problems).report(error);
                None
            }
        };
        let Some(manifest) = manifest else {
            continue;
        };
        let (namespace, name) = source
            .pack
            .as_str()
            .rsplit_once(':')
            .expect("a pack name has a colon");
        if manifest.namespace.as_str() != namespace {
            at(shown_manifest, &mut problems).report(format!(
                "exports namespace {}, not {namespace}",
                manifest.namespace
            ));
            continue;
        }
        match manifest.packs.iter().find(|(key, _)| key.as_str() == name) {
            Some((key, entry)) => {
                check_export(&tree, namespace, key, entry, &prefix, &mut problems);
            }
            None => at(shown_manifest, &mut problems).report(format!("does not export {name}")),
        }
    }
    problems
}

/// The URLs of the other repositories the repository at `repo` imports packs from, once each,
/// in import order: what [`validate_imports`] needs clones of.
pub fn import_urls(repo: &dyn Tree) -> Vec<String> {
    let Ok(Some(text)) = repo.read(CONFIG) else {
        return Vec::new();
    };
    let Some(section) = parse_yaml(&text)
        .ok()
        .and_then(|c| c.get("tenets").cloned())
    else {
        return Vec::new();
    };
    let Ok(settings) = serde_json::from_value::<Settings>(section) else {
        return Vec::new();
    };
    let mut urls: Vec<String> = Vec::new();
    for source in &settings.sources {
        if let Origin::External { url, .. } = &source.origin
            && !urls.contains(url)
        {
            urls.push(url.clone());
        }
    }
    urls
}
