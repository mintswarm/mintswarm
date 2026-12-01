//! `mintswarm-runner tool check sync` on the fixtures under `fixtures/check-sync/`, written to a
//! temporary directory with a conventions file built from the quoted rules and a runner tree: the
//! clean tree prints its resolved lines with exit 0, each broken condition gives its finding with
//! exit 1, and unusable arguments give exit 2, an empty stdout and one stderr line.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use mintswarm_rules::output::{CONTENT_RULE, EXPECTED_RULE, RULES};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// Each committed fixture, by its path under `fixtures/check-sync/` and in the tree.
const FIXTURES: [(&str, &str); 7] = [
    (
        "stages/plan.md",
        include_str!("fixtures/check-sync/stages/plan.md"),
    ),
    (
        "stages/README.md",
        include_str!("fixtures/check-sync/stages/README.md"),
    ),
    (
        "stages/fragments/shared.md",
        include_str!("fixtures/check-sync/stages/fragments/shared.md"),
    ),
    (
        "agents/msw-plan.md",
        include_str!("fixtures/check-sync/agents/msw-plan.md"),
    ),
    (
        "workspace.toml",
        include_str!("fixtures/check-sync/workspace.toml"),
    ),
    (
        "toolchain.toml",
        include_str!("fixtures/check-sync/toolchain.toml"),
    ),
    (
        "dockerignore",
        include_str!("fixtures/check-sync/dockerignore"),
    ),
];

/// The arguments of the check on the tree, relative to its directory.
const ARGS: [&str; 15] = [
    "sync",
    "--stages",
    "conventions.md",
    "--stage-dir",
    "stages",
    "--agents",
    "agents",
    "--runner-sources",
    "runner",
    "--cargo-toml",
    "workspace.toml",
    "--toolchain",
    "toolchain.toml",
    "--dockerignore",
    "dockerignore",
];

/// The resolved lines of the clean tree.
const RESOLVED: &str = "agents generator gen.py\n\
                        dockerignore includes Cargo.toml\n\
                        dockerignore includes crates\n\
                        dockerignore includes tools\n";

/// The fixtures, the conventions file and a runner tree, written to a temporary directory.
struct Tree {
    dir: TempDir,
}

impl Tree {
    fn new() -> Tree {
        let dir = TempDir::new().expect("a temporary directory");
        let tree = Tree { dir };
        for (path, text) in FIXTURES {
            tree.write(path, text);
        }
        let mut conventions = String::from("# Stage conventions\n\n");
        for rule in RULES
            .iter()
            .map(|(_, rule)| *rule)
            .chain([CONTENT_RULE, EXPECTED_RULE])
        {
            conventions.push_str(rule);
            conventions.push_str("\n\n");
        }
        tree.write("conventions.md", &conventions);
        tree.write("runner/src/lib.rs", "//! A runner.\n\npub fn run() {}\n");
        tree
    }

    fn path(&self, path: &str) -> std::path::PathBuf {
        self.dir.path().join(path)
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the directory is made");
        fs::write(path, text).expect("the file is written");
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).expect("the file is read")
    }

    /// The file at `path` with `from` replaced by `to`, which it must hold.
    fn edit(&self, path: &str, from: &str, to: &str) {
        let text = self.read(path);
        assert!(text.contains(from), "{path} holds {from:?}");
        self.write(path, &text.replacen(from, to, 1));
    }

    /// The check run on the tree.
    fn check(&self) -> Output {
        run_in(self.dir.path(), &ARGS)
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

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

/// Exit 1 with a finding of `condition` that holds `text` on stdout.
fn assert_finding(output: &Output, condition: &str, text: &str) {
    let out = stdout(output);
    assert_eq!(output.status.code(), Some(1), "{out}");
    assert!(
        out.lines()
            .any(|line| line.starts_with(&format!("{condition}: ")) && line.contains(text)),
        "a {condition} finding holding {text:?}: {out}"
    );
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
fn the_clean_tree_prints_its_resolved_lines_with_exit_0() {
    let output = Tree::new().check();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}{}",
        stdout(&output),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout(&output), RESOLVED);
    assert!(output.stderr.is_empty());
}

#[test]
fn an_altered_quoted_rule_is_a_rules_finding() {
    let tree = Tree::new();
    let (name, rule) = RULES[0];
    let words: Vec<&str> = rule.split(' ').collect();
    tree.edit("conventions.md", rule, &words[1..].join(" "));
    assert_finding(&tree.check(), "rules", name);
}

#[test]
fn a_changed_agent_line_is_an_agents_finding() {
    let tree = Tree::new();
    tree.edit(
        "agents/msw-plan.md",
        "You plan one issue.",
        "You plan two issues.",
    );
    let output = tree.check();
    assert_finding(&output, "agents", "line 10 differs");
    assert!(
        stdout(&output).contains("agents generator gen.py"),
        "the generator still resolves"
    );
}

#[test]
fn a_header_naming_other_sources_is_an_agents_finding() {
    let tree = Tree::new();
    tree.edit("agents/msw-plan.md", " and stages/fragments/shared.md", "");
    let output = tree.check();
    assert_finding(&output, "agents", "line 2 is not");
    assert!(
        !stdout(&output).contains("agents generator"),
        "no generator"
    );
}

#[test]
fn a_missing_agent_is_an_agents_finding() {
    let tree = Tree::new();
    fs::remove_file(tree.path("agents/msw-plan.md")).expect("the agent is removed");
    assert_finding(&tree.check(), "agents", "stage plan has no msw-plan.md");
}

#[test]
fn an_agent_without_a_stage_is_an_agents_finding() {
    let tree = Tree::new();
    tree.write("agents/msw-review.md", &tree.read("agents/msw-plan.md"));
    assert_finding(&tree.check(), "agents", "no stage review");
}

#[test]
fn a_fragment_no_stage_includes_is_a_stages_finding() {
    let tree = Tree::new();
    tree.write("stages/fragments/unused.md", "## Unused\n");
    assert_finding(
        &tree.check(),
        "stages",
        "fragment `unused` is included by no stage",
    );
}

#[test]
fn a_stage_whose_name_differs_from_its_file_is_a_stages_finding() {
    let tree = Tree::new();
    tree.edit("stages/plan.md", "name: plan", "name: design");
    assert_finding(&tree.check(), "stages", "does not match the file name");
}

#[test]
fn a_runner_file_implementing_a_tracker_trait_is_a_sources_finding() {
    let tree = Tree::new();
    // Assembled here so that this file, which the live check scans, does not hold the phrase.
    let source = concat!("impl ", "Reactions", " for", " Tracker {}\n");
    tree.write("runner/src/tracker/reactions.rs", source);
    let output = tree.check();
    assert_finding(&output, "sources", "Reactions");
    assert!(
        stdout(&output).contains("src/tracker/reactions.rs"),
        "names the path relative to the directory"
    );
}

#[test]
fn a_runner_tree_without_rust_sources_is_a_sources_finding() {
    let tree = Tree::new();
    fs::remove_file(tree.path("runner/src/lib.rs")).expect("the source is removed");
    tree.write("runner/README.md", "A runner.\n");
    assert_finding(&tree.check(), "sources", "holds no .rs file");
}

#[test]
fn a_rust_version_other_than_the_channel_is_a_manifest_finding() {
    let tree = Tree::new();
    tree.edit("toolchain.toml", "channel = \"1.89\"", "channel = \"1.90\"");
    assert_finding(&tree.check(), "manifest", "differs from channel");
}

#[test]
fn a_manifest_without_members_is_a_manifest_finding() {
    let tree = Tree::new();
    tree.edit(
        "workspace.toml",
        "members = [\"crates/core\", \"crates/app\", \"tools\"]\n",
        "",
    );
    assert_finding(&tree.check(), "manifest", "lacks workspace.members");
}

#[test]
fn a_member_with_no_inclusion_is_a_dockerignore_finding() {
    let tree = Tree::new();
    tree.edit("dockerignore", "!tools/\n", "");
    assert_finding(&tree.check(), "dockerignore", "workspace member tools");
}

#[test]
fn a_first_rule_other_than_star_is_a_dockerignore_finding() {
    let tree = Tree::new();
    tree.edit("dockerignore", "*\n", "**/build\n");
    assert_finding(&tree.check(), "dockerignore", "the first rule is");
}

#[test]
fn argument_refusals_are_unusable() {
    let tree = Tree::new();
    let dir = tree.dir.path();
    assert_unusable(
        &run_in(dir, &ARGS[..ARGS.len() - 2]),
        "check sync: missing --dockerignore; usage: mintswarm-runner tool check sync ",
    );
    let mut unknown = ARGS.to_vec();
    unknown.push("--all");
    assert_unusable(
        &run_in(dir, &unknown),
        "check sync: unknown argument \"--all\"; ",
    );
    let mut absent = ARGS.to_vec();
    absent[6] = "absent";
    assert_unusable(&run_in(dir, &absent), "check sync: cannot read ");
}
