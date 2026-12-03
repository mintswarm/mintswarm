//! The home table and the typed documents name the same keys: for each document type, the leaf
//! paths its derived JSON Schema gives are the rows of `HOMES` homed in that document, with
//! `<stage>` expanded over every stage and the document's prefix taken off. Also the mapping
//! scope, the project-record home and misplaced keys named as written in both documents.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_config::{
    DefinitionsDocument, DocumentKind, HOMES, HomeError, LocationKind, Lookup, MappingDocument,
    RepositoryDocument, Scope, SettingsDocument, Stage, check_homes, home_of, leaf_paths,
    parse_yaml, split,
};
use schemars::{JsonSchema, schema_for};
use serde_json::Value;

/// The `HOMES` rows of `document`, with `<stage>` expanded over every stage and the document's
/// prefix taken off.
fn rows(document: DocumentKind) -> BTreeSet<String> {
    let prefix: String = document
        .prefix()
        .iter()
        .map(|key| format!("{key}."))
        .collect();
    let mut rows = BTreeSet::new();
    for home in HOMES.iter().filter(|home| home.document == document) {
        let pattern = home.pattern.strip_prefix(&prefix).unwrap_or(home.pattern);
        if pattern.contains("<stage>") {
            for stage in Stage::ALL {
                rows.insert(pattern.replace("<stage>", stage.name()));
            }
        } else {
            rows.insert(pattern.to_owned());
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
fn mapping_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<MappingDocument>(DocumentKind::Mapping);
    assert_eq!(leaves, homes);
    assert!(homes.iter().all(|home| !home.starts_with("tracker.")));
}

#[test]
fn every_document_kind_has_homes() {
    for kind in DocumentKind::ALL {
        assert!(!rows(kind).is_empty(), "{kind} has no home");
    }
}

fn yaml(text: &str) -> Value {
    parse_yaml(text).expect("YAML")
}

#[test]
fn mapping_scope_replaces_tracker_scope() {
    let mapping = DocumentKind::Mapping;
    assert_eq!(mapping.scope(), Scope::Mapping);
    assert_eq!(mapping.template(), "mappings/<mapping-name>.yaml");
    assert_eq!(mapping.location_kind(), LocationKind::Settings);
    assert!(DocumentKind::ALL.contains(&mapping));
    assert_eq!(home_of(&["tracker", "kind"]), Lookup::Record);

    let error = check_homes(&yaml("kind: github\n"), mapping).expect_err("kind is refused");
    assert_eq!(
        error,
        HomeError::Record {
            found: mapping,
            key: "kind".to_owned(),
        }
    );
    let text = error.to_string();
    assert!(text.contains("the project record"), "{text}");

    check_homes(
        &yaml("components:\n  source: labels\n  label: \"component:{name}\"\n"),
        mapping,
    )
    .expect("components is a mapping section");
}

/// The `Misplaced` parts of `error`: key, home and home key.
fn misplaced(error: &HomeError) -> (&str, DocumentKind, &str) {
    let HomeError::Misplaced {
        key,
        home,
        home_key,
        ..
    } = error
    else {
        panic!("not Misplaced: {error}");
    };
    (key, *home, home_key)
}

#[test]
fn misplaced_keys_are_named_as_written() {
    let cases = [
        (
            "ingest:\n  match: any\n",
            DocumentKind::Mapping,
            "ingest",
            DocumentKind::Settings,
            "tracker.ingest",
        ),
        (
            "actions:\n  merge: {}\n",
            DocumentKind::Mapping,
            "actions",
            DocumentKind::Settings,
            "tracker.actions",
        ),
        (
            "kinds:\n  source: labels\n",
            DocumentKind::Settings,
            "kinds",
            DocumentKind::Mapping,
            "kinds",
        ),
        (
            "tracker:\n  kinds:\n    source: labels\n",
            DocumentKind::Settings,
            "tracker.kinds",
            DocumentKind::Mapping,
            "kinds",
        ),
        (
            "ingest:\n  match: any\n",
            DocumentKind::Settings,
            "ingest",
            DocumentKind::Settings,
            "tracker.ingest",
        ),
    ];
    for (text, found, key, home, home_key) in cases {
        let error = check_homes(&yaml(text), found).expect_err("a misplaced key is refused");
        assert_eq!(
            misplaced(&error),
            (key, home, home_key),
            "{text} in {found}"
        );
        let message = error.to_string();
        assert!(
            message.contains(&format!("{found}: {key} is a factory setting")),
            "{message}"
        );
        assert!(
            message.contains(&format!("its home is {home} at the settings location")),
            "{message}"
        );
        assert!(message.ends_with(&format!(", as {home_key}")), "{message}");
    }
}

#[test]
fn split_refuses_root_mapping_section() {
    let config = yaml(
        "kinds:\n  source: labels\ntracker:\n  kind: github\n  short_title:\n    source: labels\n    label: \"t:{option}\"\n",
    );
    let Err(HomeError::Schema(error)) = split(&config) else {
        panic!("a root kinds is not refused as a schema error");
    };
    assert_eq!(error.path(), "kinds");
    assert!(error.to_string().contains("unknown key"), "{error}");
    // `config.yaml` has no prefix, as the documents without one; read as a mapping, a root
    // `kinds` is the mapping's own section.
    for document in DocumentKind::ALL
        .into_iter()
        .filter(|document| document.prefix().is_empty())
    {
        let paths = leaf_paths(&config, document);
        assert!(
            paths
                .iter()
                .all(|path| path != "kinds" && path != "tracker.kinds"),
            "{document}: {paths:?}"
        );
    }
}
