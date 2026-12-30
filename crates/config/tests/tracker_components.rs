//! `tracker.components`: a label template with any prefix or none, the per-name `labels` map
//! beside it, the shapes the load refuses at their key paths, and
//! [`RepoConfig::component_labels`], the resolver the readers build from the block.

#![cfg(test)]

use mintswarm_config::{RepoConfig, load_repo_config};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

/// The snapshot config with `tracker.components` set to `components`.
fn with_components(components: Value) -> Value {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    config
        .pointer_mut("/tracker")
        .and_then(Value::as_object_mut)
        .expect("the config has a tracker mapping")
        .insert("components".to_owned(), components);
    config
}

fn load(config: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

#[test]
fn a_bare_template_with_per_name_labels_loads() {
    let config = load(with_components(json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "core": "svc:core", "runner": "app:runner" },
    })))
    .expect("the config loads");
    let labels = config
        .component_labels()
        .expect("the block resolves")
        .checked(config.components().keys())
        .expect("the labels suit the components");
    assert!(labels.reads_labels());
    assert_eq!(labels.label("core"), "svc:core");
    assert_eq!(labels.label("runner"), "app:runner");
    assert_eq!(labels.label("docs"), "docs");
    assert_eq!(
        labels.names_of(&["bug", "docs", "SVC:core"], config.components().keys()),
        ["docs", "core"]
    );
}

#[test]
fn the_snapshot_builds_component_labels_as_before() {
    let config = load(serde_json::from_str(REPO_JSON).expect("JSON")).expect("the config loads");
    let labels = config.component_labels().expect("the block resolves");
    assert_eq!(labels.label("agents"), "component:agents");
}

#[test]
fn per_name_labels_of_another_shape_are_refused_at_their_key() {
    for (labels, path) in [
        (json!(["svc:core"]), "tracker.components.labels"),
        (json!({ "core": 1 }), "tracker.components.labels.core"),
        (json!({ "core": "" }), "tracker.components.labels.core"),
    ] {
        let error = load(with_components(json!({
            "source": "labels",
            "label": "{name}",
            "labels": labels,
        })))
        .expect_err("the config is refused");
        assert_eq!(error.path(), path, "{error}");
    }
}

#[test]
fn an_unknown_components_key_is_refused() {
    let error = load(with_components(
        json!({ "source": "labels", "label": "{name}", "prefix": "x" }),
    ))
    .expect_err("the config is refused");
    assert_eq!(error.path(), "tracker.components.prefix", "{error}");
}
