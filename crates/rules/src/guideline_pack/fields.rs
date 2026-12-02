//! The field, parameter, value, settings, gate and placeholder rules, driven by the README's
//! field tables.

use std::collections::HashSet;
use std::sync::LazyLock;

use mintswarm_domain::records::Json;
use regex::Regex;

use super::{
    JsonPath, PLACEHOLDER, Pack, Param, Part, compile_pattern, entries, fixed, get, has, is_kind,
    join, key, one_line, typed, typed_str,
};
use crate::py::{repr, repr_str};
use crate::render::is_removed;

/// A field table entry: name, kind and whether it is required.
type Field = (&'static str, &'static str, bool);

const TOP_FIELDS: &[Field] = &[
    ("id", "string", true),
    ("version", "integer", true),
    ("name", "string", true),
    ("description", "string", false),
    ("base", "string", false),
    ("detect", "mapping", true),
    ("parameters", "entries", false),
    ("settings", "entries", false),
    ("gates", "entries", false),
];
const DETECT_FIELDS: &[Field] = &[("files", "strings", false), ("shebangs", "strings", false)];
const PARAMETER_FIELDS: &[Field] = &[
    ("name", "string", true),
    ("type", "string", true),
    ("default", "value", true),
    ("description", "string", true),
    ("choices", "list", false),
    ("pattern", "string", false),
];
const SETTING_FIELDS: &[Field] = &[
    ("template", "string", true),
    ("target", "string", true),
    ("kind", "string", true),
    ("mode", "string", false),
    ("section", "string", false),
    ("optional", "boolean", false),
    ("alternatives", "strings", false),
];
const GATE_FIELDS: &[Field] = &[
    ("name", "string", true),
    ("command", "string", true),
    ("kind", "string", true),
    ("timeout", "integer", false),
    ("optional", "boolean", false),
];
const PARAMETER_TYPES: &[&str] = &["string", "integer", "boolean"];
const SETTING_KINDS: &[&str] = &["formatter", "linter", "compiler", "toolchain", "editor"];
const SETTING_MODES: &[&str] = &["file", "fragment"];
const GATE_KINDS: &[&str] = &["format", "lint", "typecheck", "test"];

/// The glob characters a target and a template must not hold.
pub(super) const GLOB_CHARS: [char; 4] = ['*', '?', '[', ']'];

static PACK_ID: LazyLock<Regex> = LazyLock::new(|| fixed(r"\A[a-z][a-z0-9-]*\z"));
pub(super) static PARAM_NAME: LazyLock<Regex> = LazyLock::new(|| fixed(r"\A[a-z][a-z0-9_]*\z"));
static PATH_VALUE: LazyLock<Regex> = LazyLock::new(|| fixed(r"\A[A-Za-z0-9._/+-]+\z"));

/// How a field kind is named in a detail.
fn kind_name(kind: &str) -> String {
    match kind {
        "integer" => "an integer".to_owned(),
        "entries" => "a list of mappings".to_owned(),
        "strings" => "a list of strings".to_owned(),
        other => format!("a {other}"),
    }
}

/// The parameter type `name` as the module's own constant.
fn parameter_type(name: &str) -> Option<&'static str> {
    PARAMETER_TYPES.iter().copied().find(|kind| *kind == name)
}

/// Checks `obj` against a field table: a mapping, no unknown key, every required field and each
/// field of its kind.
fn check_table(pack: &mut Pack, obj: &Json, fields: &[Field], path: &[Part]) {
    let Json::Object(items) = obj else {
        let detail = pack.field(path, "is not a mapping");
        pack.add("field-type", &detail);
        return;
    };
    for (name, _) in items {
        if !fields.iter().any(|(field, _, _)| field == name) {
            let detail = pack.field(&join(path, &[key(name)]), "is not a field");
            pack.add("field-unknown", &detail);
        }
    }
    for (name, kind, required) in fields {
        match get(obj, name) {
            None if *required => {
                let detail = pack.field(path, &format!("has no {}", repr_str(name)));
                pack.add("field-missing", &detail);
            }
            None => {}
            Some(value) if !is_kind(value, kind) => {
                let detail = pack.field(
                    &join(path, &[key(name)]),
                    &format!("is not {}", kind_name(kind)),
                );
                pack.add("field-type", &detail);
            }
            Some(_) => {}
        }
    }
}

/// The string at `key` of `obj` when it is one of `values`; a string outside them is a
/// `field-enum` violation.
fn check_enum(
    pack: &mut Pack,
    obj: &Json,
    name: &str,
    values: &[&'static str],
    path: &[Part],
) -> Option<&'static str> {
    let value = typed_str(obj, name)?;
    match values.iter().copied().find(|allowed| *allowed == value) {
        Some(allowed) => Some(allowed),
        None => {
            let detail = pack.field(
                &join(path, &[key(name)]),
                &format!("{} is not one of {}", repr_str(value), values.join(", ")),
            );
            pack.add("field-enum", &detail);
            None
        }
    }
}

/// The field tables, the id, the minimum version and a non-empty `detect`.
pub(super) fn check_fields(pack: &mut Pack) {
    let Some(data) = pack.data.clone() else {
        return;
    };
    check_table(pack, &data, TOP_FIELDS, &[]);
    if let Some(id) = typed_str(&data, "id")
        && (!PACK_ID.is_match(id) || id != pack.id)
    {
        let detail = pack.field(
            &[key("id")],
            &format!(
                "{} is not a valid id equal to the directory {}",
                repr_str(id),
                repr_str(&pack.id)
            ),
        );
        pack.add("id", &detail);
    }
    if let Some(Json::Int(version)) = typed(&data, "version", "integer")
        && *version < 1
    {
        let detail = pack.field(&[key("version")], &format!("{version} is below 1"));
        pack.add("version-min", &detail);
    }
    if let Some(detect) = get(&data, "detect") {
        check_table(pack, detect, DETECT_FIELDS, &[key("detect")]);
        if let Json::Object(_) = detect {
            let lists: Vec<Option<usize>> = ["files", "shebangs"]
                .iter()
                .map(|name| match get(detect, name) {
                    None => Some(0),
                    Some(Json::Array(items)) => Some(items.len()),
                    Some(_) => None,
                })
                .collect();
            if lists.iter().all(Option::is_some) && lists.iter().flatten().sum::<usize>() == 0 {
                let detail = pack.field(&[key("detect")], "lists no file glob or shebang");
                pack.add("detect-empty", &detail);
            }
        }
    }
    for (name, fields) in [
        ("parameters", PARAMETER_FIELDS),
        ("settings", SETTING_FIELDS),
        ("gates", GATE_FIELDS),
    ] {
        if let Some(Json::Array(items)) = typed(&data, name, "entries") {
            for (index, item) in items.iter().enumerate() {
                check_table(pack, item, fields, &[key(name), Part::Index(index)]);
            }
        }
    }
}

/// The parameter rules and the value rules on each parameter's default and choices. Needs
/// [`check_placeholders`] first, for the names used in paths and commands.
pub(super) fn check_parameters(pack: &mut Pack) {
    let Some(data) = pack.data.clone() else {
        return;
    };
    let mut seen = HashSet::new();
    for (index, entry) in entries(&data, "parameters") {
        let path = vec![key("parameters"), Part::Index(index)];
        let mut name = typed_str(entry, "name").map(str::to_owned);
        let kind = check_enum(pack, entry, "type", PARAMETER_TYPES, &path).and_then(parameter_type);
        if let Some(given) = name.clone() {
            if !PARAM_NAME.is_match(&given) {
                let detail = pack.field(
                    &join(&path, &[key("name")]),
                    &format!("{} is not a valid name", repr_str(&given)),
                );
                pack.add("param-name", &detail);
                name = None;
            } else if !seen.insert(given.clone()) {
                let detail = pack.field(
                    &join(&path, &[key("name")]),
                    &format!("{} is repeated", repr_str(&given)),
                );
                pack.add("param-unique", &detail);
                name = None;
            }
        }
        let mut compiled = None;
        if has(entry, "pattern") && matches!(kind, Some("integer" | "boolean")) {
            let detail = pack.field(
                &join(&path, &[key("pattern")]),
                &format!("is not allowed for {}", kind.unwrap_or_default()),
            );
            pack.add("param-pattern", &detail);
        } else if let Some(pattern) = typed_str(entry, "pattern") {
            match compile_pattern(pattern) {
                Ok(regex) => compiled = Some((pattern.to_owned(), regex)),
                Err(error) => {
                    let detail = pack.field(
                        &join(&path, &[key("pattern")]),
                        &format!("does not compile: {}", one_line(&error.to_string())),
                    );
                    pack.add("param-pattern", &detail);
                }
            }
        }
        let Some(kind) = kind else {
            continue;
        };
        let default = get(entry, "default").cloned();
        let has_default = default.as_ref().is_some_and(|value| is_kind(value, kind));
        if let (Some(value), false) = (&default, has_default) {
            let detail = pack.field(
                &join(&path, &[key("default")]),
                &format!("{} is not {}", repr(value), kind_name(kind)),
            );
            pack.add("param-default", &detail);
        }
        let mut param = Param {
            name: name.clone().unwrap_or_default(),
            kind,
            default: default.clone(),
            has_default,
            choices: None,
            pattern: compiled,
        };
        check_choices(pack, entry, &mut param, &path);
        if kind == "string" {
            let mut values: Vec<(String, Json)> = Vec::new();
            if has_default && let Some(value) = &default {
                values.push(("default".to_owned(), value.clone()));
            }
            for (k, value) in param.choices.iter().flatten().enumerate() {
                values.push((format!("choices[{k}]"), value.clone()));
            }
            let in_paths = name
                .as_ref()
                .is_some_and(|name| pack.path_names.contains(name));
            for (label, value) in values {
                let Json::String(text) = &value else {
                    continue;
                };
                for problem in string_problems(&param, text, in_paths) {
                    let detail =
                        pack.field(&path, &format!("{label} {} {problem}", repr_str(text)));
                    pack.add("value-string", &detail);
                }
            }
        }
        if name.is_some() {
            pack.params.push(param);
        }
    }
}

/// The `choices` rules of one parameter; sets its choices when every one is of its type.
fn check_choices(pack: &mut Pack, entry: &Json, param: &mut Param, path: &[Part]) {
    if !has(entry, "choices") {
        return;
    }
    let at = join(path, &[key("choices")]);
    if param.kind == "boolean" {
        let detail = pack.field(&at, "is not allowed for boolean");
        pack.add("param-choices", &detail);
        return;
    }
    let Some(Json::Array(choices)) = typed(entry, "choices", "list") else {
        return;
    };
    if choices.is_empty() {
        let detail = pack.field(&at, "is empty");
        pack.add("param-choices", &detail);
        return;
    }
    let mut good = true;
    for (k, value) in choices.iter().enumerate() {
        let here = join(&at, &[Part::Index(k)]);
        if !is_kind(value, param.kind) {
            let detail = pack.field(
                &here,
                &format!("{} is not {}", repr(value), kind_name(param.kind)),
            );
            pack.add("param-choices", &detail);
            good = false;
        } else if choices[..k].contains(value) {
            let detail = pack.field(&here, &format!("{} is repeated", repr(value)));
            pack.add("param-choices", &detail);
        }
    }
    if good {
        param.choices = Some(choices.clone());
        if let (true, Some(default)) = (param.has_default, &param.default)
            && !choices.contains(default)
        {
            let detail = pack.field(&at, &format!("does not hold the default {}", repr(default)));
            pack.add("param-choices", &detail);
        }
    }
}

/// What breaks the value rules in the string `value` of `param`; `in_paths` when the parameter
/// is in a target, an alternative or a command.
pub(super) fn string_problems(param: &Param, value: &str, in_paths: bool) -> Vec<String> {
    let mut problems = Vec::new();
    if value.chars().any(is_removed) {
        problems.push("holds a control character".to_owned());
    }
    if let Some((pattern, regex)) = &param.pattern
        && !regex.is_match(value)
    {
        problems.push(format!(
            "does not fully match the pattern {}",
            repr_str(pattern)
        ));
    }
    if in_paths && (!PATH_VALUE.is_match(value) || value.starts_with('-')) {
        problems.push(
            "is used in a path or command, so must fully match [A-Za-z0-9._/+-]+ and not start with '-'"
                .to_owned(),
        );
    }
    problems
}

/// The `(path, string)` of every place pack.yaml may hold placeholders: each target, each
/// alternative and each gate command.
pub(super) fn allowed_strings(data: &Json) -> Vec<(JsonPath, String)> {
    let mut out = Vec::new();
    for (index, entry) in entries(data, "settings") {
        let path = [key("settings"), Part::Index(index)];
        if let Some(target) = typed_str(entry, "target") {
            out.push((join(&path, &[key("target")]), target.to_owned()));
        }
        if let Some(Json::Array(alternatives)) = get(entry, "alternatives") {
            for (k, alternative) in alternatives.iter().enumerate() {
                if let Json::String(text) = alternative {
                    out.push((
                        join(&path, &[key("alternatives"), Part::Index(k)]),
                        text.clone(),
                    ));
                }
            }
        }
    }
    for (index, entry) in entries(data, "gates") {
        if let Some(command) = typed_str(entry, "command") {
            out.push((
                vec![key("gates"), Part::Index(index), key("command")],
                command.to_owned(),
            ));
        }
    }
    out
}

/// Every string in `value`, with its path, in document order.
fn all_strings(value: &Json, path: &mut JsonPath, out: &mut Vec<(JsonPath, String)>) {
    match value {
        Json::String(text) => out.push((path.clone(), text.clone())),
        Json::Object(items) => {
            for (name, item) in items {
                path.push(key(name));
                all_strings(item, path, out);
                path.pop();
            }
        }
        Json::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push(Part::Index(index));
                all_strings(item, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

/// The placeholder rules; also records the declared names and the names used in paths and
/// commands, which [`check_parameters`] needs.
pub(super) fn check_placeholders(pack: &mut Pack) {
    let Some(data) = pack.data.clone() else {
        return;
    };
    let allowed = allowed_strings(&data);
    let mut strings = Vec::new();
    all_strings(&data, &mut Vec::new(), &mut strings);
    for (path, text) in &strings {
        if !allowed.iter().any(|(place, _)| place == path) && PLACEHOLDER.is_match(text) {
            let detail = pack.field(path, &format!("{} holds a placeholder", repr_str(text)));
            pack.add("placeholder-not-allowed", &detail);
        }
    }
    let mut uses: Vec<(String, String)> = Vec::new();
    for (path, text) in &allowed {
        for caps in PLACEHOLDER.captures_iter(text) {
            let name = caps.get(1).map_or("", |m| m.as_str()).to_owned();
            pack.path_names.insert(name.clone());
            uses.push((pack.field(path, "the placeholder"), name));
        }
    }
    let mut files = vec!["conventions.md".to_owned()];
    files.extend(pack.settings_files.iter().cloned());
    for rel in files {
        let text = pack.texts.get(&rel).cloned().unwrap_or_default();
        for caps in PLACEHOLDER.captures_iter(&text) {
            let name = caps.get(1).map_or("", |m| m.as_str()).to_owned();
            uses.push((format!("{rel}: the placeholder"), name));
        }
    }
    for (_, entry) in entries(&data, "parameters") {
        if let Some(name) = typed_str(entry, "name") {
            pack.declared.insert(name.to_owned());
        }
    }
    for (place, name) in &uses {
        if !pack.declared.contains(name) {
            pack.add(
                "placeholder-undeclared",
                &format!("{place} {{{{ {name} }}}} names no parameter of the pack"),
            );
        }
    }
    let used: HashSet<&str> = uses.iter().map(|(_, name)| name.as_str()).collect();
    for (index, entry) in entries(&data, "parameters") {
        if let Some(name) = typed_str(entry, "name")
            && PARAM_NAME.is_match(name)
            && !used.contains(name)
        {
            let detail = pack.field(
                &[key("parameters"), Part::Index(index), key("name")],
                &format!("{} is in no placeholder", repr_str(name)),
            );
            pack.add("placeholder-unused", &detail);
        }
    }
}

/// Whether every placeholder in `text` is a whole segment followed by `/`.
fn placeholder_segments(text: &str) -> bool {
    PLACEHOLDER.find_iter(text).all(|m| {
        let before_ok = m.start() == 0 || text[..m.start()].ends_with('/');
        let after_ok = text[m.end()..].starts_with('/');
        before_ok && after_ok
    })
}

/// The path with its `.` segments dropped, or the problem that makes it no usable path; with
/// `dot` false a `.` segment is itself a problem.
pub(super) fn path_problem(path: &str, dot: bool) -> Result<String, String> {
    if path.is_empty() {
        return Err("is empty".to_owned());
    }
    if path.contains('\\') {
        return Err("holds a backslash".to_owned());
    }
    if path.starts_with('/') {
        return Err("is absolute".to_owned());
    }
    let segments: Vec<&str> = path.split('/').collect();
    if !dot && segments.contains(&".") {
        return Err("has a '.' segment".to_owned());
    }
    let kept: Vec<&str> = segments.into_iter().filter(|s| *s != ".").collect();
    if kept.is_empty() {
        return Err("is empty once '.' segments are dropped".to_owned());
    }
    for segment in &kept {
        if segment.is_empty() {
            return Err("has an empty segment".to_owned());
        }
        if *segment == ".." || crate::py::lower(segment) == ".git" {
            return Err(format!("has a {} segment", repr_str(segment)));
        }
    }
    Ok(kept.join("/"))
}

/// The settings rules that need no rendering: `layout-settings-dir`, the enums, `section`,
/// `path-template`, `path-placeholder-segment` and `layout-unreferenced`.
pub(super) fn check_settings(pack: &mut Pack) {
    let Some(data) = pack.data.clone() else {
        return;
    };
    let items: Option<usize> = if has(&data, "settings") {
        match typed(&data, "settings", "entries") {
            Some(Json::Array(items)) => Some(items.len()),
            _ => None,
        }
    } else {
        Some(0)
    };
    if let Some(count) = items
        && (count > 0) != pack.has_settings_dir
    {
        let what = if count > 0 {
            "settings/ is missing"
        } else {
            "settings/ is present, but there are no settings entries"
        };
        pack.add("layout-settings-dir", what);
    }
    let mut templates = HashSet::new();
    for (index, entry) in entries(&data, "settings") {
        let path = vec![key("settings"), Part::Index(index)];
        check_enum(pack, entry, "kind", SETTING_KINDS, &path);
        let mode = if has(entry, "mode") {
            check_enum(pack, entry, "mode", SETTING_MODES, &path)
        } else {
            Some("file")
        };
        if mode == Some("fragment") && !has(entry, "section") {
            let detail = pack.field(&path, "is a fragment without a section");
            pack.add("section", &detail);
        } else if mode == Some("file") && has(entry, "section") {
            let detail = pack.field(
                &join(&path, &[key("section")]),
                "is not allowed in file mode",
            );
            pack.add("section", &detail);
        }
        if let Some(template) = typed_str(entry, "template") {
            templates.insert(template.to_owned());
            let mut problem = path_problem(template, false).err();
            if problem.is_none() && template.contains(GLOB_CHARS) {
                problem = Some("holds a glob character".to_owned());
            }
            if problem.is_none() && !template.starts_with("settings/") {
                problem = Some("does not start with settings/".to_owned());
            }
            if problem.is_none() && !pack.settings_files.contains(template) {
                problem = Some("names no file of the pack".to_owned());
            }
            if let Some(problem) = problem {
                let detail = pack.field(
                    &join(&path, &[key("template")]),
                    &format!("{} {problem}", repr_str(template)),
                );
                pack.add("path-template", &detail);
            }
        }
        let alone = Json::Object(vec![(
            "settings".to_owned(),
            Json::Array(vec![entry.clone()]),
        )]);
        for (place, text) in allowed_strings(&alone) {
            if !placeholder_segments(&text) {
                let place = join(&path, &place[2..]);
                let detail = pack.field(
                    &place,
                    &format!("{}: a placeholder is not a segment", repr_str(&text)),
                );
                pack.add("path-placeholder-segment", &detail);
            }
        }
    }
    if items.is_some() {
        let unreferenced: Vec<String> = pack
            .settings_files
            .iter()
            .filter(|rel| !templates.contains(*rel))
            .cloned()
            .collect();
        for rel in unreferenced {
            pack.add(
                "layout-unreferenced",
                &format!("{rel}: no settings entry names it"),
            );
        }
    }
}

/// The gate rules that need no rendering: the kind, the name, its uniqueness and the timeout.
pub(super) fn check_gates(pack: &mut Pack) {
    let Some(data) = pack.data.clone() else {
        return;
    };
    let pattern = format!("{}-[a-z0-9][a-z0-9-]*", regex::escape(&pack.id));
    let gate_name = fixed(&format!(r"\A(?:{pattern})\z"));
    let mut seen = HashSet::new();
    for (index, entry) in entries(&data, "gates") {
        let path = vec![key("gates"), Part::Index(index)];
        check_enum(pack, entry, "kind", GATE_KINDS, &path);
        if let Some(name) = typed_str(entry, "name") {
            if !gate_name.is_match(name) {
                let detail = pack.field(
                    &join(&path, &[key("name")]),
                    &format!("{} does not match {pattern}", repr_str(name)),
                );
                pack.add("gate-name", &detail);
            }
            if !seen.insert(name.to_owned()) {
                let detail = pack.field(
                    &join(&path, &[key("name")]),
                    &format!("{} is repeated", repr_str(name)),
                );
                pack.add("gate-unique", &detail);
            }
        }
        if let Some(Json::Int(timeout)) = typed(entry, "timeout", "integer")
            && *timeout < 1
        {
            let detail = pack.field(
                &join(&path, &[key("timeout")]),
                &format!("{timeout} is below 1"),
            );
            pack.add("gate-timeout", &detail);
        }
    }
}
