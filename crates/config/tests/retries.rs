//! `pipeline.retries`: the shared retry settings, their defaults, key-by-key fallback and the
//! loader's refusals. The variants are built from yq's JSON for the repository config.

#![cfg(test)]

use mintswarm_config::{RepoConfig, load_repo_config};
use mintswarm_domain::job::{ATTEMPT_CAP, InteractionKind, JobKind};
use mintswarm_domain::queue::{Kind, Retries};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

/// The snapshot config with `pipeline.retries` set to `retries`.
fn with_retries(retries: Value) -> Value {
    let mut config = real();
    config
        .pointer_mut("/pipeline")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline mapping")
        .insert("retries".to_owned(), retries);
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

/// Every job and interaction kind.
fn every_kind() -> impl Iterator<Item = Kind> {
    JobKind::ALL.iter().map(|kind| Kind::Job(*kind)).chain(
        InteractionKind::ALL
            .iter()
            .map(|kind| Kind::Interaction(*kind)),
    )
}

#[test]
fn absent_retries_give_three_attempts_and_thirty_seconds() {
    let config = real();
    assert!(config.pointer("/pipeline/retries").is_none());
    let config = load(config).expect("the snapshot loads");
    assert_eq!(
        config.retries(),
        Retries {
            max_attempts: 3,
            backoff_seconds: 30,
        }
    );
    assert_eq!(config.retries().max_attempts, ATTEMPT_CAP);
    assert_eq!(config.retries(), Retries::default());
    assert_eq!(
        load(with_retries(Value::Null))
            .unwrap_or_else(|error| panic!("{error}"))
            .retries(),
        Retries::default()
    );
}

#[test]
fn configured_retries_apply_to_every_kind() {
    let config = load(with_retries(
        json!({"max_attempts": 5, "backoff_seconds": 7}),
    ))
    .unwrap_or_else(|error| panic!("{error}"));
    let configured = Retries {
        max_attempts: 5,
        backoff_seconds: 7,
    };
    assert_eq!(config.retries(), configured);
    let settings = config.retry_settings();
    assert!(settings.by_kind.is_empty());
    for kind in every_kind() {
        assert_eq!(settings.for_kind(kind), configured, "{kind}");
    }
}

#[test]
fn the_default_settings_apply_to_every_kind() {
    let settings = load(real())
        .unwrap_or_else(|error| panic!("{error}"))
        .retry_settings();
    for kind in every_kind() {
        assert_eq!(settings.for_kind(kind), Retries::default(), "{kind}");
    }
}

#[test]
fn a_partial_block_falls_back_key_by_key() {
    let only_attempts =
        load(with_retries(json!({"max_attempts": 9}))).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        only_attempts.retries(),
        Retries {
            max_attempts: 9,
            backoff_seconds: 30,
        }
    );
    let only_backoff =
        load(with_retries(json!({"backoff_seconds": 0}))).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        only_backoff.retries(),
        Retries {
            max_attempts: 3,
            backoff_seconds: 0,
        }
    );
    let empty = load(with_retries(json!({}))).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(empty.retries(), Retries::default());
}

#[test]
fn bad_keys_and_values_are_refused_at_their_path() {
    refused_at(
        with_retries(json!({"max_attempt": 3})),
        "pipeline.retries.max_attempt",
    );
    refused_at(with_retries(json!([3, 30])), "pipeline.retries");
    refused_at(with_retries(json!("3")), "pipeline.retries");
    for value in [
        json!(0),
        json!(-1),
        json!(2.5),
        json!("3"),
        json!(true),
        json!(4_294_967_296_u64),
    ] {
        refused_at(
            with_retries(json!({"max_attempts": value})),
            "pipeline.retries.max_attempts",
        );
    }
    for value in [
        json!(-1),
        json!(1.5),
        json!("30"),
        json!(false),
        Value::Null,
    ] {
        refused_at(
            with_retries(json!({"backoff_seconds": value})),
            "pipeline.retries.backoff_seconds",
        );
    }
}
