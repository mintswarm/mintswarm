//! `mintswarm-runner tool gate-launch` in temporary git repositories. The merge base's helper
//! files are stubs each test writes into the merge-base commit; no live project file is read.
//! A recording stub writes its arguments and the `GIT_DIR` and `GIT_INDEX_FILE` it sees to the
//! file `GATE_LAUNCH_RECORD` names. Failures are checked by exit code, an empty stdout and one
//! `gate-launch: ` line on stderr, never by foreign wording.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The reason of every gate in the fallback.
const FALLBACK: &str = "full run: the merge base has no compatible gate selection";

/// Where the helper files are in a tree.
const HELPERS: &str = ".mintswarm/dogfood";

/// The setup file the tools read the project record from.
const SETUP: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file with one repository on `work` and both locations at `.mintswarm`.
const SETUP_TEXT: &str = "project: widgets
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: work }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: work, path: .mintswarm }
  settings: { repo: acme/widgets, ref: work, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// What the recording stub prints on a run.
const STUB_DOCUMENT: &str = "{\"stub\":\"selection\"}\n";

/// A config with the gates `whitespace` (no paths), `rust-test` (`{packages}`) and `rust-doc`
/// (`{lib_packages}`), both `crates: workspace`, and `alpha` (`a/**`).
const CONFIG: &str = "components: {}
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
  gates:
    run:
      - name: whitespace
        command: \"check whitespace\"
      - name: rust-test
        command: \"cargo test {packages}\"
        crates: workspace
      - name: rust-doc
        command: \"cargo doc {lib_packages} --no-deps\"
        crates: workspace
      - name: alpha
        command: \"check alpha\"
        paths: [\"a/**\"]
";

/// A `gate-select.sh` stub: `--protocol` alone prints `protocols`; any other call records its
/// arguments and environment, prints [`STUB_DOCUMENT`] when `prints`, and exits `exit`.
fn stub(protocols: &str, prints: bool, exit: u8) -> String {
    let print = if prints {
        format!("printf '%s' '{STUB_DOCUMENT}'")
    } else {
        ":".to_owned()
    };
    format!(
        "#!/usr/bin/env bash
if [ \"$#\" -eq 1 ] && [ \"$1\" = \"--protocol\" ]; then
    printf '%s\\n' '{protocols}'
    exit 0
fi
{{
    for arg in \"$@\"; do printf 'arg %s\\n' \"$arg\"; done
    printf 'GIT_DIR=%s\\n' \"${{GIT_DIR-unset}}\"
    printf 'GIT_INDEX_FILE=%s\\n' \"${{GIT_INDEX_FILE-unset}}\"
}} > \"$GATE_LAUNCH_RECORD\"
{print}
exit {exit}
"
    )
}

/// A repository whose first commit, the merge base, holds the config, `a/x` and `helpers`, each
/// a file name under [`HELPERS`] and its text; a base line after it and a head line `pr` from it
/// with one commit that changes `a/x`. When `helpers` hold no [`SETUP`], the merge base holds
/// [`SETUP_TEXT`] there, which the fallback reads the project record from.
struct Fixture {
    repo: TempDir,
    /// A directory for the record and other files outside the repository.
    scratch: TempDir,
    /// The first commit, the merge base.
    root: String,
    /// The base commit.
    base: String,
    /// The head commit.
    head: String,
}

impl Fixture {
    fn new(helpers: &[(&str, &str)]) -> Fixture {
        Fixture::build(helpers, None, true)
    }

    /// As [`Fixture::new`], the head commit also writing `config` to the config when given.
    fn with_head_config(helpers: &[(&str, &str)], config: Option<&str>) -> Fixture {
        Fixture::build(helpers, config, true)
    }

    /// As [`Fixture::new`], with no [`SETUP`] at the merge base unless `helpers` hold one.
    fn without_setup(helpers: &[(&str, &str)]) -> Fixture {
        Fixture::build(helpers, None, false)
    }

    /// The fixture of `helpers`, the head's `config` when given, and [`SETUP_TEXT`] at the merge
    /// base when `setup` and `helpers` hold no [`SETUP`].
    fn build(helpers: &[(&str, &str)], config: Option<&str>, setup: bool) -> Fixture {
        let repo = TempDir::new().expect("a temporary repository");
        let status = Command::new("git")
            .args(["-c", "init.defaultBranch=work", "init", "-q"])
            .arg(repo.path())
            .env_remove("GIT_DIR")
            .status()
            .expect("git init runs");
        assert!(status.success(), "git init");
        let mut fixture = Fixture {
            repo,
            scratch: TempDir::new().expect("a scratch directory"),
            root: String::new(),
            base: String::new(),
            head: String::new(),
        };
        fixture.write(".mintswarm/config.yaml", CONFIG);
        fixture.write("a/x", "a\n");
        for (name, text) in helpers {
            fixture.write(&format!("{HELPERS}/{name}"), text);
        }
        if setup
            && !helpers
                .iter()
                .any(|(name, _)| format!("{HELPERS}/{name}") == SETUP)
        {
            fixture.write(SETUP, SETUP_TEXT);
        }
        fixture.git(&["add", "."]);
        fixture.root = fixture.commit("root");
        fixture.write("base-only", "base\n");
        fixture.git(&["add", "base-only"]);
        fixture.base = fixture.commit("base moves on");
        fixture.git(&["checkout", "-q", "-b", "pr", &fixture.root]);
        fixture.write("a/x", "changed\n");
        if let Some(config) = config {
            fixture.write(".mintswarm/config.yaml", config);
        }
        fixture.git(&["add", "."]);
        fixture.head = fixture.commit("change a");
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

    /// Runs git in the repository with a fixed identity and date; its trimmed stdout.
    fn git(&self, args: &[&str]) -> String {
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
        String::from_utf8(output.stdout)
            .expect("git prints UTF-8")
            .trim()
            .to_owned()
    }

    /// Commits what is staged; the new commit's id.
    fn commit(&self, message: &str) -> String {
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Where the recording stub writes.
    fn record_path(&self) -> PathBuf {
        self.scratch.path().join("record")
    }

    /// What the recording stub wrote, one entry per line; empty when it wrote nothing.
    fn record(&self) -> Vec<String> {
        fs::read_to_string(self.record_path())
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    /// The directory the merge base's helper files are copied to.
    fn launch_dir(&self) -> PathBuf {
        self.dir()
            .join("build/runner-at-base/launch")
            .join(&self.root)
    }

    /// The tool run in the repository with `args` after `--base <base>`.
    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, &[])
    }

    /// [`Fixture::run`] with `env` set on the spawned binary.
    fn run_with(&self, args: &[&str], env: &[(&str, &Path)]) -> Output {
        let _ = fs::remove_file(self.record_path());
        let mut command = Command::new(BIN);
        command
            .args([
                "tool",
                "gate-launch",
                "--worktree",
                ".",
                "--base",
                &self.base,
            ])
            .args(args)
            .current_dir(self.dir())
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .env("GATE_LAUNCH_RECORD", self.record_path());
        for (name, value) in env {
            command.env(name, value);
        }
        command.output().expect("mintswarm-runner runs")
    }
}

/// The document a successful run printed.
fn document(output: &Output) -> Value {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

/// Every gate runs with `reason`, as one unit with no crate, no key and not cached, and the
/// placeholder commands run over the whole workspace.
fn assert_every_gate(document: &Value, reason: &str) {
    let gates = document["gates"].as_array().expect("gates is an array");
    let names: Vec<&str> = gates
        .iter()
        .map(|gate| gate["name"].as_str().expect("a name"))
        .collect();
    assert_eq!(names, ["whitespace", "rust-test", "rust-doc", "alpha"]);
    for gate in gates {
        assert_eq!(gate["run"], true, "{gate}");
        assert_eq!(gate["reason"], reason, "{gate}");
        assert_eq!(
            gate["units"],
            serde_json::json!([{"crate": null, "reason": reason, "key": null, "cached": false}]),
            "{gate}"
        );
    }
    assert_eq!(gates[1]["command"], "cargo test --workspace");
    assert_eq!(gates[2]["command"], "cargo doc --workspace --no-deps");
}

/// The recording stub's arguments.
fn args(record: &[String]) -> Vec<&str> {
    record
        .iter()
        .filter_map(|line| line.strip_prefix("arg "))
        .collect()
}

#[test]
fn no_helper_at_the_merge_base_prints_the_fallback() {
    let fixture = Fixture::new(&[]);
    let document = document(&fixture.run(&["--head", "HEAD"]));
    assert_every_gate(&document, FALLBACK);
    assert_eq!(
        document["selection"],
        serde_json::json!({
            "protocol": 2,
            "base": fixture.base,
            "merge_base": fixture.root,
            "head": fixture.head,
            "tree": fixture.head,
            "mode": "fallback",
            "changed": 1,
            "cache": "off: no compatible gate selection at the merge base",
        })
    );
    assert!(!fixture.launch_dir().join("gate-select.sh").exists());
}

#[test]
fn the_fallback_reads_the_setup_file_at_the_merge_base_not_the_work_tree() {
    let fixture = Fixture::new(&[]);
    let refused = SETUP_TEXT.replace("work_branch: work }", "work_branch: work, no_such_key: 1 }");
    assert_ne!(refused, SETUP_TEXT);
    fixture.write(SETUP, &refused);
    let document = document(&fixture.run(&["--head", "HEAD"]));
    assert_every_gate(&document, FALLBACK);
}

#[test]
fn no_protocol_in_common_prints_the_fallback() {
    for listed in ["3", "", "one two"] {
        let fixture = Fixture::new(&[("gate-select.sh", &stub(listed, true, 0))]);
        let document = document(&fixture.run(&[]));
        assert_every_gate(&document, FALLBACK);
        assert_eq!(document["selection"]["mode"], "fallback");
        assert!(fixture.record().is_empty(), "the helper is not run");
    }
}

#[test]
fn a_failing_protocol_probe_prints_the_fallback() {
    let fixture = Fixture::new(&[("gate-select.sh", "exit 1\n")]);
    assert_every_gate(&document(&fixture.run(&[])), FALLBACK);
}

#[test]
fn an_unloadable_tree_config_is_unusable() {
    let fixture = Fixture::with_head_config(&[], Some("pipeline: [\n"));
    let output = fixture.run(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
    assert!(stderr.starts_with("gate-launch: "), "{stderr}");
}

#[test]
fn all_with_no_helper_selects_every_gate() {
    let fixture = Fixture::new(&[]);
    let document = document(&fixture.run(&["--all"]));
    assert_every_gate(&document, "full run requested");
    assert_eq!(document["selection"]["mode"], "all");
}

#[test]
fn the_helper_files_are_copied_once() {
    let helpers = [
        ("gate-select.sh", stub("1 2", true, 0)),
        ("runner-at-base.sh", "# runner-at-base\n".to_owned()),
        ("project-setup.py", "# project-setup\n".to_owned()),
        ("project-setup.yaml", "work_branch: work\n".to_owned()),
    ];
    let borrowed: Vec<(&str, &str)> = helpers
        .iter()
        .map(|(name, text)| (*name, text.as_str()))
        .collect();
    let fixture = Fixture::new(&borrowed);
    document(&fixture.run(&[]));
    let dir = fixture.launch_dir();
    let mut entries: Vec<String> = fs::read_dir(&dir)
        .expect("the launch directory exists")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .into_string()
                .expect("UTF-8")
        })
        .collect();
    entries.sort_unstable();
    assert_eq!(
        entries,
        [
            "gate-select.sh",
            "project-setup.py",
            "project-setup.yaml",
            "runner-at-base.sh"
        ],
        "the four files and no temporary file"
    );
    for (name, text) in &helpers {
        assert_eq!(&fs::read_to_string(dir.join(name)).expect("a copy"), text);
    }

    let before: Vec<(u64, i64, i64)> = helpers
        .iter()
        .map(|(name, _)| {
            let meta = fs::metadata(dir.join(name)).expect("metadata");
            (meta.ino(), meta.mtime(), meta.mtime_nsec())
        })
        .collect();
    document(&fixture.run(&[]));
    let after: Vec<(u64, i64, i64)> = helpers
        .iter()
        .map(|(name, _)| {
            let meta = fs::metadata(dir.join(name)).expect("metadata");
            (meta.ino(), meta.mtime(), meta.mtime_nsec())
        })
        .collect();
    assert_eq!(before, after, "matching copies are left untouched");

    fs::write(dir.join("project-setup.py"), "# tampered\n").expect("the copy is changed");
    document(&fixture.run(&[]));
    assert_eq!(
        fs::read_to_string(dir.join("project-setup.py")).expect("a copy"),
        "# project-setup\n"
    );
}

#[test]
fn a_file_the_merge_base_lacks_is_not_written() {
    let fixture = Fixture::without_setup(&[("gate-select.sh", &stub("1 2", true, 0))]);
    document(&fixture.run(&[]));
    let dir = fixture.launch_dir();
    assert!(dir.join("gate-select.sh").is_file());
    for name in [
        "runner-at-base.sh",
        "project-setup.py",
        "project-setup.yaml",
    ] {
        assert!(!dir.join(name).exists(), "{name}");
    }
}

#[test]
fn protocol_2_passes_the_cache_flags_through() {
    let fixture = Fixture::new(&[("gate-select.sh", &stub("1 2", true, 0))]);
    let cache = fixture.scratch.path().join("cache");
    let cache = cache.to_str().expect("UTF-8");

    let output = fixture.run(&["--cache", cache, "--all"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, STUB_DOCUMENT.as_bytes());
    let record = fixture.record();
    assert_eq!(
        args(&record),
        [
            "--protocol",
            "2",
            "--base",
            &fixture.base,
            "--head",
            &fixture.head,
            "--all",
            "--cache",
            cache
        ]
    );
    assert!(record.contains(&"GIT_DIR=unset".to_owned()), "{record:?}");
    assert!(
        record.contains(&"GIT_INDEX_FILE=unset".to_owned()),
        "{record:?}"
    );

    fixture.run(&["--no-cache", "--tree", &fixture.base]);
    assert_eq!(
        args(&fixture.record()),
        [
            "--protocol",
            "2",
            "--base",
            &fixture.base,
            "--head",
            &fixture.head,
            "--tree",
            &fixture.base,
            "--no-cache"
        ]
    );
}

#[test]
fn protocol_1_passes_no_cache_flag() {
    let fixture = Fixture::new(&[("gate-select.sh", &stub("1", true, 0))]);
    let output = fixture.run(&["--cache", "/nonexistent/cache"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        args(&fixture.record()),
        [
            "--protocol",
            "1",
            "--base",
            &fixture.base,
            "--head",
            &fixture.head
        ]
    );
    fixture.run(&["--no-cache"]);
    assert!(!args(&fixture.record()).contains(&"--no-cache"));
}

#[test]
fn a_helper_exit_passes_through_without_a_fallback() {
    let fixture = Fixture::new(&[("gate-select.sh", &stub("1 2", false, 2))]);
    let output = fixture.run(&[]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "no fallback document");
    assert!(!fixture.record().is_empty(), "the helper ran");

    let fixture = Fixture::new(&[("gate-select.sh", &stub("1 2", true, 1))]);
    let output = fixture.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, STUB_DOCUMENT.as_bytes());
}

#[test]
fn an_appended_checkout_is_ignored() {
    for helpers in [vec![], vec![("gate-select.sh", stub("1 2", true, 0))]] {
        let borrowed: Vec<(&str, &str)> = helpers
            .iter()
            .map(|(name, text)| (*name, text.as_str()))
            .collect();
        let fixture = Fixture::new(&borrowed);
        let without = fixture.run(&["--head", "HEAD"]);
        let record = fixture.record();
        let with = fixture.run(&["--head", "HEAD", "--checkout", "/nonexistent/src"]);
        assert_eq!(with.status.code(), Some(0));
        assert_eq!(with.stdout, without.stdout);
        assert_eq!(fixture.record(), record);
        assert!(!args(&record).contains(&"--checkout"));

        let twice = fixture.run(&["--checkout", "/a", "--checkout", "/b"]);
        assert_eq!(twice.status.code(), Some(2));
        assert!(twice.stdout.is_empty());
    }
}

#[test]
fn git_dir_and_index_in_the_environment_change_nothing() {
    let other = TempDir::new().expect("another repository");
    let status = Command::new("git")
        .args(["init", "-q"])
        .arg(other.path())
        .env_remove("GIT_DIR")
        .status()
        .expect("git init runs");
    assert!(status.success());
    let other_git = other.path().join(".git");
    let missing_index = other.path().join("missing-index");

    for helpers in [vec![], vec![("gate-select.sh", stub("1 2", true, 0))]] {
        let borrowed: Vec<(&str, &str)> = helpers
            .iter()
            .map(|(name, text)| (*name, text.as_str()))
            .collect();
        let fixture = Fixture::new(&borrowed);
        let clean = fixture.run(&[]);
        assert_eq!(clean.status.code(), Some(0));
        let record = fixture.record();
        let set = fixture.run_with(
            &[],
            &[
                ("GIT_DIR", other_git.as_path()),
                ("GIT_INDEX_FILE", missing_index.as_path()),
            ],
        );
        assert_eq!(set.status.code(), Some(0));
        assert_eq!(set.stdout, clean.stdout);
        assert_eq!(fixture.record(), record, "the helper sees neither variable");
    }
}
