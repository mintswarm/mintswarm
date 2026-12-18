//! The tenet and glossary schemas, generated from the types in `mintswarm_domain::tenets` and
//! `mintswarm_domain::glossary`, the pipeline schemas, `definitions` and `pipeline-pack`,
//! generated from `mintswarm_domain::pipeline`, and the permission schemas, `ceiling`, `rule` and
//! `policy`, generated from `mintswarm_domain::permissions`.
//!
//! They are read by the people who write packs, so they keep the types' descriptions and are
//! written as YAML: JSON Schema 2020-12 is a data model, and YAML carries it as well as JSON
//! does. Keys are sorted, so the text depends only on the types. `mintswarm-tenets schema`
//! prints the schemas in [`NAMES`] only, and `cargo xtask schemas --api api` commits every
//! schema [`all`] lists under [`DIR`], [`GLOSSARY_DIR`], [`PIPELINE_DIR`] and
//! [`PERMISSIONS_DIR`], where the `schemas-drift` gate keeps them equal to this output.

use mintswarm_domain::glossary::Glossary;
use mintswarm_domain::permissions::{Ceiling, Policy, Rule};
use mintswarm_domain::pipeline::{Document, PackManifest};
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
/// Where the pipeline schemas are committed.
pub const PIPELINE_DIR: &str = "api/schemas/pipeline/v1";
/// Where the permission schemas are committed.
pub const PERMISSIONS_DIR: &str = "api/schemas/permissions/v1";
/// Where the committed schemas are addressed from.
const BASE: &str = "https://github.com/mintswarm/mintswarm/blob/master";

/// The documents that have a schema, by the name `mintswarm-tenets schema` takes.
pub const NAMES: [&str; 5] = ["manifest", "pack", "tenet", "settings", "glossary"];

/// The pipeline documents that have a schema: the definitions document and a pipeline pack's
/// `pack.yaml`. `mintswarm-tenets schema` does not print them.
pub const PIPELINE_NAMES: [&str; 2] = ["definitions", "pipeline-pack"];

/// The permission documents that have a schema: the ceiling, a grant's rule file and the pinned
/// policy. `mintswarm-tenets schema` does not print them.
pub const PERMISSION_NAMES: [&str; 3] = ["ceiling", "rule", "policy"];

/// The header line of the schemas in [`NAMES`].
const HEADER: &str =
    "# Generated from crates/domain/src/tenets (`mintswarm-tenets schema`); do not edit.";
/// The header line of the schemas in [`PIPELINE_NAMES`].
const PIPELINE_HEADER: &str =
    "# Generated from crates/domain/src/pipeline (`cargo xtask schemas --api api`); do not edit.";
/// The header line of the schemas in [`PERMISSION_NAMES`].
const PERMISSIONS_HEADER: &str = "# Generated from crates/domain/src/permissions (`cargo xtask schemas --api api`); do not edit.";

/// The directory a schema is committed in.
pub fn dir(name: &str) -> &'static str {
    if name == "glossary" {
        GLOSSARY_DIR
    } else if PIPELINE_NAMES.contains(&name) {
        PIPELINE_DIR
    } else if PERMISSION_NAMES.contains(&name) {
        PERMISSIONS_DIR
    } else {
        DIR
    }
}

/// The schema of the document `name` (one of [`NAMES`]) as YAML text, or `None` for any other
/// name.
pub fn schema(name: &str) -> Option<String> {
    match name {
        "manifest" => Some(text::<Manifest>(name, HEADER)),
        "pack" => Some(text::<Pack>(name, HEADER)),
        "tenet" => Some(text::<FrontMatter>(name, HEADER)),
        "settings" => Some(text::<Settings>(name, HEADER)),
        "glossary" => Some(text::<Glossary>(name, HEADER)),
        _ => None,
    }
}

/// The schema of the pipeline document `name` (one of [`PIPELINE_NAMES`]) as YAML text, or
/// `None` for any other name.
pub fn pipeline_schema(name: &str) -> Option<String> {
    match name {
        "definitions" => Some(text::<Document>(name, PIPELINE_HEADER)),
        "pipeline-pack" => Some(text::<PackManifest>(name, PIPELINE_HEADER)),
        _ => None,
    }
}

/// The schema of the permission document `name` (one of [`PERMISSION_NAMES`]) as YAML text, or
/// `None` for any other name.
pub fn permission_schema(name: &str) -> Option<String> {
    match name {
        "ceiling" => Some(text::<Ceiling>(name, PERMISSIONS_HEADER)),
        "rule" => Some(text::<Rule>(name, PERMISSIONS_HEADER)),
        "policy" => Some(text::<Policy>(name, PERMISSIONS_HEADER)),
        _ => None,
    }
}

/// The file a schema is committed as: `<name>.schema.yaml`.
pub fn file_name(name: &str) -> String {
    format!("{name}.schema.yaml")
}

/// Every schema: its path relative to the mintswarm repository root, and its text.
pub fn all() -> Vec<(String, String)> {
    let tenets = NAMES.iter().map(|name| {
        let text = schema(name).expect("every name in NAMES has a schema");
        (format!("{}/{}", dir(name), file_name(name)), text)
    });
    let pipeline = PIPELINE_NAMES.iter().map(|name| {
        let text = pipeline_schema(name).expect("every name in PIPELINE_NAMES has a schema");
        (format!("{}/{}", dir(name), file_name(name)), text)
    });
    let permissions = PERMISSION_NAMES.iter().map(|name| {
        let text = permission_schema(name).expect("every name in PERMISSION_NAMES has a schema");
        (format!("{}/{}", dir(name), file_name(name)), text)
    });
    tenets.chain(pipeline).chain(permissions).collect()
}

fn text<T: JsonSchema>(name: &str, header: &str) -> String {
    let generator = SchemaSettings::draft2020_12().into_generator();
    let mut schema = generator.into_root_schema_for::<T>().to_value();
    drop_null(&mut schema);
    if let Value::Object(root) = &mut schema {
        root.insert(
            "$id".into(),
            Value::from(format!("{BASE}/{}/{}", dir(name), file_name(name))),
        );
    }
    yaml_text(header, &schema)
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

/// A JSON value as YAML text, after the `header` comment line, with a trailing newline.
fn yaml_text(header: &str, value: &Value) -> String {
    format!("{header}\n{}", yaml(value))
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
        assert_eq!(NAMES, ["manifest", "pack", "tenet", "settings", "glossary"]);
        assert!(NAMES.iter().all(|name| schema(name).is_some()));
        assert_eq!(schema("fact"), None);
        assert_eq!(schema("definitions"), None);
        assert_eq!(schema("pipeline-pack"), None);
        assert!(PIPELINE_NAMES.iter().all(|n| pipeline_schema(n).is_some()));
        assert_eq!(pipeline_schema("pack"), None);
        for name in PERMISSION_NAMES {
            assert_eq!(schema(name), None, "{name}");
            let text = permission_schema(name).expect("a permission schema");
            assert!(text.starts_with(&format!("{PERMISSIONS_HEADER}\n")));
            assert!(text.contains("additionalProperties: false"), "{name}");
        }
        assert_eq!(permission_schema("definitions"), None);
    }

    #[test]
    fn all_lists_the_pipeline_then_the_permission_schemas_after_the_tenet_ones() {
        let paths: Vec<String> = all().into_iter().map(|(path, _)| path).collect();
        assert_eq!(
            paths[NAMES.len()..],
            [
                "api/schemas/pipeline/v1/definitions.schema.yaml",
                "api/schemas/pipeline/v1/pipeline-pack.schema.yaml",
                "api/schemas/permissions/v1/ceiling.schema.yaml",
                "api/schemas/permissions/v1/rule.schema.yaml",
                "api/schemas/permissions/v1/policy.schema.yaml",
            ]
        );
    }

    #[test]
    fn each_list_keeps_its_header() {
        let tenet = schema("tenet").expect("the tenet schema");
        assert!(tenet.starts_with(&format!("{HEADER}\n")));
        let definitions = pipeline_schema("definitions").expect("the definitions schema");
        assert!(definitions.starts_with(&format!("{PIPELINE_HEADER}\n")));
        assert!(
            definitions
                .lines()
                .next()
                .unwrap()
                .contains("crates/domain/src/pipeline")
        );
        assert!(
            definitions.contains("additionalProperties: false"),
            "unknown keys are refused"
        );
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
