//! The binary's global `--work-dir` and the tools' shared `--worktree`, run as the built binary:
//! the operands after `tool <name>` reach the tool unshifted whatever form `--work-dir` takes, a
//! worker tool refuses to run without `--worktree`, a path-only tool refuses one, and a relative
//! `--worktree` resolves against the current directory. Failures are checked by exit code and by
//! the one `mintswarm-runner: tool <name>: ` line, never by its wording.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A reply that `save-output --text` saves.
const REPLY: &str = "````markdown\n---\nstatus: complete\nartefact: review\nquestions: []\n\
                     reason: \"\"\nfindings: []\n---\n# Review\n\nAll good.\n````\n";

/// `mintswarm-runner args` in `dir`.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .output()
        .expect("mintswarm-runner runs")
}

/// Whether stderr is exactly one `mintswarm-runner: tool <name>: ` line.
fn one_refusal(output: &Output, name: &str) -> bool {
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr.starts_with(&format!("mintswarm-runner: tool {name}: "))
        && stderr.ends_with('\n')
        && stderr.lines().count() == 1
}

#[test]
fn save_output_operands_are_unshifted_after_the_work_dir() {
    for global in [
        &[][..],
        &["--work-dir", "elsewhere"],
        &["--work-dir=elsewhere"],
        &["--work-dir", "tool"],
    ] {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("reply.md"), REPLY).unwrap();
        let mut args = global.to_vec();
        args.extend([
            "tool",
            "save-output",
            "--text",
            "--round",
            "1",
            "reply.md",
            "out/review.md",
        ]);
        let output = run_in(dir.path(), &args);
        assert_eq!(output.status.code(), Some(0), "{global:?}: {output:?}");
        assert!(dir.path().join("out/review.md").is_file(), "{global:?}");
    }
}

#[test]
fn a_worker_tool_without_a_worktree_exits_2() {
    let dir = TempDir::new().unwrap();
    for (name, rest) in [
        ("msw-vcs", &["log"][..]),
        ("render-agents", &["--check"]),
        ("job-agent", &["--job", "j", "--remove"]),
        ("run-gates", &["--verdict"]),
        ("commit", &["-m", "x"]),
        ("gate-select", &["--base", "x"]),
    ] {
        let mut args = vec!["tool", name];
        args.extend(rest);
        let output = run_in(dir.path(), &args);
        assert_eq!(output.status.code(), Some(2), "{name}: {output:?}");
        assert!(output.stdout.is_empty(), "{name}");
        assert!(one_refusal(&output, name), "{name}: {output:?}");
    }
    // a malformed --worktree is refused the same way
    for args in [
        &["tool", "msw-vcs", "--worktree"][..],
        &["tool", "msw-vcs", "--worktree=", "log"],
        &[
            "tool",
            "msw-vcs",
            "--worktree",
            ".",
            "--worktree",
            ".",
            "log",
        ],
    ] {
        let output = run_in(dir.path(), args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(one_refusal(&output, "msw-vcs"), "{args:?}: {output:?}");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn a_path_only_tool_with_a_worktree_exits_2() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("reply.md"), REPLY).unwrap();
    for (name, rest) in [
        (
            "save-output",
            &["--text", "--round", "1", "reply.md", "out.md"][..],
        ),
        ("size", &["plan", "plan.md"]),
        ("frontmatter", &["show", "reply.md"]),
        ("check", &["config", "--config", "c", "--setup", "s"]),
        ("prefetch", &["--dir", "deps"]),
        ("screen", &["review", "--dir", "deps"]),
        ("artefact", &["publish"]),
        ("approval-record", &["--repo", "o/r"]),
        (
            "artefact-name",
            &["--kind", "plan", "--issue", "1", "--round", "1"],
        ),
    ] {
        let mut args = vec!["tool", name, "--worktree", "."];
        args.extend(rest);
        let output = run_in(dir.path(), &args);
        assert_eq!(output.status.code(), Some(2), "{name}: {output:?}");
        assert!(one_refusal(&output, name), "{name}: {output:?}");
    }
    let names: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(names.len(), 1, "only the reply: {names:?}");
}

#[test]
fn a_relative_worktree_resolves_against_the_current_directory() {
    let dir = TempDir::new().unwrap();
    let worktree = dir.path().join("job");
    let init = Command::new("git")
        .args(["init", "-q"])
        .arg(&worktree)
        .env_remove("GIT_DIR")
        .output()
        .expect("git runs");
    assert!(init.status.success(), "{init:?}");
    // msw-vcs opens the worktree's repository, which the current directory is not in: from the
    // parent, `--worktree job` is the same checkout as `--worktree .` inside it
    let from_parent = run_in(dir.path(), &["tool", "msw-vcs", "--worktree", "job", "log"]);
    let from_inside = run_in(&worktree, &["tool", "msw-vcs", "--worktree", ".", "log"]);
    assert_eq!(from_parent.status.code(), from_inside.status.code());
    assert_eq!(from_parent.stdout, from_inside.stdout);
    assert_eq!(from_parent.stderr, from_inside.stderr);
    // and the parent, which is in no repository, is not that checkout
    let parent = run_in(dir.path(), &["tool", "msw-vcs", "--worktree", ".", "log"]);
    assert_ne!(
        (parent.status.code(), &parent.stdout, &parent.stderr),
        (
            from_parent.status.code(),
            &from_parent.stdout,
            &from_parent.stderr
        )
    );
}
