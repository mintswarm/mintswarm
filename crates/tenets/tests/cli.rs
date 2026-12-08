//! The `mintswarm-tenets` binary: what `schema` prints is the schema the library generates, and
//! its usage errors exit 2. The committed copies are the `schemas-drift` gate's to check.

#![cfg(test)]

use std::process::Command;

use mintswarm_tenets::schemas::{NAMES, schema};

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mintswarm-tenets"))
        .args(args)
        .output()
        .expect("the binary runs")
}

#[test]
fn schema_prints_the_generated_schema() {
    for name in NAMES {
        let out = run(&["schema", name]);
        assert_eq!(out.status.code(), Some(0), "schema {name}");
        assert_eq!(
            String::from_utf8(out.stdout).expect("UTF-8"),
            schema(name).expect("a known schema"),
            "schema {name}"
        );
    }
}

#[test]
fn an_unknown_schema_is_a_usage_error() {
    for name in ["fact", "definitions", "pipeline-pack"] {
        let out = run(&["schema", name]);
        assert_eq!(out.status.code(), Some(2), "schema {name}");
        assert!(out.stdout.is_empty(), "schema {name}");
    }
}

#[test]
fn no_command_is_a_usage_error() {
    assert_eq!(run(&[]).status.code(), Some(2));
}

#[test]
fn render_needs_a_known_kind() {
    assert_eq!(run(&["render"]).status.code(), Some(2));
    assert_eq!(run(&["render", "--kind", "essay"]).status.code(), Some(2));
    assert_eq!(
        run(&["render", "--kind", "code", "--clone", "no-equals"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn render_reports_problems_with_exit_1() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let out = run(&[
        "render",
        "--kind",
        "code",
        "--root",
        dir.path().to_str().expect("UTF-8"),
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains(".mintswarm/config.yaml"));
}
