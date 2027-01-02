//! `mintswarm-runner tool glossary --worktree DIR changes`, run as the built binary on temporary
//! repositories: the JSON listing of an artefact's glossary changes against the glossary at a base
//! commit, for each status, and the refusals. Failures are checked by exit code and the
//! `glossary: ` prefix, never by an error's wording.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A repository with one commit holding `files`, and its commit id.
struct Repo {
    dir: TempDir,
    base: String,
}

impl Repo {
    fn new(files: &[(&str, &str)]) -> Repo {
        let dir = TempDir::new().expect("a temporary directory");
        let repo = Repo {
            dir,
            base: String::new(),
        };
        repo.git(&["init", "-q", "-b", "work"]);
        for (path, text) in files {
            let path = repo.path().join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
            fs::write(path, text).expect("written");
        }
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "--allow-empty", "-m", "base"]);
        let base = repo.git(&["rev-parse", "HEAD"]);
        Repo { base, ..repo }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Runs git in the repository with a fixed identity; its trimmed stdout.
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
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim()
            .to_owned()
    }

    /// `tool glossary --worktree <repo> changes` with `args`.
    fn changes(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "glossary", "--worktree"])
            .arg(self.path())
            .arg("changes")
            .args(args)
            .current_dir(self.path())
            .env_remove("GIT_DIR")
            .env_remove("MSW_TOKEN")
            .output()
            .expect("mintswarm-runner runs")
    }

    /// The listing of `artefact`, written to the worktree, against the base.
    fn listing(&self, artefact: &str) -> Value {
        fs::write(self.path().join("artefact.md"), artefact).expect("written");
        let output = self.changes(&["--changes-from", "artefact.md", "--base", &self.base]);
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        serde_json::from_slice(&output.stdout).expect("stdout is JSON")
    }
}

/// A plan whose frontmatter `glossary` key is `glossary`.
fn plan(glossary: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: plan\nquestions: []\nreason: \"\"\n\
         footprint: {{files: [a.md], estimated_lines: 1, production_lines: 1}}\n\
         size: {{value: XS, reasons: [One line.]}}\nglossary: {glossary}\n---\n# Plan: x\n\nOne line.\n"
    )
}

/// The glossary at the base: `bee` and `keeper`.
const GLOSSARY: &str = "terms:\n  \
    - {term: bee, definition: Pushes., kind: project, aliases: [the bee], see: [keeper], not: [steward], replaces: [drone]}\n  \
    - {term: keeper, definition: Merges., kind: project}\n";

fn status(listing: &Value) -> &str {
    listing["status"].as_str().expect("a status")
}

#[test]
fn a_plan_that_proposes_nothing_lists_none() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    let listing = repo.listing(&plan("{terms: [], remove: []}"));
    assert_eq!(
        listing,
        json!({"status": "none", "adds": [], "changes": [], "removes": []})
    );
}

#[test]
fn adds_changes_and_removes_are_listed_in_their_order() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    let listing = repo.listing(&plan(
        "{terms: [{term: floor, definition: The rules., kind: domain}, \
         {term: Bee, definition: Pushes branches., kind: domain, aliases: [bot], see: [floor], \
         not: [], replaces: [drone, worker]}], remove: [keeper, steward]}",
    ));
    assert_eq!(
        listing,
        json!({
            "status": "changes",
            "adds": [{"term": "floor", "kind": "domain", "definition": "The rules."}],
            "changes": [{
                "term": "Bee",
                "kind": "domain",
                "definition": "Pushes branches.",
                "old_definition": "Pushes.",
                "old_kind": "project",
                "gains": [
                    {"list": "aliases", "items": ["bot"]},
                    {"list": "see", "items": ["floor"]},
                    {"list": "replaces", "items": ["worker"]},
                ],
                "loses": [
                    {"list": "aliases", "items": ["the bee"]},
                    {"list": "see", "items": ["keeper"]},
                    {"list": "not", "items": ["steward"]},
                ],
            }],
            "removes": [
                {"term": "keeper", "definition": "Merges."},
                {"term": "steward", "definition": null},
            ],
        })
    );
}

#[test]
fn an_unchanged_kind_is_null() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    let listing = repo.listing(&plan(
        "{terms: [{term: keeper, definition: Lands., kind: project}]}",
    ));
    let change = &listing["changes"][0];
    assert_eq!(change["old_kind"], Value::Null);
    assert_eq!(change["gains"], json!([]));
    assert_eq!(change["loses"], json!([]));
}

#[test]
fn a_glossary_split_over_the_directory_is_read() {
    let repo = Repo::new(&[
        (
            ".mintswarm/glossary/a.yaml",
            "terms:\n  - {term: bee, definition: Pushes., kind: project}\n",
        ),
        (
            ".mintswarm/glossary/b.yaml",
            "terms:\n  - {term: keeper, definition: Merges., kind: project}\n",
        ),
    ]);
    let listing = repo.listing(&plan("{terms: [], remove: [keeper, bee]}"));
    assert_eq!(status(&listing), "changes");
    assert_eq!(
        listing["removes"],
        json!([
            {"term": "keeper", "definition": "Merges."},
            {"term": "bee", "definition": "Pushes."},
        ])
    );
}

#[test]
fn a_glossary_that_is_both_the_file_and_the_directory_is_unusable() {
    let repo = Repo::new(&[
        (".mintswarm/glossary.yaml", GLOSSARY),
        (
            ".mintswarm/glossary/a.yaml",
            "terms:\n  - {term: floor, definition: Rules., kind: domain}\n",
        ),
    ]);
    let listing = repo.listing(&plan("{terms: [], remove: [keeper]}"));
    assert_eq!(
        listing,
        json!({"status": "unusable-glossary", "adds": [], "changes": [], "removes": []})
    );
}

#[test]
fn a_base_that_does_not_resolve_is_an_unusable_glossary() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    fs::write(
        repo.path().join("artefact.md"),
        plan("{terms: [], remove: [keeper]}"),
    )
    .expect("written");
    let output = repo.changes(&[
        "--changes-from",
        "artefact.md",
        "--base",
        "0000000000000000000000000000000000000000",
    ]);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let listing: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(status(&listing), "unusable-glossary");
}

#[test]
fn a_frontmatter_that_does_not_read_is_an_unusable_plan() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    for artefact in [
        "# Plan: x\n\nNo frontmatter.\n".to_owned(),
        plan("{terms: [{term: x}]}"),
    ] {
        let listing = repo.listing(&artefact);
        assert_eq!(
            listing,
            json!({"status": "unusable-plan", "adds": [], "changes": [], "removes": []}),
            "{artefact}"
        );
    }
}

#[test]
fn a_design_artefact_is_listed_too() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    let design = "---\nstatus: complete\nartefact: design\nquestions: []\nreason: \"\"\n\
                  glossary: {terms: [{term: hive, definition: The runners., kind: project}]}\n\
                  ---\n# Design: x\n\nOne line.\n";
    let listing = repo.listing(design);
    assert_eq!(status(&listing), "changes", "{listing}");
    assert_eq!(listing["adds"][0]["term"], "hive");
}

#[test]
fn an_artefact_that_cannot_be_read_and_bad_arguments_exit_2() {
    let repo = Repo::new(&[(".mintswarm/glossary.yaml", GLOSSARY)]);
    let base = repo.base.clone();
    for args in [
        vec!["--changes-from", "missing.md", "--base", base.as_str()],
        vec!["--changes-from", "missing.md"],
        vec!["--base", base.as_str()],
        vec![
            "--changes-from",
            "a.md",
            "--base",
            base.as_str(),
            "--base",
            base.as_str(),
        ],
        vec!["--changes", "a.yaml", "--base", base.as_str()],
    ] {
        let output = repo.changes(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).starts_with("glossary: "),
            "{output:?}"
        );
    }
}
