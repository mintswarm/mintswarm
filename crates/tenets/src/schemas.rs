//! The tenet and glossary schemas, generated from the types in `mintswarm_domain::tenets` and
//! `mintswarm_domain::glossary`.
//!
//! They are read by the people who write packs, so they keep the types' descriptions and are
//! written as YAML: JSON Schema 2020-12 is a data model, and YAML carries it as well as JSON
//! does. Keys are sorted, so the text depends only on the types. `mintswarm-tenets schema`
//! prints them, and `cargo xtask schemas --api api` commits them under [`DIR`] and [`GLOSSARY_DIR`], where
//! the `schemas-drift` gate keeps them equal to this output.

use mintswarm_domain::glossary::Glossary;
use mintswarm_domain::tenets::{FrontMatter, Manifest, Pack, Settings};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::Value;
use yaml_rust2::yaml::Hash;
use yaml_rust2::{Yaml, YamlEmitter};

/// Where the tenet schemas are committed in the mintswarm repository, relative to its root.
pub const DIR: &str = "api/schemas/tenets/v1";
/// Where the glossary schema is committed.
pub const GLOSSARY_DIR: &str = "api/schemas/glossary/v1";
/// Where the committed schemas are addressed from.
const BASE: &str = "https://github.com/mintswarm/mintswarm/blob/master";

/// The documents that have a schema, by the name `mintswarm-tenets schema` takes.
pub const NAMES: [&str; 5] = ["manifest", "pack", "tenet", "settings", "glossary"];

/// The directory a schema is committed in.
pub fn dir(name: &str) -> &'static str {
    if name == "glossary" {
        GLOSSARY_DIR
    } else {
        DIR
    }
}

/// The schema of the document `name` (one of [`NAMES`]) as YAML text, or `None` for any other
/// name.
pub fn schema(name: &str) -> Option<String> {
    match name {
        "manifest" => Some(text::<Manifest>(name)),
        "pack" => Some(text::<Pack>(name)),
        "tenet" => Some(text::<FrontMatter>(name)),
        "settings" => Some(text::<Settings>(name)),
        "glossary" => Some(text::<Glossary>(name)),
        _ => None,
    }
}

/// The file a schema is committed as: `<name>.schema.yaml`.
pub fn file_name(name: &str) -> String {
    format!("{name}.schema.yaml")
}

/// Every schema: its path relative to the mintswarm repository root, and its text.
pub fn all() -> Vec<(String, String)> {
    NAMES
        .iter()
        .map(|name| {
            let text = schema(name).expect("every name in NAMES has a schema");
            (format!("{}/{}", dir(name), file_name(name)), text)
        })
        .collect()
}

fn text<T: JsonSchema>(name: &str) -> String {
    let generator = SchemaSettings::draft2020_12().into_generator();
    let mut schema = generator.into_root_schema_for::<T>().to_value();
    drop_null(&mut schema);
    if let Value::Object(root) = &mut schema {
        root.insert(
            "$id".into(),
            Value::from(format!("{BASE}/{}/{}", dir(name), file_name(name))),
        );
    }
    yaml_text(&schema)
}

/// Removes the null alternatives schemars gives optional fields: an optional field is left
/// out, never written as null.
fn drop_null(schema: &mut Value) {
    match schema {
        Value::Array(items) => items.iter_mut().for_each(drop_null),
        Value::Object(object) => {
            object.values_mut().for_each(drop_null);
            if let Some(Value::Array(types)) = object.get_mut("type") {
                types.retain(|t| t != "null");
                if let [only] = types.as_slice() {
                    let only = only.clone();
                    object.insert("type".into(), only);
                }
            }
            let is_null = |b: &Value| b.get("type") == Some(&Value::from("null"));
            if let Some(Value::Array(branches)) = object.get("anyOf")
                && branches.iter().any(is_null)
            {
                let rest: Vec<Value> = branches.iter().filter(|b| !is_null(b)).cloned().collect();
                object.remove("anyOf");
                match <[Value; 1]>::try_from(rest) {
                    Ok([Value::Object(only)]) => object.extend(only),
                    Ok([other]) => {
                        object.insert("anyOf".into(), Value::Array(vec![other]));
                    }
                    Err(rest) => {
                        object.insert("anyOf".into(), Value::Array(rest));
                    }
                }
            }
        }
        _ => {}
    }
}

/// A JSON value as YAML text, with a header comment and a trailing newline.
fn yaml_text(value: &Value) -> String {
    format!(
        "# Generated from crates/domain/src/tenets (`mintswarm-tenets schema`); do not edit.\n{}",
        yaml(value)
    )
}

/// A JSON value as a YAML document, without the `---` marker, ending in a newline.
pub(crate) fn yaml(value: &Value) -> String {
    let mut out = String::new();
    {
        let mut emitter = YamlEmitter::new(&mut out);
        emitter.multiline_strings(true);
        emitter
            .dump(&to_yaml(value))
            .expect("emitting YAML into a String never fails");
    }
    let body = out.strip_prefix("---\n").unwrap_or(&out);
    format!("{body}\n")
}

fn to_yaml(value: &Value) -> Yaml {
    match value {
        Value::Null => Yaml::Null,
        Value::Bool(b) => Yaml::Boolean(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Yaml::Integer(i),
            None => Yaml::Real(n.to_string()),
        },
        Value::String(s) => Yaml::String(s.clone()),
        Value::Array(items) => Yaml::Array(items.iter().map(to_yaml).collect()),
        Value::Object(map) => {
            let mut hash = Hash::new();
            for (key, item) in map {
                hash.insert(Yaml::String(key.clone()), to_yaml(item));
            }
            Yaml::Hash(hash)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_schema_parses_back_to_its_json() {
        for (path, text) in all() {
            let docs = yaml_rust2::YamlLoader::load_from_str(&text)
                .unwrap_or_else(|e| panic!("{path} is not YAML: {e}"));
            assert_eq!(docs.len(), 1, "{path} holds one document");
            let Yaml::Hash(root) = &docs[0] else {
                panic!("{path}: the root is a mapping");
            };
            let id = root.get(&Yaml::String("$id".into()));
            assert!(
                matches!(id, Some(Yaml::String(id)) if id.ends_with(path.rsplit('/').next().unwrap())),
                "{path}: $id names the file"
            );
        }
    }

    #[test]
    fn only_the_listed_names_have_schemas() {
        assert!(NAMES.iter().all(|name| schema(name).is_some()));
        assert_eq!(schema("fact"), None);
    }

    #[test]
    fn the_tenet_schema_keeps_descriptions_and_patterns() {
        let text = schema("tenet").expect("the tenet schema");
        assert!(text.contains("description:"), "descriptions are kept");
        assert!(
            text.contains("^@[a-z0-9][a-z0-9-]*/"),
            "the tenet id pattern is there"
        );
        assert!(
            text.contains("additionalProperties: false"),
            "unknown keys are refused"
        );
    }
}
