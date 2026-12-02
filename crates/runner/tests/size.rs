//! `mintswarm-runner tool size`, run as the built binary on documents written inline to a
//! temporary directory, with that directory as its working directory: the stated size of an
//! analysis, the unusable sections, a plan's size against its lines floor, and the refusals that
//! exit 2 with one stderr line and an empty stdout.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Output};

use mintswarm_domain::scale::{Scale, Size};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// An analysis whose `## Size` section is `size`, after `## Split`.
fn analysis(size: &str) -> String {
    format!(
        "# Analysis: a change\n\n## Split\n\n```json\n{{\"split\": {{\"proposed\": false}}}}\n```\n\n\
         ## Size\n{size}\n## Short title\nshort title: Change\n"
    )
}

/// A plan with an eight-key footprint of `production` production lines, and `size` after it.
fn plan(production: u64, size: &str) -> String {
    plan_with(
        &format!(
            "\"estimated_lines\": {}, \"production_lines\": {production}",
            production + 10
        ),
        size,
    )
}

/// A plan whose footprint's line counts are `lines`, and `size` after it.
fn plan_with(lines: &str, size: &str) -> String {
    format!(
        "# Plan: a change\n\n## Steps\n1. Change it.\n\n## Footprint\n\n```json\n\
         {{\"footprint\": {{\"files\": [\"a.rs\"], \"new_files\": [], {lines}, \
         \"new_dependencies\": [], \"external_steps\": [], \"gate_changes\": [], \
         \"overridden_assumptions\": []}}}}\n```\n\n## Size\n{size}\n## Verification\nIt works.\n"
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
fn analysis_prints_the_stated_size() {
    let dir = Dir::new();
    let cases = [
        (analysis("size: L\n- One reason."), "size: L\n"),
        (
            analysis("\nsize: 2XL \t\n\n- One.\n\n- Two.  \n- Three.\n\n"),
            "size: 2XL\n",
        ),
        (
            analysis("size: XS\n- One.").replace('\n', "\r\n"),
            "size: XS\n",
        ),
        (
            analysis("size: M\n- One.").replace(
                "## Split\n",
                "## Split\n\n```text\n## Size\nsize: 4XL\n- Fenced.\n```\n",
            ),
            "size: M\n",
        ),
    ];
    for (text, out) in cases {
        assert_prints(&dir.size("analysis", &text), 0, out);
    }
}

#[test]
fn analysis_unusable_sections_exit_1() {
    let dir = Dir::new();
    let first = "the first line must be exactly 'size: <XS|S|M|L|XL|2XL|3XL|4XL>'";
    let only = "'## Size' holds only the size line and '- ' reasons";
    let cases = [
        (
            analysis("size: L\n- One.").replace("## Size\n", "## Sizes\n"),
            "no '## Size' section".to_owned(),
        ),
        (
            format!("{}## Size\nsize: S\n- One.\n", analysis("size: L\n- One.")),
            "2 '## Size' sections".to_owned(),
        ),
        (
            analysis("size: L\n- One.").replace("## Split", "## Approaches"),
            "'## Size' must follow '## Split', it follows '## Approaches'".to_owned(),
        ),
        (
            "## Size\nsize: L\n- One.\n".to_owned(),
            "'## Size' must follow '## Split', it follows nothing".to_owned(),
        ),
        (analysis("\n\n"), "'## Size' is empty".to_owned()),
        (analysis("size L\n- One."), format!("line 10: {first}")),
        (analysis("size: l\n- One."), format!("line 10: {first}")),
        (analysis("size: XXL\n- One."), format!("line 10: {first}")),
        (
            analysis("size: L\n- One.\nMore prose."),
            format!("line 12: {only}"),
        ),
        (
            analysis("size: L\n- One.\n  - Nested."),
            format!("line 12: {only}"),
        ),
        (analysis("size: L\n- "), format!("line 11: {only}")),
        (
            analysis("size: L"),
            "'## Size' has 0 reasons, expected one to three".to_owned(),
        ),
        (
            analysis("size: L\n- One.\n- Two.\n- Three.\n- Four."),
            "'## Size' has 4 reasons, expected one to three".to_owned(),
        ),
    ];
    for (text, reason) in cases {
        assert_prints(
            &dir.size("analysis", &text),
            1,
            &format!("unusable size: {reason}\n"),
        );
    }
}

#[test]
fn plan_prints_judged_size_at_or_above_floor() {
    let dir = Dir::new();
    for (production, size) in [(200, "M"), (201, "L"), (0, "XS"), (30, "4XL")] {
        assert_prints(
            &dir.size("plan", &plan(production, &format!("size: {size}\n- One."))),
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
            &dir.size(
                "plan",
                &plan(production, &format!("size: {judged}\n- One.")),
            ),
            0,
            &format!("size: {floor}\nsize raised from {judged} to {floor} by planned lines\n"),
        );
    }
}

#[test]
fn plan_without_usable_size_prints_floor() {
    let dir = Dir::new();
    let no_size = "the plan states no usable size; the size shown is the lines floor";
    for size in ["size: L", "size: huge\n- One.", "- One."] {
        assert_prints(
            &dir.size("plan", &plan(820, size)),
            0,
            &format!("size: XL\n{no_size}\n"),
        );
    }
    let missing = plan(10, "size: L\n- One.").replace("## Size\n", "## Sizing\n");
    assert_prints(
        &dir.size("plan", &missing),
        0,
        &format!("size: XS\n{no_size}\n"),
    );
}

#[test]
fn plan_seven_key_footprint_uses_estimated_lines() {
    let dir = Dir::new();
    let text = plan_with("\"estimated_lines\": 600", "size: M\n- One.");
    assert_prints(
        &dir.size("plan", &text),
        0,
        "size: XL\nsize raised from M to XL by planned lines\n",
    );
}

#[test]
fn plan_unusable_footprint_exits_2() {
    let dir = Dir::new();
    for text in [
        plan(10, "size: L\n- One.").replace("## Footprint", "## Footprints"),
        plan_with(
            "\"estimated_lines\": 5, \"production_lines\": 6",
            "size: L\n- One.",
        ),
        plan(10, "size: L\n- One.").replace("```json", "```"),
    ] {
        let line = assert_unusable(&dir.size("plan", &text));
        assert!(
            line.starts_with("size: the plan's footprint is unusable: "),
            "{line}"
        );
    }
}

#[test]
fn usage_and_read_errors_exit_2_with_empty_stdout() {
    let dir = Dir::new();
    dir.write("doc.md", analysis("size: L\n- One.").as_bytes());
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
            &dir.size("analysis", &analysis(&format!("size: {name}\n- One."))),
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
    dir.write("analysis.md", analysis("size: L\n- One.").as_bytes());
    dir.write("plan.md", plan(300, "size: S\n- One.").as_bytes());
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
