//! The home table and the typed documents name the same keys: for each document type, the leaf
//! paths its derived JSON Schema gives are the rows of `HOMES` homed in that document, with
//! `<stage>` expanded over every stage.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_config::{
    DefinitionsDocument, DocumentKind, HOMES, RepositoryDocument, SettingsDocument, Stage,
    TrackerDocument,
};
use schemars::{JsonSchema, schema_for};
use serde_json::Value;

/// The `HOMES` rows of `document`, with `<stage>` expanded over every stage.
fn rows(document: DocumentKind) -> BTreeSet<String> {
    let mut rows = BTreeSet::new();
    for home in HOMES.iter().filter(|home| home.document == document) {
        if home.pattern.contains("<stage>") {
            for stage in Stage::ALL {
                rows.insert(home.pattern.replace("<stage>", stage.name()));
            }
        } else {
            rows.insert(home.pattern.to_owned());
        }
    }
    rows
}

/// The schema `$ref` points to, within `root`'s `$defs`.
fn resolve<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => {
            let name = reference.trim_start_matches("#/$defs/");
            resolve(root, &root["$defs"][name])
        }
        None => schema,
    }
}

/// The non-null branch of an `anyOf` or `oneOf` with a `{type: null}` branch, as schemars emits
/// for `Option<T>`; the schema itself otherwise.
fn non_null<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    let schema = resolve(root, schema);
    for key in ["anyOf", "oneOf"] {
        if let Some(Value::Array(branches)) = schema.get(key) {
            let rest: Vec<&Value> = branches
                .iter()
                .filter(|branch| branch.get("type").and_then(Value::as_str) != Some("null"))
                .collect();
            if let [only] = rest.as_slice() {
                return non_null(root, only);
            }
        }
    }
    schema
}

/// Collects the leaf paths below `schema` at `path` into `leaves`. A path `homes` names is a
/// leaf whatever its schema, since a home leaf's inside is its own document's business.
fn walk(
    root: &Value,
    schema: &Value,
    path: &str,
    homes: &BTreeSet<String>,
    leaves: &mut BTreeSet<String>,
) {
    let schema = non_null(root, schema);
    let join = |key: &str| {
        if path.is_empty() {
            key.to_owned()
        } else {
            format!("{path}.{key}")
        }
    };
    if !path.is_empty() && homes.contains(path) {
        leaves.insert(path.to_owned());
        return;
    }
    if let Some(Value::Object(properties)) = schema.get("properties") {
        for (key, property) in properties {
            walk(root, property, &join(key), homes, leaves);
        }
    } else if let Some(entry @ Value::Object(_)) = schema.get("additionalProperties") {
        walk(root, entry, &join("<name>"), homes, leaves);
    } else {
        leaves.insert(path.to_owned());
    }
}

fn leaves_of<T: JsonSchema>(document: DocumentKind) -> (BTreeSet<String>, BTreeSet<String>) {
    let schema = serde_json::to_value(schema_for!(T)).expect("the schema is JSON");
    let homes = rows(document);
    let mut leaves = BTreeSet::new();
    walk(&schema, &schema, "", &homes, &mut leaves);
    (leaves, homes)
}

#[test]
fn definitions_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<DefinitionsDocument>(DocumentKind::Definitions);
    assert_eq!(leaves, homes);
}

#[test]
fn repository_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<RepositoryDocument>(DocumentKind::Repository);
    assert_eq!(leaves, homes);
}

#[test]
fn settings_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<SettingsDocument>(DocumentKind::Settings);
    assert_eq!(leaves, homes);
}

#[test]
fn tracker_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<TrackerDocument>(DocumentKind::Tracker);
    assert_eq!(leaves, homes);
}

#[test]
fn every_document_kind_has_homes() {
    for kind in DocumentKind::ALL {
        assert!(!rows(kind).is_empty(), "{kind} has no home");
    }
}
