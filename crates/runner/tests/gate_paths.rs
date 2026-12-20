//! `mintswarm-runner tool gate-paths --worktree DIR --setup FILE --location DIR` in temporary git repositories,
//! with an untracked setup file whose locations are at `.mintswarm`: findings from the config in
//! the working tree and the scripts at `HEAD` on stdout with exit 1, exit 0 with an empty stdout
//! when there are none, uncommitted config edits seen and uncommitted script edits unseen, the
//! members of a real Cargo workspace, and unusable input checked by exit code, an empty stdout
//! and one `gate-paths: ` line on stderr starting with the tool's own words, never by foreign
//! wording.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}\n\
                        pipeline:\n  \
                          plan:\n    approval:\n      mode: human\n      \
                            limits: { files: 10, lines: 500, new_files: 3 }\n  \
                          plan-review: { max_rounds: 3 }\n  \
                          design-review: { max_rounds: 3 }\n  \
                          decomposition-review: { max_rounds: 3 }\n  \
                          review: { max_rounds: 5 }\n  \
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

/// The setup file, untracked in the repository and excluded.
const SETUP: &str = ".mintswarm/dogfood/project-setup.yaml";

/// The location directory the setup file names.
const LOCATION: &str = ".mintswarm";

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

/// The repository `repo` in a temporary directory, with the config at `.mintswarm/config.yaml`
/// and two scripts, one Python and one shell load site each, committed, and the setup file
/// untracked and excluded.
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
        fixture.write(
            "tools/a.py",
            "import importlib.util\n\
             spec = importlib.util.spec_from_file_location(\"b\", \"lib/b.py\")\n",
        );
        fixture.write("tools/a.sh", "set -eu\nsource lib/common.sh\n");
        fixture.write("lib/b.py", "\n");
        fixture.write("lib/common.sh", "\n");
        fixture.commit_all();
        fixture.write(".git/info/exclude", &format!("/{SETUP}\n"));
        fixture.write(SETUP, &setup(LOCATION));
        fixture
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("repo")
    }

    /// The config file in the working tree.
    fn config(&self) -> PathBuf {
        self.dir().join(LOCATION).join("config.yaml")
    }

    /// Writes `text` to the config file in the working tree.
    fn set_config(&self, text: &str) {
        self.write(".mintswarm/config.yaml", text);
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

    /// The tool run in the repository with `--setup` and `--location` naming the setup file
    /// and its location.
    fn run_config(&self) -> Output {
        self.run(&["--setup", SETUP, "--location", LOCATION])
    }
}

/// The tool run in `dir` with `args`.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "gate-paths", "--worktree", "."])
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

/// The target of the warnings `cargo metadata` raises.
const CHECKOUT: &str = "mintswarm_runner::tool::gate_select::checkout";

/// The one warning of a run whose `cargo metadata` failed, and the output without its line: the
/// first line of stderr is a JSON object at warn from [`CHECKOUT`], and one line follows it.
fn cargo_warning(output: Output) -> (Value, Output) {
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    let (first, rest) = stderr.split_once('\n').expect("a first line");
    let warning: Value = serde_json::from_str(first).unwrap_or_else(|_| panic!("{stderr}"));
    assert_eq!(warning["level"], "WARN", "{stderr}");
    assert_eq!(warning["target"], CHECKOUT, "{stderr}");
    assert_eq!(warning["message"], "cargo metadata failed", "{stderr}");
    let stderr = rest.as_bytes().to_vec();
    (warning, Output { stderr, ..output })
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
fn an_uncommitted_config_edit_changes_the_result() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.set_config(&config(""));
    assert_eq!(findings(&fixture.run_config()), UNCOVERED);
    fixture.commit_all();
    fixture.set_config(&config(", \"lib/**\""));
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
    let (_, output) = cargo_warning(fixture.run_config());
    assert_unusable(&output, "cargo metadata");
    let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
    assert!(!stderr.contains("--checkout"), "{stderr}");
}

/// The warning of a run that must not hold `secret` anywhere on its stderr, and its `stderr`
/// field, which must not be empty.
fn assert_no_secret(output: Output, secret: &str) -> String {
    let all = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!all.contains(secret), "{all}");
    let (warning, output) = cargo_warning(output);
    assert_unusable(&output, "cargo metadata");
    let cause = warning["stderr"].as_str().expect("cargo's stderr");
    assert!(!cause.is_empty(), "{warning}");
    cause.to_owned()
}

#[test]
fn a_warning_holds_no_token_that_cargo_quotes() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.write("Cargo.toml", "[workspace]\nmembers = []\n");
    // Unclosed, so that the config does not parse.
    fixture.write(
        ".cargo/config.toml",
        "[registry]\ntoken = \"made-up-token\n",
    );
    fixture.commit_all();
    let cause = assert_no_secret(fixture.run_config(), "made-up-token");
    assert!(cause.contains(".cargo/config.toml"), "{cause}");
}

/// A manifest whose one dependency `a` is `dependency`.
fn depending_on(dependency: &str) -> String {
    format!(
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\na = {dependency}\n"
    )
}

/// Cargo refuses `manifest`, with `cargo_config` as the checkout's Cargo config, and the warning
/// holds neither the made-up token nor the host the two files name, and names the manifest.
#[track_caller]
fn assert_values_left_out(manifest: &str, cargo_config: Option<&str>) {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    fixture.write("Cargo.toml", manifest);
    fixture.write("src/lib.rs", "\n");
    if let Some(cargo_config) = cargo_config {
        fixture.write(".cargo/config.toml", cargo_config);
    }
    fixture.commit_all();
    let output = fixture.run_config();
    let all = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!all.contains("example.invalid"), "{all}");
    assert_no_secret(output, "made-up-token");
    let warning: Value = serde_json::from_str(all.lines().next().expect("a line")).expect("JSON");
    let named = warning["manifest"].as_str().expect("the manifest");
    assert!(named.ends_with("Cargo.toml"), "{all}");
}

#[test]
fn a_warning_holds_no_token_of_a_url() {
    // The port is no number, so that Cargo refuses the URL and repeats it.
    assert_values_left_out(
        &depending_on("{ git = \"https://user:made-up-token@example.invalid:port/a\" }"),
        None,
    );
}

#[test]
fn a_warning_holds_no_token_of_a_url_without_a_scheme() {
    assert_values_left_out(
        &depending_on("{ git = \"x-access-token:made-up-token@example.invalid/acme/a\" }"),
        None,
    );
}

#[test]
fn a_warning_holds_no_token_of_an_scp_like_url() {
    assert_values_left_out(
        &depending_on("{ git = \"user:made-up-token@example.invalid:acme/a\" }"),
        None,
    );
}

#[test]
fn a_warning_holds_no_token_of_a_registry_index() {
    assert_values_left_out(
        &depending_on("{ version = \"1\", registry = \"foo\" }"),
        Some("[registries.foo]\nindex = \"user:made-up-token@example.invalid/x\"\n"),
    );
}

#[test]
fn a_warning_holds_no_token_after_a_space_or_a_quote_in_a_url() {
    for mark in [" ", "'", "`", "\\\"", "\\n"] {
        assert_values_left_out(
            &depending_on(&format!(
                "{{ git = \"https://user:x{mark}made-up-token@example.invalid:port/a\" }}"
            )),
            None,
        );
    }
}

#[test]
fn a_warning_holds_no_edition_that_cargo_repeats() {
    assert_values_left_out(
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"made-up-token\"\n",
        None,
    );
}

#[test]
fn a_warning_holds_no_path_of_a_missing_member_that_cargo_repeats() {
    assert_values_left_out("[workspace]\nmembers = [\"made-up-token\"]\n", None);
}

#[test]
fn relative_values_are_read_from_the_working_directory() {
    let fixture = Fixture::new(&config(", \"lib/**\""));
    let output = run_in(
        &fixture.dir().join("tools"),
        &[
            "--setup",
            &format!("../{SETUP}"),
            "--location",
            "../.mintswarm",
        ],
    );
    assert_eq!(stdout(&output), "");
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
fn a_missing_setup_file_is_unusable() {
    let fixture = Fixture::new(&config(""));
    let setup = fixture.dir().join(SETUP);
    fs::remove_file(&setup).expect("the setup file is removed");
    let shown = setup.to_str().expect("a UTF-8 path");
    assert_unusable(
        &fixture.run(&["--setup", shown, "--location", LOCATION]),
        &format!("cannot read {shown}: no such file"),
    );
}

#[test]
fn a_setup_location_other_than_the_location_given_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.write(SETUP, &setup("factory"));
    assert_unusable(&fixture.run_config(), "the definitions location is at ");
}

#[test]
fn a_location_outside_the_worktree_is_unusable() {
    let fixture = Fixture::new(&config(""));
    assert_unusable(
        &fixture.run(&["--setup", SETUP, "--location", ".."]),
        "--location ",
    );
}

#[test]
fn invalid_yaml_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.set_config("gates: [unclosed\n");
    assert_unusable(
        &fixture.run_config(),
        "config: .mintswarm/config.yaml at the working tree is not valid YAML",
    );
}

#[test]
fn a_config_that_is_not_utf8_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fs::write(fixture.config(), b"\xff\n").expect("the config is written");
    assert_unusable(
        &fixture.run_config(),
        "config: .mintswarm/config.yaml at the working tree is not UTF-8",
    );
}

#[test]
fn a_schema_failure_is_unusable() {
    let fixture = Fixture::new(&config(""));
    fixture.set_config(&format!("{PIPELINE}bogus: 1\n"));
    assert_unusable(
        &fixture.run_config(),
        "config: the project config at the working tree does not load: ",
    );
}

#[test]
fn argument_refusals_are_unusable() {
    let fixture = Fixture::new(&config(""));
    let usage =
        "usage: mintswarm-runner tool gate-paths --worktree DIR --setup FILE --location DIR";
    assert_unusable(
        &fixture.run(&[]),
        &format!("missing --setup, --location; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--setup", SETUP]),
        &format!("missing --location; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--setup"]),
        &format!("--setup needs a value; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--setup", SETUP, "--location"]),
        &format!("--location needs a value; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--setup", SETUP, "--setup", SETUP, "--location", LOCATION]),
        &format!("--setup given twice; {usage}"),
    );
    assert_unusable(
        &fixture.run(&["--setup", SETUP, "--location", LOCATION, "--all"]),
        &format!("unknown argument \"--all\"; {usage}"),
    );
}

#[test]
fn the_config_flag_is_refused() {
    let fixture = Fixture::new(&config(""));
    let usage =
        "usage: mintswarm-runner tool gate-paths --worktree DIR --setup FILE --location DIR";
    assert_unusable(
        &fixture.run(&["--config", ".mintswarm/config.yaml"]),
        &format!("unknown argument \"--config\"; {usage}"),
    );
}

#[test]
fn a_directory_outside_a_repository_is_unusable() {
    let fixture = Fixture::new(&config(""));
    let dir = TempDir::new().expect("a temporary directory");
    let setup = fixture.dir().join(SETUP);
    let location = fixture.dir().join(LOCATION);
    assert_unusable(
        &run_in(
            dir.path(),
            &[
                "--setup",
                setup.to_str().expect("a UTF-8 path"),
                "--location",
                location.to_str().expect("a UTF-8 path"),
            ],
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
    let setup = fixture.dir().join(SETUP);
    let location = fixture.dir().join(LOCATION);
    assert_unusable(
        &run_in(
            dir.path(),
            &[
                "--setup",
                setup.to_str().expect("a UTF-8 path"),
                "--location",
                location.to_str().expect("a UTF-8 path"),
            ],
        ),
        "HEAD is not a commit",
    );
}
