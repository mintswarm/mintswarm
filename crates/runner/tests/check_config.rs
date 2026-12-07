//! `mintswarm-runner tool check config` on the fixture pair under `fixtures/check-config/` and on
//! variants of it written to a temporary directory: the valid pair prints its resolved lines with
//! exit 0, each broken condition gives its finding with exit 1, a changed value changes its
//! resolved line, and unusable arguments give exit 2, an empty stdout and one stderr line in the
//! tool's own words.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

const CONFIG: &str = include_str!("fixtures/check-config/config.yaml");
const SETUP: &str = include_str!("fixtures/check-config/setup.yaml");

/// The resolved lines of the valid pair.
const RESOLVED: &str = "action approve_plan people issue_owner apps -\n\
                        action approve_design people issue_owner apps -\n\
                        action approve_decomposition people issue_owner apps -\n\
                        action approve_pr people codeowners apps -\n\
                        action merge people none apps acme-merger\n\
                        work_branch acme--app trunk\n\
                        definitions_in_tree yes\n\
                        decision_tracker acme--app\n\
                        memories_branch acme-memories\n";

/// A config and a setup written to a temporary directory.
struct Pair {
    dir: TempDir,
}

impl Pair {
    fn new(config: &str, setup: &str) -> Pair {
        let dir = TempDir::new().expect("a temporary directory");
        fs::write(dir.path().join("config.yaml"), config).expect("the config is written");
        fs::write(dir.path().join("setup.yaml"), setup).expect("the setup is written");
        Pair { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The check run on the pair, by paths relative to the directory.
    fn check(&self) -> Output {
        run_in(
            self.dir.path(),
            &["config", "--config", "config.yaml", "--setup", "setup.yaml"],
        )
    }
}

/// `tool check` run in `dir` with `args`.
fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "check"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("mintswarm-runner runs")
}

/// `text` with `from` replaced by `to`, which the fixture must hold.
fn edit(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "the fixture holds {from:?}");
    text.replace(from, to)
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

/// Exit 1 with a finding of `condition` on stdout.
fn assert_finding(output: &Output, condition: &str) {
    let out = stdout(output);
    assert_eq!(output.status.code(), Some(1), "{out}");
    assert!(
        out.lines()
            .any(|line| line.starts_with(&format!("{condition}: "))),
        "a {condition} finding: {out}"
    );
}

/// Exit 0 with no finding, and the resolved lines of the valid pair with `from` replaced by `to`.
fn assert_resolved(output: &Output, from: &str, to: &str) {
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout(output), edit(RESOLVED, from, to));
}

/// Exit 2, nothing on stdout and one line on stderr starting with `ours`.
fn assert_unusable(output: &Output, ours: &str) {
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty(), "stdout is empty");
    let stderr = String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8");
    assert_eq!(stderr.lines().count(), 1, "one line: {stderr}");
    assert!(stderr.starts_with(ours), "{stderr}");
}

#[test]
fn the_valid_pair_prints_its_resolved_lines_with_exit_0() {
    let output = Pair::new(CONFIG, SETUP).check();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), RESOLVED);
    assert!(output.stderr.is_empty());
}

#[test]
fn absolute_paths_are_read_as_given() {
    let pair = Pair::new(CONFIG, SETUP);
    let elsewhere = TempDir::new().expect("a temporary directory");
    let config = pair.path("config.yaml");
    let setup = pair.path("setup.yaml");
    let output = run_in(
        elsewhere.path(),
        &[
            "config",
            "--setup",
            setup.to_str().expect("a UTF-8 path"),
            "--config",
            config.to_str().expect("a UTF-8 path"),
        ],
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), RESOLVED);
}

#[test]
fn a_config_that_is_not_yaml_is_a_config_finding() {
    assert_finding(&Pair::new("tracker: [unclosed\n", SETUP).check(), "config");
}

#[test]
fn an_approval_row_naming_an_app_is_a_config_finding() {
    let config = edit(
        CONFIG,
        "approve_plan:          { people: issue_owner, apps: [] }",
        "approve_plan:          { people: issue_owner, apps: [acme-merger] }",
    );
    let output = Pair::new(&config, SETUP).check();
    assert_finding(&output, "config");
    assert!(!stdout(&output).contains("action "), "no trust rows");
}

#[test]
fn a_missing_label_is_a_labels_finding() {
    let config = edit(CONFIG, "    label: \"acme-plan:{option}\"\n", "");
    assert_finding(&Pair::new(&config, SETUP).check(), "labels");
}

#[test]
fn a_label_without_its_option_is_a_labels_finding() {
    let config = edit(CONFIG, "\"acme-decomp:{option}\"", "\"acme-decomp\"");
    assert_finding(&Pair::new(&config, SETUP).check(), "labels");
}

#[test]
fn a_gate_command_without_a_base_activity_is_an_activity_finding() {
    let config = edit(CONFIG, "\"cargo test\"", "\"frobnicate --now\"");
    let output = Pair::new(&config, SETUP).check();
    assert_finding(&output, "activity");
    assert!(
        stdout(&output).contains("activity: test: "),
        "names the gate"
    );
}

#[test]
fn no_gates_is_an_activity_finding() {
    let start = CONFIG.find("    run:\n").expect("the fixture has gates");
    let config = format!("{}    run: []\n", &CONFIG[..start]);
    assert_finding(&Pair::new(&config, SETUP).check(), "activity");
}

#[test]
fn a_decision_tracker_outside_the_trackers_is_a_setup_finding() {
    let setup = edit(
        SETUP,
        "decision_tracker: acme--app",
        "decision_tracker: acme--other",
    );
    let output = Pair::new(CONFIG, &setup).check();
    assert_finding(&output, "setup");
    assert!(!stdout(&output).contains("work_branch "), "no setup lines");
}

#[test]
fn a_setup_that_is_not_yaml_is_a_setup_finding() {
    assert_finding(&Pair::new(CONFIG, "project: [unclosed\n").check(), "setup");
}

#[test]
fn a_changed_merge_app_changes_its_line() {
    let config = edit(CONFIG, "apps: [acme-merger]", "apps: [acme-lander]");
    assert_resolved(
        &Pair::new(&config, SETUP).check(),
        "apps acme-merger",
        "apps acme-lander",
    );
}

#[test]
fn a_changed_work_branch_changes_its_line() {
    let setup = SETUP.replace("trunk", "main");
    assert_resolved(
        &Pair::new(CONFIG, &setup).check(),
        "acme--app trunk",
        "acme--app main",
    );
}

#[test]
fn definitions_off_the_work_branch_are_not_in_tree() {
    let setup = edit(
        SETUP,
        "definitions: { repo: acme/app, ref: trunk",
        "definitions: { repo: acme/app, ref: acme-definitions",
    );
    assert_resolved(
        &Pair::new(CONFIG, &setup).check(),
        "definitions_in_tree yes",
        "definitions_in_tree no",
    );
}

#[test]
fn a_changed_decision_tracker_changes_its_line() {
    let setup = edit(
        &edit(
            SETUP,
            "  - { tracker_key: acme--app, repo: acme/app }\n",
            "  - { tracker_key: acme--app, repo: acme/app }\n  \
               - { tracker_key: acme--decisions, repo: acme/decisions }\n",
        ),
        "decision_tracker: acme--app",
        "decision_tracker: acme--decisions",
    );
    assert_resolved(
        &Pair::new(CONFIG, &setup).check(),
        "decision_tracker acme--app",
        "decision_tracker acme--decisions",
    );
}

#[test]
fn a_changed_memories_branch_changes_its_line() {
    let setup = edit(SETUP, "branch: acme-memories", "branch: acme-notes");
    assert_resolved(
        &Pair::new(CONFIG, &setup).check(),
        "memories_branch acme-memories",
        "memories_branch acme-notes",
    );
}

/// The sign-off line of the `contributions.cla` block [`with_cla`] appends.
const CLA_LINE: &str = "I have read the Acme CLA 2.0 and agree to its terms.";

/// The `cla` resolved line of the block [`with_cla`] appends.
const CLA_RESOLVED: &str = "cla CLA.md 2.0 logins octocat trailers -\n";

/// The fixture config with a `contributions.cla` block whose newest line is `line`.
fn with_cla(line: &str) -> String {
    format!(
        "{CONFIG}contributions:\n  cla:\n    document: CLA.md\n    versions:\n      \
         - {{ version: \"1.0\", line: \"I agree to Acme CLA 1.0.\", \
         published_at: \"2026-01-01T00:00:00Z\" }}\n      \
         - {{ version: \"2.0\", line: {line:?}, published_at: \"2026-06-01T00:00:00Z\" }}\n    \
         exempt: {{ logins: [octocat] }}\n"
    )
}

#[test]
fn a_document_holding_the_newest_line_resolves_the_cla() {
    let pair = Pair::new(&with_cla(CLA_LINE), SETUP);
    fs::write(pair.path("CLA.md"), format!("# CLA\n\n  {CLA_LINE}\r\n")).expect("written");
    let output = pair.check();
    let merge = "action merge people none apps acme-merger\n";
    assert_resolved(&output, merge, &format!("{merge}{CLA_RESOLVED}"));
}

#[test]
fn a_document_without_the_newest_line_is_a_cla_finding() {
    let pair = Pair::new(&with_cla(CLA_LINE), SETUP);
    fs::write(pair.path("CLA.md"), "# CLA\n\nI agree to Acme CLA 1.0.\n").expect("written");
    let output = pair.check();
    assert_finding(&output, "cla");
    assert!(stdout(&output).contains(CLA_RESOLVED), "the cla line");
}

#[test]
fn a_missing_document_is_a_cla_finding() {
    let output = Pair::new(&with_cla(CLA_LINE), SETUP).check();
    assert_finding(&output, "cla");
}

#[test]
fn a_cla_line_without_its_version_is_a_config_finding() {
    let pair = Pair::new(&with_cla("I have read the Acme CLA."), SETUP);
    fs::write(pair.path("CLA.md"), "I have read the Acme CLA.\n").expect("written");
    let output = pair.check();
    assert_finding(&output, "config");
    assert!(
        !stdout(&output).lines().any(|line| line.starts_with("cla ")),
        "no cla line"
    );
}

#[test]
fn a_config_without_contributions_resolves_no_cla_line() {
    let output = Pair::new(CONFIG, SETUP).check();
    assert!(
        !stdout(&output).lines().any(|line| line.starts_with("cla")),
        "no cla line"
    );
}

#[test]
fn argument_refusals_are_unusable() {
    let pair = Pair::new(CONFIG, SETUP);
    let dir = pair.dir.path();
    let usage = "usage: mintswarm-runner tool check config --config FILE --setup FILE";
    assert_unusable(
        &run_in(dir, &["config", "--config", "config.yaml"]),
        &format!("check config: missing --setup; {usage}"),
    );
    assert_unusable(
        &run_in(dir, &["config"]),
        &format!("check config: missing --config, --setup; {usage}"),
    );
    assert_unusable(
        &run_in(
            dir,
            &[
                "config",
                "--config",
                "config.yaml",
                "--config",
                "config.yaml",
                "--setup",
                "setup.yaml",
            ],
        ),
        &format!("check config: --config given twice; {usage}"),
    );
    assert_unusable(
        &run_in(dir, &["config", "--config", "config.yaml", "--setup"]),
        &format!("check config: --setup needs a value; {usage}"),
    );
    assert_unusable(
        &run_in(
            dir,
            &[
                "config",
                "--config",
                "config.yaml",
                "--setup",
                "setup.yaml",
                "--all",
            ],
        ),
        "check config: unknown argument \"--all\"; ",
    );
    assert_unusable(
        &run_in(
            dir,
            &["config", "--config", "absent.yaml", "--setup", "setup.yaml"],
        ),
        "check config: cannot read ",
    );
}

#[test]
fn a_missing_or_unknown_check_is_unusable() {
    let dir = TempDir::new().expect("a temporary directory");
    assert_unusable(&run_in(dir.path(), &[]), "check: names no check; ");
    assert_unusable(
        &run_in(dir.path(), &["frobnicate"]),
        "check: unknown check \"frobnicate\"; ",
    );
}
