//! The `mintswarm-tenets` binary: what `schema` prints is the committed schema, and its usage
//! errors exit 2.

#![cfg(test)]

use std::path::Path;
use std::process::Command;

use mintswarm_tenets::schemas::{NAMES, dir, file_name};

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_mintswarm-tenets"))
        .args(args)
        .output()
        .expect("the binary runs")
}

#[test]
fn schema_prints_the_committed_schema() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for name in NAMES {
        let out = run(&["schema", name]);
        assert_eq!(out.status.code(), Some(0), "schema {name}");
        let committed = std::fs::read_to_string(root.join(dir(name)).join(file_name(name)))
            .expect("the committed schema");
        assert_eq!(
            String::from_utf8(out.stdout).expect("UTF-8"),
            committed,
            "schema {name}"
        );
    }
}

#[test]
fn an_unknown_schema_is_a_usage_error() {
    let out = run(&["schema", "fact"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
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
