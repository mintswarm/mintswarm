//! `mintswarm-runner tool gate-select` in temporary git repositories: the changed paths come from
//! the commits between the merge base and head, the config from the tree, the head by default.
//! Commits are addressed by id only. Failures are checked by exit code, an empty stdout and one
//! `gate-select: ` line on stderr starting with the tool's own words, never by foreign wording.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A commit id that names no commit.
const MISSING: &str = "0123456789abcdef0123456789abcdef01234567";

/// A config with the gates `whitespace` (no paths), `alpha` (`a/**`) and `beta` (`b/**`), then
/// `extra` appended to `pipeline.gates.run`, at its entries' indentation.
fn config(extra: &str) -> String {
    format!(
        "components: {{}}\n\
         pipeline:\n  \
           plan:\n    approval:\n      mode: always\n      \
             limits: {{ files: 10, lines: 500, new_files: 3 }}\n  \
           landing:\n    mode: always\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             run:\n      \
               - name: whitespace\n        command: \"check whitespace\"\n      \
               - name: alpha\n        command: \"check alpha\"\n        timeout: 60\n        \
                 paths: [\"a/**\"]\n      \
               - name: beta\n        command: \"check beta\"\n        paths: [\"b/**\"]\n\
         {extra}"
    )
}

/// A repository whose first commit holds the config, `a/x` and `b/y`.
struct Fixture {
    repo: TempDir,
    /// The first commit.
    root: String,
}

impl Fixture {
    fn new() -> Fixture {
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
            root: String::new(),
        };
        fixture.write(".mintswarm/config.yaml", &config(""));
        fixture.write("a/x", "a\n");
        fixture.write("b/y", "b\n");
        fixture.git(&["add", "."]);
        fixture.root = fixture.commit("root");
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

    /// Detaches at `id`.
    fn detach(&self, id: &str) {
        self.git(&["checkout", "-q", "--detach", id]);
    }

    /// A commit on a side line from the root, holding the config `text`; its id. It leaves the
    /// worktree detached at the new commit.
    fn side_config(&self, text: &str) -> String {
        self.detach(&self.root);
        self.write(".mintswarm/config.yaml", text);
        self.git(&["add", ".mintswarm/config.yaml"]);
        self.commit("side config")
    }

    /// A base commit after the root, and the line `pr` started at the root, checked out: the
    /// base's id. Head commits then go on `pr`, so the root is the merge base.
    fn lines(&self) -> String {
        self.detach(&self.root);
        self.write("base-only", "base\n");
        self.git(&["add", "base-only"]);
        let base = self.commit("base moves on");
        self.git(&["checkout", "-q", "-b", "pr", &self.root]);
        base
    }

    /// The tool run in the repository with `args`.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "gate-select"])
            .args(args)
            .current_dir(self.dir())
            .env_remove("GIT_DIR")
            .output()
            .expect("mintswarm-runner runs")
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

/// Each gate's name, whether it runs and its reason.
fn decisions(document: &Value) -> Vec<(String, bool, String)> {
    document["gates"]
        .as_array()
        .expect("gates is an array")
        .iter()
        .map(|gate| {
            (
                gate["name"].as_str().expect("a name").to_owned(),
                gate["run"].as_bool().expect("a run flag"),
                gate["reason"].as_str().expect("a reason").to_owned(),
            )
        })
        .collect()
}

fn decision(name: &str, run: bool, reason: &str) -> (String, bool, String) {
    (name.to_owned(), run, reason.to_owned())
}

/// Exit 2, nothing on stdout and one `gate-select: ` line on stderr, followed by `ours`, the
/// start of the tool's own message.
fn assert_unusable(output: &Output, ours: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
    let stderr = String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8");
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
    assert!(
        stderr.starts_with(&format!("gate-select: {ours}")),
        "{stderr}"
    );
}

#[test]
fn diff_run_prints_gates_and_selection() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    fixture.write("a/x", "changed\n");
    fixture.write("c/new", "new\n");
    fixture.git(&["add", "a/x", "c/new"]);
    let head = fixture.commit("change a");

    let document = document(&fixture.run(&["--base", &base, "--head", &head]));
    let gates = document["gates"].as_array().expect("gates is an array");
    for gate in gates {
        let mut keys: Vec<&str> = gate
            .as_object()
            .expect("a gate object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["command", "name", "reason", "run", "timeout"]);
    }
    assert_eq!(gates[1]["command"], "check alpha");
    assert_eq!(gates[1]["timeout"], 60);
    assert_eq!(gates[2]["timeout"], 1800);
    assert_eq!(
        decisions(&document),
        [
            decision("whitespace", true, "no paths declared"),
            decision("alpha", true, "affected: a/x matches a/**"),
            decision(
                "beta",
                false,
                "not affected: no changed path matches its paths"
            ),
        ]
    );
    assert_eq!(
        document["selection"],
        serde_json::json!({
            "protocol": 1,
            "base": base,
            "merge_base": fixture.root,
            "head": head,
            "tree": head,
            "mode": "diff",
            "changed": 2,
        })
    );
}

#[test]
fn head_defaults_to_the_checkout() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    fixture.write("b/y", "changed\n");
    fixture.git(&["add", "b/y"]);
    let head = fixture.commit("change b");
    let document = document(&fixture.run(&["--base", &base]));
    assert_eq!(document["selection"]["head"], head.as_str());
    assert_eq!(document["selection"]["tree"], head.as_str());
}

#[test]
fn rename_counts_both_paths() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    fixture.git(&["mv", "a/x", "b/x"]);
    let head = fixture.commit("move x");
    let document = document(&fixture.run(&["--base", &base, "--head", &head]));
    assert_eq!(
        decisions(&document),
        [
            decision("whitespace", true, "no paths declared"),
            decision("alpha", true, "affected: a/x matches a/**"),
            decision("beta", true, "affected: b/x matches b/**"),
        ]
    );
    assert_eq!(document["selection"]["changed"], 2);
}

#[test]
fn deletion_counts_its_path() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    fixture.git(&["rm", "-q", "b/y"]);
    let head = fixture.commit("delete y");
    let document = document(&fixture.run(&["--base", &base, "--head", &head]));
    assert_eq!(
        decisions(&document)[2],
        decision("beta", true, "affected: b/y matches b/**")
    );
    assert!(!decisions(&document)[1].1, "alpha does not run");
    assert_eq!(document["selection"]["changed"], 1);
}

#[test]
fn tree_reads_config_at_tree() {
    let fixture = Fixture::new();
    let tree = fixture.side_config(&config(
        "      - name: gamma\n        command: \"check gamma\"\n        paths: [\"a/**\"]\n",
    ));
    let base = fixture.lines();
    fixture.write("a/x", "changed\n");
    fixture.git(&["add", "a/x"]);
    let head = fixture.commit("change a");

    let at_head = document(&fixture.run(&["--base", &base, "--head", &head]));
    let names: Vec<String> = decisions(&at_head)
        .into_iter()
        .map(|(name, ..)| name)
        .collect();
    assert_eq!(names, ["whitespace", "alpha", "beta"]);

    let at_tree = document(&fixture.run(&["--base", &base, "--head", &head, "--tree", &tree]));
    assert_eq!(
        decisions(&at_tree)[3],
        decision("gamma", true, "affected: a/x matches a/**")
    );
    assert_eq!(at_tree["selection"]["tree"], tree.as_str());
    assert_eq!(at_tree["selection"]["head"], head.as_str());
    assert_eq!(at_tree["selection"]["changed"], 1);
}

#[test]
fn all_selects_every_gate() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    fixture.write("a/x", "changed\n");
    fixture.git(&["add", "a/x"]);
    let head = fixture.commit("change a");
    let document = document(&fixture.run(&["--all", "--base", &base, "--head", &head]));
    assert_eq!(document["selection"]["mode"], "all");
    assert_eq!(document["selection"]["changed"], 1);
    for (name, run, reason) in decisions(&document) {
        assert!(run, "{name} runs");
        assert_eq!(reason, "full run requested");
    }
}

#[test]
fn missing_commit_is_one_line_exit_2() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    let head = fixture.commit("empty");
    assert_unusable(
        &fixture.run(&["--base", MISSING, "--head", &head]),
        "--base ",
    );
    assert_unusable(
        &fixture.run(&["--base", &base, "--head", &head, "--tree", MISSING]),
        "--tree ",
    );
}

#[test]
fn invalid_config_at_tree_is_one_line_exit_2() {
    let fixture = Fixture::new();
    let tree = fixture.side_config("gates: [unclosed\n");
    let base = fixture.lines();
    let head = fixture.commit("empty");
    assert_unusable(
        &fixture.run(&["--base", &base, "--head", &head, "--tree", &tree]),
        "config: ",
    );
}
