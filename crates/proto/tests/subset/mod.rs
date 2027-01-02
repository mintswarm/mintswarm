//! A validator for the keyword subset `mintswarm_proto::schema` writes, shared by the schema
//! tests: `type` (one name, or a list with `"null"`), `enum`, `properties`,
//! `additionalProperties`, `required`, `items`, `minimum`, `maximum`, `pattern` and
//! `minLength`, and the keywords a `$ref` leads to.
//!
//! A `$ref` is resolved and its target applied beside the node's other keywords. A reference
//! with a file part, relative to `schema::FRONTMATTER_SCHEMAS`, must name the glossary schema,
//! which is loaded with `yaml-rust2` from `test_fixtures::GLOSSARY_SCHEMA`, so that no test reads
//! outside the crate; a `#/...` reference is resolved inside the document the node belongs to,
//! the loaded one once a reference has left the frontmatter schema. The glossary schema those
//! references reach adds `oneOf` (exactly one subschema matches), `const`, `minLength` and a
//! `type` left out beside a `$ref` or a `oneOf`; `description` is ignored. The frontmatter and
//! data schemas write `minLength` themselves for a `text` string, and the two patterns the
//! validator knows, `schema::SINGLE_LINE` and `schema::LINE`: a default string's and a `line`
//! string's, `LINE` also being the glossary's `Line`. Any other pattern, type or keyword is a
//! problem.

use std::path::{Component, Path, PathBuf};

use mintswarm_proto::schema::{FRONTMATTER_SCHEMAS, LINE, SINGLE_LINE};
use mintswarm_proto::test_fixtures::{GLOSSARY_SCHEMA, GLOSSARY_SCHEMA_PATH};
use serde_json::{Map, Number, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// The keywords the validator reads.
const KEYWORDS: [&str; 14] = [
    "type",
    "enum",
    "properties",
    "additionalProperties",
    "required",
    "items",
    "minimum",
    "maximum",
    "pattern",
    "$ref",
    "oneOf",
    "const",
    "minLength",
    "description",
];

/// The workspace-relative path a reference's file part names, resolved lexically from
/// `FRONTMATTER_SCHEMAS`; `None` when it climbs above the workspace root.
fn referenced_path(file: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for component in Path::new(FRONTMATTER_SCHEMAS).join(file).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !path.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(path)
}

/// A YAML node as JSON; `None` for a node a schema never holds, such as a float or an alias.
fn yaml_to_json(yaml: &Yaml) -> Option<Value> {
    Some(match yaml {
        Yaml::Hash(entries) => {
            let mut map = Map::new();
            for (key, value) in entries {
                map.insert(key.as_str()?.to_owned(), yaml_to_json(value)?);
            }
            Value::Object(map)
        }
        Yaml::Array(items) => Value::Array(items.iter().map(yaml_to_json).collect::<Option<_>>()?),
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Integer(number) => Value::Number(Number::from(*number)),
        Yaml::Boolean(flag) => Value::Bool(*flag),
        Yaml::Null => Value::Null,
        _ => return None,
    })
}

/// The schema `reference` names, with the document its own `#/...` references resolve in;
/// `document` is the document the referring node belongs to.
pub fn resolve(reference: &str, document: &Value) -> Result<(Value, Value), String> {
    let (file, pointer) = reference.split_once('#').unwrap_or((reference, ""));
    let target = if file.is_empty() {
        document.clone()
    } else {
        if referenced_path(file).as_deref() != Some(Path::new(GLOSSARY_SCHEMA_PATH)) {
            return Err(format!(
                "{reference}: names a file other than {GLOSSARY_SCHEMA_PATH}"
            ));
        }
        let documents = YamlLoader::load_from_str(GLOSSARY_SCHEMA)
            .map_err(|error| format!("{reference}: {GLOSSARY_SCHEMA_PATH} is not YAML: {error}"))?;
        let [loaded] = documents.as_slice() else {
            return Err(format!(
                "{reference}: {GLOSSARY_SCHEMA_PATH} is not one document"
            ));
        };
        yaml_to_json(loaded).ok_or_else(|| format!("{reference}: an unexpected YAML node"))?
    };
    let schema = target
        .pointer(pointer)
        .cloned()
        .ok_or_else(|| format!("{reference}: no {pointer:?} in its document"))?;
    Ok((schema, target))
}

/// Whether `value` is of the JSON Schema type `name`, within `schema`'s bounds for integers.
fn is_type(value: &Value, name: &str, schema: &Value) -> Option<bool> {
    Some(match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "integer" => whole(value).is_some_and(|n| {
            whole(&schema["minimum"]).is_none_or(|min| n >= min)
                && whole(&schema["maximum"]).is_none_or(|max| n <= max)
        }),
        _ => return None,
    })
}

/// `value` as a whole number, signed or not; `None` for anything else.
fn whole(value: &Value) -> Option<i128> {
    value
        .as_i64()
        .map(i128::from)
        .or_else(|| value.as_u64().map(i128::from))
}

/// Collects into `problems` where `value` breaks the `type` of `schema`; `false` when the rest
/// of the schema need not be read.
fn check_type(value: &Value, schema: &Value, at: &str, problems: &mut Vec<String>) -> bool {
    let names: Vec<&str> = match schema.get("type") {
        Some(Value::String(name)) => vec![name.as_str()],
        Some(Value::Array(names)) => names.iter().filter_map(Value::as_str).collect(),
        None if schema.get("$ref").is_some() || schema.get("oneOf").is_some() => return true,
        other => {
            problems.push(format!("{at}: unknown type {other:?}"));
            return false;
        }
    };
    let mut fits = false;
    for name in &names {
        match is_type(value, name, schema) {
            Some(true) => fits = true,
            Some(false) => {}
            None => {
                problems.push(format!("{at}: unknown type {name}"));
                return false;
            }
        }
    }
    if !fits {
        problems.push(format!("{at}: {value} is not {}", schema["type"]));
    }
    fits
}

/// Collects into `problems` where `value` breaks `schema`, read through the keyword subset;
/// `document` is the document `schema` belongs to.
fn validate(value: &Value, schema: &Value, document: &Value, at: &str, problems: &mut Vec<String>) {
    if let Some(object) = schema.as_object()
        && let Some(keyword) = object.keys().find(|key| !KEYWORDS.contains(&key.as_str()))
    {
        problems.push(format!("{at}: unknown keyword {keyword}"));
        return;
    }
    if let Some(reference) = schema.get("$ref") {
        let Some(reference) = reference.as_str() else {
            problems.push(format!("{at}: $ref is not a string"));
            return;
        };
        match resolve(reference, document) {
            Ok((target, target_document)) => {
                validate(value, &target, &target_document, at, problems);
            }
            Err(problem) => {
                problems.push(format!("{at}: {problem}"));
                return;
            }
        }
    }
    if !check_type(value, schema, at, problems) {
        return;
    }
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        let matching = branches
            .iter()
            .filter(|branch| {
                let mut found = Vec::new();
                validate(value, branch, document, at, &mut found);
                found.is_empty()
            })
            .count();
        if matching != 1 {
            problems.push(format!(
                "{at}: {value} matches {matching} of the oneOf branches"
            ));
        }
    }
    if let Some(constant) = schema.get("const")
        && value != constant
    {
        problems.push(format!("{at}: {value} is not {constant}"));
    }
    if let Some(names) = schema.get("enum").and_then(Value::as_array)
        && !names.contains(value)
    {
        problems.push(format!("{at}: {value} is not in the enum"));
    }
    if let (Some(minimum), Some(text)) = (
        schema.get("minLength").and_then(Value::as_u64),
        value.as_str(),
    ) && (text.chars().count() as u64) < minimum
    {
        problems.push(format!("{at}: shorter than {minimum}"));
    }
    if let Some(pattern) = schema.get("pattern") {
        let text = value.as_str();
        if pattern == SINGLE_LINE {
            if text.is_some_and(|text| text.contains(['\r', '\n'])) {
                problems.push(format!("{at}: holds a line break"));
            }
        } else if pattern == LINE {
            if text.is_some_and(|text| text.is_empty() || text.contains('\n')) {
                problems.push(format!("{at}: is empty or holds a line feed"));
            }
        } else {
            problems.push(format!("{at}: unknown pattern {pattern}"));
        }
    }
    if let Some(object) = value.as_object() {
        let closed = schema.get("additionalProperties") == Some(&Value::Bool(false));
        for (key, field) in object {
            match schema
                .get("properties")
                .and_then(|properties| properties.get(key))
            {
                Some(property) => {
                    validate(field, property, document, &format!("{at}.{key}"), problems);
                }
                None if closed => problems.push(format!("{at}: unknown key {key}")),
                None => {}
            }
        }
        for name in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !object.contains_key(name) {
                problems.push(format!("{at}: missing key {name}"));
            }
        }
    }
    if let (Some(items), Some(schema_items)) = (value.as_array(), schema.get("items")) {
        for (index, item) in items.iter().enumerate() {
            validate(
                item,
                schema_items,
                document,
                &format!("{at}[{index}]"),
                problems,
            );
        }
    }
}

/// The problems `value` has against `schema`.
pub fn problems(value: &Value, schema: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    validate(value, schema, schema, "$", &mut problems);
    problems
}
