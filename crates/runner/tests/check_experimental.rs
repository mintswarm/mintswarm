//! `mintswarm-runner tool check experimental --worktree DIR --config FILE [--markdown PATH...]` in
//! temporary git repositories whose config lists the folder `lab`: exit 0 when production names no path into
//! it, exit 1 with each dependency's file, line and path, and exit 2 with an empty stdout and
//! one stderr line starting with the tool's own words for input it cannot use.

#![cfg(test)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The config's path in the repository.
const CONFIG: &str = ".mintswarm/config.yaml";

/// The sections every config needs, with the folder `lab` also named by component paths and
/// `shared`, up to `pipeline`'s last key.
const HEAD: &str = "\
components:
  tooling: { paths: [\"lab/**\", \"lab\"] }
shared: [\"lab/shared.txt\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing: { mode: human, footprint: { lines_factor: 1.5 } }
";

/// A config that lists `lab`, its gates those of a project that keeps the rule.
fn listed() -> String {
    format!(
        "{HEAD}  experimental_folders: [lab]\n  gates:\n    run:\n      - name: whitespace\n        \
         command: \"git diff --check\"\n"
    )
}

/// A repository in a temporary directory.
struct Repo {
    dir: TempDir,
}

impl Repo {
    /// The repository with `config` and the experiment `lab/a.sh`, committed.
    fn new(config: &str) -> Repo {
        let repo = Repo {
            dir: TempDir::new().expect("a temporary directory"),
        };
        repo.git(&["init", "-q"]);
        repo.write(CONFIG, config);
        repo.write("lab/a.sh", "bash lab/b.sh\n");
        repo.commit();
        repo
    }

    /// The repository listing `lab`, with each of `files` committed.
    fn with(files: &[(&str, &str)]) -> Repo {
        let repo = Repo::new(&listed());
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.commit();
        repo
    }

    fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().expect("a parent directory"))
            .expect("the directories are created");
        fs::write(path, text).expect("the file is written");
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(self.dir.path())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    fn commit(&self) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", "x"]);
    }

    fn check(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "check", "experimental"])
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .expect("the runner starts")
    }

    /// The exit code and stdout of the gate's own command line; stderr must be empty.
    fn gate(&self) -> (Option<i32>, String) {
        let output = self.check(&["--worktree", ".", "--config", CONFIG]);
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        let stdout = String::from_utf8(output.stdout).expect("UTF-8");
        (output.status.code(), stdout)
    }
}

/// Asserts that the gate passes in `repo`.
fn clean(repo: &Repo) {
    assert_eq!(repo.gate(), (Some(0), String::new()));
}

/// Asserts that the gate fails in `repo` with exactly `lines`.
fn fails(repo: &Repo, lines: &[&str]) {
    let stdout: String = lines.iter().map(|line| format!("{line}\n")).collect();
    assert_eq!(repo.gate(), (Some(1), stdout));
}

#[test]
fn the_folder_may_be_named_where_it_is_no_dependency() {
    clean(&Repo::with(&[
        ("README.md", "Run `bash lab/a.sh`.\n"),
        ("crates/x/src/lib.rs", "const NAME: &str = \"lab\";\n"),
        ("tests/lab/a.sh", "bash tests/lab/b.sh\n"),
        (
            "lab/Cargo.toml",
            "x = { path = \"../crates/x\" }\na = \"lab/a\"\n",
        ),
    ]));
}

#[test]
fn no_listed_folder_gives_no_finding() {
    let config = listed().replace("  experimental_folders: [lab]\n", "");
    let repo = Repo::new(&config);
    repo.write("a.sh", "bash lab/a.sh\n");
    repo.commit();
    clean(&repo);
}

#[test]
fn each_kind_of_file_that_depends_on_the_folder_is_reported() {
    let repo = Repo::with(&[
        (
            ".github/workflows/a.yml",
            "steps:\n  - run: bash lab/a.sh\n",
        ),
        (
            ".github/workflows/b.yml",
            "steps:\n  - run: make\n    working-directory: lab\n",
        ),
        ("Dockerfile", "FROM scratch\nCOPY lab/a.sh /a.sh\n"),
        (
            "crates/x/Cargo.toml",
            "[dependencies]\na = { path = \"../../lab/a\" }\n",
        ),
        (
            "crates/x/src/lib.rs",
            "\nconst A: &str = include_str!(\"crates/x/../../lab/a.sh\");\n",
        ),
        ("run.sh", "cd /\nbash \"$ROOT/lab/a.sh\"\n"),
        ("web/src/a.ts", "import { a } from \"../../lab/a\";\n"),
    ]);
    symlink("../lab/a.sh", repo.path("web/link.md")).expect("a symlink");
    symlink("lab", repo.path("zlink")).expect("a symlink");
    repo.commit();
    fails(
        &repo,
        &[
            ".github/workflows/a.yml:2: lab/a.sh",
            ".github/workflows/b.yml:3: lab",
            "Dockerfile:2: lab/a.sh",
            "crates/x/Cargo.toml:2: ../../lab/a",
            "crates/x/src/lib.rs:2: crates/x/../../lab/a.sh",
            "run.sh:2: /lab/a.sh",
            "web/link.md:1: ../lab/a.sh",
            "web/src/a.ts:1: ../../lab/a",
            "zlink:1: lab",
        ],
    );
}

#[test]
fn a_folder_named_without_a_slash_is_reported() {
    let config = listed().replace("git diff --check", "cd lab && bash a.sh");
    let repo = Repo::new(&config);
    repo.write("Dockerfile", "FROM scratch\nCOPY lab /x\n");
    repo.write("a.py", "import os\nfrom lab.model import run\n");
    repo.write("a.ts", "join(root, \"lab\", \"a.js\");\n");
    repo.write("pnpm-workspace.yaml", "packages:\n  - lab\n");
    repo.commit();
    let line = config.lines().count();
    fails(
        &repo,
        &[
            &format!("{CONFIG}:{line}: lab"),
            "Dockerfile:2: lab",
            "a.py:2: lab.model",
            "a.ts:1: lab",
            "pnpm-workspace.yaml:2: lab",
        ],
    );
}

#[test]
fn an_exclusion_word_in_a_gate_command_hides_nothing() {
    for (command, path) in [
        ("bash lab/a.sh", "lab/a.sh"),
        ("exclude=web bash lab/a.sh", "lab/a.sh"),
        ("echo ignore: x; cd lab", "lab"),
    ] {
        let config = listed().replace("git diff --check", command);
        let line = config.lines().count();
        fails(&Repo::new(&config), &[&format!("{CONFIG}:{line}: {path}")]);
    }
}

#[test]
fn what_keeps_the_folder_out_is_not_reported() {
    clean(&Repo::with(&[
        (".gitignore", "lab/out/\n"),
        (".prettierignore", "lab/\n"),
        ("Cargo.toml", "[workspace]\nexclude = [\"lab\"]\n"),
        ("a.yml", "exclude: |\n  lab/a|\n  web/b\n"),
        ("pyproject.toml", "exclude = '''\n^lab/\n'''\n"),
    ]));
}

#[test]
fn a_command_below_an_exclusion_over_several_lines_is_reported() {
    let config = listed().replace(
        "\"git diff --check\"",
        "|\n          ignore: |\n            web\n          bash lab/a.sh",
    );
    let repo = Repo::new(&config);
    repo.write("a.yml", "exclude: |\n  lab/x\nrun: bash lab/a.sh\n");
    repo.write(
        "b.yml",
        "run: |\n  exclude: |\n    lab/x\n  bash lab/a.sh\n",
    );
    repo.write("c.toml", "exclude = '''\n^lab/\n'''\nrun = \"lab/a.sh\"\n");
    repo.commit();
    let line = config.lines().count();
    fails(
        &repo,
        &[
            &format!("{CONFIG}:{line}: lab/a.sh"),
            "a.yml:3: lab/a.sh",
            "b.yml:4: lab/a.sh",
            "c.toml:4: lab/a.sh",
        ],
    );
}

#[test]
fn markdown_is_searched_only_where_the_command_names_it() {
    let repo = Repo::with(&[
        ("README.md", "Run `bash lab/a.sh`.\n"),
        ("AGENTS.md", "Run `bash lab/a.sh`.\n"),
        ("skills/x/SKILL.md", "# X\n\nRun `cd lab`.\n"),
        ("skills2/SKILL.md", "Run `bash lab/a.sh`.\n"),
    ]);
    let base = ["--worktree", ".", "--config", CONFIG];
    let output = repo.check(&[&base[..], &["--markdown", "skills/"]].concat());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "skills/x/SKILL.md:3: lab\n"
    );
    let both = ["--markdown", "./AGENTS.md", "--markdown", "skills"];
    let output = repo.check(&[&base[..], &both].concat());
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "AGENTS.md:1: lab/a.sh\nskills/x/SKILL.md:3: lab\n"
    );
}

#[test]
fn every_command_of_the_config_is_searched() {
    let repo = Repo::new(&format!(
        "{HEAD}  experimental_folders: [lab]
  gates:
    run:
      - name: whitespace
        command: \"git diff --check\"
      - name: lab
        paths: [\"lab/gate.sh\"]
        command: >-
          make &&
          bash lab/gate.sh
    format:
      - {{ name: f, command: \"bash lab/format.sh\", paths: [\"lab/**\"], gate: lab }}
    toolchain:
    - \"bash lab/version.sh\"
    report:
      formats: [a, b]
      converters:
        a: {{ command: [bash, lab/convert.sh], extension: a }}
        b:
          command:
            - python3
            - lab
          extension: b
"
    ));
    let text = fs::read_to_string(repo.path(CONFIG)).expect("the config");
    let line = |needle: &str| {
        let at = text
            .lines()
            .position(|line| line.trim_end().ends_with(needle));
        at.expect("the line") + 1
    };
    fails(
        &repo,
        &[
            &format!("{CONFIG}:{}: lab/gate.sh", line("bash lab/gate.sh")),
            &format!("{CONFIG}:{}: lab/format.sh", line("gate: lab }")),
            &format!("{CONFIG}:{}: lab/version.sh", line("version.sh\"")),
            &format!("{CONFIG}:{}: lab/convert.sh", line("extension: a }")),
            &format!("{CONFIG}:{}: lab", line("- lab")),
        ],
    );
}

#[test]
fn the_commit_is_searched_and_not_the_working_tree() {
    let repo = Repo::with(&[("a.sh", "bash lab/a.sh\n")]);
    repo.write("a.sh", "true\n");
    repo.write("b.sh", "bash lab/a.sh\n");
    fails(&repo, &["a.sh:1: lab/a.sh"]);
}

#[test]
fn unusable_input_exits_2() {
    let repo = Repo::with(&[("broken.yaml", "pipeline: {}\n"), ("a.sh", "lab/a\n")]);
    let outside = TempDir::new().expect("a temporary directory");
    let outside = outside.path().to_str().expect("UTF-8");
    for args in [
        &[][..],
        &["--worktree", "."],
        &["--config", CONFIG],
        &["--worktree", ".", "--config"],
        &["--worktree", ".", "--worktree", ".", "--config", CONFIG],
        &["--worktree", ".", "--config", CONFIG, "x"],
        &["--worktree", ".", "--config", "missing.yaml"],
        &["--worktree", ".", "--config", "broken.yaml"],
        &["--worktree", outside, "--config", CONFIG],
        &["--worktree", ".", "--config", CONFIG, "--markdown"],
        &["--worktree", ".", "--config", CONFIG, "--markdown", "skils"],
    ] {
        let output = repo.check(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(stderr.starts_with("check experimental: "), "{stderr}");
        assert_eq!(stderr.lines().count(), 1, "{stderr}");
    }
}
