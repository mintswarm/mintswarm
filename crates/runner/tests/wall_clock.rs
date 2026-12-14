//! `mintswarm-runner tool wall-clock`, run as the built binary on temporary work directories:
//! every stage's limit and the default as one JSON object, and the refusals. Failures are checked
//! by exit code and the `wall-clock: ` prefix, never by the config error's wording.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use mintswarm_config::Stage;
use serde_json::{Map, Value};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// `mintswarm-runner --work-dir <dir> tool wall-clock args`.
fn wall_clock(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("--work-dir")
        .arg(dir)
        .args(["tool", "wall-clock"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .output()
        .expect("mintswarm-runner runs")
}

/// A work directory whose `runner.yaml` holds `yaml`.
fn work_dir(yaml: &str) -> TempDir {
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("runner.yaml"), yaml).expect("runner.yaml written");
    dir
}

/// The limits printed by a successful run in a work directory holding `yaml`.
fn limits(yaml: &str) -> Map<String, Value> {
    let dir = work_dir(yaml);
    let output = wall_clock(dir.path(), &[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    match serde_json::from_slice(&output.stdout).expect("stdout is JSON") {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

/// Every key the output names: each stage and `default`.
fn keys() -> BTreeSet<String> {
    Stage::ALL
        .into_iter()
        .map(|stage| stage.name().to_owned())
        .chain(["default".to_owned()])
        .collect()
}

/// That `output` is a config refusal: exit 2, nothing on stdout, stderr from the tool.
fn refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).starts_with("wall-clock: "),
        "{output:?}"
    );
}

#[test]
fn one_stage_configured() {
    let limits = limits("wall_clock: {review: 120}\n");
    for key in keys() {
        let expected = if key == "review" { 120 } else { 3600 };
        assert_eq!(limits[&key], Value::from(expected), "{key}");
    }
}

#[test]
fn names_every_stage_and_the_default() {
    let dir = work_dir("wall_clock: {review: 120}\n");
    let output = wall_clock(dir.path(), &[]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    assert!(stdout.ends_with('\n'), "{stdout}");
    let Value::Object(map) = serde_json::from_str(&stdout).expect("stdout is JSON") else {
        panic!("not an object: {stdout}");
    };
    assert_eq!(map.keys().cloned().collect::<BTreeSet<_>>(), keys());
    assert_eq!(map.len(), 12);
    assert!(map.values().all(Value::is_u64), "{stdout}");
}

#[test]
fn no_wall_clock_key() {
    let limits = limits("plane_address: http://127.0.0.1:7443\n");
    assert_eq!(limits.len(), 12);
    for key in keys() {
        assert_eq!(limits[&key], Value::from(3600), "{key}");
    }
}

#[test]
fn fractional_limit_rounds_up() {
    let limits = limits("wall_clock: {plan: 1.5}\n");
    assert_eq!(limits["plan"], Value::from(2));
}

#[test]
fn invalid_config_exits_2() {
    for yaml in [
        "wall_clock: {review: 0}\n",
        "wall_clock: {bogus: 10}\n",
        "wall_clock: [1]\n",
    ] {
        let dir = work_dir(yaml);
        refused(&wall_clock(dir.path(), &[]));
    }
}

#[test]
fn unreadable_config_exits_2() {
    let dir = TempDir::new().expect("a temporary directory");
    fs::create_dir(dir.path().join("runner.yaml")).expect("a directory made");
    refused(&wall_clock(dir.path(), &[]));
}

#[test]
fn missing_config_exits_2() {
    let dir = TempDir::new().expect("a temporary directory");
    refused(&wall_clock(dir.path(), &[]));
}

#[test]
fn operands_and_worktree_refused() {
    let dir = work_dir("{}\n");
    let output = wall_clock(dir.path(), &["extra"]);
    refused(&output);
    assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 1);

    let output = wall_clock(dir.path(), &["--worktree", "."]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
}
