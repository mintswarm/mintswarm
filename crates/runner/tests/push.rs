//! `mintswarm-runner tool push` as a binary, only for the cases that stop before any git command
//! reaches a remote: the missing token and a usage error. Each runs with a cleared environment
//! and a temporary `HOME` and working directory, so no live file or variable is read; the
//! refusals and the push itself are tested in-crate on temporary repositories.

use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The binary's `tool push` with `args`, in a temporary directory with a cleared environment
/// holding only `PATH`, `HOME` and `envs`.
fn tool_push(args: &[&str], envs: &[(&str, &str)]) -> (Output, TempDir) {
    let dir = TempDir::new().expect("a temporary directory");
    let mut command = Command::new(BIN);
    command
        .args(["tool", "push", "--worktree", "."])
        .args(args)
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path());
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command.envs(envs.iter().copied());
    let output = command.output().expect("the binary runs");
    (output, dir)
}

#[test]
fn tool_push_without_msw_token_exits_2() {
    let (output, _dir) = tool_push(
        &[
            "mintswarm/1-job",
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("push: "), "{stderr}");
    assert!(stderr.contains("MSW_TOKEN"), "{stderr}");
}

#[test]
fn tool_push_usage_error_exits_2() {
    let (output, _dir) = tool_push(
        &[
            "mintswarm/1-job",
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
            "--force",
        ],
        &[("MSW_TOKEN", "ghs_unusedByThisTest")],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with("push: usage: "), "{stderr}");
    assert!(!stderr.contains("ghs_unusedByThisTest"), "{stderr}");
}
