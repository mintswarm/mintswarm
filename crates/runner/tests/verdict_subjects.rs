//! `mintswarm-runner tool verdict-subjects`, run as the built binary in temporary directories:
//! the protected paths a glob matches and the words the gate commands may name, as the plan floor
//! reads them, and the refusals. Failures are checked by exit code and the `verdict-subjects: `
//! prefix, never by a message's wording.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// `tool verdict-subjects` with `args` in `dir`.
fn subjects(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "verdict-subjects"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("mintswarm-runner runs")
}

/// The array a successful run prints.
fn printed(output: &Output) -> Vec<String> {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(text.lines().count(), 1, "{text}");
    serde_json::from_str(&text).expect("a JSON array of strings")
}

/// That `output` is a refusal: exit 2, nothing on stdout, one `verdict-subjects: ` line.
fn refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("verdict-subjects: "), "{output:?}");
    assert_eq!(stderr.lines().count(), 1, "{output:?}");
}

/// The protected paths among `paths` by the globs file `globs`.
fn protected(globs: &str, paths: &Value) -> Vec<String> {
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("globs"), globs).expect("written");
    fs::write(dir.path().join("paths.json"), paths.to_string()).expect("written");
    printed(&subjects(
        dir.path(),
        &["protected", "--globs", "globs", "--paths", "paths.json"],
    ))
}

/// The gate words of the `pipeline.gates` mapping `gates`.
fn gate_words(gates: &Value) -> Vec<String> {
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("gates.json"), gates.to_string()).expect("written");
    printed(&subjects(
        dir.path(),
        &["gate-words", "--gates", "gates.json"],
    ))
}

/// The gate words of one command.
fn words_of(command: &str) -> Vec<String> {
    gate_words(&json!({"run": [{"name": "g", "command": command}]}))
}

#[test]
fn a_glob_matches_without_regard_to_case() {
    let hits = protected(
        ".mintswarm/config.yaml\n",
        &json!([
            ".MintSwarm/Config.YAML",
            ".mintswarm/config.yml",
            "README.md"
        ]),
    );
    assert_eq!(hits, [".MintSwarm/Config.YAML"]);
}

#[test]
fn double_and_single_stars_match_as_the_floor_matches_them() {
    let hits = protected(
        ".claude/skills/**\ncrates/*/Cargo.toml\n**/SECURITY.md\n",
        &json!([
            ".claude/skills/msw-land/SKILL.md",
            ".claude/skills",
            "crates/runner/Cargo.toml",
            "crates/runner/sub/Cargo.toml",
            "SECURITY.md",
            "docs/deep/SECURITY.md",
            "crates/runner/src/main.rs",
        ]),
    );
    assert_eq!(
        hits,
        [
            ".claude/skills/msw-land/SKILL.md",
            "crates/runner/Cargo.toml",
            "SECURITY.md",
            "docs/deep/SECURITY.md",
        ]
    );
}

#[test]
fn a_path_is_listed_once_in_its_first_order_and_unmatched_ones_are_left_out() {
    let hits = protected(
        "\na/**\n\nb/*\n",
        &json!(["b/x", "c/y", "a/z", "b/x", "a/z"]),
    );
    assert_eq!(hits, ["b/x", "a/z"]);
    assert!(protected("a/**\n", &json!([])).is_empty());
    assert!(protected("a/**\n", &json!(["b/c"])).is_empty());
}

#[test]
fn paths_may_hold_spaces_and_newlines() {
    let hits = protected(
        "docs/**\n",
        &json!(["docs/a file.md", "docs/two\nlines.md", "other/a b"]),
    );
    assert_eq!(hits, ["docs/a file.md", "docs/two\nlines.md"]);
}

#[test]
fn the_config_comes_first_then_each_word() {
    let words = words_of("bash scripts/check.sh --fast");
    assert_eq!(
        words,
        [
            ".mintswarm/config.yaml",
            "bash",
            "",
            "scripts/check.sh",
            "",
            "--fast",
            "",
        ]
    );
}

#[test]
fn words_after_cd_are_read_from_each_directory() {
    let words = words_of("cd ./web && cd ./apps && bash y.sh");
    for want in ["web", "web/apps", "web/apps/y.sh", "y.sh"] {
        assert!(words.contains(&want.to_owned()), "{want} in {words:?}");
    }
}

#[test]
fn values_after_an_equals_sign_are_words_too() {
    let words = words_of("node --config=web/vite.config.ts x");
    assert!(
        words.contains(&"web/vite.config.ts".to_owned()),
        "{words:?}"
    );
    assert!(words.contains(&"--config=web/vite.config.ts".to_owned()));
}

#[test]
fn parentheses_keep_every_directory_a_command_may_be_in() {
    let words = words_of("(cd web; node a.mjs) && node ../b.mjs --x=/c");
    for want in [
        "web",
        "web/node",
        "web/a.mjs",
        "b.mjs",
        "../b.mjs",
        "c",
        "web/c",
    ] {
        assert!(words.contains(&want.to_owned()), "{want} in {words:?}");
    }
}

#[test]
fn an_absent_or_null_run_names_the_config_alone() {
    assert_eq!(gate_words(&json!({})), [".mintswarm/config.yaml"]);
    assert_eq!(
        gate_words(&json!({"run": null})),
        [".mintswarm/config.yaml"]
    );
    assert_eq!(gate_words(&json!({"run": []})), [".mintswarm/config.yaml"]);
}

#[test]
fn what_the_floor_refuses_exits_2() {
    let dir = TempDir::new().expect("a temporary directory");
    for gates in [
        json!({"run": {"name": "g"}}),
        json!({"run": "bash x.sh"}),
        json!({"run": ["bash x.sh"]}),
        json!({"run": [{"name": "g"}]}),
        json!({"run": [{"name": "g", "command": 1}]}),
        json!({"run": [{"name": "g", "command": "echo 'open"}]}),
        json!({"run": [{"name": "g", "command": "echo x\\"}]}),
        json!([]),
    ] {
        fs::write(dir.path().join("gates.json"), gates.to_string()).expect("written");
        refused(&subjects(
            dir.path(),
            &["gate-words", "--gates", "gates.json"],
        ));
    }
}

#[test]
fn input_that_does_not_read_exits_2() {
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("globs"), "a/**\n").expect("written");
    fs::write(dir.path().join("dup.json"), r#"{"run": [], "run": []}"#).expect("written");
    fs::write(dir.path().join("numbers.json"), "[1]").expect("written");
    fs::write(dir.path().join("object.json"), "{}").expect("written");
    fs::write(dir.path().join("bad.txt"), [0xff, 0xfe]).expect("written");
    for args in [
        &["gate-words", "--gates", "missing.json"][..],
        &["gate-words", "--gates", "dup.json"][..],
        &["gate-words", "--gates", "bad.txt"][..],
        &["protected", "--globs", "globs", "--paths", "numbers.json"][..],
        &["protected", "--globs", "globs", "--paths", "object.json"][..],
        &["protected", "--globs", "bad.txt", "--paths", "numbers.json"][..],
        &["protected", "--globs", "missing", "--paths", "numbers.json"][..],
    ] {
        refused(&subjects(dir.path(), args));
    }
}

#[test]
fn bad_arguments_and_a_worktree_exit_2() {
    let dir = TempDir::new().expect("a temporary directory");
    for args in [
        &[][..],
        &["check"][..],
        &["protected", "--globs", "g"][..],
        &["gate-words"][..],
        &["gate-words", "--gates", "a", "--gates", "b"][..],
    ] {
        refused(&subjects(dir.path(), args));
    }
    let output = Command::new(BIN)
        .args(["tool", "verdict-subjects", "--worktree", "."])
        .args(["gate-words", "--gates", "gates.json"])
        .current_dir(dir.path())
        .output()
        .expect("mintswarm-runner runs");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}
