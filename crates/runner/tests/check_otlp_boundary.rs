//! `mintswarm-runner tool check otlp-boundary` on a tree built in a temporary directory from the
//! fixtures under `fixtures/otlp-boundary/`, run with the gate's exact arguments: the tree passes
//! with the check's own module and its fixtures at the excepted paths, a manifest that adds an
//! OTLP crate and a source outside the exceptions that names the generated types are reported,
//! and unusable arguments give exit 2, an empty stdout and one stderr line in the tool's words.

#![cfg(test)]

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A manifest that adds an OTLP crate.
const MANIFEST: &str = include_str!("fixtures/otlp-boundary/manifest.toml");
/// A source that names the generated types.
const SOURCE: &str = include_str!("fixtures/otlp-boundary/source.rs.txt");
/// A source that holds the word in allowed forms only.
const ALLOWED: &str = include_str!("fixtures/otlp-boundary/allowed.rs.txt");
/// A stand-in for the check's own module.
const MODULE: &str = include_str!("fixtures/otlp-boundary/module.rs.txt");

/// The gate command's arguments after `tool check`.
const GATE_ARGS: &[&str] = &[
    "otlp-boundary",
    "--manifests",
    "Cargo.toml",
    "--manifests",
    "crates",
    "--manifests",
    "xtask",
    "--sources",
    "crates",
    "--sources",
    "xtask",
    "--sources",
    "tests",
    "--except",
    "crates/proto",
    "--except",
    "crates/runner/src/tool/check/otlp_boundary.rs",
    "--except",
    "crates/runner/tests/fixtures/otlp-boundary",
];

/// A manifest that names no OTLP crate.
const BENIGN_MANIFEST: &str = "[package]\nname = \"acme\"\nversion = \"0.1.0\"\n";

/// The fixture directory inside the tree.
const FIXTURES: &str = "crates/runner/tests/fixtures/otlp-boundary";

/// A tree laid out as the gate expects it, with the check's module and fixtures at their
/// excepted paths.
struct Tree {
    dir: TempDir,
}

impl Tree {
    fn new() -> Tree {
        let tree = Tree {
            dir: TempDir::new().expect("a temporary directory"),
        };
        tree.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\", \"xtask\"]\n",
        );
        tree.write("xtask/Cargo.toml", BENIGN_MANIFEST);
        tree.write("crates/runner/Cargo.toml", BENIGN_MANIFEST);
        tree.write("crates/proto/Cargo.toml", BENIGN_MANIFEST);
        tree.write("crates/proto/src/lib.rs", SOURCE);
        tree.write("crates/domain/src/facts.rs", ALLOWED);
        tree.write("crates/runner/src/tool/check/otlp_boundary.rs", MODULE);
        tree.write(&format!("{FIXTURES}/manifest.toml"), MANIFEST);
        tree.write(&format!("{FIXTURES}/source.rs.txt"), SOURCE);
        tree.write(&format!("{FIXTURES}/allowed.rs.txt"), ALLOWED);
        tree.write(&format!("{FIXTURES}/module.rs.txt"), MODULE);
        tree.write(&format!("{FIXTURES}/source.rs"), SOURCE);
        tree
    }

    /// Writes `text` at `path` in the tree, creating its directories.
    fn write(&self, path: &str, text: &str) {
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent directory"))
            .expect("the directories are created");
        fs::write(path, text).expect("the file is written");
    }

    /// The check run in the tree with the gate's arguments.
    fn check(&self) -> Output {
        run_in(self.dir.path(), GATE_ARGS)
    }
}

/// `tool check` run in `dir` with `args`.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "check"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("mintswarm-runner runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// Exit 1 with exactly the findings `expected` on stdout.
fn assert_findings(output: &Output, expected: &str) {
    assert_eq!(stdout(output), expected, "{}", stderr(output));
    assert_eq!(output.status.code(), Some(1));
}

/// Exit 2, an empty stdout and one stderr line starting with the check's prefix.
fn assert_unusable(output: &Output) {
    let err = stderr(output);
    assert_eq!(output.status.code(), Some(2), "{err}");
    assert_eq!(stdout(output), "");
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.starts_with("check otlp-boundary: "), "{err}");
}

#[test]
fn the_tree_passes_with_the_gate_arguments() {
    let output = Tree::new().check();
    assert_eq!(stdout(&output), "", "{}", stderr(&output));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
}

#[test]
fn a_root_manifest_that_adds_an_otlp_crate_is_reported() {
    let tree = Tree::new();
    tree.write("Cargo.toml", MANIFEST);
    assert_findings(&tree.check(), "manifest: Cargo.toml\n");
}

#[test]
fn the_excepted_crate_manifest_is_still_checked() {
    let tree = Tree::new();
    tree.write("crates/proto/Cargo.toml", MANIFEST);
    assert_findings(&tree.check(), "manifest: crates/proto/Cargo.toml\n");
}

#[test]
fn a_source_outside_the_exceptions_that_names_the_types_is_reported() {
    let tree = Tree::new();
    tree.write("crates/domain/src/uses.rs", SOURCE);
    assert_findings(&tree.check(), "source: crates/domain/src/uses.rs\n");
}

#[test]
fn an_exception_covers_whole_path_components_only() {
    let tree = Tree::new();
    tree.write("crates/proto-extra/src/lib.rs", SOURCE);
    assert_findings(&tree.check(), "source: crates/proto-extra/src/lib.rs\n");
}

#[test]
fn argument_refusals_are_unusable() {
    let tree = Tree::new();
    let dir = tree.dir.path();
    assert_unusable(&run_in(dir, &["otlp-boundary", "--sources", "crates"]));
    assert_unusable(&run_in(
        dir,
        &["otlp-boundary", "--manifests", "Cargo.toml"],
    ));
    assert_unusable(&run_in(
        dir,
        &[
            "otlp-boundary",
            "--manifests",
            "Cargo.toml",
            "--sources",
            "crates",
            "--all",
        ],
    ));
    assert_unusable(&run_in(
        dir,
        &["otlp-boundary", "--manifests", "Cargo.toml", "--sources"],
    ));
}
