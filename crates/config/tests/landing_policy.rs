//! The keeper's judged landing policy: `pipeline.landing.waived_floor_rules`,
//! `pipeline.landing.waived_hard_triggers` and `pipeline.landing.protected_paths`, and the
//! `approval.<knob>` knobs read back typed. The variants are built from yq's JSON for the
//! repository config.

#![cfg(test)]

use mintswarm_config::{ApprovalKnob, Mode, RepoConfig, load_repo_config};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
}

/// The snapshot config with `pipeline.landing.<key>` set to `value`.
fn with_landing(key: &str, value: Value) -> Value {
    let mut config = real();
    config
        .pointer_mut("/pipeline/landing")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline.landing mapping")
        .insert(key.to_owned(), value);
    config
}

/// The snapshot config without `pipeline.landing.<key>`.
fn without_landing(key: &str) -> Value {
    let mut config = real();
    config
        .pointer_mut("/pipeline/landing")
        .and_then(Value::as_object_mut)
        .expect("the config has a pipeline.landing mapping")
        .remove(key);
    config
}

/// The snapshot config with `approval` set to `approval`.
fn with_approval(approval: Value) -> Value {
    let mut config = real();
    config
        .as_object_mut()
        .expect("the config is a mapping")
        .insert("approval".to_owned(), approval);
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

const KEYS: [&str; 3] = [
    "waived_floor_rules",
    "waived_hard_triggers",
    "protected_paths",
];

#[test]
fn the_snapshot_policy_is_read_typed() {
    let config = load(real()).unwrap_or_else(|error| panic!("{error}"));
    let landing = config.landing();
    assert_eq!(
        landing.waived_floor_rules,
        [
            "require-human-paths",
            "require-human-components",
            "undeclared-files",
            "undeclared-new-files",
            "protected",
        ]
    );
    assert_eq!(landing.waived_hard_triggers, ["credentials"]);
    assert!(
        landing
            .protected_paths
            .contains(&".claude/skills/**".to_owned())
    );
    assert!(
        landing
            .protected_paths
            .contains(&"crates/core/src/keeper/**".to_owned())
    );
    assert_eq!(
        config.approval_knob("landing"),
        Some(ApprovalKnob {
            mode: Mode::Judged,
            threshold: 80,
        })
    );
    assert_eq!(config.approval_knob("plan"), None);
}

#[test]
fn absent_or_null_keys_read_as_empty() {
    for key in KEYS {
        for config in [without_landing(key), with_landing(key, Value::Null)] {
            let config = load(config).unwrap_or_else(|error| panic!("{key}: {error}"));
            let landing = config.landing();
            let read = match key {
                "waived_floor_rules" => &landing.waived_floor_rules,
                "waived_hard_triggers" => &landing.waived_hard_triggers,
                _ => &landing.protected_paths,
            };
            assert!(read.is_empty(), "{key}: {read:?}");
        }
    }
}

#[test]
fn a_non_list_a_blank_entry_and_a_duplicate_are_refused() {
    for key in KEYS {
        let path = format!("pipeline.landing.{key}");
        for bad in [
            json!("credentials"),
            json!({"a": 1}),
            json!([1]),
            json!([""]),
            json!(["  "]),
            json!(["a", "a"]),
        ] {
            refused_at(with_landing(key, bad), &path);
        }
    }
}

#[test]
fn an_unknown_landing_key_is_refused() {
    refused_at(
        with_landing("protected", json!(["a"])),
        "pipeline.landing.protected",
    );
}

#[test]
fn a_knob_without_a_threshold_or_with_a_bad_mode_is_refused() {
    refused_at(
        with_approval(json!({"landing": {"mode": "judged"}})),
        "approval.landing.threshold",
    );
    refused_at(
        with_approval(json!({"landing": {"mode": "trusted", "threshold": 80}})),
        "approval.landing.mode",
    );
    refused_at(
        with_approval(json!({"landing": {"mode": "judged", "threshold": 101}})),
        "approval.landing.threshold",
    );
}

#[test]
fn every_knob_is_read_back_typed() {
    let config = load(with_approval(json!({
        "landing": {"mode": "shadow", "threshold": 0},
        "plan": {"mode": "human", "threshold": 100},
    })))
    .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        config.approval_knob("landing"),
        Some(ApprovalKnob {
            mode: Mode::Shadow,
            threshold: 0,
        })
    );
    assert_eq!(
        config.approval_knob("plan"),
        Some(ApprovalKnob {
            mode: Mode::Human,
            threshold: 100,
        })
    );
    let none = load(with_approval(Value::Null)).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(none.approval_knob("landing"), None);
}
