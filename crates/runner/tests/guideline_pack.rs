//! `mintswarm-runner tool guideline-pack`, run as the built binary on pack roots written to
//! temporary directories and git repositories: the exit classes and output lines of `check` and
//! `render`, render's key order, the version rule against a real merge base, the line printed
//! without `--base`, and that the tool runs no process but git.

// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A valid pack with no parameters, settings or gates.
fn plain(id: &str, version: i64) -> String {
    format!("id: \"{id}\"\nversion: {version}\nname: \"{id}\"\ndetect:\n  shebangs: [\"{id}\"]\n")
}

/// A valid pack with an integer, a boolean and a string parameter, and one gate.
const TOOL_PACK: &str = r#"id: "tool"
version: 1
name: "Tool"
detect:
  files: ["**/*.tl"]
parameters:
  - name: "width"
    type: "integer"
    default: 100
    description: "How wide?"
    choices: [80, 100]
  - name: "strict"
    type: "boolean"
    default: true
    description: "Strict?"
  - name: "root"
    type: "string"
    default: "src"
    description: "Where?"
gates:
  - name: "tool-check"
    command: "tool check --strict={{ strict }} --width={{ width }} {{ root }}"
    kind: "lint"
"#;

/// A git repository, or a plain directory, holding a pack root at `packs/`.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    fn plain_dir() -> Fixture {
        Fixture {
            dir: TempDir::new().expect("a temporary directory"),
        }
    }

    fn repo() -> Fixture {
        let fixture = Fixture::plain_dir();
        fixture.git(&["-c", "init.defaultBranch=master", "init", "-q"]);
        fixture
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the parent is created");
        fs::write(path, text).expect("the file is written");
    }

    fn pack(&self, id: &str, yaml: &str) {
        self.write(&format!("packs/{id}/pack.yaml"), yaml);
        self.write(&format!("packs/{id}/conventions.md"), &format!("# {id}\n"));
    }

    /// Runs git in the directory with a fixed identity and date; its trimmed stdout.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(self.path())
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
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", message]);
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with_path(args, None)
    }

    fn run_with_path(&self, args: &[&str], path: Option<&Path>) -> Output {
        let mut command = Command::new(BIN);
        command
            .args(["tool", "guideline-pack", "--worktree", "."])
            .args(args)
            .current_dir(self.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        if let Some(path) = path {
            command.env("PATH", path);
        }
        command.output().expect("the tool runs")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Asserts an exit 2: nothing on stdout and one `guideline-pack: ` line on stderr.
fn assert_unusable(output: &Output, what: &str) {
    assert_eq!(output.status.code(), Some(2), "{what}: {}", stderr(output));
    assert_eq!(stdout(output), "", "{what}");
    let err = stderr(output);
    assert_eq!(err.lines().count(), 1, "{what}: {err}");
    assert!(err.starts_with("guideline-pack: "), "{what}: {err}");
}

#[test]
fn check_exits_0_on_complying_packs() {
    let fixture = Fixture::plain_dir();
    fixture.pack("one", &plain("one", 1));
    fixture.pack("tool", TOOL_PACK);
    let output = fixture.run(&["check", "--root", "packs"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "check: version-bump not evaluated (no --base)\ncheck: 2 packs, 0 violations\n"
    );
    assert_eq!(stderr(&output), "");
}

#[test]
fn check_on_the_default_root() {
    let fixture = Fixture::plain_dir();
    fixture.write("defaults/packs/one/pack.yaml", &plain("one", 1));
    fixture.write("defaults/packs/one/conventions.md", "# one\n");
    let output = fixture.run(&["check"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).ends_with("check: 1 packs, 0 violations\n"));
}

#[test]
fn check_exits_1_with_one_line_per_violation() {
    let fixture = Fixture::plain_dir();
    fixture.pack("one", &plain("one", 1));
    fixture.write("packs/one/conventions.md", "no title\n");
    fixture.write("packs/one/notes.txt", "x\n");
    let output = fixture.run(&["check", "--root", "packs"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "one: layout-files: notes.txt: not part of a pack\n\
         one: conventions-title: conventions.md: the first line is not a `# ` title\n\
         check: version-bump not evaluated (no --base)\n\
         check: 1 packs, 2 violations\n"
    );
}

#[test]
fn a_root_without_packs_complies() {
    let fixture = Fixture::plain_dir();
    fixture.write("packs/README.md", "x\n");
    let output = fixture.run(&["check", "--root", "packs"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(stdout(&output).ends_with("check: 0 packs, 0 violations\n"));
}

#[test]
fn a_symlink_to_a_directory_in_the_root_is_reported() {
    let fixture = Fixture::plain_dir();
    fixture.pack("one", &plain("one", 1));
    std::os::unix::fs::symlink("one", fixture.path().join("packs/link")).unwrap();
    let output = fixture.run(&["check", "--root", "packs"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout(&output)
            .starts_with("link: layout-files: link: a symlink to a directory in the pack root\n"),
        "{}",
        stdout(&output)
    );
}

#[test]
fn check_refuses_unusable_input() {
    let fixture = Fixture::plain_dir();
    fixture.pack("one", &plain("one", 1));
    for (args, what) in [
        (vec![], "no subcommand"),
        (vec!["verify"], "an unknown subcommand"),
        (vec!["check", "--rot", "packs"], "an unknown argument"),
        (
            vec!["check", "--root", "packs", "--root", "packs"],
            "a repeated --root",
        ),
        (vec!["check", "--root"], "--root without a value"),
        (vec!["check", "--root", ""], "an empty --root"),
        (vec!["check", "--root", "--base"], "a flag as the value"),
        (vec!["check", "--root", "missing"], "a missing root"),
        (
            vec!["check", "--root", "packs", "--base", "master"],
            "--base outside a work tree",
        ),
    ] {
        assert_unusable(&fixture.run(&args), what);
    }
}

#[test]
fn check_refuses_an_unresolvable_ref_and_no_merge_base() {
    let fixture = Fixture::repo();
    fixture.pack("one", &plain("one", 1));
    fixture.commit("base");
    assert_unusable(
        &fixture.run(&["check", "--root", "packs", "--base", "nowhere"]),
        "an unknown REF",
    );
    fixture.git(&["checkout", "-q", "--orphan", "other"]);
    fixture.commit("unrelated");
    assert_unusable(
        &fixture.run(&["check", "--root", "packs", "--base", "master"]),
        "no merge base",
    );
}

#[test]
fn render_prints_one_object_with_its_keys_in_order() {
    let fixture = Fixture::plain_dir();
    fixture.pack("tool", TOOL_PACK);
    let output = fixture.run(&[
        "render",
        "tool",
        "--root",
        "packs",
        "width=80",
        "strict=false",
        "root=lib",
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stderr(&output), "");
    let text = stdout(&output);
    let value: serde_json::Value = serde_json::from_str(&text).expect("one JSON object");
    let keys: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("  \""))
        .filter_map(|line| line.trim_start().strip_prefix('"')?.split('"').next())
        .collect();
    assert_eq!(
        keys,
        [
            "pack",
            "version",
            "values",
            "conventions",
            "settings",
            "gates"
        ]
    );
    assert_eq!(value["values"]["width"], 80);
    assert_eq!(value["values"]["strict"], false);
    assert_eq!(
        value["gates"][0]["command"],
        "tool check --strict=false --width=80 lib"
    );
}

#[test]
fn render_exits_1_with_the_violations_on_stderr() {
    let fixture = Fixture::plain_dir();
    fixture.pack("tool", TOOL_PACK);
    let output = fixture.run(&["render", "tool", "--root", "packs", "width=120"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert_eq!(
        stderr(&output),
        "tool: param-choices: width=120 is not one of [80, 100]\n"
    );
    fixture.write("packs/tool/conventions.md", "untitled\n");
    let output = fixture.run(&["render", "tool", "--root", "packs"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "");
    assert!(stderr(&output).contains("tool: conventions-title: "));
}

#[test]
fn render_refuses_unusable_input() {
    let fixture = Fixture::plain_dir();
    fixture.pack("tool", TOOL_PACK);
    for (args, what) in [
        (vec!["render"], "no PACK"),
        (vec!["render", "--root", "packs"], "no PACK after --root"),
        (
            vec!["render", "width=80", "--root", "packs"],
            "a value before PACK",
        ),
        (
            vec!["render", "gamma", "--root", "packs"],
            "an unknown PACK",
        ),
        (
            vec!["render", "../tool", "--root", "packs"],
            "a PACK with a slash",
        ),
        (
            vec!["render", "tool", "--root", "packs", "width"],
            "an argument without =",
        ),
        (
            vec!["render", "tool", "--root", "packs", "width=80", "width=100"],
            "a repeated name",
        ),
        (
            vec!["render", "tool", "--root", "packs", "colour=red"],
            "an undeclared name",
        ),
        (
            vec!["render", "tool", "--root", "packs", "width=1.5"],
            "1.5",
        ),
        (
            vec!["render", "tool", "--root", "packs", "width=010"],
            "010",
        ),
        (
            vec!["render", "tool", "--root", "packs", "strict=yes"],
            "yes",
        ),
        (
            vec!["render", "tool", "--root", "missing"],
            "a missing root",
        ),
    ] {
        assert_unusable(&fixture.run(&args), what);
    }
}

#[test]
fn version_bump_follows_the_merge_base() {
    let fixture = Fixture::repo();
    fixture.write(".gitignore", "*.log\n");
    for id in [
        "bumped",
        "kept",
        "edited",
        "untracked",
        "ignored",
        "unchanged",
    ] {
        fixture.pack(id, &plain(id, 1));
    }
    fixture.commit("base");
    fixture.git(&["checkout", "-q", "-b", "work"]);
    // committed changes: one bumped by one, one left at its version
    fixture.pack("bumped", &plain("bumped", 2));
    fixture.write("packs/kept/conventions.md", "# kept, changed\n");
    // new packs: one at 1, one at 2
    fixture.pack("fresh", &plain("fresh", 1));
    fixture.pack("late", &plain("late", 2));
    fixture.commit("work");
    // a worktree edit, an untracked file and an ignored file
    fixture.write("packs/edited/conventions.md", "# edited, not committed\n");
    fixture.write("packs/untracked/notes.txt", "x\n");
    fixture.write("packs/ignored/debug.log", "x\n");
    let output = fixture.run(&["check", "--root", "packs", "--base", "master"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    let bumps: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(": version-bump: "))
        .collect();
    assert_eq!(
        bumps,
        [
            "edited: version-bump: pack.yaml: version 1; the pack changed since 1, so it is 2",
            "kept: version-bump: pack.yaml: version 1; the pack changed since 1, so it is 2",
            "late: version-bump: pack.yaml: a new pack starts at version 1, not 2",
            "untracked: version-bump: pack.yaml: version 1; the pack changed since 1, so it is 2",
        ],
        "{text}"
    );
    assert!(!text.contains("version-bump not evaluated"), "{text}");
    assert!(text.ends_with("check: 8 packs, 6 violations\n"), "{text}");
}

#[test]
fn version_bump_with_the_root_at_the_top_of_the_work_tree() {
    let fixture = Fixture::repo();
    fixture.write("one/pack.yaml", &plain("one", 1));
    fixture.write("one/conventions.md", "# one\n");
    fixture.write("two/pack.yaml", &plain("two", 1));
    fixture.write("two/conventions.md", "# two\n");
    fixture.commit("base");
    fixture.git(&["checkout", "-q", "-b", "work"]);
    fixture.write("one/conventions.md", "# one, changed\n");
    let output = fixture.run(&["check", "--root", ".", "--base", "master"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let text = stdout(&output);
    let bumps: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(": version-bump: "))
        .collect();
    assert_eq!(
        bumps,
        ["one: version-bump: pack.yaml: version 1; the pack changed since 1, so it is 2"],
        "{text}"
    );
}

#[test]
fn version_bump_from_inside_the_pack_root() {
    let fixture = Fixture::repo();
    fixture.pack("one", &plain("one", 1));
    fixture.commit("base");
    fixture.git(&["checkout", "-q", "-b", "work"]);
    fixture.write("packs/one/conventions.md", "# one, changed\n");
    let output = Command::new(BIN)
        .args([
            "tool",
            "guideline-pack",
            "--worktree",
            ".",
            "check",
            "--root",
            ".",
            "--base",
            "master",
        ])
        .current_dir(fixture.path().join("packs"))
        .env_remove("GIT_DIR")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).contains("one: version-bump: "));
}

#[test]
fn without_base_the_version_rule_is_not_evaluated() {
    let fixture = Fixture::repo();
    fixture.pack("one", &plain("one", 5));
    fixture.commit("base");
    let output = fixture.run(&["check", "--root", "packs"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output).lines().next(),
        Some("check: version-bump not evaluated (no --base)")
    );
}

/// A directory of logging shims: `git` logs and runs the real git; the others log and fail.
fn shims(dir: &Path, log: &Path) -> PathBuf {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is on PATH");
    let write = |name: &str, body: &str| {
        let path = bin.join(name);
        fs::write(
            &path,
            format!("#!/bin/sh\necho {name} >> '{}'\n{body}\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    write("git", &format!("exec '{}' \"$@\"", git.display()));
    for name in ["yq", "python3", "python", "bash", "sh"] {
        write(name, "exit 1");
    }
    bin
}

#[test]
fn runs_no_process_but_git() {
    let fixture = Fixture::repo();
    fixture.pack("one", &plain("one", 1));
    fixture.pack("tool", TOOL_PACK);
    fixture.commit("base");
    fixture.git(&["checkout", "-q", "-b", "work"]);
    fixture.pack("one", &plain("one", 2));
    let state = TempDir::new().unwrap();
    let log = state.path().join("calls.log");
    let bin = shims(state.path(), &log);
    let output = fixture.run_with_path(
        &["check", "--root", "packs", "--base", "master"],
        Some(&bin),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}{}",
        stdout(&output),
        stderr(&output)
    );
    let output = fixture.run_with_path(&["render", "tool", "--root", "packs"], Some(&bin));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let calls = fs::read_to_string(&log).unwrap_or_default();
    assert!(calls.lines().any(|call| call == "git"), "{calls}");
    assert!(calls.lines().all(|call| call == "git"), "{calls}");
}
