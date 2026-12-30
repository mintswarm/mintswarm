//! `mintswarm-runner tool pr-labels` in temporary git repositories: the changed paths come from
//! the commits between the merge base and head, the config from the base. Failures are checked
//! by exit code and an empty stdout only, never by wording.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The pipeline block every config needs, as in `crates/rules/tests/pr_labels.rs`.
const PIPELINE: &str = "pipeline:
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// A config with the components `runner`, `cli` and `web`, the first under the name `runner`.
fn config(runner: &str) -> String {
    format!(
        "components:\n  \
           {runner}:\n    paths: [\"crates/runner/**\"]\n  \
           cli:\n    paths: [\"crates/cli/**\"]\n  \
           web:\n    paths: [\"web/**\"]\n\
         {PIPELINE}"
    )
}

/// The project setup file for the fixture's repository on `master`, with both locations at
/// the definitions directory.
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

/// A repository on `master` with the setup file, the config and one file per component, and a
/// directory for the label files outside it.
struct Fixture {
    repo: TempDir,
    files: TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture::with(&[(".mintswarm/config.yaml", &config("runner"))])
    }

    /// A fixture whose base commit holds the config `documents`, each a path and its text,
    /// beside the component files.
    fn with(documents: &[(&str, &str)]) -> Fixture {
        let fixture = Fixture {
            repo: TempDir::new().expect("a temporary repository"),
            files: TempDir::new().expect("a temporary directory for the label files"),
        };
        let status = Command::new("git")
            .args(["-c", "init.defaultBranch=master", "init", "-q"])
            .arg(fixture.repo.path())
            .env_remove("GIT_DIR")
            .status()
            .expect("git init runs");
        assert!(status.success(), "git init");
        fixture.write(mintswarm_config::SETUP_FILE, &setup());
        for (path, text) in documents {
            fixture.write(path, text);
        }
        fixture.write("crates/runner/a.rs", "runner\n");
        fixture.write("crates/cli/x.rs", "cli\n");
        fixture.write("web/a.ts", "web\n");
        fixture.git(&["add", "."]);
        fixture.commit("base");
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

    /// Starts the branch `pr` at `master`; the fork point's id.
    fn branch(&self) -> String {
        self.git(&["checkout", "-q", "-b", "pr", "master"]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// A label file holding `json`.
    fn labels(&self, name: &str, json: &str) -> PathBuf {
        let path = self.files.path().join(name);
        fs::write(&path, json).expect("the label file is written");
        path
    }

    /// The tool run in the repository with `--base base`, the given label files and `extra`.
    fn run_with(&self, base: &str, pr: &Path, repo: &Path, extra: &[&str]) -> Output {
        Command::new(BIN)
            .args([
                "tool",
                "pr-labels",
                "--worktree",
                ".",
                "--base",
                base,
                "--pr-labels",
            ])
            .arg(pr)
            .arg("--repo-labels")
            .arg(repo)
            .args(extra)
            .current_dir(self.dir())
            .env_remove("GIT_DIR")
            .output()
            .expect("mintswarm-runner runs")
    }

    /// The tool run with no labels on the PR or the repository.
    fn run(&self, base: &str, extra: &[&str]) -> Output {
        let pr = self.labels("pr.json", "[]");
        let repo = self.labels("repo.json", "[]");
        self.run_with(base, &pr, &repo, extra)
    }
}

/// The changes a successful run printed.
fn changes(output: &Output) -> serde_json::Value {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

/// The names under `key`: strings for `add` and `remove`, the `name` of objects for `create`.
fn names(changes: &serde_json::Value, key: &str) -> Vec<String> {
    changes[key]
        .as_array()
        .unwrap_or_else(|| panic!("{key} is an array"))
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .or_else(|| entry["name"].as_str())
                .expect("a label name")
                .to_owned()
        })
        .collect()
}

fn added(output: &Output) -> Vec<String> {
    names(&changes(output), "add")
}

/// Exit 2 and nothing on stdout.
fn assert_unusable(output: &Output) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
}

#[test]
fn modified_runner_file_adds_runner_label() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", "crates/runner/a.rs"]);
    fixture.commit("change the runner");
    assert_eq!(added(&fixture.run(&base, &[])), ["component:runner"]);
}

#[test]
fn rename_labels_both_sides() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.git(&["mv", "crates/cli/x.rs", "crates/runner/x.rs"]);
    fixture.commit("move x");
    assert_eq!(
        added(&fixture.run(&base, &[])),
        ["component:cli", "component:runner"]
    );
}

#[test]
fn deleted_web_file_adds_web_label() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.git(&["rm", "-q", "web/a.ts"]);
    fixture.commit("delete web");
    assert_eq!(added(&fixture.run(&base, &[])), ["component:web"]);
}

#[test]
fn worktree_changes_are_ignored() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", "crates/runner/a.rs"]);
    fixture.commit("change the runner");
    let before = fixture.run(&base, &[]);
    assert_eq!(added(&before), ["component:runner"]);

    fixture.write("web/a.ts", "uncommitted\n");
    fixture.write("crates/cli/x.rs", "staged\n");
    fixture.git(&["add", "crates/cli/x.rs"]);
    fixture.write("crates/cli/new.rs", "untracked\n");
    // the setup file is read at the base too: a working copy the runner refuses does not matter
    fixture.write(
        mintswarm_config::SETUP_FILE,
        &format!("{}unknown_key: 1\n", setup()),
    );
    let after = fixture.run(&base, &[]);
    assert_eq!(after.status.code(), Some(0));
    assert_eq!(after.stdout, before.stdout);
}

#[test]
fn config_is_read_at_base() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.write(".mintswarm/config.yaml", &config("daemon"));
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", ".mintswarm/config.yaml", "crates/runner/a.rs"]);
    fixture.commit("rename the runner component");
    fixture.write(".mintswarm/config.yaml", &config("other"));
    let added = added(&fixture.run(&base, &[]));
    assert!(added.contains(&"component:runner".to_owned()), "{added:?}");
    assert!(!added.contains(&"component:daemon".to_owned()), "{added:?}");
    assert!(!added.contains(&"component:other".to_owned()), "{added:?}");
}

#[test]
fn base_advance_is_not_counted() {
    let fixture = Fixture::new();
    fixture.branch();
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", "crates/runner/a.rs"]);
    fixture.commit("change the runner");
    fixture.git(&["checkout", "-q", "master"]);
    fixture.write("web/a.ts", "advanced\n");
    fixture.git(&["add", "web/a.ts"]);
    let base = fixture.commit("advance the base");
    fixture.git(&["checkout", "-q", "pr"]);
    assert_eq!(added(&fixture.run(&base, &[])), ["component:runner"]);
}

#[test]
fn no_band_leaves_verdict_labels() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", "crates/runner/a.rs"]);
    fixture.commit("change the runner");
    let pr = fixture.labels(
        "pr.json",
        r#"[{"name": "msw-verdict:safe", "color": "ededed"}]"#,
    );
    let repo = fixture.labels("repo.json", r#"[{"name": "msw-verdict:safe"}]"#);
    let changes = changes(&fixture.run_with(&base, &pr, &repo, &[]));
    for key in ["add", "remove", "create"] {
        let names = names(&changes, key);
        assert!(
            !names.iter().any(|name| name.starts_with("msw-verdict:")),
            "{key}: {names:?}"
        );
    }
}

#[test]
fn band_safe_adds_verdict_label() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    let changes = changes(&fixture.run(&base, &["--band", "safe"]));
    assert_eq!(names(&changes, "add"), ["msw-verdict:safe"]);
    assert_eq!(names(&changes, "create"), ["msw-verdict:safe"]);
}

#[test]
fn band_outside_set_is_usage_error() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    for band in ["bogus", "Safe", "likely_safe"] {
        assert_unusable(&fixture.run(&base, &["--band", band]));
    }
}

#[test]
fn malformed_labels_exit_2() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    let good = fixture.labels("good.json", r#"[{"name": "x"}]"#);
    for (i, bad) in ["[", "{}", r#"[{"nom":"x"}]"#, r#"[{"name":3}]"#, "[1]"]
        .iter()
        .enumerate()
    {
        let bad = fixture.labels(&format!("bad{i}.json"), bad);
        assert_unusable(&fixture.run_with(&base, &bad, &good, &[]));
        assert_unusable(&fixture.run_with(&base, &good, &bad, &[]));
    }
}

#[test]
fn unknown_base_exits_2() {
    let fixture = Fixture::new();
    fixture.branch();
    for base in ["0123456789abcdef0123456789abcdef01234567", "master"] {
        assert_unusable(&fixture.run(base, &[]));
    }
}

#[test]
fn explicit_head_commit_is_used() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", "crates/runner/a.rs"]);
    let head = fixture.commit("change the runner");
    fixture.git(&["checkout", "-q", "master"]);
    // the worktree's HEAD is the base, so only the explicit head gives a change
    assert_eq!(added(&fixture.run(&base, &[])), Vec::<String>::new());
    assert_eq!(
        added(&fixture.run(&base, &["--head", &head])),
        ["component:runner"]
    );
    assert_eq!(
        added(&fixture.run(&base, &["--head", "HEAD"])),
        Vec::<String>::new()
    );
}

#[test]
fn unresolvable_head_exits_2() {
    let fixture = Fixture::new();
    let base = fixture.branch();
    let short = &base[..12];
    for head in ["0123456789abcdef0123456789abcdef01234567", "pr", short] {
        assert_unusable(&fixture.run(&base, &["--head", head]));
    }
}

#[test]
fn components_in_the_tracker_mapping_give_the_same_labels() {
    let components = "components:\n  \
                        runner:\n    paths: [\"crates/runner/**\"]\n  \
                        cli:\n    paths: [\"crates/cli/**\"]\n  \
                        web:\n    paths: [\"web/**\"]\n";
    let single = format!(
        "tracker:\n  components: {{ source: labels, label: \"area/{{name}}\" }}\n\
         {components}{PIPELINE}"
    );
    let single = Fixture::with(&[(".mintswarm/config.yaml", &single)]);
    let split = Fixture::with(&[
        (".mintswarm/definitions.yaml", "{}\n"),
        (".mintswarm/repositories/acme--widgets.yaml", components),
        (".mintswarm/settings.yaml", PIPELINE),
        (
            ".mintswarm/mappings/default.yaml",
            "components: { source: labels, label: \"area/{name}\" }\n",
        ),
    ]);
    let mut outputs = Vec::new();
    for fixture in [&single, &split] {
        let base = fixture.branch();
        fixture.write("crates/runner/a.rs", "changed\n");
        fixture.git(&["add", "crates/runner/a.rs"]);
        fixture.commit("change the runner");
        outputs.push(changes(&fixture.run(&base, &[])));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(names(&outputs[1], "add"), ["area/runner"]);
}

#[test]
fn a_bare_template_with_per_name_labels_leaves_other_labels_alone() {
    let text = format!(
        "tracker:\n  components:\n    source: labels\n    label: \"{{name}}\"\n    \
         labels: {{ runner: \"svc:runner\" }}\n{}",
        config("runner")
    );
    let fixture = Fixture::with(&[(".mintswarm/config.yaml", &text)]);
    let base = fixture.branch();
    fixture.write("crates/runner/a.rs", "changed\n");
    fixture.git(&["add", "crates/runner/a.rs"]);
    fixture.commit("change the runner");
    let pr = fixture.labels(
        "pr.json",
        r#"[{"name": "bug"}, {"name": "mintswarm"}, {"name": "web"}, {"name": "runner"}]"#,
    );
    let repo = fixture.labels("repo.json", r#"[{"name": "bug"}]"#);
    let changes = changes(&fixture.run_with(&base, &pr, &repo, &[]));
    assert_eq!(names(&changes, "add"), ["svc:runner"]);
    assert_eq!(names(&changes, "remove"), ["web"]);
}

/// The network clients nothing that links into the binary may name. Each is matched as a part of
/// a name, so `hyper-util` and `tokio-hyper` count as `hyper`.
const NETWORK_CLIENTS: [&str; 3] = ["hyper", "ureq", "octocrab"];

/// The dependencies, by name, that name a network client yet connect only to a local Unix
/// socket: `hyper-util`'s tokio adapter is the connector of `tool job-agent`'s job tools client.
const LOCAL_CONNECTORS: [&str; 1] = ["hyper-util"];

/// Every network client `manifest` lets link into the binary, one line each naming where:
///
/// - the name or the `package` name of a dependency in a [`linked_dependency_tables`] table;
/// - a feature a linked dependency turns on in its `features`;
/// - a string in a value of the top-level `[features]` table.
///
/// Features count because they turn on optional crates, which then link into the binary as any
/// dependency does: `foo = { features = ["ureq"] }` or `default = ["sentry/ureq"]` brings in
/// `ureq` without naming it as a dependency.
fn network_clients(manifest: &toml::Table) -> Vec<String> {
    let named = |text: &str| {
        NETWORK_CLIENTS
            .into_iter()
            .find(|client| text.contains(client))
    };
    let strings = |value: Option<&toml::Value>| -> Vec<String> {
        value
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let mut found = Vec::new();
    for (path, table) in linked_dependency_tables(manifest) {
        for (name, spec) in table {
            let package = spec.get("package").and_then(toml::Value::as_str);
            let local = LOCAL_CONNECTORS.contains(&name.as_str()) && package.is_none();
            for text in std::iter::once(name.as_str())
                .chain(package)
                .filter(|_| !local)
            {
                if let Some(client) = named(text) {
                    found.push(format!("[{path}] {name}: {text} names {client}"));
                }
            }
            for feature in strings(spec.get("features")) {
                if let Some(client) = named(&feature) {
                    found.push(format!("[{path}] {name}: feature {feature} names {client}"));
                }
            }
        }
    }
    if let Some(features) = manifest.get("features") {
        let features = features.as_table().expect("`features` is a table");
        for (feature, enables) in features {
            for enabled in strings(Some(enables)) {
                if let Some(client) = named(&enabled) {
                    found.push(format!("[features] {feature}: {enabled} names {client}"));
                }
            }
        }
    }
    found
}

/// The dependency tables of `manifest` that link into the binary, each with its path in the
/// manifest: `dependencies` and `build-dependencies`, at the top and under every
/// `target.<cfg>`. `dev-dependencies`, which only tests and examples build, are left out.
fn linked_dependency_tables(manifest: &toml::Table) -> Vec<(String, &toml::Table)> {
    const LINKED: [&str; 2] = ["dependencies", "build-dependencies"];
    let mut tables = Vec::new();
    for key in LINKED {
        if let Some(table) = manifest.get(key) {
            let table = table.as_table().expect("a dependency table is a table");
            tables.push((key.to_owned(), table));
        }
    }
    if let Some(targets) = manifest.get("target") {
        let targets = targets.as_table().expect("`target` is a table");
        for (cfg, target) in targets {
            let target = target.as_table().expect("a target is a table");
            for key in LINKED {
                if let Some(table) = target.get(key) {
                    let table = table.as_table().expect("a dependency table is a table");
                    tables.push((format!("target.{cfg}.{key}"), table));
                }
            }
        }
    }
    tables
}

/// `tool glossary propose` reaches GitHub through `mintswarm-github`, and the dependency tools'
/// transport is built on `reqwest`, so the manifest has both; `tool pr-labels` itself uses no
/// network client. The manifest, parsed as TOML, lets no other link into the binary, as
/// [`network_clients`] reads it: by a dependency's name, its `package` or the features it turns
/// on, in `dependencies` and `build-dependencies` at the top and under every `target.<cfg>`, or by
/// the `[features]` table. Only `dev-dependencies` may name one, since only tests build them, and
/// [`LOCAL_CONNECTORS`], which reach no network.
#[test]
fn pr_labels_uses_no_network_dependency() {
    // gate-inputs: none
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = fs::read_to_string(dir.join("Cargo.toml")).expect("the manifest is read");
    let manifest: toml::Table = toml::from_str(&text).expect("the manifest is TOML");
    let tables = linked_dependency_tables(&manifest);
    assert!(
        tables.iter().any(|(path, _)| path == "dependencies"),
        "the manifest has no [dependencies]"
    );
    let found = network_clients(&manifest);
    assert!(found.is_empty(), "{found:#?}");
    let source =
        fs::read_to_string(dir.join("src/tool/pr_labels.rs")).expect("the tool's source is read");
    for name in ["mintswarm_github", "reqwest", "hyper", "ureq", "octocrab"] {
        assert!(!source.contains(name), "{name}");
    }
}
