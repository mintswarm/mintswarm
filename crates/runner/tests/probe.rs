//! `mintswarm-runner probe` in a joined runner directory, with stand-in `git` and `claude` first
//! on a `PATH` of their own and a home of its own: what it prints, that it exits 0 whatever the
//! probes find, and the change flag of a second run.

#![cfg(test)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

use tempfile::TempDir;

/// The binary under test.
const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// What a signed-in Claude Code answers to `auth status --json`, as the recording in
/// `tests/harness/claude/fixtures/probe.txt` shows it.
const SIGNED_IN: &str =
    r#"{"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": "x"}"#;

/// The built-ins other than `tool.git` and `harness.claude`.
const OTHERS: [&str; 9] = [
    "tool.bash",
    "tool.pnpm",
    "toolchain.cxx",
    "toolchain.dart",
    "toolchain.flutter",
    "toolchain.node",
    "toolchain.python",
    "toolchain.rust",
    "toolchain.xcode",
];

/// Runs the new stand-in `file` once, outside any probe's timeout: a host may check a new
/// executable at its first run, which can take seconds on a loaded machine.
fn warm(file: &std::path::Path) {
    let _ = std::process::Command::new(file)
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// A joined runner directory, a directory of stand-ins and a home.
struct World {
    tmp: TempDir,
}

impl World {
    fn new() -> World {
        let tmp = TempDir::new().unwrap();
        for dir in ["runner", "bin", "home"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        let world = World { tmp };
        let joined = world.command().arg("join").output().unwrap();
        assert!(joined.status.success(), "join: {joined:?}");
        world.script("git", "echo 'git version 2.47.1'");
        world.script(
            "claude",
            &format!(
                "case $1 in\n  --version) echo '2.1.330 (Claude Code)' ;;\n  auth) echo '{SIGNED_IN}' ;;\n  *) exit 1 ;;\nesac"
            ),
        );
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn script(&self, name: &str, body: &str) {
        let file = self.path("bin").join(name);
        std::fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        warm(&file);
    }

    /// The binary in the runner directory, with only `PATH` (the stand-ins, then `/bin`) and
    /// `HOME` set.
    fn command(&self) -> Command {
        let mut command = Command::new(BIN);
        command
            .current_dir(self.path("runner"))
            .env_clear()
            .env("PATH", format!("{}:/bin", self.path("bin").display()))
            .env("HOME", self.path("home"));
        command
    }

    fn probe(&self) -> Output {
        self.command().arg("probe").output().unwrap()
    }
}

/// The printed lines of `output`, after checking that it exited 0.
fn lines(output: &Output) -> Vec<String> {
    assert!(output.status.success(), "probe: {output:?}");
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The line of `id`, which must be there once.
fn line<'l>(lines: &'l [String], id: &str) -> &'l str {
    let found: Vec<&String> = lines
        .iter()
        .filter(|line| line.split(' ').next() == Some(id))
        .collect();
    assert_eq!(found.len(), 1, "{id} in {lines:?}");
    found[0]
}

#[test]
fn probe_reports_git_and_claude_with_versions_and_the_rest_a_value_or_unknown() {
    let world = World::new();
    let lines = lines(&world.probe());
    assert_eq!(line(&lines, "tool.git"), "tool.git builtin 2.47.1");
    assert_eq!(
        line(&lines, "harness.claude"),
        "harness.claude builtin 2.1.330 credential_mode=subscription logged_in=true"
    );
    assert_eq!(
        line(&lines, "harness.claude.models"),
        "harness.claude.models builtin unknown"
    );
    for id in OTHERS {
        let words: Vec<&str> = line(&lines, id).split(' ').collect();
        assert_eq!(words[1], "builtin", "{words:?}");
        assert!(
            words[2] == "unknown" || words[2].starts_with(|c: char| c.is_ascii_digit()),
            "{words:?}"
        );
    }
    let mut ids: Vec<&str> = lines[..lines.len() - 1]
        .iter()
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    let printed = ids.clone();
    ids.sort_unstable();
    assert_eq!(printed, ids, "in id order");
    assert_eq!(ids.len(), OTHERS.len() + 3);
    assert_eq!(lines.last().map(String::as_str), Some("changed"));
}

#[test]
fn probe_exits_zero_when_every_probe_is_unknown() {
    let world = World::new();
    let output = world
        .command()
        .env("PATH", "/nonexistent-mintswarm-probe-path")
        .arg("probe")
        .output()
        .unwrap();
    let lines = lines(&output);
    assert_eq!(line(&lines, "tool.git"), "tool.git builtin unknown");
    assert_eq!(
        line(&lines, "harness.claude"),
        "harness.claude builtin unknown"
    );
}

#[test]
fn a_second_probe_run_reports_unchanged() {
    let world = World::new();
    assert_eq!(
        lines(&world.probe()).last().map(String::as_str),
        Some("changed")
    );
    assert_eq!(
        lines(&world.probe()).last().map(String::as_str),
        Some("unchanged")
    );
    world.script("git", "echo 'git version 2.48.0'");
    let lines = lines(&world.probe());
    assert_eq!(line(&lines, "tool.git"), "tool.git builtin 2.48.0");
    assert_eq!(lines.last().map(String::as_str), Some("changed"));
}

#[test]
fn a_machine_probe_replaces_the_builtin_in_the_output() {
    let world = World::new();
    let probes = world.path("runner").join("probes");
    std::fs::create_dir(&probes).unwrap();
    std::fs::write(
        probes.join("git.yaml"),
        "id: git\nkind: tool\ndetect:\n  - env: HOME\n",
    )
    .unwrap();
    let lines = lines(&world.probe());
    assert_eq!(line(&lines, "tool.git"), "tool.git machine known");
}
