//! The process's log of warnings: which `tracing` events the subscriber writes and in what form,
//! and, on the built binary, that a subcommand writes them to stderr and outlives a closed one.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use mintswarm_domain::process_log::ProcessLog;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_server::tool::close_issue::REFUSED;
use serde_json::{Value, json};
use support::{Home, KEEPER_CLIENT, KEEPER_SLUG};

/// The lines the subscriber gives its sink while `raise` runs.
fn written(raise: impl FnOnce()) -> Vec<String> {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let log = ProcessLog::new({
        let lines = Arc::clone(&lines);
        move |line: &str| lines.lock().unwrap().push(line.to_owned())
    });
    tracing::subscriber::with_default(log, raise);
    let lines = lines.lock().unwrap();
    lines.clone()
}

#[test]
fn only_warn_and_error_events_are_written() {
    let lines = written(|| {
        let span = tracing::error_span!("a span", uri = "/v1/projects?page_token=abc");
        let _entered = span.enter();
        tracing::error!("an error");
        tracing::warn!("a warning");
        tracing::info!("an info");
        tracing::debug!("a debug");
        tracing::trace!("a trace");
    });
    let events: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2, "{lines:?}");
    assert_eq!(events[0]["level"], "ERROR");
    assert_eq!(events[0]["message"], "an error");
    assert_eq!(events[1]["level"], "WARN");
    assert_eq!(events[1]["message"], "a warning");
    assert!(!lines.concat().contains("page_token"), "{lines:?}");
}

#[test]
fn a_line_is_one_json_object_with_the_events_typed_fields() {
    let lines = written(|| {
        tracing::warn!(
            target: "somewhere",
            error = %"first\nsecond",
            count = 7_u64,
            delta = -2_i64,
            ratio = 0.5_f64,
            endless = f64::INFINITY,
            held = true,
            name = "widgets",
            "two\nlines"
        );
    });
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(r#"{"at":""#), "{lines:?}");
    assert!(!lines[0].contains('\n'), "{lines:?}");
    let mut line: Value = serde_json::from_str(&lines[0]).unwrap();
    let at = line.as_object_mut().unwrap().remove("at").unwrap();
    let at = at.as_str().unwrap();
    // `at` has milliseconds, as `serve`'s reports have.
    let (secs, millis) = at.split_once('.').unwrap();
    assert!(parse_utc_seconds(&format!("{secs}Z")).is_some(), "{at}");
    assert_eq!(millis.len(), "123Z".len(), "{at}");
    assert_eq!(
        line,
        json!({
            "level": "WARN",
            "target": "somewhere",
            "message": "two\nlines",
            "error": "first\nsecond",
            "count": 7,
            "delta": -2,
            "ratio": 0.5,
            "endless": "inf",
            "held": true,
            "name": "widgets",
        })
    );
}

#[test]
fn a_field_named_like_a_key_of_the_line_is_renamed() {
    let lines = written(|| {
        tracing::warn!(at = 1_u64, level = "high", target = "main", "a clash");
    });
    let line: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(line["level"], "WARN", "{lines:?}");
    assert_eq!(line["field_at"], 1);
    assert_eq!(line["field_level"], "high");
    assert_eq!(line["field_target"], "main");
}

/// Runs the built binary's `tool close-issue` with its stderr on `stderr`, as a keeper whose
/// config names the `file` key store and whose key is missing: it warns about the store, then
/// refuses, and with no key to sign with it sends GitHub nothing.
fn close_issue_without_a_key(stderr: Stdio) -> Output {
    let home = Home::new();
    home.put_keeper();
    home.remove_key(KEEPER_SLUG, KEEPER_CLIENT);
    // A `git` that says no directory is in a work tree, so the file key store under the build
    // directory is accepted; nothing else is on PATH.
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(&git, "#!/bin/sh\necho false\n").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let setup = home.path().join("project-setup.yaml");
    std::fs::write(
        &setup,
        "project: widgets\n\
         repositories:\n  - { repo_key: widgets, repo: octo/widgets, work_branch: main }\n\
         trackers:\n  - { tracker_key: issues, repo: octo/widgets, mapping: default }\n\
         locations:\n  definitions: { repo: octo/widgets, ref: main, path: \".mintswarm\" }\n  \
         settings: { repo: octo/widgets, ref: main, path: \".mintswarm\" }\n\
         memories: { backend: github-branch, repo: octo/widgets, branch: mem }\n\
         decision_tracker: issues\n",
    )
    .unwrap();
    Command::new(env!("CARGO_BIN_EXE_mintswarm-server"))
        .args(["tool", "close-issue", "570", "--repo", "octo/widgets"])
        .arg("--setup")
        .arg(&setup)
        .arg("--project-setup")
        .arg(&setup)
        .args([
            "--record-url",
            "https://github.com/octo/widgets/issues/570#issuecomment-7712",
            "--delivered-by",
            "1688",
        ])
        .env_clear()
        .env("PATH", &bin)
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap()
}

#[test]
fn a_tool_subcommand_writes_a_warning_before_its_own_line() {
    let output = close_issue_without_a_key(Stdio::piped());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(i32::from(REFUSED)), "{stderr}");
    assert!(output.stdout.is_empty());
    let lines: Vec<&str> = stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{stderr}");
    let warning: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(warning["level"], "WARN");
    assert_eq!(warning["target"], "mintswarm_github::key_store");
    assert!(
        lines[1].starts_with("mintswarm-server tool close-issue: "),
        "{stderr}"
    );
}

#[test]
fn a_warning_on_a_closed_stderr_does_not_end_the_command() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = close_issue_without_a_key(writer.into());
    assert_eq!(output.status.code(), Some(i32::from(REFUSED)));
    assert!(output.stdout.is_empty());
}
