//! `mintswarm-runner tool gate-paths --config FILE` in temporary git repositories, with the
//! config in a file beside the repository: findings from the config in `FILE` and the tree at
//! `HEAD` on stdout with exit 1, exit 0 with an empty stdout when there are none, uncommitted
//! edits to the tree unseen, the members of a real Cargo workspace, and unusable input checked by
//! exit code, an empty stdout and one `gate-paths: ` line on stderr starting with the tool's own
//! words, never by foreign wording.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}\n\
                        pipeline:\n  \
                          plan:\n    approval:\n      mode: human\n      \
                            limits: { files: 10, lines: 500, new_files: 3 }\n  \
                          landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";

/// A config with `whitespace` (no paths), `py` running `tools/a.py` and `sh` running
/// `tools/a.sh`, each with `paths` naming its script and then `extra`.
fn config(extra: &str) -> String {
    format!(
        "{PIPELINE}  gates:\n    \
           run:\n      \
             - name: whitespace\n        command: \"true\"\n      \
             - name: py\n        command: \"python3 tools/a.py\"\n        \
               paths: [\"tools/a.py\"{extra}]\n      \
             - name: sh\n        command: \"bash tools/a.sh\"\n        \
               paths: [\"tools/a.sh\"{extra}]\n"
    )
}

/// A directory holding `config.yaml` and the repository `repo`, with the same config and two
/// scripts, one Python and one shell load site each, committed.
struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new(config: &str) -> Fixture {
        let root = TempDir::new().expect("a temporary directory");
        let status = Command::new("git")
            .args(["-c", "init.defaultBranch=work", "init", "-q"])
            .arg(root.path().join("repo"))
            .env_remove("GIT_DIR")
            .status()
            .expect("git init runs");
        assert!(status.success(), "git init");
        let fixture = Fixture { root };
        fixture.set_config(config);
        fixture.write(".mintswarm/config.yaml", config);
        fixture.write(
            "tools/a.py",
            "import importlib.util\n\
             spec = importlib.util.spec_from_file_location(\"b\", \"lib/b.py\")\n",
        );
        fixture.write("tools/a.sh", "set -eu\nsource lib/common.sh\n");
        fixture.write("lib/b.py", "\n");
        fixture.write("lib/common.sh", "\n");
        fixture.commit_all();
        fixture
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("repo")
    }

    /// The config file beside the repository.
    fn config(&self) -> PathBuf {
        self.root.path().join("config.yaml")
    }

    /// Writes `text` to the config file beside the repository.
    fn set_config(&self, text: &str) {
        fs::write(self.config(), text).expect("the config is written");
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.dir().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the parent is created");
        fs::write(path, text).expect("the file is written");
    }

    /// Runs git in the repository with a fixed identity and date.
    fn git(&self, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.dir())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Commits every file in the worktree.
    fn commit_all(&self) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "fixture"]);
    }

    /// The tool run in the repository with `args`.
    fn run(&self, args: &[&str]) -> Output {
        run_in(&self.dir(), args)
    }

    /// The tool run in the repository with `--config` naming the config beside it.
    fn run_config(&self) -> Output {
        let config = self.config();
        self.run(&["--config", config.to_str().expect("a UTF-8 path")])
    }
}

/// The tool run in `dir` with `args`.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "gate-paths"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .output()
        .expect("mintswarm-runner runs")
}

/// The stdout of a run that exited with `code`.
fn exited(output: &Output, code: i32) -> String {
    assert_eq!(
        output.status.code(),
        Some(code),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

/// The stdout of a run that exited 0.
fn stdout(output: &Output) -> String {
    exited(output, 0)
}

/// The stdout of a run that exited 1, with findings.
fn findings(output: &Output) -> String {
    exited(output, 1)
}

/// The findings of the fixture with only its scripts in `paths`.
const UNCOVERED: &str = "py: lib/b.py is not covered by its paths, loaded at tools/a.py:2\n\
                         sh: lib/common.sh is not covered by its paths, loaded at tools/a.sh:2\n";

/// Exit 2, nothing on stdout and one `gate-paths: ` line on stderr, followed by `ours`, the
/// start of the tool's own message.
fn assert_unusable(output: &Output, ours: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
    let stderr = String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8");
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
    assert!(
        stderr.starts_with(&format!("gate-paths: {ours}")),
        "{stderr}"
    );
}

#[test]
fn findings_exit_1_on_stdout() {
    let fixture = Fixture::new(&config(""));
    assert_eq!(findings(&fixture.run_config()), UNCOVERED);
}

#[test]
fn no_findings_exit_0_with_an_empty_stdout() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    assert_eq!(stdout(&fixture.run_config()), "");
}

#[test]
fn the_config_given_decides_over_the_one_at_head() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.set_config(&config(""));
    assert_eq!(findings(&fixture.run_config()), UNCOVERED);
    fixture.set_config(&config(", \"lib/**\""));
    fixture.write(".mintswarm/config.yaml", &config(""));
    fixture.commit_all();
    assert_eq!(stdout(&fixture.run_config()), "");
}

#[test]
fn an_unknown_crate_in_a_real_workspace_exits_1() {
    let gate = "      - name: rust-x\n        command: \"cargo test -p x\"\n        \
                crates: [x, nope]\n        paths: [\"tools/**\", \"lib/**\"]\n";
    let fixture = Fixture::new(&format!("{}{gate}", config(", \"lib/**\"")));
    fixture.write(
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/x\"]\nresolver = \"2\"\n",
    );
    fixture.write(
        "crates/x/Cargo.toml",
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    fixture.write("crates/x/src/lib.rs", "\n");
    fixture.commit_all();
    assert_eq!(
        findings(&fixture.run_config()),
        "rust-x: nope is not a workspace member\n"
    );
}

#[test]
fn a_broken_manifest_exits_2() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.write("Cargo.toml", "[workspace\n");
    fixture.commit_all();
    let output = fixture.run_config();
    assert_unusable(&output, "cargo metadata");
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    assert!(!stderr.contains("--checkout"), "{stderr}");
}

#[test]
fn a_relative_config_is_read_from_the_working_directory() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    assert_eq!(stdout(&fixture.run(&["--config", "../config.yaml"])), "");
}

#[test]
fn uncommitted_edits_to_the_tree_are_not_seen() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.write(
        "tools/a.py",
        "spec_from_file_location(\"c\", \"other/c.py\")\n",
    );
    fixture.write("other/c.py", "\n");
    assert_eq!(stdout(&fixture.run_config()), "");
}

#[test]
fn an_unreadable_config_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fs::remove_file(fixture.config()).expect("the config is removed");
    assert_unusable(&fixture.run_config(), "cannot read ");
}

#[test]
fn invalid_yaml_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.set_config("gates: [unclosed\n");
    let shown = fixture.config().display().to_string();
    assert_unusable(
        &fixture.run_config(),
        &format!("config: {shown} is not valid YAML"),
    );
}

#[test]
fn a_config_that_is_not_utf8_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fs::write(fixture.config(), b"\xff\n").expect("the config is written");
    let shown = fixture.config().display().to_string();
    assert_unusable(
        &fixture.run_config(),
        &format!("config: {shown} is not UTF-8"),
    );
}

#[test]
fn a_schema_failure_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.set_config(&format!("{PIPELINE}bogus: 1\n"));
    let shown = fixture.config().display().to_string();
    assert_unusable(&fixture.run_config(), &format!("config: {shown}: "));
}

#[test]
fn argument_refusals_are_unusable() {
    let fixture = Fixture::new(&config(""));
    let usage = "usage: mintswarm-runner tool gate-paths --config FILE";
    assert_unusable(&fixture.run(&[]), &format!("missing --config; {usage}"));
    assert_unusable(
        &fixture.run(&["--config"]),
        &format!("--config needs a value; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--config", "../config.yaml", "--config", "../config.yaml"]),
        &format!("--config given twice; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--config", "../config.yaml", "--all"]),
        &format!("unknown argument \"--all\"; {usage}"),
    );
}

#[test]
fn a_directory_outside_a_repository_is_unusable() {
    let fixture = Fixture::new(&config(""));
    let dir = TempDir::new().expect("a temporary directory");
    let config = fixture.config();
    assert_unusable(
        &run_in(
            dir.path(),
            &["--config", config.to_str().expect("a UTF-8 path")],
        ),
        "not in a repository",
    );
}

#[test]
fn a_repository_without_commits_is_unusable() {
    let fixture = Fixture::new(&config(""));
    let dir = TempDir::new().expect("a temporary directory");
    let status = Command::new("git")
        .args(["-c", "init.defaultBranch=work", "init", "-q"])
        .arg(dir.path())
        .env_remove("GIT_DIR")
        .status()
        .expect("git init runs");
    assert!(status.success(), "git init");
    let config = fixture.config();
    assert_unusable(
        &run_in(
            dir.path(),
            &["--config", config.to_str().expect("a UTF-8 path")],
        ),
        "HEAD is not a commit",
    );
}
