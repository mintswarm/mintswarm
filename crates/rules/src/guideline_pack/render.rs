//! The single-pass render, the rules checked on rendered text and the base rule.
//!
//! A placeholder is replaced by its parameter's value in one pass, so a value that itself holds a
//! placeholder stays as it is, and a placeholder naming no value stays as written. The path,
//! fragment, uniqueness and command rules are checked on the rendered settings and gates, with
//! the defaults in a check and with the given values in [`render`].

use std::collections::HashMap;
use std::sync::LazyLock;

use mintswarm_config::shlex_split;
use mintswarm_domain::records::Json;
use regex::{Captures, Regex};

use super::fields::{GLOB_CHARS, path_problem, string_problems};
use super::yaml::is_plain_integer;
use super::{
    INT_LIMIT, PLACEHOLDER, Pack, Part, Tree, Violation, analyse, checked, dotted, entries, fixed,
    key, one_line, text_of, typed, typed_str,
};
use crate::exit::Unusable;
use crate::json::{Style, dumps};
use crate::markdown::py_strip;
use crate::py::{repr, repr_str};

static HEADER_LINE: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"\A\[ *([^\[\]#]+?) *\] *(?:#.*)?\z"));
static DOUBLE_HEADER: LazyLock<Regex> =
    LazyLock::new(|| fixed(r"\A\[\[ *([^\[\]#]+?) *\]\] *(?:#.*)?\z"));

/// A settings entry, rendered, with its index; paths keep their `.` segments.
struct RenderedSetting {
    index: usize,
    template: Option<String>,
    target: Option<String>,
    kind: Option<String>,
    mode: String,
    section: Option<String>,
    optional: bool,
    alternatives: Vec<String>,
    text: Option<String>,
}

/// A gate, rendered, with its index.
struct RenderedGate {
    index: usize,
    name: Option<String>,
    command: Option<String>,
    timeout: Option<Json>,
}

/// A settings entry as the uniqueness rule sees it: its label, its target with `.` segments
/// dropped, its mode and its section.
pub(super) type UniqueEntry = (String, String, String, Option<String>);

/// The README's single pass over `template`; a name without a value stays as it is.
fn render_text(template: &str, values: &HashMap<String, Json>) -> String {
    PLACEHOLDER
        .replace_all(template, |caps: &Captures<'_>| {
            let name = caps.get(1).map_or("", |m| m.as_str());
            match values.get(name) {
                Some(value) => text_of(value),
                None => caps.get(0).map_or("", |m| m.as_str()).to_owned(),
            }
        })
        .into_owned()
}

/// The rendered conventions, settings and gates of `pack`.
fn render_parts(
    pack: &Pack,
    values: &HashMap<String, Json>,
) -> (String, Vec<RenderedSetting>, Vec<RenderedGate>) {
    let Some(data) = &pack.data else {
        return (String::new(), Vec::new(), Vec::new());
    };
    let mut settings = Vec::new();
    for (index, entry) in entries(data, "settings") {
        let template = typed_str(entry, "template").map(str::to_owned);
        let mode = typed_str(entry, "mode").unwrap_or("file").to_owned();
        let text = template
            .as_ref()
            .filter(|template| pack.settings_files.contains(*template))
            .and_then(|template| pack.texts.get(template));
        let alternatives = match typed(entry, "alternatives", "strings") {
            Some(Json::Array(items)) => items
                .iter()
                .filter_map(|item| match item {
                    Json::String(text) => Some(render_text(text, values)),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        settings.push(RenderedSetting {
            index,
            target: typed_str(entry, "target").map(|target| render_text(target, values)),
            kind: typed_str(entry, "kind").map(str::to_owned),
            section: if mode == "fragment" {
                typed_str(entry, "section").map(str::to_owned)
            } else {
                None
            },
            optional: matches!(typed(entry, "optional", "boolean"), Some(Json::Bool(true))),
            alternatives,
            text: text.map(|text| render_text(text, values)),
            template,
            mode,
        });
    }
    let mut gates = Vec::new();
    for (index, entry) in entries(data, "gates") {
        gates.push(RenderedGate {
            index,
            name: typed_str(entry, "name").map(str::to_owned),
            command: typed_str(entry, "command").map(|command| render_text(command, values)),
            timeout: super::get(entry, "timeout").cloned(),
        });
    }
    let conventions = render_text(
        pack.texts.get("conventions.md").map_or("", String::as_str),
        values,
    );
    (conventions, settings, gates)
}

/// The path with its `.` segments dropped, or as it is when it is no usable path.
fn normalised(path: &str) -> String {
    path_problem(path, true).unwrap_or_else(|_| path.to_owned())
}

fn optional_text(text: Option<&String>) -> Json {
    text.map_or(Json::Null, |text| Json::String(text.clone()))
}

/// The render output of a checked pack with values for every parameter.
fn render_pack(pack: &Pack, values: &HashMap<String, Json>) -> Json {
    let (conventions, settings, gates) = render_parts(pack, values);
    let data = pack.data.as_ref();
    let field = |name: &str| {
        data.and_then(|data| super::get(data, name))
            .cloned()
            .unwrap_or(Json::Null)
    };
    let values: Vec<(String, Json)> = pack
        .params
        .iter()
        .map(|param| {
            let value = values
                .get(&param.name)
                .cloned()
                .or_else(|| param.default.clone())
                .unwrap_or(Json::Null);
            (param.name.clone(), value)
        })
        .collect();
    let settings = settings
        .iter()
        .map(|setting| {
            Json::Object(vec![
                ("template".into(), optional_text(setting.template.as_ref())),
                (
                    "target".into(),
                    setting
                        .target
                        .as_deref()
                        .map_or(Json::Null, |target| Json::String(normalised(target))),
                ),
                ("kind".into(), optional_text(setting.kind.as_ref())),
                ("mode".into(), Json::String(setting.mode.clone())),
                ("section".into(), optional_text(setting.section.as_ref())),
                ("optional".into(), Json::Bool(setting.optional)),
                (
                    "alternatives".into(),
                    Json::Array(
                        setting
                            .alternatives
                            .iter()
                            .map(|alternative| Json::String(normalised(alternative)))
                            .collect(),
                    ),
                ),
                ("text".into(), optional_text(setting.text.as_ref())),
            ])
        })
        .collect();
    let gates = gates
        .into_iter()
        .map(|gate| {
            let mut object = vec![
                ("name".into(), optional_text(gate.name.as_ref())),
                ("command".into(), optional_text(gate.command.as_ref())),
            ];
            if let Some(timeout) = gate.timeout {
                object.push(("timeout".into(), timeout));
            }
            Json::Object(object)
        })
        .collect();
    Json::Object(vec![
        ("pack".into(), field("id")),
        ("version".into(), field("version")),
        ("values".into(), Json::Object(values)),
        ("conventions".into(), Json::String(conventions)),
        ("settings".into(), Json::Array(settings)),
        ("gates".into(), Json::Array(gates)),
    ])
}

/// The violations of the rules checked on rendered text, and the pack's own entries for the
/// uniqueness rule. `base_entries` are the base's, when the pack is derived from a clean base.
pub(super) fn rendered_problems(
    pack: &Pack,
    values: &HashMap<String, Json>,
    base_entries: Option<Vec<UniqueEntry>>,
) -> (Vec<(&'static str, String)>, Vec<UniqueEntry>) {
    let (_, settings, gates) = render_parts(pack, values);
    let mut violations = Vec::new();
    let mut add = |rule: &'static str, path: &[Part], message: &str| {
        violations.push((rule, one_line(&pack.field(path, message))));
    };
    let mut own = Vec::new();
    for setting in &settings {
        let path = vec![key("settings"), Part::Index(setting.index)];
        if let Some(target) = &setting.target {
            let mut kept = path_problem(target, true);
            if kept.is_ok() && target.contains(GLOB_CHARS) {
                kept = Err("holds a glob character".to_owned());
            }
            match kept {
                Err(problem) => {
                    let mut at = path.clone();
                    at.push(key("target"));
                    add(
                        "path-target",
                        &at,
                        &format!("renders to {}, which {problem}", repr_str(target)),
                    );
                }
                Ok(kept) => own.push((
                    dotted(&path),
                    kept,
                    setting.mode.clone(),
                    setting.section.clone(),
                )),
            }
        }
        for (k, alternative) in setting.alternatives.iter().enumerate() {
            if let Err(problem) = path_problem(alternative, true) {
                let mut at = path.clone();
                at.extend([key("alternatives"), Part::Index(k)]);
                add(
                    "path-alternatives",
                    &at,
                    &format!("renders to {}, which {problem}", repr_str(alternative)),
                );
            }
        }
        if let (true, Some(section), Some(text)) =
            (setting.mode == "fragment", &setting.section, &setting.text)
        {
            let template = setting.template.clone().unwrap_or_default();
            for problem in fragment_problems(text, section) {
                let mut at = path.clone();
                at.push(key("template"));
                add("fragment-header", &at, &format!("{template}: {problem}"));
            }
        }
    }
    let mut combined = base_entries.unwrap_or_default();
    combined.extend(own.iter().cloned());
    for problem in unique_problems(&combined) {
        violations.push(("settings-unique", format!("pack.yaml: {problem}")));
    }
    for gate in &gates {
        let Some(command) = &gate.command else {
            continue;
        };
        let at = vec![key("gates"), Part::Index(gate.index), key("command")];
        match shlex_split(command) {
            Err(error) => {
                let detail = one_line(&pack.field(&at, &format!("{}: {error}", repr_str(command))));
                violations.push(("gate-command", detail));
            }
            Ok(words) if words.is_empty() => {
                let detail =
                    one_line(&pack.field(&at, &format!("{} has no word", repr_str(command))));
                violations.push(("gate-command", detail));
            }
            Ok(_) => {}
        }
    }
    (violations, own)
}

/// What breaks the fragment rule in the rendered fragment `text` of the section `section`.
fn fragment_problems(text: &str, section: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let lines: Vec<&str> = text.split('\n').collect();
    if !HEADER_LINE.is_match(py_strip(lines.first().copied().unwrap_or(""))) {
        problems.push("does not start with a header line".to_owned());
    }
    let mut seen: Vec<String> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let number = index + 1;
        let stripped = py_strip(line);
        if DOUBLE_HEADER.is_match(stripped) {
            problems.push(format!("line {number}: a [[...]] header"));
        }
        let Some(name) = HEADER_LINE
            .captures(stripped)
            .and_then(|caps| caps.get(1))
            .map(|m| m.as_str().to_owned())
        else {
            continue;
        };
        let under = name
            .strip_prefix(section)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|rest| !rest.is_empty());
        if name != section && !under {
            problems.push(format!(
                "line {number}: the header {} is not {} or under it",
                repr_str(&name),
                repr_str(section)
            ));
        }
        if seen.contains(&name) {
            problems.push(format!(
                "line {number}: the header {} is repeated",
                repr_str(&name)
            ));
        }
        seen.push(name);
    }
    problems
}

/// A rendered target and its section.
type TargetSection = (String, Option<String>);

fn repr_section(section: Option<&String>) -> String {
    section.map_or_else(|| "None".to_owned(), |section| repr_str(section))
}

/// What breaks the uniqueness rule among `items`.
fn unique_problems(items: &[UniqueEntry]) -> Vec<String> {
    let mut problems = Vec::new();
    // each (target, section) pair with the label and mode of its first entry
    let mut pairs: Vec<(TargetSection, (String, String))> = Vec::new();
    let mut by_target: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for (label, target, mode, section) in items {
        let pair = (target.clone(), section.clone());
        match pairs.iter().find(|(seen, _)| *seen == pair) {
            Some((_, (first, first_mode))) if mode != "file" && first_mode != "file" => {
                problems.push(format!(
                    "{label} repeats the target {} and section {} of {first}",
                    repr_str(target),
                    repr_section(section.as_ref())
                ));
            }
            Some(_) => {}
            None => pairs.push((pair, (label.clone(), mode.clone()))),
        }
        match by_target.iter_mut().find(|(seen, _)| seen == target) {
            Some((_, users)) => users.push((label.clone(), mode.clone())),
            None => by_target.push((target.clone(), vec![(label.clone(), mode.clone())])),
        }
    }
    for (target, users) in &by_target {
        let first_file = users.iter().find(|(_, mode)| mode == "file");
        if let (Some((file, _)), true) = (first_file, users.len() > 1) {
            let others: Vec<&str> = users
                .iter()
                .filter(|(label, _)| label != file)
                .map(|(label, _)| label.as_str())
                .collect();
            problems.push(format!(
                "{file} is a file entry whose target {} {} also use",
                repr_str(target),
                others.join(", ")
            ));
        }
    }
    problems
}

/// Applies the base rule; returns the base's rendered entries when the base itself is clean.
pub(super) fn check_base(tree: &Tree, pack: &mut Pack) -> Option<Vec<UniqueEntry>> {
    let base_id = typed_str(pack.data.as_ref()?, "base")?.to_owned();
    if base_id == pack.id {
        let detail = pack.field(&[key("base")], "names the pack itself");
        pack.add("base", &detail);
        return None;
    }
    if !tree.is_pack(&base_id) {
        let detail = pack.field(
            &[key("base")],
            &format!("{} names no pack", repr_str(&base_id)),
        );
        pack.add("base", &detail);
        return None;
    }
    let base = analyse(tree, &base_id);
    if base
        .data
        .as_ref()
        .is_some_and(|data| super::has(data, "base"))
    {
        let detail = pack.field(
            &[key("base")],
            &format!("{} has a base of its own", repr_str(&base_id)),
        );
        pack.add("base", &detail);
        return None;
    }
    if base.data.is_none() || !base.violations.is_empty() {
        return None;
    }
    let (problems, own) = rendered_problems(&base, &base.defaults(), None);
    if !problems.is_empty() {
        return None;
    }
    Some(
        own.into_iter()
            .map(|(label, target, mode, section)| {
                (format!("{base_id}: {label}"), target, mode, section)
            })
            .collect(),
    )
}

/// What [`render`] gives for a usable request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rendered {
    /// The pack renders: the JSON object's text, without a final newline.
    Json(String),
    /// The pack or the given values break rules; nothing renders.
    Violations(Vec<Violation>),
}

/// A given value read by its parameter's type.
fn literal(param: &super::Param, text: &str) -> Result<Json, Unusable> {
    match param.kind {
        "integer" => match text.parse::<i64>() {
            Ok(number) if is_plain_integer(text) => Ok(Json::Int(number)),
            _ => Err(Unusable::new(format!(
                "{}={} is not a plain decimal integer within +-{INT_LIMIT}",
                param.name,
                repr_str(text)
            ))),
        },
        "boolean" => match text {
            "true" => Ok(Json::Bool(true)),
            "false" => Ok(Json::Bool(false)),
            _ => Err(Unusable::new(format!(
                "{}={} is not true or false",
                param.name,
                repr_str(text)
            ))),
        },
        _ => Ok(Json::String(text.to_owned())),
    }
}

/// Renders the pack `id` of `tree` with the `given` values, each a parameter name and its text;
/// the names are distinct. An unknown pack, an undeclared name and an ill-typed value are
/// [`Unusable`]; the pack's own violations, and those of the values, are
/// [`Rendered::Violations`].
pub fn render(tree: &Tree, id: &str, given: &[(String, String)]) -> Result<Rendered, Unusable> {
    if !tree.is_pack(id) {
        return Err(Unusable::new(format!(
            "no pack {} under the root",
            repr_str(id)
        )));
    }
    let as_violations = |found: Vec<(&'static str, String)>| {
        Rendered::Violations(
            found
                .into_iter()
                .map(|(rule, detail)| Violation {
                    pack: id.to_owned(),
                    rule,
                    detail,
                })
                .collect(),
        )
    };
    let (pack, violations) = checked(tree, id);
    if !violations.is_empty() {
        return Ok(as_violations(violations));
    }
    let mut values = pack.defaults();
    let mut chosen = Vec::new();
    for (name, text) in given {
        let Some(param) = pack.params.iter().find(|param| param.name == *name) else {
            return Err(Unusable::new(format!(
                "{id} declares no parameter {}",
                repr_str(name)
            )));
        };
        let value = literal(param, text)?;
        values.insert(name.clone(), value.clone());
        chosen.push((param, value));
    }
    let mut found = Vec::new();
    for (param, value) in chosen {
        let name = &param.name;
        if let Some(choices) = &param.choices
            && !choices.contains(&value)
        {
            let choices = repr(&Json::Array(choices.clone()));
            found.push((
                "param-choices",
                format!("{name}={} is not one of {choices}", repr(&value)),
            ));
        }
        if let Json::String(text) = &value {
            for problem in string_problems(param, text, pack.path_names.contains(name)) {
                found.push((
                    "value-string",
                    format!("{name}={} {problem}", repr_str(text)),
                ));
            }
        }
    }
    let (problems, _) = rendered_problems(&pack, &values, None);
    found.extend(problems);
    if !found.is_empty() {
        return Ok(as_violations(found));
    }
    Ok(Rendered::Json(dumps(
        &render_pack(&pack, &values),
        Style::DISK,
    )))
}
