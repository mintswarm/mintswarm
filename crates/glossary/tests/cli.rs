//! The `mintswarm-glossary` binary: its exit codes, and the problems it prints.

#![cfg(test)]

use std::path::Path;
use std::process::{Command, Output};

use mintswarm_domain::glossary::FILE;

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mintswarm-glossary"))
        .args(args)
        .output()
        .expect("the binary runs")
}

fn check(root: &Path) -> Output {
    run(&["check", root.to_str().expect("UTF-8")])
}

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

#[test]
fn no_glossary_exits_0() {
    let dir = tempfile::tempdir().expect("a directory");
    let out = check(dir.path());
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn a_valid_glossary_exits_0() {
    let dir = tempfile::tempdir().expect("a directory");
    write(
        dir.path(),
        FILE,
        "terms:\n  - term: \"keeper\"\n    definition: \"Merges.\"\n    kind: \"project\"\n",
    );
    let out = check(dir.path());
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn the_current_directory_is_the_default_root() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), FILE, "- not a mapping\n");
    let out = Command::new(env!("CARGO_BIN_EXE_mintswarm-glossary"))
        .arg("check")
        .current_dir(dir.path())
        .output()
        .expect("the binary runs");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn problems_exit_1_one_per_line() {
    let dir = tempfile::tempdir().expect("a directory");
    write(
        dir.path(),
        FILE,
        "terms:\n  - term: \"bee\"\n    definition: \"Files.\"\n    kind: \"project\"\n    see: [\"nowhere\", \"neither\"]\n",
    );
    let out = check(dir.path());
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).expect("UTF-8");
    assert_eq!(text.lines().count(), 2, "{text}");
    assert!(text.lines().all(|line| line.starts_with(FILE)), "{text}");
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&[]).status.code(), Some(2));
    assert_eq!(run(&["validate"]).status.code(), Some(2));
    assert_eq!(run(&["check", ".", "extra"]).status.code(), Some(2));
}

#[test]
fn a_root_that_isnt_a_directory_exits_2() {
    let dir = tempfile::tempdir().expect("a directory");
    let file = dir.path().join("file");
    std::fs::write(&file, "x").expect("write");
    assert_eq!(check(&file).status.code(), Some(2));
    assert_eq!(check(&dir.path().join("missing")).status.code(), Some(2));
}
