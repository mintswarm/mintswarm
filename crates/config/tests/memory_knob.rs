//! The memory pipeline's knob `approval.memory`: its mode only `shadow` or `judged`, its threshold
//! from 0 to 100, read back typed, and judged at 25 when absent. The variants are built from yq's
//! JSON for the repository config.

#![cfg(test)]

use mintswarm_config::{MemoryKnob, MemoryMode, Mode, RepoConfig, load_repo_config};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn real() -> Value {
    serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON")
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

/// The snapshot config without `approval`.
fn without_approval() -> Value {
    let mut config = real();
    config
        .as_object_mut()
        .expect("the config is a mapping")
        .remove("approval");
    config
}

fn load(config: Value) -> Result<RepoConfig, mintswarm_config::Error> {
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

/// Asserts that `config` is refused at `path`, and returns the error's text.
fn refused_at(config: Value, path: &str) -> String {
    let error = load(config).expect_err("the config is refused");
    assert_eq!(error.path(), path, "{error}");
    error.to_string()
}

#[test]
fn mode_takes_shadow_and_judged() {
    for (name, memory, mode) in [
        ("shadow", MemoryMode::Shadow, Mode::Shadow),
        ("judged", MemoryMode::Judged, Mode::Judged),
    ] {
        let config = load(with_approval(
            json!({ "memory": { "mode": name, "threshold": 25 } }),
        ))
        .expect("the memory knob loads");
        assert_eq!(
            config.memory_knob(),
            MemoryKnob {
                mode: memory,
                threshold: 25,
            }
        );
        let knob = config.approval_knob("memory").expect("the knob is kept");
        assert_eq!(knob.mode, mode);
        assert_eq!(knob.threshold, 25);
    }
}

#[test]
fn any_other_mode_is_refused() {
    let modes = [
        json!("human"),
        json!("dangerously-auto"),
        json!("always"),
        json!("never"),
        json!("trusted"),
        json!(""),
        json!(1),
        Value::Null,
    ];
    let mut knobs: Vec<Value> = modes
        .into_iter()
        .map(|mode| json!({ "mode": mode, "threshold": 25 }))
        .collect();
    knobs.push(json!({ "threshold": 25 }));
    for knob in knobs {
        let text = refused_at(
            with_approval(json!({ "memory": knob })),
            "approval.memory.mode",
        );
        assert!(text.contains("shadow, judged"), "{knob}: {text}");
    }
}

#[test]
fn threshold_takes_0_to_100() {
    for threshold in [0, 25, 100] {
        let config = load(with_approval(
            json!({ "memory": { "mode": "shadow", "threshold": threshold } }),
        ))
        .expect("the threshold loads");
        assert_eq!(config.memory_knob().threshold, threshold);
    }
}

#[test]
fn any_other_threshold_is_refused() {
    let thresholds = [json!(-1), json!(101), json!("25"), json!(25.5), Value::Null];
    let mut knobs: Vec<Value> = thresholds
        .into_iter()
        .map(|threshold| json!({ "mode": "judged", "threshold": threshold }))
        .collect();
    knobs.push(json!({ "mode": "judged" }));
    for knob in knobs {
        refused_at(
            with_approval(json!({ "memory": knob })),
            "approval.memory.threshold",
        );
    }
}

#[test]
fn an_absent_knob_reads_as_judged_at_25() {
    for config in [
        without_approval(),
        with_approval(Value::Null),
        with_approval(json!({ "landing": { "mode": "judged", "threshold": 80 } })),
    ] {
        let config = load(config).expect("the config loads");
        assert_eq!(
            config.memory_knob(),
            MemoryKnob {
                mode: MemoryMode::Judged,
                threshold: 25,
            }
        );
        assert_eq!(config.memory_knob(), MemoryKnob::DEFAULT);
        assert_eq!(config.approval_knob("memory"), None);
    }
}

#[test]
fn other_knobs_keep_all_four_modes() {
    let config = load(with_approval(
        json!({ "plan": { "mode": "human", "threshold": 80 } }),
    ))
    .expect("a human plan knob loads");
    assert_eq!(
        config.approval_knob("plan").map(|knob| knob.mode),
        Some(Mode::Human)
    );
}

#[test]
fn the_dogfood_snapshot_reads_as_shadow_at_25() {
    let config = load(real()).expect("the snapshot loads");
    assert_eq!(
        config.memory_knob(),
        MemoryKnob {
            mode: MemoryMode::Shadow,
            threshold: 25,
        }
    );
}
