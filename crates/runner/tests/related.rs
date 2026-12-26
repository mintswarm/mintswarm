//! `mintswarm-runner tool related check`, run as the built binary on documents written to a
//! temporary directory, with that directory as its working directory: a design whose duplicate or
//! contradicts row no must_decide question names exits 1 naming the row, one whose rows have
//! their questions or do not stop exits 0, and the refusals exit 2 with one stderr line and an
//! empty stdout.

use std::fs;
use std::process::{Command, Output};

use mintswarm_runner::tool::related::USAGE;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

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

    /// `tool related` with `args`, in the directory.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "related"])
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .expect("mintswarm-runner runs")
    }

    /// `tool related check --artefact design.md` on `text`.
    fn check(&self, text: &str) -> Output {
        self.write("design.md", text.as_bytes());
        self.run(&["check", "--artefact", "design.md"])
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// A design whose header holds `questions`, each `(kind, question)`, with `related` set to the
/// YAML value `related`.
fn design(questions: &[(&str, &str)], related: &str) -> String {
    let mut header = String::from(if questions.is_empty() {
        "questions: []\n"
    } else {
        "questions:\n"
    });
    for (i, (kind, question)) in questions.iter().enumerate() {
        header.push_str(&format!(
            "  - id: q{}\n    kind: {kind}\n    question: {question:?}\n    why: A case.\n    \
             shape: yes_no\n",
            i + 1
        ));
        if *kind == "must_decide" {
            header.push_str(
                "    options:\n      - {id: \"yes\", label: Yes, consequence: A case.}\n      \
                 - {id: \"no\", label: No, consequence: Another case.}\n",
            );
        } else {
            header.push_str(
                "    options:\n      - {id: \"yes\", label: Yes, consequence: A case., \
                 recommended: 80, selected: true}\n      - {id: \"no\", label: No, \
                 consequence: Another case., recommended: 20}\n    recommendation: \
                 {reason: A case.}\n",
            );
        }
    }
    let status = if questions.iter().all(|(kind, _)| *kind == "assumption") {
        "complete"
    } else {
        "needs_input"
    };
    format!(
        "---\nstatus: {status}\nartefact: design\n{header}reason: ''\nrelated: {related}\n\
         glossary: {{terms: [], remove: []}}\n---\n\
         # Design: an example\n"
    )
}

const DUPLICATE: &str = "\n  - {item: '#12', relation: duplicate, evidence: Both ask for it.}";

/// Asserts that `output` is a refusal: exit 2, nothing on stdout, one `related: ` line on stderr.
fn assert_refused(output: &Output, case: &str) {
    assert_eq!(output.status.code(), Some(2), "{case}");
    assert!(output.stdout.is_empty(), "{case}");
    let stderr = stderr(output);
    assert_eq!(stderr.lines().count(), 1, "{case}: {stderr}");
    assert!(stderr.starts_with("related: "), "{case}: {stderr}");
}

#[test]
fn a_duplicate_row_without_its_question_exits_1_naming_the_row() {
    let dir = Dir::new();
    let output = dir.check(&design(&[], DUPLICATE));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "duplicate #12: no must_decide question names it\nrelated: hit\n"
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn a_duplicate_row_with_its_must_decide_question_exits_0() {
    let dir = Dir::new();
    let output = dir.check(&design(
        &[("must_decide", "Is #12 the same change?")],
        DUPLICATE,
    ));
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "related: clean\n");
    assert!(output.stderr.is_empty());
}

#[test]
fn a_contradicts_row_only_a_recommended_question_names_exits_1() {
    let dir = Dir::new();
    let output = dir.check(&design(
        &[("recommended", "Does #12 still stand?")],
        "\n  - {item: '#12', relation: contradicts, evidence: It undoes it.}\n  \
         - {item: '#3', relation: overlaps, evidence: Both touch the floor.}",
    ));
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "contradicts #12: no must_decide question names it\nrelated: hit\n"
    );
}

#[test]
fn an_empty_or_non_stop_related_list_exits_0() {
    let dir = Dir::new();
    for related in [
        "[]",
        "\n  - {item: '#3', relation: overlaps, evidence: E.}\n  - {item: '#4', relation: \
         depends_on, evidence: E.}\n  - {item: '#5', relation: blocks, evidence: E.}\n  - {item: \
         '#6', relation: supersedes, evidence: E.}",
    ] {
        let output = dir.check(&design(&[], related));
        assert_eq!(
            output.status.code(),
            Some(0),
            "{related}: {}",
            stderr(&output)
        );
        assert_eq!(stdout(&output), "related: clean\n");
    }
}

#[test]
fn a_kind_without_a_related_list_or_an_unusable_document_is_refused() {
    let dir = Dir::new();
    let cases: [(&str, &[u8]); 4] = [
        (
            "an assessment",
            b"---\nstatus: failed\nartefact: assessment\nreason: an input is missing\n---\n",
        ),
        ("no frontmatter", b"# Design\n"),
        (
            "a refused frontmatter",
            b"---\nstatus: complete\nartefact: design\nreason: ''\nrelated: [x]\n---\n",
        ),
        ("not UTF-8", b"---\nreason: \xff\n---\n"),
    ];
    for (case, bytes) in cases {
        dir.write("doc.md", bytes);
        assert_refused(&dir.run(&["check", "--artefact", "doc.md"]), case);
    }
    assert_refused(
        &dir.run(&["check", "--artefact", "missing.md"]),
        "missing file",
    );
}

#[test]
fn wrong_arguments_print_the_usage() {
    let dir = Dir::new();
    dir.write("design.md", design(&[], "[]").as_bytes());
    let cases: [&[&str]; 6] = [
        &[],
        &["check"],
        &["check", "design.md"],
        &["check", "--artefact"],
        &["check", "--artefact", "design.md", "extra"],
        &["apply", "--artefact", "design.md"],
    ];
    for args in cases {
        let output = dir.run(args);
        assert_refused(&output, &format!("{args:?}"));
        assert_eq!(stderr(&output), format!("related: {USAGE}\n"));
    }
}
