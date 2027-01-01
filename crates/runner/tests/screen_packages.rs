//! `mintswarm-runner tool screen packages`, run as the built binary in temporary directories: a
//! plan-mode screen record's packages as the plan floor reads them, the records it answers
//! `unusable-record`, and the runs it refuses. Refusals are checked by exit code and the `screen: `
//! prefix, and `unusable-record` by its status, never by a reason's wording. The
//! tool's unit tests check, over a recording transport, that it makes no request.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// `tool screen packages` with `args` in `dir`.
fn packages(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "screen", "packages"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("mintswarm-runner runs")
}

/// A valid plan-mode record with two packages.
fn record() -> Value {
    json!({
        "tool": "dependency-screen",
        "version": 1,
        "mode": "plan",
        "date": "2026-12-01",
        "packages": [
            {
                "name": "demo",
                "manifest": "Cargo.toml",
                "ecosystem": "crates.io",
                "version": "1.2.3",
                "status": "screened",
                "reason": "",
                "disqualifiers": ["advisory"],
                "problems": {"advisories": [{"id": "RUSTSEC-1"}], "typosquat_of": null},
                "dependencies": {"direct": 2, "transitive": 5},
            },
            {
                "name": "left-pad",
                "manifest": "web/package.json",
                "status": "unscreened",
                "reason": "the registry did not answer",
                "disqualifiers": [],
            },
        ],
    })
}

/// The directory holding `screen.json` with `text`.
fn with_record(text: &str) -> TempDir {
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("screen.json"), text).expect("written");
    dir
}

/// That `output` answers `unusable-record`: exit 0, one line with that status and a reason.
fn unusable_record(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(text.lines().count(), 1, "{output:?}");
    let printed: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(printed["status"], "unusable-record", "{printed}");
    assert!(
        printed["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "{printed}"
    );
    assert_eq!(printed.as_object().map(|o| o.len()), Some(2), "{printed}");
}

/// That `output` is a refusal: exit 2, nothing on stdout, one `screen: ` line.
fn refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("screen: "), "{output:?}");
    assert_eq!(stderr.lines().count(), 1, "{output:?}");
}

#[test]
fn a_valid_record_prints_its_packages_as_it_holds_them() {
    let dir = with_record(&record().to_string());
    let output = packages(dir.path(), &["--record", "screen.json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let text = String::from_utf8(output.stdout).expect("UTF-8");
    assert_eq!(text.lines().count(), 1, "{text}");
    let printed: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(
        printed,
        json!({"status": "usable", "packages": record()["packages"]})
    );
}

#[test]
fn a_record_with_no_packages_prints_an_empty_array() {
    let mut value = record();
    value["packages"] = json!([]);
    let dir = with_record(&value.to_string());
    let output = packages(dir.path(), &["--record", "screen.json"]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        r#"{"status": "usable", "packages": []}"#
    );
}

#[test]
fn a_missing_or_unreadable_record_exits_2() {
    let dir = TempDir::new().expect("a temporary directory");
    refused(&packages(dir.path(), &["--record", "screen.json"]));
    fs::create_dir(dir.path().join("a-directory")).expect("made");
    refused(&packages(dir.path(), &["--record", "a-directory"]));
}

#[test]
fn json_that_is_not_strict_is_an_unusable_record() {
    let text = record().to_string();
    for bad in [
        "{".to_owned(),
        text.replacen("{", r#"{"tool": "dependency-screen", "#, 1),
        format!("{text} x"),
        "[1, NaN]".to_owned(),
    ] {
        let dir = with_record(&bad);
        unusable_record(&packages(dir.path(), &["--record", "screen.json"]));
    }
    let dir = TempDir::new().expect("a temporary directory");
    fs::write(dir.path().join("screen.json"), [0xff, 0xfe]).expect("written");
    unusable_record(&packages(dir.path(), &["--record", "screen.json"]));
}

#[test]
fn a_record_the_floor_does_not_read_is_an_unusable_record() {
    let changed = |edit: &dyn Fn(&mut Value)| {
        let mut value = record();
        edit(&mut value);
        value
    };
    for bad in [
        changed(&|v| v["tool"] = json!("other")),
        changed(&|v| v["version"] = json!(2)),
        changed(&|v| v["version"] = json!("1")),
        changed(&|v| v["mode"] = json!("review")),
        changed(&|v| v["packages"] = json!({})),
        changed(&|v| v["packages"][0]["status"] = json!("flagged")),
        changed(&|v| v["packages"][0]["name"] = json!(1)),
        changed(&|v| v["packages"][0]["disqualifiers"] = json!(["advisory", "advisory"])),
        changed(&|v| v["packages"][0]["disqualifiers"] = json!(["unknown"])),
        json!([]),
    ] {
        let dir = with_record(&bad.to_string());
        unusable_record(&packages(dir.path(), &["--record", "screen.json"]));
    }
}

#[test]
fn bad_arguments_and_a_worktree_exit_2() {
    let dir = with_record(&record().to_string());
    for args in [
        &[][..],
        &["--record"][..],
        &["--record", "screen.json", "--record", "screen.json"][..],
        &["--dir", "."][..],
    ] {
        refused(&packages(dir.path(), args));
    }
    let output = Command::new(BIN)
        .args(["tool", "screen", "--worktree", "."])
        .args(["packages", "--record", "screen.json"])
        .current_dir(dir.path())
        .output()
        .expect("mintswarm-runner runs");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
}
