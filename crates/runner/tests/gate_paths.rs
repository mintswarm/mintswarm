//! `mintswarm-runner tool gate-paths` in temporary git repositories: findings from the commit at
//! `HEAD` with exit 0 whatever they are, uncommitted edits unseen, and unusable input checked by
//! exit code, an empty stdout and one `gate-paths: ` line on stderr starting with the tool's own
//! words, never by foreign wording.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}\n\
                        pipeline:\n  \
                          plan:\n    approval:\n      mode: always\n      \
                            limits: { files: 10, lines: 500, new_files: 3 }\n  \
                          landing:\n    mode: always\n    footprint: { lines_factor: 1.5 }\n";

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

/// A repository with the config and two scripts, one Python and one shell load site each,
/// committed.
struct Fixture {
    repo: TempDir,
}

impl Fixture {
    fn new(config: &str) -> Fixture {
        let repo = TempDir::new().expect("a temporary repository");
        let status = Command::new("git")
            .args(["-c", "init.defaultBranch=work", "init", "-q"])
            .arg(repo.path())
            .env_remove("GIT_DIR")
            .status()
            .expect("git init runs");
        assert!(status.success(), "git init");
        let fixture = Fixture { repo };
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

    fn dir(&self) -> &Path {
        self.repo.path()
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
        run_in(self.dir(), args)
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

/// The stdout of a run that exited 0.
fn stdout(output: &Output) -> String {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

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
fn uncovered_loads_are_printed_with_exit_0() {
    let fixture = Fixture::new(&config(""));
    assert_eq!(
        stdout(&fixture.run(&[])),
        "py: lib/b.py is not covered by its paths, loaded at tools/a.py:2\n\
         sh: lib/common.sh is not covered by its paths, loaded at tools/a.sh:2\n"
    );
}

#[test]
fn covered_loads_print_nothing_with_exit_0() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    assert_eq!(stdout(&fixture.run(&[])), "");
}

#[test]
fn uncommitted_edits_are_not_seen() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.write(".mintswarm/config.yaml", &config(""));
    fixture.write(
        "tools/a.py",
        "spec_from_file_location(\"c\", \"lib/c.py\")\n",
    );
    fixture.write("lib/c.py", "\n");
    assert_eq!(stdout(&fixture.run(&[])), "");
}

#[test]
fn a_missing_config_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.git(&["rm", "-q", ".mintswarm/config.yaml"]);
    fixture.git(&["commit", "-q", "-m", "no config"]);
    assert_unusable(&fixture.run(&[]), "no .mintswarm/config.yaml at HEAD");
}

#[test]
fn invalid_yaml_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.write(".mintswarm/config.yaml", "gates: [unclosed\n");
    fixture.commit_all();
    assert_unusable(
        &fixture.run(&[]),
        "config: .mintswarm/config.yaml at the tree is not valid YAML",
    );
}

#[test]
fn a_schema_failure_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.write(".mintswarm/config.yaml", &format!("{PIPELINE}bogus: 1\n"));
    fixture.commit_all();
    assert_unusable(&fixture.run(&[]), "config: ");
}

#[test]
fn an_operand_is_refused() {
    let fixture = Fixture::new(&config(""));
    assert_unusable(
        &fixture.run(&["--all"]),
        "takes no arguments; usage: mintswarm-runner tool gate-paths",
    );
}

#[test]
fn a_directory_outside_a_repository_is_unusable() {
    let dir = TempDir::new().expect("a temporary directory");
    assert_unusable(&run_in(dir.path(), &[]), "not in a repository");
}

#[test]
fn a_repository_without_commits_is_unusable() {
    let dir = TempDir::new().expect("a temporary directory");
    let status = Command::new("git")
        .args(["-c", "init.defaultBranch=work", "init", "-q"])
        .arg(dir.path())
        .env_remove("GIT_DIR")
        .status()
        .expect("git init runs");
    assert!(status.success(), "git init");
    assert_unusable(&run_in(dir.path(), &[]), "HEAD is not a commit");
}
