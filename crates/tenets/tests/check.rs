//! `mintswarm-tenets check`: the curated fixtures under `tests/fixtures/check` check clean, and an
//! invalid config entry, a manifest that does not match its `--packs` directories and an invalid
//! pack each give a finding; a malformed command line exits 2.

#![cfg(test)]

use std::path::Path;
use std::process::{Command, Output};

/// Runs the binary with the fixture directory as its current directory.
fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_mintswarm-tenets"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check"))
        .arg("check")
        .args(args)
        .output()
        .expect("the binary runs")
}

fn lines(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Asserts exit 1 and a line at `path` that contains `fragment`.
fn finds(out: &Output, path: &str, fragment: &str) {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let lines = lines(out);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("{path}: ")) && l.contains(fragment)),
        "no line at {path} containing {fragment:?} in {lines:#?}"
    );
}

#[test]
fn the_clean_fixture_checks_clean() {
    let out = run(&[
        "--config",
        "config.yaml",
        "--manifest",
        "tenets.yaml",
        "--packs",
        "packs",
    ]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
}

#[test]
fn an_invalid_config_entry_is_a_finding() {
    let out = run(&[
        "--config",
        "config-invalid.yaml",
        "--manifest",
        "tenets.yaml",
        "--packs",
        "packs",
    ]);
    finds(&out, "config-invalid.yaml", "");
}

#[test]
fn a_pack_yaml_the_manifest_does_not_list_is_a_finding() {
    let out = run(&[
        "--config",
        "config.yaml",
        "--manifest",
        "tenets.yaml",
        "--packs",
        "packs",
        "--packs",
        "bad-packs",
    ]);
    finds(&out, "tenets.yaml", "bad-packs/bad");
    assert_eq!(lines(&out).len(), 1, "{out:?}");
}

#[test]
fn a_listed_pack_outside_every_packs_directory_is_a_finding() {
    let out = run(&[
        "--config",
        "config.yaml",
        "--manifest",
        "tenets.yaml",
        "--packs",
        "bad-packs",
    ]);
    finds(&out, "tenets.yaml", "packs/good is outside every --packs");
}

#[test]
fn an_invalid_pack_is_a_finding() {
    let out = run(&[
        "--config",
        "config.yaml",
        "--manifest",
        "tenets-bad-pack.yaml",
        "--packs",
        "packs",
        "--packs",
        "bad-packs",
    ]);
    finds(
        &out,
        "bad-packs/bad/pack.yaml",
        "is not its key in tenets-bad-pack.yaml",
    );
}

#[test]
fn a_malformed_command_line_exits_2() {
    let config = ["--config", "config.yaml", "--manifest", "tenets.yaml"];
    for args in [
        vec![],
        config.to_vec(),
        [config.as_slice(), &["--packs", "no-such-directory"]].concat(),
        [config.as_slice(), &["--packs", "/"]].concat(),
        [config.as_slice(), &["--packs", "../check"]].concat(),
        [
            config.as_slice(),
            &["--packs", "packs", "--config", "config.yaml"],
        ]
        .concat(),
        vec![
            "--config",
            "absent.yaml",
            "--manifest",
            "tenets.yaml",
            "--packs",
            "packs",
        ],
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?}: {out:?}");
    }
}
