//! The component label resolver: templates with any prefix or none, per-name labels for labels
//! no one template builds, matching only declared components ignoring ASCII case, and the
//! refusals of a block that does not resolve or labels that do not suit the components.

#![cfg(test)]

use mintswarm_domain::component_label::{ComponentLabels, DEFAULT_TEMPLATE, Error, Source};
use serde_json::{Value, json};

fn resolved(block: &Value) -> ComponentLabels {
    ComponentLabels::from_block(Some(block)).expect("the block resolves")
}

const WIND_HQ: [&str; 6] = ["station", "rider", "common", "infra", "tooling", "edge"];

fn wind_hq() -> ComponentLabels {
    resolved(&json!({
        "source": "labels",
        "label": "{name}",
        "labels": {
            "station": "svc:station",
            "rider": "app:rider",
            "common": "lib:whq-common",
        },
    }))
    .checked(WIND_HQ)
    .expect("the labels suit the components")
}

#[test]
fn an_absent_block_is_field_mode_with_the_default_template() {
    let labels = ComponentLabels::from_block(None).expect("an absent block resolves");
    assert_eq!(labels.source(), Source::Field);
    assert!(!labels.reads_labels());
    assert_eq!(labels.label("core"), "component:core");
    assert_eq!(labels, ComponentLabels::default());
    assert_eq!(DEFAULT_TEMPLATE, "component:{name}");
}

#[test]
fn field_mode_takes_a_template_of_its_own() {
    let labels =
        resolved(&json!({ "source": "field", "field": "Component", "label": "area/{name}" }));
    assert_eq!(labels.source(), Source::Field);
    assert_eq!(labels.label("core"), "area/core");
}

#[test]
fn a_bare_template_builds_the_name_itself() {
    let labels = resolved(&json!({ "source": "labels", "label": "{name}" }));
    assert!(labels.reads_labels());
    assert_eq!(labels.label("infra"), "infra");
    assert_eq!(labels.name_of("infra", ["infra", "edge"]), Some("infra"));
    assert_eq!(labels.name_of("bug", ["infra", "edge"]), None);
}

#[test]
fn mixed_label_families_build_and_resolve() {
    let labels = wind_hq();
    let built: Vec<String> = WIND_HQ.iter().map(|name| labels.label(name)).collect();
    assert_eq!(
        built,
        [
            "svc:station",
            "app:rider",
            "lib:whq-common",
            "infra",
            "tooling",
            "edge"
        ]
    );
    let carried = [
        "bug",
        "SVC:Station",
        "infra",
        "mintswarm",
        "lib:whq-common",
        "svc:station",
    ];
    assert_eq!(
        labels.names_of(&carried, WIND_HQ),
        ["station", "infra", "common"]
    );
}

#[test]
fn a_per_name_label_replaces_the_template_for_its_component() {
    let labels = wind_hq();
    // `station` is named only by its own label, never by the template.
    assert_eq!(labels.name_of("station", WIND_HQ), None);
}

#[test]
fn a_label_for_no_declared_component_names_none() {
    let labels = resolved(&json!({ "source": "labels", "label": "component:{name}" }));
    assert_eq!(labels.name_of("component:gone", ["core"]), None);
    assert!(labels.names_of(&["component:gone"], ["core"]).is_empty());
}

#[test]
fn labels_match_ignoring_ascii_case() {
    let labels = resolved(&json!({ "source": "labels", "label": "component:{name}" }));
    assert_eq!(labels.name_of("Component:Core", ["core"]), Some("core"));
}

#[test]
fn a_template_needs_its_placeholder_exactly_once() {
    for template in ["component:", "{name}-{name}"] {
        let error = ComponentLabels::from_block(Some(&json!({
            "source": "labels",
            "label": template,
        })))
        .expect_err("refused");
        assert!(matches!(error, Error::Template { .. }), "{error}");
    }
}

#[test]
fn labels_mode_needs_a_template() {
    let error =
        ComponentLabels::from_block(Some(&json!({ "source": "labels" }))).expect_err("refused");
    assert_eq!(error, Error::MissingTemplate);
}

#[test]
fn an_unknown_source_is_refused() {
    let error =
        ComponentLabels::from_block(Some(&json!({ "source": "custom", "label": "{name}" })))
            .expect_err("refused");
    assert!(matches!(error, Error::Source { .. }), "{error}");
}

#[test]
fn per_name_labels_must_be_non_empty_strings() {
    for labels in [
        json!(["svc:station"]),
        json!({ "station": 1 }),
        json!({ "station": "" }),
    ] {
        let error = ComponentLabels::from_block(Some(&json!({
            "source": "labels",
            "label": "{name}",
            "labels": labels,
        })))
        .expect_err("refused");
        assert_eq!(error, Error::Labels);
    }
}

#[test]
fn a_per_name_label_for_an_undeclared_component_is_refused() {
    let error = resolved(&json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "gone": "svc:gone" },
    }))
    .checked(["station"])
    .expect_err("refused");
    assert_eq!(
        error,
        Error::Undeclared {
            name: "gone".to_owned()
        }
    );
}

#[test]
fn two_components_sharing_a_label_are_refused() {
    let error = resolved(&json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "station": "Infra" },
    }))
    .checked(["station", "infra"])
    .expect_err("refused");
    assert!(matches!(error, Error::Shared { .. }), "{error}");
}
