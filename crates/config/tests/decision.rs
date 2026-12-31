//! `tracker.kinds.decision` and `tracker.decision` load, in field and labels mode, through the
//! repository config and through a tracker mapping, and a bad `options` list is refused at its
//! key path.

#![cfg(test)]

use mintswarm_config::{
    DecisionSettings, MappingDocument, RepoConfig, TrackerMapping, load_repo_config,
};
use mintswarm_domain::corpus::document::DecisionState;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::tracker::{IssueType, KindSource};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

/// The real config with `tracker.decision` set to `block`.
fn with_block(block: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    with_tracker(|tracker| {
        tracker.insert("decision".to_owned(), block);
    })
}

/// The real config with its `tracker` changed by `change`.
fn with_tracker(
    change: impl FnOnce(&mut serde_json::Map<String, Value>),
) -> Result<RepoConfig, mintswarm_config::Error> {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    change(
        config
            .pointer_mut("/tracker")
            .and_then(Value::as_object_mut)
            .expect("tracker is a mapping"),
    );
    load_repo_config(&(serde_json::to_string_pretty(&config).expect("JSON serialises") + "\n"))
}

fn block(options: Value) -> Value {
    json!({
        "source": "field",
        "field": "msw-decision",
        "label": "msw-decision:{option}",
        "options": options,
    })
}

fn mapping(
    decision: Value,
    kinds: Option<Value>,
) -> Result<TrackerMapping, mintswarm_config::Error> {
    TrackerMapping::from_document(&MappingDocument {
        kinds,
        decision: Some(decision),
        ..MappingDocument::default()
    })
}

#[test]
fn the_config_block_loads() {
    // As `.mintswarm/config.yaml` sets both keys.
    let config = with_tracker(|tracker| {
        tracker
            .get_mut("kinds")
            .and_then(Value::as_object_mut)
            .expect("tracker.kinds is a mapping")
            .insert("decision".to_owned(), json!({ "issue_type": "Decision" }));
        tracker.insert(
            "decision".to_owned(),
            block(json!(["standing", "superseded", "revoked"])),
        );
    })
    .expect("the blocks load");
    assert_eq!(config.kinds().decision(), Some("Decision"));
    assert_eq!(config.kinds().resolve(Some("Decision"), &[]), None);
}

#[test]
fn a_mapping_types_the_block_in_field_and_labels_mode() {
    let typed = mapping(
        block(json!(["revoked", "standing", "superseded"])),
        Some(json!({ "decision": { "issue_type": "Decision" } })),
    )
    .expect("the mapping is typed");
    assert_eq!(
        typed.decision(),
        Some(&DecisionSettings {
            source: FieldSource::Field {
                name: "msw-decision".into()
            },
            options: vec![
                DecisionState::Revoked,
                DecisionState::Standing,
                DecisionState::Superseded
            ],
        })
    );
    let field = typed.decision().expect("decision").field_ref();
    assert_eq!(field.options, ["revoked", "standing", "superseded"]);
    assert_eq!(typed.kinds().and_then(|k| k.decision()), Some("Decision"));

    let labels = mapping(
        json!({
            "source": "labels",
            "label": "msw-decision:{option}",
            "options": ["standing", "superseded", "revoked"],
        }),
        Some(json!({ "source": "labels", "decision": { "label": "kind:decision" } })),
    )
    .expect("the mapping is typed");
    assert_eq!(
        labels.decision().map(|d| &d.source),
        Some(&FieldSource::Labels {
            label: "msw-decision:{option}".into()
        })
    );
    let kinds = labels.kinds().expect("kinds");
    assert_eq!(kinds.source(), KindSource::Labels);
    assert_eq!(kinds.decision(), Some("kind:decision"));
    assert_eq!(kinds.resolve(None, &["kind:decision".to_owned()]), None);
    assert_eq!(kinds.name_of(IssueType::Plan), None);
}

#[test]
fn a_decision_block_missing_a_state_is_refused_at_its_options() {
    for options in [json!(["standing", "superseded"]), json!([])] {
        let error = with_block(block(options.clone())).expect_err("a state is missing");
        assert_eq!(error.path(), "tracker.decision.options", "{error}");
        let error = mapping(block(options), None).expect_err("a state is missing");
        assert_eq!(error.path(), "decision.options", "{error}");
    }
    let mut without = block(json!([]));
    without
        .as_object_mut()
        .expect("a mapping")
        .remove("options");
    let error = with_block(without.clone()).expect_err("options is missing");
    assert_eq!(error.path(), "tracker.decision.options", "{error}");
    let error = with_block(block(json!("standing"))).expect_err("options is no list");
    assert_eq!(error.path(), "tracker.decision.options", "{error}");
}

#[test]
fn an_unknown_or_repeated_state_is_refused_at_its_entry() {
    for options in [
        json!(["standing", "superseded", "withdrawn", "revoked"]),
        json!(["standing", "superseded", "standing", "revoked"]),
        json!(["standing", "superseded", 3, "revoked"]),
        json!(["standing", "superseded", "Revoked"]),
    ] {
        let error = with_block(block(options.clone())).expect_err("an entry is refused");
        assert_eq!(error.path(), "tracker.decision.options[2]", "{error}");
        let error = mapping(block(options), None).expect_err("an entry is refused");
        assert_eq!(error.path(), "decision.options[2]", "{error}");
    }
}

#[test]
fn the_block_takes_only_its_keys() {
    let mut extra = block(json!(["standing", "superseded", "revoked"]));
    extra
        .as_object_mut()
        .expect("a mapping")
        .insert("status".to_owned(), json!("off"));
    let error = with_block(extra).expect_err("status is unknown here");
    assert_eq!(error.path(), "tracker.decision.status", "{error}");
    let mut fieldless = block(json!(["standing", "superseded", "revoked"]));
    fieldless
        .as_object_mut()
        .expect("a mapping")
        .remove("field");
    let error = with_block(fieldless).expect_err("field mode needs a field");
    assert_eq!(error.path(), "tracker.decision.field", "{error}");
}
