//! `mintswarm-runner tool size`, run as the built binary on documents written inline to a
//! temporary directory, with that directory as its working directory: the size an analysis's
//! frontmatter holds, the frontmatters that hold no usable size, a plan's frontmatter size against
//! the lines floor of its footprint, and the refusals that exit 2 with one stderr line and an
//! empty stdout.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

use mintswarm_domain::scale::{Scale, Size};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// An analysis whose frontmatter holds `size`, the YAML of its `size` key or nothing, beside
/// empty glossary changes, and whose prose holds no data section.
fn analysis_with(status: &str, size: &str) -> String {
    format!(
        "---\nstatus: {status}\nartefact: analysis\nreason: \"\"\n\
         split: {{ proposed: false, reason: none, components: [], finding: \"\" }}\n\
         {size}short_title: Command line\nglossary: {{ terms: [], remove: [] }}\n---\n# Analysis: a change\n\n## Approaches\nOne.\n"
    )
}

/// A complete analysis whose frontmatter size is `value` with one reason.
fn analysis(value: &str) -> String {
    analysis_with(
        "complete",
        &format!("size:\n  value: \"{value}\"\n  reasons: [One reason.]\n"),
    )
}

/// A complete plan whose footprint has `production` production lines and whose frontmatter size
/// is `value` with one reason.
fn plan(production: u64, value: &str) -> String {
    plan_with(
        "complete",
        &format!(
            "{}size: {{ value: \"{value}\", reasons: [One reason.] }}\n",
            footprint(production + 10, production)
        ),
    )
}

/// The YAML of a footprint with these line counts.
fn footprint(estimated: u64, production: u64) -> String {
    format!(
        "footprint: {{ files: [a.rs], new_files: [], estimated_lines: {estimated}, \
         production_lines: {production}, new_dependencies: [], external_steps: [], \
         gate_changes: [], overridden_assumptions: [] }}\n"
    )
}

/// A plan whose frontmatter has `status` and the data keys `data`, the YAML of its `footprint` and
/// `size` keys or less, beside empty glossary changes, and whose prose holds no data section.
fn plan_with(status: &str, data: &str) -> String {
    let reason = if status == "failed" {
        "An input is missing."
    } else {
        ""
    };
    format!(
        "---\nstatus: {status}\nartefact: plan\nreason: \"{reason}\"\n{data}\
         glossary: {{ terms: [], remove: [] }}\n---\n\
         # Plan: a change\n\n## Steps\n1. Change it.\n\n## Verification\nIt works.\n"
    )
}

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
        let path = self.dir.path().join(path);
        fs::create_dir_all(path.parent().expect("a parent")).expect("the directory is made");
        fs::write(path, bytes).expect("the file is written");
    }

    /// `tool size` with `args`, in the directory.
    fn run(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["tool", "size"])
            .args(args)
            .current_dir(self.dir.path())
            .output()
            .expect("mintswarm-runner runs")
    }

    /// `tool size <mode> doc.md` on `text`.
    fn size(&self, mode: &str, text: &str) -> Output {
        self.write("doc.md", text.as_bytes());
        self.run(&[mode, "doc.md"])
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// Exit `code`, `out` on stdout and nothing on stderr.
fn assert_prints(output: &Output, code: i32, out: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", stderr(output));
    assert_eq!(stdout(output), out);
    assert_eq!(stderr(output), "");
}

/// Exit 2, nothing on stdout and one `size: ` line on stderr.
fn assert_unusable(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(2), "{}", stdout(output));
    assert_eq!(stdout(output), "");
    let stderr = stderr(output);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("size: "), "{stderr}");
    stderr
}

#[test]
fn analysis_prints_the_frontmatter_size() {
    let dir = Dir::new();
    assert_prints(&dir.size("analysis", &analysis("L")), 0, "size: L\n");
    let three = analysis_with(
        "needs_input",
        "size:\n  value: 2XL\n  reasons:\n    - One.\n    - Two.\n    - Three.\n",
    );
    assert_prints(&dir.size("analysis", &three), 0, "size: 2XL\n");
    let prose = format!("{}\n## Size\nsize: 4XL\n- In the prose.\n", analysis("M"));
    assert_prints(&dir.size("analysis", &prose), 0, "size: M\n");
}

#[test]
fn analysis_without_a_usable_frontmatter_size_exits_1() {
    let dir = Dir::new();
    let no_block = "the document does not open with a --- line".to_owned();
    let cases = [
        (analysis("L").replace('\n', "\r\n"), Some(no_block.clone())),
        (
            "# Analysis: a change\n\n## Split\n\n## Size\nsize: L\n- One.\n## Short title\n\
             short title: Command line\n"
                .to_owned(),
            Some(no_block),
        ),
        (
            analysis("L").replace("artefact: analysis", "artefact: plan"),
            None,
        ),
        (
            analysis_with("failed", "").replace("reason: \"\"", "reason: An input is missing."),
            Some("the frontmatter holds no size".to_owned()),
        ),
        (analysis("l"), None),
        (analysis("XXL"), None),
        (analysis_with("complete", ""), None),
        (
            analysis_with("complete", "size:\n  value: L\n  reasons: []\n"),
            None,
        ),
        (analysis_with("complete", "size:\n  value: L\n"), None),
        (
            analysis_with("complete", "size:\n  value: L\n  reasons: [a, b, c, d]\n"),
            None,
        ),
        (
            analysis_with("complete", "size:\n  value: L\n  reasons: [a, \" \"]\n"),
            None,
        ),
    ];
    for (text, reason) in cases {
        let output = dir.size("analysis", &text);
        assert_eq!(output.status.code(), Some(1), "{text}: {}", stderr(&output));
        assert_eq!(stderr(&output), "", "{text}");
        let out = stdout(&output);
        assert_eq!(out.lines().count(), 1, "{text}: {out}");
        assert!(out.starts_with("unusable size: "), "{text}: {out}");
        if let Some(reason) = reason {
            assert_eq!(out, format!("unusable size: {reason}\n"), "{text}");
        }
    }
}

#[test]
fn a_plan_given_as_an_analysis_is_named() {
    let dir = Dir::new();
    let text = plan(10, "L");
    assert_prints(
        &dir.size("analysis", &text),
        1,
        "unusable size: the document is a plan, not an analysis\n",
    );
}

#[test]
fn plan_prints_judged_size_at_or_above_floor() {
    let dir = Dir::new();
    for (production, size) in [(200, "M"), (201, "L"), (0, "XS"), (30, "4XL")] {
        assert_prints(
            &dir.size("plan", &plan(production, size)),
            0,
            &format!("size: {size}\n"),
        );
    }
}

#[test]
fn plan_raises_size_below_floor() {
    let dir = Dir::new();
    for (production, judged, floor) in [(201, "M", "L"), (7001, "XS", "4XL"), (26, "XS", "S")] {
        assert_prints(
            &dir.size("plan", &plan(production, judged)),
            0,
            &format!("size: {floor}\nsize raised from {judged} to {floor} by planned lines\n"),
        );
    }
}

#[test]
fn plan_without_a_usable_frontmatter_exits_2() {
    let dir = Dir::new();
    let size = "size: { value: L, reasons: [One.] }\n";
    let cases = [
        (
            "# Plan: a change\n\n## Size\nsize: L\n- One.\n".to_owned(),
            "size: the plan's frontmatter is not usable: ",
        ),
        (
            plan_with("complete", &footprint(10, 10)),
            "size: the plan's frontmatter is not usable: ",
        ),
        (
            plan_with("complete", size),
            "size: the plan's frontmatter is not usable: ",
        ),
        (
            plan(10, "huge"),
            "size: the plan's frontmatter is not usable: ",
        ),
        (
            plan_with("complete", &format!("{}{size}", footprint(5, 6))),
            "size: the plan's frontmatter is not usable: ",
        ),
        (
            plan_with("failed", size),
            "size: the plan's frontmatter holds no footprint\n",
        ),
        (
            plan_with("failed", &footprint(10, 10)),
            "size: the plan's frontmatter holds no size\n",
        ),
        (
            analysis("L"),
            "size: the document's artefact is analysis, not plan\n",
        ),
    ];
    for (text, start) in cases {
        let line = assert_unusable(&dir.size("plan", &text));
        assert!(line.starts_with(start), "{text}: {line}");
    }
}

#[test]
fn usage_and_read_errors_exit_2_with_empty_stdout() {
    let dir = Dir::new();
    dir.write("doc.md", analysis("L").as_bytes());
    dir.write("bad.md", b"## Size\n\xff\n");
    let usage = "size: usage: mintswarm-runner tool size analysis PATH | mintswarm-runner tool size plan PATH\n";
    assert_eq!(assert_unusable(&dir.run(&[])), usage);
    assert_eq!(
        assert_unusable(&dir.run(&["analysis", "doc.md", "extra"])),
        usage
    );
    assert_eq!(assert_unusable(&dir.run(&["--help"])), usage);
    let unknown = assert_unusable(&dir.run(&["design", "doc.md"]));
    assert!(
        unknown.starts_with("size: unknown mode \"design\"; usage: "),
        "{unknown}"
    );
    let missing = assert_unusable(&dir.run(&["analysis", "absent.md"]));
    assert!(
        missing.starts_with("size: cannot read absent.md: "),
        "{missing}"
    );
    assert_eq!(
        assert_unusable(&dir.run(&["plan", "bad.md"])),
        "size: cannot read bad.md: not UTF-8 text\n"
    );
}

#[test]
fn sizes_are_the_eight_in_order() {
    let names: Vec<&str> = Size::ALL.iter().map(|size| size.name()).collect();
    assert_eq!(names, ["XS", "S", "M", "L", "XL", "2XL", "3XL", "4XL"]);
    let dir = Dir::new();
    for name in names {
        assert_prints(
            &dir.size("analysis", &analysis(name)),
            0,
            &format!("size: {name}\n"),
        );
    }
}

#[test]
fn runs_no_script() {
    let dir = Dir::new();
    let marker = dir.dir.path().join("marker");
    let script = ".mintswarm/dogfood/plan-approval/size.py";
    dir.write(
        script,
        format!("#!/bin/sh\ntouch {}\n", marker.display()).as_bytes(),
    );
    fs::set_permissions(
        dir.dir.path().join(script),
        fs::Permissions::from_mode(0o755),
    )
    .expect("executable");
    let bin = dir.dir.path().join("bin");
    fs::create_dir(&bin).expect("an empty PATH directory");
    dir.write("analysis.md", analysis("L").as_bytes());
    dir.write("plan.md", plan(300, "S").as_bytes());
    for (args, out) in [
        (["analysis", "analysis.md"], "size: L\n"),
        (
            ["plan", "plan.md"],
            "size: L\nsize raised from S to L by planned lines\n",
        ),
    ] {
        let output = Command::new(BIN)
            .args(["tool", "size"])
            .args(args)
            .env_clear()
            .env("PATH", &bin)
            .current_dir(dir.dir.path())
            .output()
            .expect("mintswarm-runner runs");
        assert_prints(&output, 0, out);
    }
    assert!(!marker.exists(), "no script ran");
}
