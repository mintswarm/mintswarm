//! The admission settings the loader reads: `pipeline.deadmission_grace_seconds`, its default and
//! refusals, and `tracker.kinds`, built into [`Kinds`], with its optional goal and idea entries.
//! The variants are built from yq's JSON for the repository config.

#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{DEFAULT_DEADMISSION_GRACE, RepoConfig, Stage, load_repo_config};
use mintswarm_domain::tracker::{IssueType, KindSource, Kinds};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

/// The mapping at `pointer` in `config`.
fn mapping_at<'a>(config: &'a mut Value, pointer: &str) -> &'a mut serde_json::Map<String, Value> {
    config
        .pointer_mut(pointer)
        .and_then(Value::as_object_mut)
        .unwrap_or_else(|| panic!("the config has a mapping at {pointer}"))
}

/// The snapshot config with `pipeline.deadmission_grace_seconds` set to `grace`.
fn with_grace(grace: Value) -> Value {
    let mut config = real();
    mapping_at(&mut config, "/pipeline").insert("deadmission_grace_seconds".to_owned(), grace);
    config
}

/// The snapshot config with `tracker.kinds` set to `kinds`.
fn with_kinds(kinds: Value) -> Value {
    let mut config = real();
    mapping_at(&mut config, "/tracker").insert("kinds".to_owned(), kinds);
    config
}

fn load(config: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

/// Asserts that `config` is refused at `path`.
fn refused_at(config: Value, path: &str) {
    let error = load(config).expect_err("the config is refused");
    assert_eq!(error.path(), path, "{error}");
}

fn names(pairs: &[(IssueType, &str)]) -> Vec<(IssueType, String)> {
    pairs
        .iter()
        .map(|(kind, name)| (*kind, (*name).to_owned()))
        .collect()
}

#[test]
fn an_absent_grace_is_six_hundred_seconds() {
    let config = real();
    assert!(
        config
            .pointer("/pipeline/deadmission_grace_seconds")
            .is_none()
    );
    let config = load(config).expect("the snapshot loads");
    assert_eq!(config.deadmission_grace(), Duration::from_secs(600));
    assert_eq!(config.deadmission_grace(), DEFAULT_DEADMISSION_GRACE);
}

#[test]
fn a_set_grace_loads_as_its_seconds() {
    let zero = load(with_grace(json!(0))).expect("a grace of 0 loads");
    assert_eq!(zero.deadmission_grace(), Duration::ZERO);
    let thirty = load(with_grace(json!(30))).expect("a grace of 30 loads");
    assert_eq!(thirty.deadmission_grace(), Duration::from_secs(30));
}

#[test]
fn a_grace_that_is_no_non_negative_integer_is_refused_at_its_path() {
    for grace in [json!(-1), json!(1.5), json!("30"), json!(true), Value::Null] {
        refused_at(with_grace(grace), "pipeline.deadmission_grace_seconds");
    }
}

#[test]
fn the_grace_is_a_shared_pipeline_key_and_no_stage_block() {
    let plain = load(real()).expect("the snapshot loads");
    let with = load(with_grace(json!(45))).expect("a config with the grace loads");
    assert_eq!(with.deadmission_grace(), Duration::from_secs(45));
    assert!(
        Stage::ALL
            .iter()
            .all(|stage| stage.name() != "deadmission_grace_seconds")
    );
    // Every stage-derived setting reads as it does without the key.
    assert_eq!(with.plan_approval(), plain.plan_approval());
    assert_eq!(with.landing(), plain.landing());
    assert_eq!(with.review_max_rounds(), plain.review_max_rounds());
    assert_eq!(with.gates(), plain.gates());
    assert_eq!(with.retries(), plain.retries());

    let mut bogus = with_grace(json!(45));
    mapping_at(&mut bogus, "/pipeline").insert("bogus".to_owned(), json!(1));
    refused_at(bogus, "pipeline.bogus");
}

#[test]
fn the_snapshot_maps_design_plan_and_task_issue_types() {
    let config = load(real()).expect("the snapshot loads");
    assert_eq!(
        config.kinds(),
        &Kinds::issue_types(names(&[
            (IssueType::Design, "Design"),
            (IssueType::Plan, "Plan"),
            (IssueType::Implementation, "Task"),
        ]))
    );
}

#[test]
fn labels_kinds_are_built_from_labels() {
    let config = load(with_kinds(json!({
        "source": "labels",
        "design": { "label": "kind:design" },
        "implementation": { "label": "kind:task" },
    })))
    .expect("labels kinds load");
    assert_eq!(config.kinds().source(), KindSource::Labels);
    assert_eq!(
        config.kinds(),
        &Kinds::labels(names(&[
            (IssueType::Design, "kind:design"),
            (IssueType::Implementation, "kind:task"),
        ]))
    );
}

#[test]
fn an_absent_source_reads_as_issue_types() {
    let config = load(with_kinds(json!({ "design": { "issue_type": "Design" } })))
        .expect("kinds without a source load");
    assert_eq!(
        config.kinds(),
        &Kinds::issue_types(names(&[(IssueType::Design, "Design")]))
    );
}

#[test]
fn absent_kinds_or_tracker_map_no_kind() {
    let mut without_kinds = real();
    mapping_at(&mut without_kinds, "/tracker").remove("kinds");
    let config = load(without_kinds).expect("a tracker without kinds loads");
    assert_eq!(config.kinds(), &Kinds::issue_types([]));

    let mut without_tracker = real();
    without_tracker
        .as_object_mut()
        .expect("the config is a mapping")
        .remove("tracker");
    let config = load(without_tracker).expect("a config without a tracker loads");
    assert_eq!(config.kinds(), &Kinds::issue_types([]));

    let config = load(with_kinds(json!({}))).expect("empty kinds load");
    assert_eq!(config.kinds(), &Kinds::issue_types([]));
}

#[test]
fn an_absent_kind_entry_leaves_that_kind_unmapped() {
    let config = load(with_kinds(json!({
        "source": "issue_types",
        "design": { "issue_type": "Design" },
        "implementation": { "issue_type": "Task" },
    })))
    .expect("kinds without plan load");
    let kinds = config.kinds();
    assert_eq!(kinds.resolve(Some("Plan"), &[]), None);
    assert_eq!(kinds.resolve(Some("Design"), &[]), Some(IssueType::Design));
    assert_eq!(
        kinds.resolve(Some("Task"), &[]),
        Some(IssueType::Implementation)
    );
}

#[test]
fn goal_and_idea_entries_load_in_issue_types_mode() {
    let config = load(with_kinds(json!({
        "source": "issue_types",
        "design": { "issue_type": "Design" },
        "plan": { "issue_type": "Plan" },
        "implementation": { "issue_type": "Task" },
        "goal": { "issue_type": "Goal" },
        "idea": { "issue_type": "Idea" },
    })))
    .expect("issue-types kinds with goal and idea load");
    let kinds = config.kinds();
    assert_eq!(kinds.goal(), Some("Goal"));
    assert_eq!(kinds.idea(), Some("Idea"));
    assert_eq!(kinds.resolve(Some("Goal"), &[]), None);
    assert_eq!(kinds.resolve(Some("Idea"), &[]), None);
    assert_eq!(kinds.name_of(IssueType::Design), Some("Design"));
    assert_eq!(kinds.name_of(IssueType::Plan), Some("Plan"));
    assert_eq!(kinds.name_of(IssueType::Implementation), Some("Task"));
}

#[test]
fn goal_and_idea_entries_load_in_labels_mode() {
    let config = load(with_kinds(json!({
        "source": "labels",
        "design": { "label": "kind:design" },
        "plan": { "label": "kind:plan" },
        "implementation": { "label": "kind:task" },
        "goal": { "label": "kind:goal" },
        "idea": { "label": "kind:idea" },
    })))
    .expect("labels kinds with goal and idea load");
    let kinds = config.kinds();
    assert_eq!(kinds.goal(), Some("kind:goal"));
    assert_eq!(kinds.idea(), Some("kind:idea"));
    assert_eq!(kinds.resolve(None, &["kind:goal".into()]), None);
    assert_eq!(kinds.resolve(None, &["kind:idea".into()]), None);
    assert_eq!(kinds.name_of(IssueType::Design), Some("kind:design"));
    assert_eq!(kinds.name_of(IssueType::Plan), Some("kind:plan"));
    assert_eq!(kinds.name_of(IssueType::Implementation), Some("kind:task"));
}

#[test]
fn each_entry_loads_without_the_other() {
    let config = load(with_kinds(json!({ "goal": { "issue_type": "Goal" } })))
        .expect("kinds with a goal alone load");
    assert_eq!(config.kinds().goal(), Some("Goal"));
    assert_eq!(config.kinds().idea(), None);

    let config = load(with_kinds(json!({ "idea": { "issue_type": "Idea" } })))
        .expect("kinds with an idea alone load");
    assert_eq!(config.kinds().goal(), None);
    assert_eq!(config.kinds().idea(), Some("Idea"));
}

#[test]
fn kinds_without_goal_or_idea_read_none() {
    let config = load(real()).expect("the snapshot loads");
    assert_eq!(config.kinds().goal(), None);
    assert_eq!(config.kinds().idea(), None);
    assert_eq!(
        config.kinds(),
        &Kinds::issue_types(names(&[
            (IssueType::Design, "Design"),
            (IssueType::Plan, "Plan"),
            (IssueType::Implementation, "Task"),
        ]))
    );

    let config = load(with_kinds(json!({}))).expect("empty kinds load");
    assert_eq!(config.kinds().goal(), None);
    assert_eq!(config.kinds().idea(), None);
}

#[test]
fn malformed_kinds_are_refused_at_their_path() {
    for (kinds, path) in [
        (json!("issue_types"), "tracker.kinds"),
        (json!({ "source": "fields" }), "tracker.kinds.source"),
        (json!({ "source": 1 }), "tracker.kinds.source"),
        (json!({ "other": {} }), "tracker.kinds.other"),
        (json!({ "design": "Design" }), "tracker.kinds.design"),
        (
            json!({ "design": { "issue_type": "Design", "extra": "x" } }),
            "tracker.kinds.design.extra",
        ),
        (
            json!({ "source": "issue_types", "design": { "label": "x" } }),
            "tracker.kinds.design.label",
        ),
        (
            json!({ "source": "labels", "plan": { "issue_type": "Plan" } }),
            "tracker.kinds.plan.issue_type",
        ),
        (json!({ "design": {} }), "tracker.kinds.design.issue_type"),
        (
            json!({ "source": "labels", "implementation": {} }),
            "tracker.kinds.implementation.label",
        ),
        (
            json!({ "design": { "issue_type": 7 } }),
            "tracker.kinds.design.issue_type",
        ),
        (json!({ "goal": "Goal" }), "tracker.kinds.goal"),
        (
            json!({ "goal": { "issue_type": "Goal", "extra": "x" } }),
            "tracker.kinds.goal.extra",
        ),
        (
            json!({ "source": "issue_types", "idea": { "label": "x" } }),
            "tracker.kinds.idea.label",
        ),
        (
            json!({ "source": "labels", "goal": { "issue_type": "Goal" } }),
            "tracker.kinds.goal.issue_type",
        ),
        (json!({ "idea": {} }), "tracker.kinds.idea.issue_type"),
        (
            json!({ "goal": { "issue_type": 7 } }),
            "tracker.kinds.goal.issue_type",
        ),
    ] {
        refused_at(with_kinds(kinds), path);
    }
}
