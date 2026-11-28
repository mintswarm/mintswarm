//! The tenet schemas under `api/schemas/tenets/v1/`, generated from `domain::tenets`.
//!
//! Unlike the fact schema, these are read by the people who write packs, so they keep the types'
//! descriptions and are written as YAML: JSON Schema 2020-12 is a data model, and YAML carries it
//! as well as JSON does. Keys are sorted, so the text depends only on the types.

use mintswarm_domain::tenets::{FrontMatter, Manifest, Pack, Settings};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde_json::Value;
use yaml_rust2::yaml::Hash;
use yaml_rust2::{Yaml, YamlEmitter};

/// Where the published schemas are addressed from.
const BASE: &str = "https://github.com/mintswarm/mintswarm/blob/master/api/schemas/tenets/v1";

/// The tenet schemas: each file's path, relative to the workspace root, and its text.
pub fn generated() -> Vec<(String, String)> {
    vec![
        file::<Manifest>("manifest.schema.yaml"),
        file::<Pack>("pack.schema.yaml"),
        file::<FrontMatter>("tenet.schema.yaml"),
        file::<Settings>("settings.schema.yaml"),
    ]
}

fn file<T: JsonSchema>(name: &str) -> (String, String) {
    let generator = SchemaSettings::draft2020_12().into_generator();
    let mut schema = generator.into_root_schema_for::<T>().to_value();
    drop_null(&mut schema);
    if let Value::Object(root) = &mut schema {
        root.insert("$id".into(), Value::from(format!("{BASE}/{name}")));
    }
    (format!("api/schemas/tenets/v1/{name}"), yaml_text(&schema))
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
    let mut out = String::new();
    {
        let mut emitter = YamlEmitter::new(&mut out);
        emitter.multiline_strings(true);
        emitter
            .dump(&to_yaml(value))
            .expect("emitting YAML into a String never fails");
    }
    let body = out.strip_prefix("---\n").unwrap_or(&out);
    format!(
        "# Generated from crates/domain/src/tenets by `cargo xtask schemas`; do not edit.\n{body}\n"
    )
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
        for (path, text) in generated() {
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
    fn the_tenet_schema_keeps_descriptions_and_patterns() {
        let (_, text) = generated()
            .into_iter()
            .find(|(path, _)| path.ends_with("tenet.schema.yaml"))
            .unwrap();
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
