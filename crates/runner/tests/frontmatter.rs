//! `mintswarm-runner tool frontmatter`, run as the built binary on documents written to a
//! temporary directory, with that directory as its working directory: `show` against the YAML
//! parsed independently, the refusals that exit 2 with one stderr line and an empty stdout,
//! `render --key questions`, `render --key related` with rows, with each relation a package lists
//! and with an empty list, `related` on a kind that carries none, `render --key findings`,
//! `responses` and `verification` on a review, an address round and a handoff, an unknown key and
//! the usage; and, in process, a renderer added to the table reached through the tool's arguments.

use std::ffi::OsString;
use std::fs;
use std::process::{Command, Output};

use mintswarm_rules::exit::Verdict;
use mintswarm_rules::frontmatter::{Document, RenderError, Renderers};
use mintswarm_runner::tool::frontmatter::{USAGE, run_with};
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// A plan with one assumption, a footprint, a size and one glossary change.
const PLAN: &str = "---
status: complete
artefact: plan
reason: ''
pr_title: 'feat(rules): a reader'
questions:
  - id: q1
    kind: assumption
    question: Refuse a BOM?
    why: The reader needs one byte form.
    shape: yes_no
    options:
      - {id: 'yes', label: Refuse it, consequence: one byte form, recommended: 80, selected: true}
      - {id: 'no', label: Accept it, consequence: two byte forms, recommended: 20}
    recommendation:
      reason: Savers write none.
footprint:
  files: [crates/rules/src/frontmatter.rs, crates/rules/src/lib.rs]
  new_files: [crates/rules/src/frontmatter.rs]
  estimated_lines: 300
  production_lines: 180
  new_dependencies: []
  external_steps: []
  gate_changes: []
  overridden_assumptions: []
size:
  value: M
  reasons: [One reader and its tests.]
glossary:
  terms:
    - term: frontmatter reader
      definition: >-
        The one reader of a stage
        artefact's frontmatter.
      kind: project
  remove: [front matter]
---
# Plan

Body.
";

/// A temporary working directory.
struct Dir {
    dir: TempDir,
}

impl Dir {
    fn new() -> Dir {
        Dir {
            dir: TempDir::new().expect("a temporary directory"),
        }
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        fs::write(self.dir.path().join(path), bytes).expect("the file is written");
    }

    /// `tool frontmatter` with `args`, in the directory.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "frontmatter"])
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .expect("mintswarm-runner runs")
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// Asserts that `output` is a refusal: exit 2, nothing on stdout, one `frontmatter: ` line on
/// stderr.
fn assert_refused(output: &Output, case: &str) {
    assert_eq!(output.status.code(), Some(2), "{case}");
    assert!(output.stdout.is_empty(), "{case}");
    let stderr = stderr(output);
    assert_eq!(stderr.lines().count(), 1, "{case}: {stderr}");
    assert!(stderr.starts_with("frontmatter: "), "{case}: {stderr}");
}

#[test]
fn show_prints_the_frontmatter_as_json() {
    let dir = Dir::new();
    dir.write("plan.md", PLAN.as_bytes());
    let output = dir.run(&["show", "plan.md"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let printed = stdout(&output);
    assert_eq!(printed.lines().count(), 1);
    assert!(printed.ends_with('\n'));
    let shown: Value = serde_json::from_str(&printed).expect("stdout is JSON");
    let block = PLAN
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map(|(block, _)| block)
        .expect("the plan has a block");
    let expected = mintswarm_config::parse_yaml(block).expect("the block parses");
    assert_eq!(shown, expected);
    assert!(output.stderr.is_empty());
}

#[test]
fn show_prints_a_plans_footprint_size_and_glossary() {
    let dir = Dir::new();
    dir.write("plan.md", PLAN.as_bytes());
    let output = dir.run(&["show", "plan.md"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let shown: Value = serde_json::from_str(&stdout(&output)).expect("stdout is JSON");
    assert_eq!(
        shown["footprint"]["files"],
        serde_json::json!(["crates/rules/src/frontmatter.rs", "crates/rules/src/lib.rs"])
    );
    assert_eq!(shown["footprint"]["production_lines"], 180);
    assert_eq!(shown["size"]["value"], "M");
    assert_eq!(
        shown["glossary"],
        serde_json::json!({
            "terms": [{
                "term": "frontmatter reader",
                "definition": "The one reader of a stage artefact's frontmatter.",
                "kind": "project"
            }],
            "remove": ["front matter"]
        })
    );
}

#[test]
fn show_refuses_a_complete_plan_without_a_footprint() {
    let dir = Dir::new();
    dir.write(
        "plan.md",
        b"---\nstatus: complete\nartefact: plan\nreason: ''\n\
          size: { value: S, reasons: [One file.] }\n---\n# Plan\n",
    );
    assert_refused(&dir.run(&["show", "plan.md"]), "no footprint");
}

#[test]
fn an_invalid_document_prints_nothing_and_exits_2() {
    let cases: [(&str, &[u8]); 8] = [
        ("no block", b"# Plan\n"),
        ("unclosed", b"---\nstatus: complete\nartefact: plan\n"),
        ("bad yaml", b"---\nstatus: [complete\n---\n"),
        ("not a mapping", b"---\n---\n"),
        ("no artefact", b"---\nstatus: complete\nreason: ''\n---\n"),
        (
            "unknown artefact",
            b"---\nstatus: complete\nartefact: memo\nreason: ''\n---\n",
        ),
        (
            "schema",
            b"---\nstatus: complete\nartefact: plan\nreason: ''\nsize: L\n---\n",
        ),
        ("not utf-8", b"---\nreason: \xff\n---\n"),
    ];
    let dir = Dir::new();
    for (case, bytes) in cases {
        dir.write("doc.md", bytes);
        assert_refused(&dir.run(&["show", "doc.md"]), case);
        assert_refused(&dir.run(&["render", "doc.md", "--key", "questions"]), case);
    }
    assert_refused(&dir.run(&["show", "missing.md"]), "missing file");
}

#[test]
fn render_questions_prints_the_bullets() {
    let dir = Dir::new();
    dir.write("plan.md", PLAN.as_bytes());
    let output = dir.run(&["render", "plan.md", "--key", "questions"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "- **Assumption:** Refuse a BOM? → (yes) Refuse it\n\
         \x20 - Why: The reader needs one byte form.\n\
         \x20 - Options: (yes) Refuse it: one byte form · (no) Accept it: two byte forms\n\
         \x20 - Confidence: 80% · 20%\n\
         \x20 - Reason: Savers write none.\n\
         \x20 - Shape: yes_no\n"
    );
}

#[test]
fn a_rated_assumption_renders_its_selected_option_and_every_option() {
    let plan = PLAN.replace(
        "    shape: yes_no\n    options:\n      - {id: 'yes', label: Refuse it, consequence: one byte form, recommended: 80, selected: true}\n      - {id: 'no', label: Accept it, consequence: two byte forms, recommended: 20}\n",
        "    shape: one\n    options:\n      \
         - {id: a, label: Accept it, consequence: two byte forms, recommended: 15}\n      \
         - {id: b, label: Refuse it, consequence: one byte form, recommended: 75, selected: true}\n      \
         - {id: c, label: Strip it, consequence: a silent change, recommended: 10}\n",
    );
    assert_ne!(plan, PLAN, "the assumption is replaced");
    let dir = Dir::new();
    dir.write("plan.md", plan.as_bytes());
    let output = dir.run(&["render", "plan.md", "--key", "questions"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let rendered = stdout(&output);
    assert_eq!(
        rendered,
        "- **Assumption:** Refuse a BOM? → (b) Refuse it\n\
         \x20 - Why: The reader needs one byte form.\n\
         \x20 - Options: (a) Accept it: two byte forms · (b) Refuse it: one byte form · (c) Strip it: a silent change\n\
         \x20 - Confidence: 15% · 75% · 10%\n\
         \x20 - Reason: Savers write none.\n"
    );
    assert!(!rendered.contains("Alternatives:"), "{rendered}");
}

#[test]
fn a_single_option_assumption_reads_and_renders_its_one_option() {
    let plan = PLAN.replace(
        "    shape: yes_no\n    options:\n      - {id: 'yes', label: Refuse it, consequence: one byte form, recommended: 80, selected: true}\n      - {id: 'no', label: Accept it, consequence: two byte forms, recommended: 20}\n",
        "    shape: one\n    options:\n      \
         - {id: a, label: Refuse it, consequence: one byte form, recommended: 80, selected: true}\n",
    );
    assert_ne!(plan, PLAN, "the assumption is replaced");
    let dir = Dir::new();
    dir.write("plan.md", plan.as_bytes());
    let shown = dir.run(&["show", "plan.md"]);
    assert_eq!(shown.status.code(), Some(0), "{}", stderr(&shown));
    let output = dir.run(&["render", "plan.md", "--key", "questions"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "- **Assumption:** Refuse a BOM? → (a) Refuse it\n\
         \x20 - Why: The reader needs one byte form.\n\
         \x20 - Options: (a) Refuse it: one byte form\n\
         \x20 - Confidence: 80%\n\
         \x20 - Reason: Savers write none.\n"
    );
}

#[test]
fn an_unknown_key_is_refused() {
    let dir = Dir::new();
    dir.write("plan.md", PLAN.as_bytes());
    let output = dir.run(&["render", "plan.md", "--key", "nothing"]);
    assert_refused(&output, "unknown key");
    let stderr = stderr(&output);
    for key in [
        "envelope",
        "findings",
        "questions",
        "related",
        "responses",
        "verification",
    ] {
        assert!(stderr.contains(key), "{key}: {stderr}");
    }
}

/// A plan with `related` set to `list`, a YAML flow or block value.
fn related_plan(list: &str) -> String {
    format!(
        "---\nstatus: complete\nartefact: plan\nreason: ''\nrelated: {list}\n\
         footprint: {{ files: [a.rs], estimated_lines: 1, production_lines: 1 }}\n\
         size: {{ value: XS, reasons: [One line.] }}\nglossary: {{ terms: [], remove: [] }}\n---\n# Plan\n"
    )
}

#[test]
fn render_related_prints_the_table() {
    let dir = Dir::new();
    dir.write(
        "plan.md",
        related_plan(
            "\n  - { item: '#12', relation: depends_on, evidence: It needs the store. }\n  \
             - { item: 'acme/tools#3', relation: supersedes, evidence: It replaces the reader. }",
        )
        .as_bytes(),
    );
    let output = dir.run(&["render", "plan.md", "--key", "related"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "## Related\n\
         \n\
         | Item | Relation | Evidence |\n\
         | --- | --- | --- |\n\
         | #12 | depends_on | It needs the store. |\n\
         | acme/tools#3 | supersedes | It replaces the reader. |\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn render_related_lists_each_package_relation_with_its_evidence() {
    let dir = Dir::new();
    dir.write(
        "plan.md",
        related_plan(
            "\n  - { item: '#3', relation: overlaps, evidence: Both edit the floor. }\n  \
             - { item: '#4', relation: depends_on, evidence: It needs the list. }\n  \
             - { item: 'acme/tools#5', relation: blocks, evidence: It waits for this. }\n  \
             - { item: '#6', relation: supersedes, evidence: It replaces the reader. }",
        )
        .as_bytes(),
    );
    let output = dir.run(&["render", "plan.md", "--key", "related"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "## Related\n\
         \n\
         | Item | Relation | Evidence |\n\
         | --- | --- | --- |\n\
         | #3 | overlaps | Both edit the floor. |\n\
         | #4 | depends_on | It needs the list. |\n\
         | acme/tools#5 | blocks | It waits for this. |\n\
         | #6 | supersedes | It replaces the reader. |\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn render_related_prints_none_for_an_empty_list() {
    let dir = Dir::new();
    dir.write("plan.md", related_plan("[]").as_bytes());
    let output = dir.run(&["render", "plan.md", "--key", "related"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "## Related\n\nNone.\n");
}

#[test]
fn related_on_a_review_is_refused() {
    let dir = Dir::new();
    dir.write(
        "review.md",
        b"---\nstatus: complete\nartefact: review\nreason: ''\nfindings: []\nrelated: []\n---\n",
    );
    assert_refused(&dir.run(&["show", "review.md"]), "show");
    assert_refused(
        &dir.run(&["render", "review.md", "--key", "related"]),
        "render",
    );
}

#[test]
fn render_prints_the_review_loop_sections() {
    let dir = Dir::new();
    dir.write(
        "review.md",
        b"---\nstatus: complete\nartefact: review\nreason: ''\nfindings:\n  \
          - { id: F1, severity: major, location: a.rs, claim: It breaks., evidence: A test., \
          suggested_fix: Fix it. }\n---\n# Review\n",
    );
    dir.write(
        "address.md",
        b"---\nstatus: complete\nartefact: address\nreason: ''\nresponses:\n  \
          - { finding: F1, response: disputed, detail: It holds. }\n---\n# Address round 1\n",
    );
    dir.write(
        "handoff.md",
        b"---\nstatus: complete\nartefact: handoff\nreason: ''\nverification: []\n---\n# Handoff\n",
    );
    let cases = [
        (
            "review.md",
            "findings",
            "## Findings\n\n- **F1** · `major` · `a.rs`: It breaks.\n  - Evidence: A test.\n  \
             - Fix: Fix it.\n",
        ),
        (
            "address.md",
            "responses",
            "## Responses\n\n| Finding | Response | Commit | Detail |\n| --- | --- | --- | --- |\n\
             | F1 | disputed | — | It holds. |\n",
        ),
        ("handoff.md", "verification", "## Verification\n\nNone.\n"),
    ];
    for (file, key, expected) in cases {
        let output = dir.run(&["render", file, "--key", key]);
        assert_eq!(output.status.code(), Some(0), "{key}: {}", stderr(&output));
        assert_eq!(stdout(&output), expected, "{key}");
    }
    assert_refused(
        &dir.run(&["render", "review.md", "--key", "verification"]),
        "verification on a review",
    );
}

#[test]
fn wrong_arguments_print_the_usage() {
    let dir = Dir::new();
    dir.write("plan.md", PLAN.as_bytes());
    let cases: [&[&str]; 5] = [
        &[],
        &["show"],
        &["show", "plan.md", "extra"],
        &["render", "plan.md"],
        &["render", "plan.md", "--kye", "questions"],
    ];
    for args in cases {
        let output = dir.run(args);
        assert_refused(&output, &format!("{args:?}"));
        assert_eq!(stderr(&output), format!("frontmatter: {USAGE}\n"));
    }
}

/// A fixture renderer: the document's `pr_title`.
fn title(document: &Document) -> Result<String, RenderError> {
    Ok(format!(
        "{}\n",
        document
            .frontmatter
            .header()
            .pr_title
            .clone()
            .unwrap_or_default()
    ))
}

#[test]
fn a_key_added_to_the_table_is_reached_through_the_arguments() {
    let dir = Dir::new();
    dir.write("plan.md", PLAN.as_bytes());
    let renderers = Renderers::default().with("fixture", title);
    let argv: Vec<OsString> = ["render", "plan.md", "--key", "fixture"]
        .into_iter()
        .map(OsString::from)
        .collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let outcome = run_with(&argv, dir.dir.path(), &renderers, &mut out, &mut err);
    assert_eq!(outcome, Ok(Verdict::Clean));
    assert_eq!(
        String::from_utf8(out).expect("UTF-8"),
        "feat(rules): a reader\n"
    );
    assert!(err.is_empty());
}
