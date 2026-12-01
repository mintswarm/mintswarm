//! The `mintswarm-glossary` binary: its exit codes, the problems it prints, and that it reads
//! only the glossaries it is given and resolves `refs` against the root it is given.

#![cfg(test)]

use std::path::Path;
use std::process::{Command, Output};

use mintswarm_domain::glossary::{DIR, FILE};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mintswarm-glossary"))
        .args(args)
        .output()
        .expect("the binary runs")
}

fn utf8(path: &Path) -> &str {
    path.to_str().expect("UTF-8")
}

/// `check` with the given glossary forms and root.
fn check_with(glossaries: &[&Path], root: &Path) -> Output {
    let mut args = vec!["check"];
    for glossary in glossaries {
        args.extend(["--glossary", utf8(glossary)]);
    }
    args.extend(["--root", utf8(root)]);
    run(&args)
}

/// `check` as the gate runs it: both forms under `root`, with `root` as the root.
fn check(root: &Path) -> Output {
    check_with(&[&root.join(FILE), &root.join(DIR)], root)
}

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

const VALID: &str =
    "terms:\n  - term: \"keeper\"\n    definition: \"Merges.\"\n    kind: \"project\"\n";

const WITH_REFS: &str = "terms:\n  - term: \"keeper\"\n    definition: \"Merges.\"\n    kind: \"project\"\n    refs: [\"docs/k.md\"]\n";

#[test]
fn no_existing_glossary_exits_2() {
    let dir = tempfile::tempdir().expect("a directory");
    let out = check(dir.path());
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}

#[test]
fn a_valid_glossary_exits_0() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), FILE, VALID);
    let out = check(dir.path());
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn only_the_given_glossary_is_read() {
    let root = tempfile::tempdir().expect("a directory");
    write(root.path(), FILE, "- not a mapping\n");
    let elsewhere = tempfile::tempdir().expect("a directory");
    write(elsewhere.path(), "glossary.yaml", VALID);
    let out = check_with(&[&elsewhere.path().join("glossary.yaml")], root.path());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty());
}

#[test]
fn refs_resolve_against_the_root() {
    let beside = tempfile::tempdir().expect("a directory");
    write(beside.path(), "glossary.yaml", WITH_REFS);
    let glossary = beside.path().join("glossary.yaml");
    let root = tempfile::tempdir().expect("a directory");
    write(root.path(), "docs/k.md", "k\n");
    let out = check_with(&[&glossary], root.path());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    write(beside.path(), "docs/k.md", "k\n");
    let out = check_with(
        &[&glossary],
        tempfile::tempdir().expect("a directory").path(),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
}

#[test]
fn both_forms_with_only_the_file_present_exit_0() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), FILE, VALID);
    assert!(!dir.path().join(DIR).exists());
    assert_eq!(check(dir.path()).status.code(), Some(0));
}

#[test]
fn both_forms_holding_files_exit_1() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), FILE, VALID);
    write(dir.path(), &format!("{DIR}/a.yaml"), "terms: []\n");
    let out = check(dir.path());
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).expect("UTF-8");
    assert!(
        text.lines()
            .any(|line| line.starts_with(utf8(&dir.path().join(FILE)))
                && line.contains("more than one holds files")),
        "{text}"
    );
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
    let file = dir.path().join(FILE);
    assert!(
        text.lines().all(|line| line.starts_with(utf8(&file))),
        "{text}"
    );
}

#[test]
fn usage_errors_exit_2() {
    assert_eq!(run(&[]).status.code(), Some(2));
    assert_eq!(run(&["validate"]).status.code(), Some(2));
    assert_eq!(run(&["check"]).status.code(), Some(2));
    assert_eq!(run(&["check", "."]).status.code(), Some(2));
    assert_eq!(run(&["check", "--glossary", FILE]).status.code(), Some(2));
    assert_eq!(run(&["check", "--root", "."]).status.code(), Some(2));
    assert_eq!(
        run(&["check", "--glossary", FILE, "--root", ".", "--root", "."])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn a_form_given_twice_exits_2() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), FILE, VALID);
    let file = dir.path().join(FILE);
    let dotted = dir.path().join(".").join(FILE);
    for repeat in [&file, &dotted] {
        let out = check_with(&[&file, repeat], dir.path());
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("is given twice"),
            "{out:?}"
        );
    }
    assert_eq!(
        run(&[
            "check",
            "--glossary",
            FILE,
            "--glossary",
            &format!("./{FILE}"),
            "--root",
            "."
        ])
        .status
        .code(),
        Some(2)
    );
}

#[test]
fn distinct_forms_that_share_a_name_are_not_a_repeat() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), "glossary.yaml", VALID);
    let inner = dir.path().join("inner");
    std::fs::create_dir(&inner).expect("mkdir");
    let out = Command::new(env!("CARGO_BIN_EXE_mintswarm-glossary"))
        .current_dir(&inner)
        .args([
            "check",
            "--glossary",
            "glossary.yaml",
            "--glossary",
            "../glossary.yaml",
            "--root",
            ".",
        ])
        .output()
        .expect("the binary runs");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

#[test]
fn a_root_that_isnt_a_directory_exits_2() {
    let dir = tempfile::tempdir().expect("a directory");
    write(dir.path(), FILE, VALID);
    let glossary = dir.path().join(FILE);
    let file = dir.path().join("file");
    std::fs::write(&file, "x").expect("write");
    assert_eq!(check_with(&[&glossary], &file).status.code(), Some(2));
    assert_eq!(
        check_with(&[&glossary], &dir.path().join("missing"))
            .status
            .code(),
        Some(2)
    );
}
