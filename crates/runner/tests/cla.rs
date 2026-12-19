//! `mintswarm-runner tool cla check` in a temporary git repository whose base commit holds
//! `contributions.cla`, over the saved PR snapshot in `tests/fixtures/cla/snapshot.json`.
//! Failures are checked by exit code, an empty stdout and one stderr line, never by wording.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The sign-off line of version 1.0.
const V1: &str = "I have read the mintswarm CLA 1.0 and agree to its terms.";

/// The snapshot's only commit, which `--commits` lists so the output does not use the clock.
const COMMIT: &str = "1111111111111111111111111111111111111111";

/// The config at the base: one component, the pipeline block every config needs, and
/// `contributions.cla` with version 1.0.
fn config() -> String {
    format!(
        "components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
      limits: {{ files: 10, lines: 500, new_files: 3 }}
  plan-review: {{ max_rounds: 3 }}
  design-review: {{ max_rounds: 3 }}
  decomposition-review: {{ max_rounds: 3 }}
  review: {{ max_rounds: 5 }}
  landing:
    mode: human
    footprint: {{ lines_factor: 1.5 }}
contributions:
  cla:
    document: CLA.md
    versions:
      - version: \"1.0\"
        line: {V1:?}
        published_at: \"2026-12-01T00:00:00Z\"
    exempt:
      logins: []
      trailers: []
"
    )
}

/// The project setup file for the fixture's repository on `master`, with both locations at the
/// definitions directory.
fn setup() -> String {
    let location = mintswarm_config::DEFINITIONS_DIR;
    format!(
        "project: widgets
repositories:
  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: master }}
trackers:
  - {{ tracker_key: acme--widgets, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: master, path: {location} }}
  settings: {{ repo: acme/widgets, ref: master, path: {location} }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: acme--widgets
"
    )
}

/// The saved snapshot.
fn snapshot() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cla/snapshot.json");
    serde_json::from_slice(&fs::read(path).expect("the fixture reads"))
        .expect("the fixture is JSON")
}

/// A repository on `master` with the setup file, the config and the CLA document, and a directory
/// for the saved files outside it.
struct Fixture {
    repo: TempDir,
    files: TempDir,
    base: String,
}

impl Fixture {
    fn new() -> Fixture {
        let mut fixture = Fixture {
            repo: TempDir::new().expect("a temporary repository"),
            files: TempDir::new().expect("a temporary directory for the saved files"),
            base: String::new(),
        };
        let status = Command::new("git")
            .args(["-c", "init.defaultBranch=master", "init", "-q"])
            .arg(fixture.repo.path())
            .env_remove("GIT_DIR")
            .status()
            .expect("git init runs");
        assert!(status.success(), "git init");
        fixture.write(mintswarm_config::SETUP_FILE, &setup());
        fixture.write(".mintswarm/config.yaml", &config());
        fixture.write("CLA.md", "# CLA\n");
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-q", "-m", "base"]);
        fixture.base = fixture.git(&["rev-parse", "HEAD"]);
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

    /// A saved file holding `text`.
    fn saved(&self, name: &str, text: &str) -> PathBuf {
        let path = self.files.path().join(name);
        fs::write(&path, text).expect("the saved file is written");
        path
    }

    /// The tool's command with the snapshot `pr`, no recorded signatures and the snapshot's
    /// commit seen before.
    fn command(&self, pr: &Path) -> Command {
        let signatures = self.saved("signatures.json", r#"{"signatures": []}"#);
        let commits = self.saved(
            "commits.json",
            &json!({ "commits": [{ "sha": COMMIT, "first_seen_at": "2026-12-07T09:00:00Z" }] })
                .to_string(),
        );
        let mut command = Command::new(BIN);
        command
            .args([
                "tool",
                "cla",
                "--worktree",
                ".",
                "check",
                "--base",
                &self.base,
            ])
            .arg("--pr")
            .arg(pr)
            .arg("--signatures")
            .arg(signatures)
            .arg("--commits")
            .arg(commits)
            .current_dir(self.dir())
            .env_remove("GIT_DIR");
        command
    }

    /// The tool run on the snapshot `pr`.
    fn run(&self, pr: &Value) -> Output {
        let pr = self.saved("pr.json", &pr.to_string());
        self.command(&pr).output().expect("mintswarm-runner runs")
    }
}

/// The output a successful run printed.
fn printed(output: &Output) -> Value {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

/// The signer whose login is `login`.
fn signer<'v>(output: &'v Value, login: &str) -> &'v Value {
    output["cla_status"]["signers"]
        .as_array()
        .expect("signers is an array")
        .iter()
        .find(|signer| signer["login"] == login)
        .unwrap_or_else(|| panic!("no signer {login}: {output}"))
}

/// Exit 2, nothing on stdout and exactly one line on stderr.
fn assert_unusable(output: &Output) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
}

#[test]
fn author_comment_signs() {
    let fixture = Fixture::new();
    let output = printed(&fixture.run(&snapshot()));
    assert_eq!(signer(&output, "alice")["state"], "signed");
    let signatures = output["signatures"]["signatures"]
        .as_array()
        .expect("signatures is an array");
    assert_eq!(signatures.len(), 1);
    assert_eq!(signatures[0]["login"], "alice");
    assert_eq!(signatures[0]["version"], "1.0");
    assert_eq!(signatures[0]["source"], "comment");
}

#[test]
fn without_the_line_the_author_is_pending() {
    let fixture = Fixture::new();
    let mut pr = snapshot();
    pr["comments"] = json!([]);
    let output = printed(&fixture.run(&pr));
    let alice = signer(&output, "alice");
    assert_eq!(alice["state"], "pending");
    assert_eq!(alice["line"], V1);
    assert_eq!(output["signatures"]["signatures"], json!([]));
}

#[test]
fn malformed_snapshot_exits_2() {
    let fixture = Fixture::new();
    let not_json = fixture.saved("not-json.json", "{ not json");
    assert_unusable(
        &fixture
            .command(&not_json)
            .output()
            .expect("mintswarm-runner runs"),
    );

    let mut surplus = snapshot();
    surplus
        .as_object_mut()
        .expect("an object")
        .insert("surplus".to_owned(), json!(1));
    assert_unusable(&fixture.run(&surplus));
}

#[test]
fn runs_without_token_or_network() {
    let fixture = Fixture::new();
    let expected = printed(&fixture.run(&snapshot()));
    let pr = fixture.saved("pr.json", &snapshot().to_string());
    let path = std::env::var_os("PATH").unwrap_or_default();
    let output = fixture
        .command(&pr)
        .env_clear()
        .env("PATH", path)
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .output()
        .expect("mintswarm-runner runs");
    assert_eq!(printed(&output), expected);
}

#[test]
fn cla_uses_no_network_client() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tool/cla.rs");
    let source = fs::read_to_string(path).expect("the tool's source reads");
    for name in [
        "mintswarm_github",
        "reqwest",
        "hyper",
        "ureq",
        "octocrab",
        "MSW_TOKEN",
    ] {
        assert!(!source.contains(name), "src/tool/cla.rs names {name}");
    }
}
