//! `mintswarm-runner tool gate-select` in temporary git repositories: the changed paths come from
//! the commits between the merge base and head, the config from the tree, the head by default.
//! Commits are addressed by id only. Failures are checked by exit code, an empty stdout and one
//! `gate-select: ` line on stderr starting with the tool's own words, never by foreign wording.
//!
//! The crate cases write a small Cargo workspace into the repository and pass a worktree of the
//! merge base as `--checkout`, by a path that is not canonical; the tool runs the real
//! `cargo metadata` from `PATH` there.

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
           plan:\n    approval:\n      mode: human\n  \
           plan-review: {{ max_rounds: 3 }}\n  \
           design-review: {{ max_rounds: 3 }}\n  \
           decomposition-review: {{ max_rounds: 3 }}\n  \
           review: {{ max_rounds: 5 }}\n  \
           landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             run:\n      \
               - name: whitespace\n        command: \"check whitespace\"\n      \
               - name: alpha\n        command: \"check alpha\"\n        timeout: 60\n        \
                 paths: [\"a/**\"]\n      \
               - name: beta\n        command: \"check beta\"\n        paths: [\"b/**\"]\n\
         {extra}"
    )
}

/// The setup file the tool reads the project record from, at the merge base.
const SETUP: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file with one repository on `work` and both locations at `path`.
fn setup(path: &str) -> String {
    format!(
        "project: widgets\n\
         repositories:\n  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: work }}\n\
         trackers:\n  - {{ tracker_key: acme--widgets, repo: acme/widgets }}\n\
         locations:\n\
         \x20 definitions: {{ repo: acme/widgets, ref: work, path: \"{path}\" }}\n\
         \x20 settings: {{ repo: acme/widgets, ref: work, path: \"{path}\" }}\n\
         memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}\n\
         decision_tracker: acme--widgets\n"
    )
}

/// A repository whose first commit holds the setup file, the config, `a/x` and `b/y`.
struct Fixture {
    repo: TempDir,
    /// The first commit.
    root: String,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with(&[
            (".mintswarm/config.yaml", &config("")),
            ("a/x", "a\n"),
            ("b/y", "b\n"),
        ])
    }

    /// A repository whose first commit holds `files`, each a path and its text, with a setup file
    /// whose locations are at `.mintswarm`.
    fn with(files: &[(&str, &str)]) -> Fixture {
        Fixture::with_setup(files, &setup(".mintswarm"))
    }

    /// A repository whose first commit holds `files` and the setup file `text`.
    fn with_setup(files: &[(&str, &str)], text: &str) -> Fixture {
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
        fixture.write(SETUP, text);
        for (path, text) in files {
            fixture.write(path, text);
        }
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
            .args(["tool", "gate-select", "--worktree", "."])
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
        assert_eq!(
            keys,
            ["command", "name", "reason", "run", "timeout", "units"]
        );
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
                "not affected: no changed path or crate selects it"
            ),
        ]
    );
    assert_eq!(
        document["selection"],
        serde_json::json!({
            "protocol": 2,
            "base": base,
            "merge_base": fixture.root,
            "head": head,
            "tree": head,
            "mode": "diff",
            "changed": 2,
            "cache": "off: no --cache given",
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
fn the_config_runs_every_gate_at_its_source_path_only() {
    let unrelated = "not: the config\n";
    let fixture = Fixture::with_setup(
        &[
            ("factory/config.yaml", &config("")),
            (".mintswarm/config.yaml", unrelated),
            ("a/x", "a\n"),
            ("b/y", "b\n"),
        ],
        &setup("factory"),
    );
    let base = fixture.lines();
    fixture.write("factory/config.yaml", &format!("{}# moved\n", config("")));
    fixture.git(&["add", "factory/config.yaml"]);
    let moved = fixture.commit("change the config");
    let document_moved = document(&fixture.run(&["--base", &base, "--head", &moved]));
    for (name, run, reason) in decisions(&document_moved) {
        assert!(run, "{name} runs");
        assert_eq!(reason, "shared input changed: factory/config.yaml");
    }

    let fixture = Fixture::with_setup(
        &[
            ("factory/config.yaml", &config("")),
            (".mintswarm/config.yaml", unrelated),
            ("a/x", "a\n"),
            ("b/y", "b\n"),
        ],
        &setup("factory"),
    );
    let base = fixture.lines();
    fixture.write(".mintswarm/config.yaml", "not: the config either\n");
    fixture.git(&["add", ".mintswarm/config.yaml"]);
    let old = fixture.commit("change the unrelated file");
    let document_old = document(&fixture.run(&["--base", &base, "--head", &old]));
    let not_affected = "not affected: no changed path or crate selects it";
    assert_eq!(
        decisions(&document_old),
        [
            decision("whitespace", true, "no paths declared"),
            decision("alpha", false, not_affected),
            decision("beta", false, not_affected),
        ]
    );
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

// --- crate-graph selection ---------------------------------------------------------------------

/// A config whose gates are `whitespace` (no declaration), `rust-test` (`{packages}`),
/// `rust-doc` (`{lib_packages}`), `xtask-check` (`crates: [xtask]`) and `web` (`web/**`), with
/// `assets/**` as `mid`'s inputs; `inputs` and `list` replace that input entry and the list.
fn crate_config(inputs: &str, list: &str) -> String {
    format!(
        "components: {{}}\n\
         pipeline:\n  \
           plan:\n    approval:\n      mode: human\n  \
           plan-review: {{ max_rounds: 3 }}\n  \
           design-review: {{ max_rounds: 3 }}\n  \
           decomposition-review: {{ max_rounds: 3 }}\n  \
           review: {{ max_rounds: 5 }}\n  \
           landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n  \
           gates:\n    \
             crate_inputs:\n      {inputs}: [\"assets/**\"]\n    \
             run:\n      \
               - name: whitespace\n        command: \"check whitespace\"\n      \
               - name: rust-test\n        \
                 command: \"cargo nextest run --no-tests=pass {{packages}}\"\n        \
                 crates: workspace\n      \
               - name: rust-doc\n        command: \"cargo test --doc {{lib_packages}}\"\n        \
                 crates: workspace\n      \
               - name: xtask-check\n        command: \"cargo xtask check\"\n        \
                 crates: [{list}]\n      \
               - name: web\n        command: \"check web\"\n        paths: [\"web/**\"]\n"
    )
}

/// A package manifest for `name` with `deps`, a dependencies section and its entries.
fn manifest(name: &str, deps: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{deps}")
}

/// A repository whose first commit holds the config `config` and a workspace: libraries
/// `crates/base`, `crates/mid` (depending on `base`) and the test-less `crates/quiet` (a dev
/// dependency on `base`), the binary-only `xtask` (depending on `mid`), `assets/logo.svg` and
/// `web/app.ts`.
fn workspace(config: &str) -> Fixture {
    let mid = manifest("mid", "[dependencies]\nbase = { path = \"../base\" }\n");
    let quiet = manifest(
        "quiet",
        "[dev-dependencies]\nbase = { path = \"../base\" }\n",
    );
    let xtask = manifest(
        "xtask",
        "[dependencies]\nmid = { path = \"../crates/mid\" }\n",
    );
    Fixture::with(&[
        (".mintswarm/config.yaml", config),
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/base\", \"crates/mid\", \"crates/quiet\", \"xtask\"]\n\
             resolver = \"2\"\n",
        ),
        ("crates/base/Cargo.toml", &manifest("base", "")),
        ("crates/base/src/lib.rs", "pub fn base() {}\n"),
        ("crates/mid/Cargo.toml", &mid),
        ("crates/mid/src/lib.rs", "pub fn mid() {}\n"),
        ("crates/quiet/Cargo.toml", &quiet),
        ("crates/quiet/src/lib.rs", "pub fn quiet() {}\n"),
        ("xtask/Cargo.toml", &xtask),
        ("xtask/src/main.rs", "fn main() {}\n"),
        ("assets/logo.svg", "<svg/>\n"),
        ("web/app.ts", "export {};\n"),
    ])
}

/// A worktree of a commit, outside the repository.
struct Worktree {
    _dir: TempDir,
    /// Its path, spelt with a `.` step so that it is not canonical.
    path: String,
}

impl Worktree {
    fn file(&self, path: &str) -> std::path::PathBuf {
        Path::new(&self.path).join(path)
    }
}

impl Fixture {
    /// A detached worktree of `id` in a temporary directory of its own.
    fn worktree(&self, id: &str) -> Worktree {
        let dir = TempDir::new().expect("a temporary directory");
        let path = format!("{}/./mb", dir.path().display());
        self.git(&["worktree", "add", "-q", "--detach", &path, id]);
        Worktree { _dir: dir, path }
    }

    /// The base line and a head on `pr` changing `paths` from the root, which is the merge base;
    /// the base's and the head's ids.
    fn change(&self, paths: &[&str]) -> (String, String) {
        let base = self.lines();
        for path in paths {
            let text = fs::read_to_string(self.dir().join(path)).unwrap_or_default();
            self.write(path, &format!("{text}# changed\n"));
            self.git(&["add", path]);
        }
        let head = self.commit("change");
        (base, head)
    }

    /// The tool for `base` and `head` with `--checkout` at `checkout` and `extra` arguments.
    fn run_at(&self, base: &str, head: &str, checkout: &Worktree, extra: &[&str]) -> Output {
        let mut args = vec!["--base", base, "--head", head, "--checkout", &checkout.path];
        args.extend_from_slice(extra);
        self.run(&args)
    }
}

/// The gate named `name` in a document.
fn gate<'a>(document: &'a Value, name: &str) -> &'a Value {
    document["gates"]
        .as_array()
        .expect("gates is an array")
        .iter()
        .find(|gate| gate["name"] == name)
        .expect("the gate is in the document")
}

/// A gate's units as crate and reason, asserting that none has a key or is cached, as in every
/// run without `--cache`.
fn units(gate: &Value) -> Vec<(Option<String>, String)> {
    gate["units"]
        .as_array()
        .expect("units is an array")
        .iter()
        .map(|unit| {
            assert_eq!(unit["key"], Value::Null);
            assert_eq!(unit["cached"], false);
            (
                unit["crate"].as_str().map(str::to_owned),
                unit["reason"].as_str().expect("a reason").to_owned(),
            )
        })
        .collect()
}

fn unit(name: Option<&str>, reason: &str) -> (Option<String>, String) {
    (name.map(str::to_owned), reason.to_owned())
}

/// The document for a change to `paths` in the default crate workspace.
fn crate_run(paths: &[&str]) -> Value {
    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(paths);
    document(&fixture.run_at(&base, &head, &checkout, &[]))
}

#[test]
fn a_web_change_runs_no_crate_gate() {
    let document = crate_run(&["web/app.ts"]);
    let test = gate(&document, "rust-test");
    assert_eq!(test["run"], false);
    assert_eq!(test["command"], Value::Null);
    assert!(units(test).is_empty());
    assert_eq!(
        test["reason"],
        "not affected: no changed path or crate selects it"
    );
    assert_eq!(gate(&document, "web")["run"], true);
}

#[test]
fn a_member_change_gives_a_unit_per_affected_crate() {
    let document = crate_run(&["crates/base/src/lib.rs"]);
    let test = gate(&document, "rust-test");
    assert_eq!(test["run"], true);
    assert_eq!(test["reason"], "affected crates: base, mid, quiet, xtask");
    assert_eq!(
        units(test),
        [
            unit(Some("base"), "changed: crates/base/src/lib.rs"),
            unit(Some("mid"), "depends on base"),
            unit(Some("quiet"), "depends on base"),
            unit(Some("xtask"), "depends on mid"),
        ]
    );
    assert_eq!(
        test["command"],
        "cargo nextest run --no-tests=pass -p base -p mid -p quiet -p xtask"
    );
    assert_eq!(
        units(gate(&document, "xtask-check")),
        [unit(None, "affected crates: xtask")]
    );
}

#[test]
fn manifests_and_inputs_attribute_crates() {
    let member = crate_run(&["crates/mid/Cargo.toml"]);
    assert_eq!(
        units(gate(&member, "rust-test"))[0],
        unit(Some("mid"), "changed: crates/mid/Cargo.toml")
    );

    let root = crate_run(&["Cargo.toml"]);
    let test = gate(&root, "rust-test");
    assert_eq!(units(test), [unit(None, "changed: Cargo.toml")]);
    assert_eq!(
        test["command"],
        "cargo nextest run --no-tests=pass --workspace"
    );

    let inputs = crate_run(&["assets/logo.svg"]);
    assert_eq!(
        units(gate(&inputs, "rust-test"))[0],
        unit(Some("mid"), "inputs: assets/logo.svg matches assets/**")
    );
}

#[test]
fn an_xtask_only_change_and_a_test_less_crate() {
    let xtask = crate_run(&["xtask/src/main.rs"]);
    assert_eq!(
        gate(&xtask, "rust-test")["command"],
        "cargo nextest run --no-tests=pass -p xtask"
    );
    let doc = gate(&xtask, "rust-doc");
    assert_eq!(doc["run"], false);
    assert_eq!(
        doc["reason"],
        "not affected: no affected crate has a library target"
    );
    assert_eq!(doc["command"], Value::Null);

    let quiet = crate_run(&["crates/quiet/src/lib.rs"]);
    let test = gate(&quiet, "rust-test");
    assert_eq!(
        units(test),
        [unit(Some("quiet"), "changed: crates/quiet/src/lib.rs")]
    );
    assert_eq!(
        test["command"],
        "cargo nextest run --no-tests=pass -p quiet"
    );
    assert_eq!(gate(&quiet, "xtask-check")["run"], false);
}

#[test]
fn a_placeholder_undeclared_at_the_merge_base_runs_the_workspace() {
    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let tree = fixture.side_config(&format!(
        "{}      - name: late\n        command: \"cargo test {{packages}}\"\n        \
         crates: workspace\n",
        crate_config("mid", "xtask")
    ));
    let (base, head) = fixture.change(&["crates/quiet/src/lib.rs"]);
    let document = document(&fixture.run_at(&base, &head, &checkout, &["--tree", &tree]));
    let late = gate(&document, "late");
    assert_eq!(late["reason"], "no paths declared");
    assert_eq!(units(late), [unit(None, "no paths declared")]);
    assert_eq!(late["command"], "cargo test --workspace");
}

#[test]
fn unknown_crate_names_at_the_merge_base_are_refused() {
    for config in [crate_config("nope", "xtask"), crate_config("mid", "nope")] {
        let fixture = workspace(&config);
        let checkout = fixture.worktree(&fixture.root);
        let (base, head) = fixture.change(&["web/app.ts"]);
        let output = fixture.run_at(&base, &head, &checkout, &[]);
        assert_unusable(&output, "pipeline.gates.");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(" nope,"), "{stderr}");
    }
}

#[test]
fn crate_gates_fail_closed_without_a_usable_checkout() {
    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(&["web/app.ts"]);
    assert_unusable(
        &fixture.run(&["--base", &base, "--head", &head]),
        "the merge base declares crates",
    );

    fs::write(checkout.file("crates/base/src/lib.rs"), "// dirty\n").expect("a tracked edit");
    assert_unusable(
        &fixture.run_at(&base, &head, &checkout, &[]),
        "--checkout is not clean",
    );
    fixture.git(&["-C", &checkout.path, "checkout", "-q", "--", "."]);
    fs::write(checkout.file("crates/new.rs"), "\n").expect("an untracked file");
    assert_unusable(
        &fixture.run_at(&base, &head, &checkout, &[]),
        "--checkout is not clean",
    );
    fs::remove_file(checkout.file("crates/new.rs")).expect("the untracked file is removed");
    document(&fixture.run_at(&base, &head, &checkout, &[]));

    let at_head = fixture.worktree(&head);
    assert_unusable(
        &fixture.run_at(&base, &head, &at_head, &[]),
        "--checkout is not at the merge base",
    );
    let below = Worktree {
        _dir: TempDir::new().expect("a temporary directory"),
        path: format!("{}/crates", checkout.path),
    };
    assert_unusable(
        &fixture.run_at(&base, &head, &below, &[]),
        "--checkout is not the top of its worktree",
    );

    // A full run needs no graph.
    let all = document(&fixture.run(&["--all", "--base", &base, "--head", &head]));
    assert_eq!(
        gate(&all, "rust-test")["command"],
        "cargo nextest run --no-tests=pass --workspace"
    );
}

// --- the gate result cache ---------------------------------------------------------------------

/// A temporary cache directory and its path as text.
fn cache_dir() -> (TempDir, String) {
    let dir = TempDir::new().expect("a cache directory");
    let path = dir.path().to_str().expect("a UTF-8 path").to_owned();
    (dir, path)
}

/// Every unit's key in a document, by gate and crate.
fn keys(document: &Value) -> Vec<(String, Option<String>, Value)> {
    document["gates"]
        .as_array()
        .expect("gates is an array")
        .iter()
        .flat_map(|gate| {
            let name = gate["name"].as_str().expect("a name").to_owned();
            gate["units"]
                .as_array()
                .expect("units is an array")
                .iter()
                .map(move |unit| {
                    (
                        name.clone(),
                        unit["crate"].as_str().map(str::to_owned),
                        unit["key"].clone(),
                    )
                })
        })
        .collect()
}

/// The key of `gate`'s unit for `krate`, asserted to be `sha256:` and 64 hex digits.
fn key_of(document: &Value, name: &str, krate: Option<&str>) -> String {
    let unit = gate(document, name)["units"]
        .as_array()
        .expect("units is an array")
        .iter()
        .find(|unit| unit["crate"].as_str() == krate)
        .unwrap_or_else(|| panic!("{name} has a unit for {krate:?}"));
    let key = unit["key"].as_str().expect("a key").to_owned();
    let hex = key.strip_prefix("sha256:").expect("a sha256: key");
    assert_eq!(hex.len(), 64, "{key}");
    key
}

/// Asserts that the document's cache is `expected` and that no unit has a key or is cached.
fn assert_off(document: &Value, expected: &str) {
    assert_eq!(document["selection"]["cache"], expected);
    for (name, krate, key) in keys(document) {
        assert_eq!(key, Value::Null, "{name} {krate:?}");
    }
    for entry in document["gates"].as_array().expect("gates") {
        units(entry);
    }
}

#[test]
fn cache_values_follow_the_flags() {
    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(&["crates/base/src/lib.rs"]);
    let (_cache, cache) = cache_dir();
    for (extra, expected) in [
        (vec![], "off: no --cache given"),
        (vec!["--no-cache"], "off: --no-cache"),
    ] {
        let document = document(&fixture.run_at(&base, &head, &checkout, &extra));
        assert_eq!(document["selection"]["protocol"], 2);
        assert_off(&document, expected);
    }
    let used = document(&fixture.run_at(&base, &head, &checkout, &["--cache", &cache]));
    assert_eq!(used["selection"]["cache"], "used");
    for krate in ["base", "mid", "quiet", "xtask"] {
        key_of(&used, "rust-test", Some(krate));
    }
    // An empty store marks nothing, and the commands stay as without --cache.
    let without = document(&fixture.run_at(&base, &head, &checkout, &[]));
    for name in ["rust-test", "rust-doc", "xtask-check"] {
        assert_eq!(
            gate(&used, name)["command"],
            gate(&without, name)["command"]
        );
    }
    assert!(
        used["gates"]
            .as_array()
            .expect("gates")
            .iter()
            .flat_map(|gate| gate["units"].as_array().expect("units"))
            .all(|unit| unit["cached"] == false && unit.get("pass").is_none())
    );
    assert_unusable(
        &fixture.run_at(&base, &head, &checkout, &["--cache", &cache, "--no-cache"]),
        "--cache and --no-cache exclude each other",
    );
}

#[test]
fn touching_every_file_keeps_every_key() {
    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(&["crates/base/src/lib.rs", "web/app.ts"]);
    let (_cache, cache) = cache_dir();
    let before = fixture.run_at(&base, &head, &checkout, &["--cache", &cache]);
    let first = document(&before);
    assert_eq!(first["selection"]["cache"], "used");
    key_of(&first, "web", None);
    key_of(&first, "rust-test", Some("base"));

    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    for path in fixture.git(&["ls-files"]).lines() {
        fs::File::options()
            .write(true)
            .open(fixture.dir().join(path))
            .expect("a tracked file opens")
            .set_modified(later)
            .expect("the modification time is set");
    }
    let after = fixture.run_at(&base, &head, &checkout, &["--cache", &cache]);
    document(&after);
    assert_eq!(after.stdout, before.stdout);
}

/// The path-only config with the toolchain probe `printenv MSW_PROBE_FIXTURE`.
fn probe_config() -> String {
    config("").replace(
        "gates:\n    run:\n",
        "gates:\n    toolchain: [\"printenv MSW_PROBE_FIXTURE\"]\n    run:\n",
    )
}

#[test]
fn a_probe_output_change_changes_the_key() {
    let text = probe_config();
    assert!(text.contains("toolchain:"), "{text}");
    let fixture = Fixture::with(&[
        (".mintswarm/config.yaml", &text),
        ("a/x", "a\n"),
        ("b/y", "b\n"),
    ]);
    let (base, head) = fixture.change(&["a/x"]);
    let (_cache, cache) = cache_dir();
    let run = |value: &str| {
        let output = Command::new(BIN)
            .args([
                "tool",
                "gate-select",
                "--worktree",
                ".",
                "--base",
                &base,
                "--head",
                &head,
            ])
            .args(["--cache", &cache])
            .current_dir(fixture.dir())
            .env_remove("GIT_DIR")
            .env("MSW_PROBE_FIXTURE", value)
            .output()
            .expect("mintswarm-runner runs");
        key_of(&document(&output), "alpha", None)
    };
    let one = run("one");
    assert_eq!(run("one"), one);
    assert_ne!(run("two"), one);
}

#[test]
fn a_dirty_worktree_turns_the_cache_off() {
    let fixture = Fixture::new();
    let (base, head) = fixture.change(&["a/x"]);
    let (_cache, cache) = cache_dir();
    fixture.write("untracked", "new\n");
    let document = document(&fixture.run(&["--base", &base, "--head", &head, "--cache", &cache]));
    assert_off(&document, "off: the working tree is not clean");
}

#[test]
fn a_head_other_than_head_turns_the_cache_off() {
    let fixture = Fixture::new();
    let (base, head) = fixture.change(&["a/x"]);
    let (_cache, cache) = cache_dir();
    fixture.detach(&base);
    let document = document(&fixture.run(&["--base", &base, "--head", &head, "--cache", &cache]));
    assert_off(&document, "off: HEAD is not the head");
}

#[test]
fn all_turns_the_cache_off() {
    let fixture = Fixture::new();
    let (base, head) = fixture.change(&["a/x"]);
    let (_cache, cache) = cache_dir();
    let document =
        document(&fixture.run(&["--all", "--base", &base, "--head", &head, "--cache", &cache]));
    assert_off(&document, "off: full run requested");
}

#[test]
fn a_non_utf8_path_turns_the_cache_off() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let mut fixture = Fixture::new();
    let blob = fixture.git(&["hash-object", "-w", "a/x"]);
    let odd = OsStr::from_bytes(b"odd-\xff");
    let raw = |args: &[&OsStr]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(fixture.dir())
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    };
    let cacheinfo = format!("100644,{blob},");
    let mut spec = cacheinfo.into_bytes();
    spec.extend_from_slice(odd.as_bytes());
    raw(&[
        OsStr::new("update-index"),
        OsStr::new("--add"),
        OsStr::new("--cacheinfo"),
        OsStr::from_bytes(&spec),
    ]);
    raw(&[
        OsStr::new("update-index"),
        OsStr::new("--skip-worktree"),
        odd,
    ]);
    fixture.root = fixture.commit("a path that is not UTF-8");
    let (base, head) = fixture.change(&["a/x"]);
    let (_cache, cache) = cache_dir();
    let output = fixture.run(&["--base", &base, "--head", &head, "--cache", &cache]);
    assert_eq!(output.status.code(), Some(0));
    let document = document(&output);
    assert_off(&document, "off: a path at the head is not UTF-8");
}

#[test]
fn recorded_passes_mark_units_cached() {
    use mintswarm_runner::gate_cache::{Entry, Recorded, record};

    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(&["crates/base/src/lib.rs"]);
    let (_cache, cache) = cache_dir();
    let first = document(&fixture.run_at(&base, &head, &checkout, &["--cache", &cache]));
    for krate in ["base", "mid", "quiet"] {
        let entry = Entry {
            key: key_of(&first, "rust-test", Some(krate)),
            gate: "rust-test".to_owned(),
            unit: Some(krate.to_owned()),
            head: head.clone(),
            recorded_at: "2026-12-01T10:00:00Z".to_owned(),
            duration_ms: 10,
        };
        assert_eq!(
            record(Path::new(&cache), &entry).expect("the pass is recorded"),
            Recorded::Written
        );
    }

    let second = document(&fixture.run_at(&base, &head, &checkout, &["--cache", &cache]));
    assert_eq!(second["selection"]["cache"], "used");
    let test = gate(&second, "rust-test");
    assert_eq!(test["run"], true);
    assert_eq!(
        test["command"],
        "cargo nextest run --no-tests=pass -p xtask"
    );
    for unit in test["units"].as_array().expect("units") {
        if unit["crate"] == "xtask" {
            assert_eq!(unit["cached"], false);
            assert!(unit.get("pass").is_none());
        } else {
            assert_eq!(unit["cached"], true, "{unit}");
            assert_eq!(
                unit["pass"],
                serde_json::json!({"head": head, "recorded_at": "2026-12-01T10:00:00Z"})
            );
        }
    }
    assert_eq!(keys(&second), keys(&first));
    assert_eq!(
        gate(&second, "rust-doc")["command"],
        gate(&first, "rust-doc")["command"]
    );
}

#[test]
fn no_cache_looks_nothing_up() {
    use mintswarm_runner::gate_cache::{Entry, record};

    let fixture = workspace(&crate_config("mid", "xtask"));
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(&["crates/base/src/lib.rs"]);
    let (_cache, cache) = cache_dir();
    let first = document(&fixture.run_at(&base, &head, &checkout, &["--cache", &cache]));
    for (name, krate, key) in keys(&first) {
        let Some(key) = key.as_str() else { continue };
        let entry = Entry {
            key: key.to_owned(),
            gate: name,
            unit: krate,
            head: head.clone(),
            recorded_at: "2026-12-01T10:00:00Z".to_owned(),
            duration_ms: 10,
        };
        record(Path::new(&cache), &entry).expect("the pass is recorded");
    }
    let cached = document(&fixture.run_at(&base, &head, &checkout, &["--cache", &cache]));
    assert_eq!(gate(&cached, "rust-test")["command"], Value::Null);

    let off = document(&fixture.run_at(&base, &head, &checkout, &["--no-cache"]));
    assert_off(&off, "off: --no-cache");
    assert_eq!(
        gate(&off, "rust-test")["command"],
        "cargo nextest run --no-tests=pass -p base -p mid -p quiet -p xtask"
    );
}

#[test]
fn a_checkout_leaves_a_path_only_selection_unchanged() {
    let fixture = Fixture::new();
    let checkout = fixture.worktree(&fixture.root);
    let (base, head) = fixture.change(&["a/x"]);
    let without = document(&fixture.run(&["--base", &base, "--head", &head]));
    let with = document(&fixture.run_at(&base, &head, &checkout, &[]));
    assert_eq!(with, without);
    assert_eq!(
        decisions(&with),
        [
            decision("whitespace", true, "no paths declared"),
            decision("alpha", true, "affected: a/x matches a/**"),
            decision(
                "beta",
                false,
                "not affected: no changed path or crate selects it"
            ),
        ]
    );
}

/// The fixture's setup file with a key on its repository entry that this reader refuses, as a
/// change that adds a setup key leaves it.
fn refused_setup() -> String {
    let setup = setup(".mintswarm");
    let refused = setup.replace("work_branch: work }", "work_branch: work, no_such_key: 1 }");
    assert_ne!(refused, setup);
    refused
}

#[test]
fn a_setup_file_the_change_makes_unreadable_is_read_at_the_merge_base() {
    let fixture = Fixture::new();
    let base = fixture.lines();
    fixture.write(SETUP, &refused_setup());
    fixture.write("a/x", "changed\n");
    fixture.git(&["add", SETUP, "a/x"]);
    let head = fixture.commit("a setup key");
    let selected = document(&fixture.run(&["--base", &base, "--head", &head]));
    assert_eq!(
        decisions(&selected)[1],
        decision("alpha", true, "affected: a/x matches a/**")
    );
    // and a work tree setup file this reader refuses is never read
    fixture.write(SETUP, "not: a setup\n");
    document(&fixture.run(&["--base", &base, "--head", &head]));
}

#[test]
fn a_merge_base_without_the_setup_file_is_unusable() {
    let fixture = Fixture::new();
    fixture.git(&["rm", "-q", "--cached", SETUP]);
    let root = fixture.commit("no setup");
    fixture.write("a/x", "changed\n");
    fixture.git(&["add", "a/x"]);
    let head = fixture.commit("change a");
    assert!(fixture.dir().join(SETUP).is_file());
    assert_unusable(&fixture.run(&["--base", &root, "--head", &head]), "no ");
}

// --- the git status warning ----------------------------------------------------------------------

/// A made-up credential of letters alone, with letters outside `a`–`f`, so that no id or number
/// rule could catch it.
const MADE_UP: &str = "ponyxmadeupwordsecret";

/// The real git's absolute path, from the test's own `PATH`.
fn real_git() -> std::path::PathBuf {
    let path = std::env::var_os("PATH").expect("PATH is set");
    std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .expect("git is on PATH")
}

#[test]
fn a_failed_git_status_is_logged_without_a_quoted_value() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let (base, head) = fixture.change(&["a/x"]);
    let (_cache, cache) = cache_dir();
    // A `git` first on PATH: `status` prints our own message, with an apostrophe before the
    // quoted made-up credential, and exits 128; any other command runs the real git.
    let wrapper = TempDir::new().expect("a wrapper directory");
    let message = wrapper.path().join("message");
    fs::write(
        &message,
        format!("fatal: our test config's value '{MADE_UP}' is bad\n"),
    )
    .expect("the message is written");
    let git = wrapper.path().join("git");
    fs::write(
        &git,
        format!(
            "#!/bin/sh\n\
             for a in \"$@\"; do\n\
             if [ \"$a\" = status ]; then cat '{message}' >&2; exit 128; fi\n\
             done\n\
             exec '{real}' \"$@\"\n",
            message = message.display(),
            real = real_git().display(),
        ),
    )
    .expect("the wrapper is written");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("the wrapper runs");
    let path = std::env::join_paths(std::iter::once(wrapper.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").expect("PATH")),
    ))
    .expect("a PATH");

    let output = Command::new(BIN)
        .args(["tool", "gate-select", "--worktree", "."])
        .args(["--base", &base, "--head", &head, "--cache", &cache])
        .current_dir(fixture.dir())
        .env_remove("GIT_DIR")
        .env("PATH", path)
        .output()
        .expect("mintswarm-runner runs");

    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    assert!(!stderr.contains(MADE_UP), "{stderr}");
    let (first, rest) = stderr.split_once('\n').expect("a first line");
    let warning: Value = serde_json::from_str(first).unwrap_or_else(|_| panic!("{stderr}"));
    assert_eq!(warning["level"], "WARN", "{stderr}");
    assert_eq!(
        warning["target"], "mintswarm_runner::tool::gate_select::checkout",
        "{stderr}"
    );
    assert_eq!(warning["message"], "git status failed", "{stderr}");
    assert!(
        warning["stderr"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "{stderr}"
    );
    assert_eq!(rest.lines().count(), 1, "{stderr}");
    assert!(rest.starts_with("gate-select: the VCS failed"), "{stderr}");
}
