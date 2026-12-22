//! `mintswarm-runner tool render-agents`, run as the built binary in a temporary tree built
//! inline, with the tree as its working directory: it writes every agent and removes orphans,
//! the agents it writes pass `tool check sync`, `--check` reports drift and writes nothing, and
//! unusable sources and arguments exit 2 with one stderr line and an empty stdout.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A stage that includes the fragment `shared` at a marker.
const PLAN: &str = "---\n\
                    name: plan\n\
                    description: The \"plan\" stage.\n\
                    capabilities: [shell, read, search]\n\
                    tier: strong\n\
                    includes: [shared]\n\
                    ---\n\
                    # Plan\n\
                    \n\
                    <!-- fragment: shared -->\n\
                    \n\
                    The end.\n";

/// The agent `PLAN` renders to.
const PLAN_AGENT: &str = "---\n\
                          # Generated from .mintswarm/pipelines/agents/plan.md and \
                          .mintswarm/pipelines/fragments/shared.md by \
                          .mintswarm/dogfood/render-agents.py; do not edit.\n\
                          name: msw-plan\n\
                          description: \"The \\\"plan\\\" stage.\"\n\
                          tools: Read, Grep, Glob, Bash\n\
                          model: opus\n\
                          ---\n\
                          # Plan\n\
                          \n\
                          Shared text.\n\
                          \n\
                          The end.\n";

/// A stage with no fragment.
const REVIEW: &str = "---\n\
                      name: review\n\
                      description: The review stage.\n\
                      capabilities: [read, edit]\n\
                      tier: light\n\
                      ---\n\
                      # Review\n";

/// The agent `REVIEW` renders to.
const REVIEW_AGENT: &str = "---\n\
                            # Generated from .mintswarm/pipelines/agents/review.md by \
                            .mintswarm/dogfood/render-agents.py; do not edit.\n\
                            name: msw-review\n\
                            description: \"The review stage.\"\n\
                            tools: Read, Edit, Write\n\
                            model: haiku\n\
                            ---\n\
                            # Review\n";

const PLAN_PATH: &str = ".claude/agents/msw-plan.md";
const REVIEW_PATH: &str = ".claude/agents/msw-review.md";

/// A tree with two stages, a fragment, a stage README and a frontmatter-less pack agent fragment.
struct Tree {
    dir: TempDir,
}

impl Tree {
    fn new() -> Tree {
        let tree = Tree {
            dir: TempDir::new().expect("a temporary directory"),
        };
        tree.write(".mintswarm/pipelines/agents/plan.md", PLAN);
        tree.write(".mintswarm/pipelines/agents/review.md", REVIEW);
        tree.write(".mintswarm/pipelines/agents/README.md", "# Not a stage\n");
        tree.write(
            ".mintswarm/pipelines/agents/triage.md",
            "Not a stage either.\n",
        );
        tree.write(
            ".mintswarm/pipelines/fragments/shared.md",
            "Shared text.\n\n",
        );
        tree
    }

    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn write_bytes(&self, path: &str, bytes: &[u8]) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the directory is made");
        fs::write(path, bytes).expect("the file is written");
    }

    fn write(&self, path: &str, text: &str) {
        self.write_bytes(path, text.as_bytes());
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).expect("the file is read")
    }

    fn exists(&self, path: &str) -> bool {
        self.path(path).exists()
    }

    /// `tool render-agents` with `args`, in the tree.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "render-agents", "--worktree", "."])
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .expect("mintswarm-runner runs")
    }

    /// The agents written and the tool's output.
    fn written(&self) -> Output {
        let output = self.run(&[]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        output
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// Exit 2, nothing on stdout and one stderr line starting with `prefix`.
fn assert_unusable(output: &Output, prefix: &str) -> String {
    assert_eq!(output.status.code(), Some(2), "{}", stderr(output));
    assert_eq!(stdout(output), "");
    let stderr = stderr(output);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with(prefix), "{stderr}");
    stderr
}

#[test]
fn writes_every_agent_and_removes_orphans() {
    let tree = Tree::new();
    tree.write(".claude/agents/msw-gone.md", "old\n");
    tree.write(".claude/agents/other.md", "not ours\n");
    tree.write(PLAN_PATH, "stale\n");
    let output = tree.written();
    assert_eq!(
        stdout(&output),
        "wrote .claude/agents/msw-plan.md\n\
         wrote .claude/agents/msw-review.md\n\
         removed .claude/agents/msw-gone.md\n"
    );
    assert_eq!(tree.read(PLAN_PATH), PLAN_AGENT);
    assert_eq!(tree.read(REVIEW_PATH), REVIEW_AGENT);
    assert!(!tree.exists(".claude/agents/msw-gone.md"));
    assert_eq!(tree.read(".claude/agents/other.md"), "not ours\n");
    assert!(!tree.exists(".claude/agents/msw-README.md"));
    assert!(!tree.exists(".claude/agents/msw-triage.md"));
}

#[test]
fn rendered_agents_pass_check_sync() {
    let tree = Tree::new();
    tree.written();
    tree.write("conventions.md", "# Conventions\n");
    tree.write("runner/lib.rs", "pub fn run() {}\n");
    tree.write(
        "workspace.toml",
        "[workspace]\nmembers = [\"crates/a\"]\n\n[workspace.package]\nrust-version = \"1.90\"\n",
    );
    tree.write("toolchain.toml", "[toolchain]\nchannel = \"1.90\"\n");
    tree.write("dockerignore", "*\n!crates\n");
    let output = Command::new(BIN)
        .args([
            "tool",
            "check",
            "sync",
            "--stages",
            "conventions.md",
            "--stage-dir",
            ".mintswarm/pipelines/agents",
            "--fragment-dir",
            ".mintswarm/pipelines/fragments",
            "--agents",
            ".claude/agents",
            "--runner-sources",
            "runner",
            "--cargo-toml",
            "workspace.toml",
            "--toolchain",
            "toolchain.toml",
            "--dockerignore",
            "dockerignore",
        ])
        .current_dir(tree.dir.path())
        .output()
        .expect("mintswarm-runner runs");
    let out = stdout(&output);
    assert!(
        !out.lines()
            .any(|line| line.starts_with("stages:") || line.starts_with("agents:")),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|line| line == "agents generator .mintswarm/dogfood/render-agents.py"),
        "{out}"
    );
}

#[test]
fn check_is_clean_after_writing() {
    let tree = Tree::new();
    tree.written();
    let output = tree.run(&["--check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "");
}

#[test]
fn check_reports_missing_differs_and_orphan() {
    let tree = Tree::new();
    tree.write(PLAN_PATH, &PLAN_AGENT.replace("Shared text.", "Edited."));
    tree.write(".claude/agents/msw-zz.md", "orphan\n");
    let output = tree.run(&["--check"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "differs: .claude/agents/msw-plan.md\n\
         line 10 differs from the rendered stage\n\
         missing: .claude/agents/msw-review.md\n\
         orphan: .claude/agents/msw-zz.md\n\
         run mintswarm-runner tool render-agents --worktree . to regenerate\n"
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn differs_names_the_first_differing_line() {
    for (agent, line) in [
        (PLAN_AGENT.replace("model: opus", "model: sonnet"), 6),
        (format!("{PLAN_AGENT}extra\n"), 13),
        (PLAN_AGENT.replace("The end.\n", "The end."), 13),
        (PLAN_AGENT.replacen("---\n", "---\r\n", 1), 1),
    ] {
        let tree = Tree::new();
        tree.written();
        tree.write(PLAN_PATH, &agent);
        let output = tree.run(&["--check"]);
        assert_eq!(output.status.code(), Some(1));
        assert!(
            stdout(&output).starts_with(&format!(
                "differs: {PLAN_PATH}\nline {line} differs from the rendered stage\n"
            )),
            "{}",
            stdout(&output)
        );
    }
}

#[test]
fn check_writes_nothing() {
    let tree = Tree::new();
    tree.write(PLAN_PATH, "stale\n");
    tree.write(".claude/agents/msw-zz.md", "orphan\n");
    let output = tree.run(&["--check"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(tree.read(PLAN_PATH), "stale\n");
    assert_eq!(tree.read(".claude/agents/msw-zz.md"), "orphan\n");
    assert!(!tree.exists(REVIEW_PATH));

    let empty = Tree::new();
    let output = empty.run(&["--check"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!empty.exists(".claude"));
}

#[test]
fn source_errors_exit_2_with_one_stderr_line() {
    type Break = fn(&Tree);
    let cases: [(&str, Break, &str); 7] = [
        (
            "no stage",
            |tree| {
                fs::remove_file(tree.path(".mintswarm/pipelines/agents/plan.md")).expect("removed");
                fs::remove_file(tree.path(".mintswarm/pipelines/agents/review.md"))
                    .expect("removed");
                fs::remove_dir_all(tree.path(".mintswarm/pipelines/fragments")).expect("removed");
            },
            "render-agents: no stage definitions in .mintswarm/pipelines/agents",
        ),
        (
            "bad frontmatter",
            |tree| tree.write(".mintswarm/pipelines/agents/review.md", "---\n# Review\n"),
            "render-agents: .mintswarm/pipelines/agents/review.md: ",
        ),
        (
            "unknown capability",
            |tree| {
                tree.write(
                    ".mintswarm/pipelines/agents/review.md",
                    &REVIEW.replace("[read, edit]", "[fly]"),
                )
            },
            "render-agents: .mintswarm/pipelines/agents/review.md: unknown capabilities: fly\n",
        ),
        (
            "missing fragment",
            |tree| {
                fs::remove_file(tree.path(".mintswarm/pipelines/fragments/shared.md"))
                    .expect("removed")
            },
            "render-agents: .mintswarm/pipelines/agents/plan.md: fragment `shared` cannot be read",
        ),
        (
            "unused fragment",
            |tree| tree.write(".mintswarm/pipelines/fragments/unused.md", "Unused.\n"),
            "render-agents: .mintswarm/pipelines/fragments/unused.md: fragment `unused` is \
             included by no stage",
        ),
        (
            "fragment with frontmatter",
            |tree| {
                tree.write(
                    ".mintswarm/pipelines/fragments/shared.md",
                    "---\nkey: v\n---\n",
                )
            },
            "render-agents: .mintswarm/pipelines/agents/plan.md: ",
        ),
        (
            "non-UTF-8 fragment",
            |tree| tree.write_bytes(".mintswarm/pipelines/fragments/shared.md", b"\xff\xfe\n"),
            "render-agents: .mintswarm/pipelines/agents/plan.md: ",
        ),
    ];
    for (name, break_tree, prefix) in cases {
        for args in [&[][..], &["--check"]] {
            let tree = Tree::new();
            break_tree(&tree);
            let output = tree.run(args);
            assert_unusable(&output, prefix);
            assert!(!tree.exists(".claude"), "{name}: nothing is written");
        }
    }
}

#[test]
fn per_job_agents_are_neither_removed_nor_reported() {
    const JOB_AGENT: &str = ".claude/agents/msw-job-x--plan.md";
    let tree = Tree::new();
    tree.write(JOB_AGENT, "a per-job agent\n");
    let output = tree.written();
    assert_eq!(
        stdout(&output),
        "wrote .claude/agents/msw-plan.md\n\
         wrote .claude/agents/msw-review.md\n"
    );
    assert_eq!(tree.read(JOB_AGENT), "a per-job agent\n");
    let output = tree.run(&["--check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert_eq!(stdout(&output), "");
    assert_eq!(stderr(&output), "");
}

#[test]
fn a_stage_named_job_is_refused() {
    for args in [&[][..], &["--check"]] {
        let tree = Tree::new();
        tree.write(
            ".mintswarm/pipelines/agents/job-x.md",
            &REVIEW.replace("review", "job-x"),
        );
        let output = tree.run(args);
        assert_unusable(
            &output,
            "render-agents: .mintswarm/pipelines/agents/job-x.md: ",
        );
        assert!(!tree.exists(".claude"), "nothing is written");
    }
}

#[test]
fn bad_arguments_exit_2() {
    let tree = Tree::new();
    for args in [
        &["--write"][..],
        &["--check", "--check"],
        &["check"],
        &["--check", "x"],
        &["--help"],
    ] {
        let output = tree.run(args);
        let line = assert_unusable(&output, "usage: ");
        assert_eq!(
            line, "usage: mintswarm-runner tool render-agents --worktree DIR [--check]\n",
            "{args:?}"
        );
    }
    assert!(!tree.exists(".claude"));
}

#[test]
fn runs_no_script() {
    let tree = Tree::new();
    let marker = tree.path("marker");
    let trap = format!("#!/bin/sh\ntouch {}\n", marker.display());
    tree.write(".mintswarm/dogfood/render-agents.py", &trap);
    let bin = tree.path("bin");
    fs::create_dir(&bin).expect("an empty PATH directory");
    fs::set_permissions(
        tree.path(".mintswarm/dogfood/render-agents.py"),
        fs::Permissions::from_mode(0o755),
    )
    .expect("executable");
    for args in [&[][..], &["--check"]] {
        let output = Command::new(BIN)
            .args(["tool", "render-agents", "--worktree", "."])
            .args(args)
            .env_clear()
            .env("PATH", &bin)
            .current_dir(tree.dir.path())
            .output()
            .expect("mintswarm-runner runs");
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    }
    assert!(!Path::new(&marker).exists(), "no script ran");
    assert_eq!(tree.read(PLAN_PATH), PLAN_AGENT);
}
