//! The home table and the typed documents name the same keys: for each document type, the leaf
//! paths its derived JSON Schema gives are the rows of `HOMES` homed in that document, with
//! `<stage>` expanded over every stage and the document's prefix taken off. Also the mapping
//! scope, the trust and repository settings documents, the ceiling and the tree homes, whose keys
//! are refused in every document, the project-record home, misplaced keys named as written in both
//! documents, actions blocks named by their actions' homes, and the installation document, whose
//! `providers` is refused elsewhere naming its home.

#![cfg(test)]

use std::collections::BTreeSet;

use mintswarm_config::{
    DefinitionsDocument, DocumentKind, HOMES, HomeError, InstallationDocument, LocationKind,
    Lookup, MappingDocument, RepositoryDocument, RepositorySettingsDocument, Scope,
    SettingsDocument, Stage, TREE_HOMES, TreeHome, TrustDocument, check_homes, home_of, leaf_paths,
    load_repo_config, parse_yaml, split,
};
use mintswarm_domain::permissions::Ceiling;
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
fn trust_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<TrustDocument>(DocumentKind::Trust);
    assert_eq!(leaves, homes);
    assert_eq!(homes, BTreeSet::from(["ingest".to_owned()]));
}

#[test]
fn repository_settings_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<RepositorySettingsDocument>(DocumentKind::RepositorySettings);
    assert_eq!(leaves, homes);
    assert_eq!(homes, BTreeSet::from(["actions".to_owned()]));
}

#[test]
fn ceiling_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<Ceiling>(DocumentKind::Ceiling);
    assert_eq!(leaves, homes);
    assert!(homes.contains("deny"), "{homes:?}");
}

#[test]
fn ceiling_kind_is_the_seventh_at_the_definitions_location() {
    let ceiling = DocumentKind::Ceiling;
    assert_eq!(DocumentKind::ALL.len(), 8);
    assert_eq!(DocumentKind::ALL[6], ceiling);
    assert_eq!(ceiling.template(), "ceiling.yaml");
    assert_eq!(ceiling.location_kind(), LocationKind::Definitions);
    assert_eq!(ceiling.scope(), Scope::Project);
    assert_eq!(ceiling.prefix(), ["ceiling"]);
    check_homes(&yaml("deny:\n  shell: [\"rm\"]\n"), ceiling).expect("deny is at home");
}

#[test]
fn installation_kind_is_the_eighth_at_the_settings_location() {
    let installation = DocumentKind::Installation;
    assert_eq!(DocumentKind::ALL.len(), 8);
    assert_eq!(DocumentKind::ALL.last(), Some(&installation));
    assert_eq!(installation.template(), "installation.yaml");
    assert_eq!(installation.location_kind(), LocationKind::Settings);
    assert_eq!(installation.scope(), Scope::Project);
    assert!(installation.prefix().is_empty());
    check_homes(&yaml("providers:\n  ci: { kind: token }\n"), installation)
        .expect("providers is at home");
}

#[test]
fn installation_document_matches_its_homes() {
    let (leaves, homes) = leaves_of::<InstallationDocument>(DocumentKind::Installation);
    assert_eq!(leaves, homes);
    assert_eq!(homes, BTreeSet::from(["providers".to_owned()]));
}

#[test]
fn providers_outside_installation_yaml_names_its_home() {
    for found in [
        DocumentKind::Definitions,
        DocumentKind::Repository,
        DocumentKind::Settings,
    ] {
        let error = check_homes(&yaml("providers: {}\n"), found).expect_err("refused");
        assert_eq!(
            misplaced(&error),
            ("providers", DocumentKind::Installation, "providers"),
            "{found}"
        );
        let text = error.to_string();
        assert!(
            text.contains("its home is installation.yaml at the settings location"),
            "{text}"
        );
    }
}

#[test]
fn providers_in_a_prefixed_document_is_an_unknown_key() {
    for found in [
        DocumentKind::Mapping,
        DocumentKind::Trust,
        DocumentKind::RepositorySettings,
        DocumentKind::Ceiling,
    ] {
        let error = check_homes(&yaml("providers: {}\n"), found).expect_err("refused");
        let HomeError::Schema(error) = error else {
            panic!("{found}: not a schema error: {error}");
        };
        assert_eq!(error.path(), "providers", "{found}");
        assert!(
            error.message().starts_with("unknown key"),
            "{found}: {error}"
        );
    }
}

#[test]
fn the_permission_tree_is_the_one_tree_home() {
    assert_eq!(
        TREE_HOMES,
        [TreeHome {
            key: "permissions",
            location: LocationKind::Settings,
            template: "permissions/<agent>/<capability>/<name>.yaml",
        }]
    );
}

/// The `ceiling` and `permissions` blocks every document refuses, whatever they hold: the text,
/// the key, the home's name and its location.
fn homed_blocks() -> Vec<(String, &'static str, &'static str, &'static str)> {
    let homes = [
        ("ceiling", "ceiling.yaml", "the definitions location"),
        (
            "permissions",
            "permissions/<agent>/<capability>/<name>.yaml",
            "the settings location",
        ),
    ];
    let mut blocks = Vec::new();
    for (key, home, location) in homes {
        for value in ["{ deny: { shell: [\"rm\"] } }", "{ bogus: 1 }", "{}", "~"] {
            blocks.push((format!("{key}: {value}\n"), key, home, location));
        }
    }
    blocks
}

/// Checks that `error` is at `key` and names `home` at `location`.
fn assert_names_home(error: &HomeError, key: &str, home: &str, location: &str, what: &str) {
    let HomeError::Schema(error) = error else {
        panic!("{what}: not a schema error: {error}");
    };
    assert_eq!(error.path(), key, "{what}");
    let text = error.to_string();
    assert!(text.contains(home) && text.contains(location), "{text}");
}

#[test]
fn a_ceiling_or_permissions_key_in_any_document_names_its_home() {
    for (text, key, home, location) in homed_blocks() {
        for document in DocumentKind::ALL {
            let what = format!("{text} in {document}");
            let error = check_homes(&yaml(&text), document).expect_err(&what);
            assert_names_home(&error, key, home, location, &what);
        }
    }
}

#[test]
fn split_refuses_ceiling_and_permissions_blocks() {
    for (text, key, home, location) in homed_blocks() {
        let error = split(&yaml(&text), None).expect_err(&text);
        assert_names_home(&error, key, home, location, &text);
    }
    let error = split(&yaml("providers: {}\n"), None).expect_err("providers is refused");
    assert_names_home(
        &error,
        "providers",
        "installation.yaml",
        "the config repository's settings location",
        "providers in config.yaml",
    );
    let documents = split(&yaml("{}"), None).expect("an empty config splits");
    assert_eq!(documents.document(DocumentKind::Ceiling), None);
    assert_eq!(documents.document(DocumentKind::Installation), None);
}

#[test]
fn the_repository_config_names_the_home_of_ceiling_and_permissions() {
    for (text, key, home, location) in homed_blocks() {
        let error = load_repo_config(&text).expect_err(&text);
        assert_names_home(&HomeError::Schema(error), key, home, location, &text);
    }
}

#[test]
fn trust_and_repository_settings_kinds() {
    let trust = DocumentKind::Trust;
    assert_eq!(trust.template(), "trust.yaml");
    assert_eq!(trust.scope(), Scope::Project);
    assert_eq!(trust.location_kind(), LocationKind::Settings);
    assert_eq!(trust.prefix(), ["tracker"]);

    let settings = DocumentKind::RepositorySettings;
    assert_eq!(settings.template(), "repository-settings/<repo-key>.yaml");
    assert_eq!(settings.scope(), Scope::Repository);
    assert_eq!(settings.location_kind(), LocationKind::Settings);
    assert_eq!(settings.prefix(), ["tracker"]);

    for kind in [trust, settings] {
        assert!(DocumentKind::ALL.contains(&kind), "{kind}");
        assert_ne!(kind, DocumentKind::Repository);
        assert_ne!(kind.template(), DocumentKind::Repository.template());
    }
    assert_eq!(
        home_of(&["tracker", "ingest"]),
        Lookup::Home(DocumentKind::Trust)
    );
    assert_eq!(home_of(&["actions"]), Lookup::Home(DocumentKind::Settings));
    assert_eq!(
        home_of(&["tracker", "actions"]),
        Lookup::Home(DocumentKind::RepositorySettings)
    );
    check_homes(&yaml("ingest:\n  match: any\n"), trust).expect("ingest is at home");
    check_homes(&yaml("actions:\n  merge: {}\n"), settings).expect("actions is at home");
    check_homes(
        &yaml("actions:\n  approve_plan: {}\n"),
        DocumentKind::Settings,
    )
    .expect("actions is at home");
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
            DocumentKind::Trust,
            "ingest",
        ),
        (
            "actions:\n  merge: {}\n",
            DocumentKind::Mapping,
            "actions.merge",
            DocumentKind::RepositorySettings,
            "actions.merge",
        ),
        (
            "actions:\n  approve_plan: {}\n",
            DocumentKind::Mapping,
            "actions.approve_plan",
            DocumentKind::Settings,
            "actions.approve_plan",
        ),
        (
            "actions:\n  merge: {}\n",
            DocumentKind::Repository,
            "actions.merge",
            DocumentKind::RepositorySettings,
            "actions.merge",
        ),
        (
            "tracker:\n  actions:\n    approve_pr: {}\n",
            DocumentKind::Settings,
            "tracker.actions.approve_pr",
            DocumentKind::RepositorySettings,
            "actions.approve_pr",
        ),
        (
            "actions:\n  bogus: {}\n",
            DocumentKind::Mapping,
            "actions",
            DocumentKind::RepositorySettings,
            "actions",
        ),
        (
            "actions:\n  bogus: {}\n",
            DocumentKind::Repository,
            "actions",
            DocumentKind::Settings,
            "actions",
        ),
        (
            "actions: {}\n",
            DocumentKind::Repository,
            "actions",
            DocumentKind::Settings,
            "actions",
        ),
        (
            "actions: [merge]\n",
            DocumentKind::Trust,
            "actions",
            DocumentKind::RepositorySettings,
            "actions",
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
            DocumentKind::Trust,
            "ingest",
        ),
        (
            "ingest:\n  match: any\n",
            DocumentKind::RepositorySettings,
            "ingest",
            DocumentKind::Trust,
            "ingest",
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
    let Err(HomeError::Schema(error)) = split(&config, None) else {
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

#[test]
fn split_refuses_root_actions() {
    let config = yaml("actions:\n  approve_plan: { people: issue_owner, apps: [] }\n");
    let Err(HomeError::Schema(error)) = split(&config, None) else {
        panic!("a root actions is not refused as a schema error");
    };
    assert_eq!(error.path(), "actions");
    assert!(error.to_string().contains("unknown key"), "{error}");
}

#[test]
fn mixed_actions_block_names_the_first_action_home() {
    // Outside its document, a block holding actions of both homes names the home of its first
    // row in key order, the order of the action names, whatever order it is written in.
    for (text, found, key, home) in [
        (
            "actions:\n  merge: {}\n  approve_plan: {}\n",
            DocumentKind::Repository,
            "actions.approve_plan",
            DocumentKind::Settings,
        ),
        (
            "actions:\n  approve_plan: {}\n  merge: {}\n",
            DocumentKind::Repository,
            "actions.approve_plan",
            DocumentKind::Settings,
        ),
        (
            "actions:\n  approve_plan: {}\n  approve_pr: {}\n",
            DocumentKind::Mapping,
            "actions.approve_plan",
            DocumentKind::Settings,
        ),
        (
            "actions:\n  approve_pr: {}\n  merge: {}\n",
            DocumentKind::Trust,
            "actions.approve_pr",
            DocumentKind::RepositorySettings,
        ),
    ] {
        let error = check_homes(&yaml(text), found).expect_err("a misplaced block is refused");
        let home_key = key.strip_prefix("tracker.").unwrap_or(key);
        assert_eq!(
            misplaced(&error),
            (key, home, home_key),
            "{text} in {found}"
        );
    }
}
