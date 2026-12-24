//! `pipeline.affinity_grace`, as the loader reads it: a duration such as `15m`, 15 minutes when
//! absent, and every value that is not such a duration refused at its path. The variants are
//! built from yq's JSON for the repository config.

#![cfg(test)]

use std::time::Duration;

use mintswarm_config::{DEFAULT_AFFINITY_GRACE, RepoConfig, Stage, load_repo_config};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

/// The snapshot config with `pipeline.affinity_grace` set to `grace`.
fn with_grace(grace: Value) -> Value {
    let mut config = real();
    config
        .pointer_mut("/pipeline")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline mapping")
        .insert("affinity_grace".to_owned(), grace);
    config
}

fn load(config: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

#[test]
fn an_absent_grace_is_fifteen_minutes() {
    let config = real();
    assert!(config.pointer("/pipeline/affinity_grace").is_none());
    let config = load(config).expect("the snapshot loads");
    assert_eq!(config.affinity_grace(), Duration::from_secs(900));
    assert_eq!(config.affinity_grace(), DEFAULT_AFFINITY_GRACE);
}

#[test]
fn a_duration_is_read_in_its_unit() {
    for (grace, seconds) in [("30m", 1800), ("2h", 7200), ("1d", 86_400), ("15m", 900)] {
        let config =
            load(with_grace(json!(grace))).unwrap_or_else(|error| panic!("{grace} loads: {error}"));
        assert_eq!(
            config.affinity_grace(),
            Duration::from_secs(seconds),
            "{grace}"
        );
    }
}

#[test]
fn a_value_that_is_not_a_duration_is_refused_at_its_path() {
    for grace in [
        json!("15"),
        json!("15s"),
        json!("0m"),
        json!(""),
        Value::Null,
        json!(true),
        json!(900),
    ] {
        let error = load(with_grace(grace.clone())).expect_err("the grace is refused");
        assert_eq!(error.path(), "pipeline.affinity_grace", "{grace}: {error}");
    }
}

#[test]
fn the_grace_is_a_shared_pipeline_key_and_no_stage_block() {
    let plain = load(real()).expect("the snapshot loads");
    let with = load(with_grace(json!("45m"))).expect("a config with the grace loads");
    assert!(
        Stage::ALL
            .iter()
            .all(|stage| stage.name() != "affinity_grace")
    );
    assert_eq!(with.plan_approval(), plain.plan_approval());
    assert_eq!(with.landing(), plain.landing());
    assert_eq!(with.retries(), plain.retries());
    assert_eq!(with.deadmission_grace(), plain.deadmission_grace());
}
