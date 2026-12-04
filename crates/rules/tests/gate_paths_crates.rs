//! The gate paths rule's crate part: each section 4.2 form of a `CARGO_MANIFEST_DIR` use that
//! resolves, unresolved uses and the markers that stand for them, climbing literals in
//! path-forming positions and the strings that are not such positions, `build/target` paths,
//! scripts a test runs, build reads against `crate_inputs`, entries only tests read, and unknown
//! package names. Every Rust source here is fixture text held in a raw string.

use std::collections::BTreeMap;

use mintswarm_config::{CONFIG_FILE, Crates, DEFINITIONS_DIR, RunGate};
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_paths::{Finding, Inputs, findings};
use mintswarm_rules::gate_select::Member;

/// The member `name` in `dir`.
fn member(name: &str, dir: &str) -> Member {
    Member {
        name: name.to_owned(),
        dir: dir.to_owned(),
        lib: true,
        dependencies: Vec::new(),
    }
}

/// The findings, as printed, of `gates` and `crate_inputs` over the tracked `files`, with the
/// members `a` in `crates/a` and `b` in `crates/b`.
fn report(
    files: &[(&str, &str)],
    crate_inputs: &[(&str, &[&str])],
    gates: &[RunGate],
) -> Vec<String> {
    let members = [member("a", "crates/a"), member("b", "crates/b")];
    let crate_inputs: BTreeMap<String, Vec<String>> = crate_inputs
        .iter()
        .map(|(name, globs)| {
            let globs = globs.iter().map(|glob| (*glob).to_owned()).collect();
            ((*name).to_owned(), globs)
        })
        .collect();
    let sources = [format!("{DEFINITIONS_DIR}/{CONFIG_FILE}")];
    let inputs = Inputs {
        run: gates,
        run_all: &[],
        crate_inputs: &crate_inputs,
        sources: &sources,
    };
    let contents: BTreeMap<&str, &str> = files.iter().copied().collect();
    let names: Vec<String> = contents.keys().map(|name| (*name).to_owned()).collect();
    let mut read = |path: &str| -> Result<Option<Vec<u8>>, Unusable> {
        Ok(contents.get(path).map(|text| text.as_bytes().to_vec()))
    };
    findings(inputs, &members, &names, &mut read)
        .expect("findings")
        .iter()
        .map(Finding::to_string)
        .collect()
}

/// The findings of the files alone.
fn plain(files: &[(&str, &str)]) -> Vec<String> {
    report(files, &[], &[])
}

/// The test read finding of crate `a` at `site`.
fn reads(site: &str, target: &str) -> String {
    format!("a: {site} reads {target}, outside the crate")
}

/// The unmarked use finding of crate `a` at `site`.
fn unmarked(site: &str) -> String {
    format!(
        "a: {site} uses CARGO_MANIFEST_DIR in a form that does not resolve, without a gate-inputs marker"
    )
}

/// The in-crate fixture every resolving form names.
const FIXTURE: (&str, &str) = ("crates/a/tests/fixtures/x.json", "{}\n");

#[test]
fn each_section_4_2_form_resolves() {
    let source = r#"use std::path::{Path, PathBuf};
fn one() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/x.json")
}
fn two() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures")
}
const THREE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/x.json");
fn four() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/deep")
        .parent()
        .unwrap()
        .join("x.json")
}
fn five(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}
fn six() -> Vec<u8> {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("tests/fixtures");
    std::fs::read(dir.join("x.json")).unwrap()
}
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}
fn seven() -> PathBuf {
    fixtures().join("x.json")
}
const EIGHT: &str = include_str!("fixtures/x.json");
"#;
    let lib = "pub const X: &str = include_str!(\"../tests/fixtures/x.json\");\n";
    let files = [
        ("crates/a/tests/forms.rs", source),
        ("crates/a/src/lib.rs", lib),
        FIXTURE,
    ];
    assert_eq!(plain(&files), Vec::<String>::new());
}

#[test]
fn an_unresolved_use_without_a_marker_is_a_finding() {
    let source = r#"fn root() -> PathBuf { PathBuf::from(env!("CARGO_MANIFEST_DIR")) }
fn text() -> String { format!("{}/x", env!("CARGO_MANIFEST_DIR")) }
fn var() -> String { std::env::var("CARGO_MANIFEST_DIR").unwrap() }
fn join(name: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join(name) }
fn bound() { let root = Path::new(env!("CARGO_MANIFEST_DIR")); }
"#;
    let site = |line: usize| unmarked(&format!("crates/a/tests/t.rs:{line}"));
    assert_eq!(
        plain(&[("crates/a/tests/t.rs", source)]),
        [site(1), site(2), site(3), site(4), site(5)]
    );
}

#[test]
fn markers_on_the_line_or_above_cover_a_use() {
    let source = r#"fn a() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")) // gate-inputs: none
}
fn b() -> PathBuf {
    // Why the root is needed.
    // gate-inputs: none
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root
}
/// A documented helper.
// gate-inputs: none
#[allow(dead_code)]
pub(crate) fn c() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root
}
fn d() -> PathBuf {
    // gate-inputs: docs/**
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root
}
// gate-inputs: none

fn e() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
"#;
    assert_eq!(
        plain(&[("crates/a/tests/t.rs", source)]),
        [
            reads("crates/a/tests/t.rs:18", "docs/**"),
            unmarked("crates/a/tests/t.rs:25"),
        ]
    );
}

#[test]
fn a_helper_marker_covers_its_call_sites() {
    let source = r#"// gate-inputs: none
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn a() -> PathBuf {
    root().join("tests/x")
}
fn b(name: &str) -> PathBuf {
    root().join(name)
}
"#;
    assert_eq!(
        plain(&[("crates/a/tests/t.rs", source)]),
        Vec::<String>::new()
    );
}

/// The files `docs/a.md` to `docs/f.md`.
const DOCS: [(&str, &str); 6] = [
    ("docs/a.md", "a\n"),
    ("docs/b.md", "b\n"),
    ("docs/c.md", "c\n"),
    ("docs/d.md", "d\n"),
    ("docs/e.md", "e\n"),
    ("docs/f.md", "f\n"),
];

#[test]
fn a_climbing_literal_in_a_path_forming_position_is_a_finding() {
    let source = r#"const A: &str = include_str!("../../../docs/a.md");
fn b() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/b.md") }
fn c() -> &'static Path { Path::new("../../../docs/c.md") }
fn d() -> PathBuf { PathBuf::from("../../../docs/d.md") }
const E: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/e.md");
fn f(dir: &Path) -> PathBuf { dir.join("../../../docs/f.md") }
const G: &str = include_str!("../src/lib.rs");
fn h() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/../src/lib.rs") }
"#;
    let mut files = vec![
        ("crates/a/tests/t.rs", source),
        ("crates/a/src/lib.rs", "\n"),
    ];
    files.extend(DOCS);
    let site = |line: usize, doc: &str| reads(&format!("crates/a/tests/t.rs:{line}"), doc);
    assert_eq!(
        plain(&files),
        [
            site(1, "docs/a.md"),
            site(2, "docs/b.md"),
            site(3, "docs/c.md"),
            site(4, "docs/d.md"),
            site(5, "docs/e.md"),
            site(6, "docs/f.md"),
        ]
    );
}

#[test]
fn a_marked_helper_does_not_silence_a_climb_at_its_call_site() {
    let none = r#"// gate-inputs: none
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn a() -> PathBuf {
    root().join("../../x")
}
fn b() -> PathBuf {
    root().join("../../y") // gate-inputs: none
}
"#;
    let files = [("crates/a/tests/t.rs", none), ("x", "\n"), ("y", "\n")];
    assert_eq!(plain(&files), [reads("crates/a/tests/t.rs:6", "x")]);

    let glob = r#"// gate-inputs: x
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn a() -> PathBuf {
    root().join("../../x")
}
"#;
    let files = [("crates/a/tests/t.rs", glob), ("x", "\n")];
    assert_eq!(plain(&files), [reads("crates/a/tests/t.rs:1", "x")]);
}

#[test]
fn a_climb_inside_a_marked_body_is_still_checked() {
    let source = r#"// gate-inputs: none
fn a() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.join("../../x")
}
// gate-inputs: none
fn b() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    root.join("../../y") // gate-inputs: none
}
"#;
    // A bound root is no chain start, so the climb resolves from the site's directory.
    assert_eq!(
        plain(&[("crates/a/tests/t.rs", source)]),
        [reads("crates/a/tests/t.rs:4", "crates/x")]
    );
}

#[test]
fn climbing_literals_held_in_strings_are_not_findings() {
    let scanner = r##"const INPUT: &str = r#"
const A: &str = include_str!("../../../docs/a.md");
fn b() -> PathBuf { Path::new("../../../docs/b.md").join("../../c") }
"#;
"##;
    let shell = r#"fn link() {
    Command::new("sh").args(["-c", "ln -s ../link x && cat ../../docs/a.md"]).status().unwrap();
}
"#;
    let generated = r#"use std::path::Path;
const OUT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/../../x.bin"));
"#;
    let build = r#"fn main() {
    let absolute = std::path::Path::new("/tmp/x");
    println!("{}", format!("include_bytes!({absolute:?})"));
    println!("{}", format!("include_str!(\"../../../docs/a.md\")"));
}
"#;
    let data = r#"fn names() { for name in ["../a", "../../../b", "c"] { let _ = name; } }
"#;
    let embed = "const S: &str = include_str!(\"../x/y.rs\");\n";
    let test_data = "fn up() -> &'static Path { Path::new(\"..\") }\n";
    let files = [
        ("crates/a/tests/scanner.rs", scanner),
        ("crates/a/tests/shell.rs", shell),
        ("crates/a/src/generated.rs", generated),
        ("crates/a/build.rs", build),
        ("crates/a/tests/data.rs", data),
        ("crates/a/src/q/sql.rs", embed),
        ("crates/a/src/x/y.rs", "\n"),
        ("crates/a/src/foo/tests.rs", test_data),
        DOCS[0],
    ];
    assert_eq!(plain(&files), Vec::<String>::new());
}

#[test]
fn a_build_target_path_is_a_finding() {
    let test = r#"fn bin() -> &'static str {
    "build/target/debug/tool"
}
fn command() -> &'static str {
    "cargo build && build/target/debug/tool --flag"
}
"#;
    let check = r#"pub fn binary() -> &'static str { "../../build/target/release/x" }
"#;
    let files = [
        ("crates/a/tests/t.rs", test),
        ("crates/a/src/tool/check.rs", check),
    ];
    assert_eq!(
        plain(&files),
        [
            "a: crates/a/src/tool/check.rs:1 names the build/target path ../../build/target/release/x",
            "a: crates/a/tests/t.rs:2 names the build/target path build/target/debug/tool",
        ]
    );
}

#[test]
fn a_test_running_an_escaping_script_is_a_finding() {
    let source = r#"use std::process::Command;
fn fixtures() -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures") }
#[test]
fn runs() {
    Command::new("python3").arg(fixtures().join("parents.py")).status().unwrap();
    let dir = fixtures();
    Command::new("python3").arg(dir.join("dots.py")).status().unwrap();
    Command::new("bash").arg(dir.join("climb.sh")).status().unwrap();
    Command::new("python3").arg(dir.join("clean.py")).status().unwrap();
}
"#;
    let files = [
        ("crates/a/tests/run.rs", source),
        (
            "crates/a/tests/fixtures/parents.py",
            "from pathlib import Path\nROOT = Path(__file__).resolve().parents[3]\n",
        ),
        (
            "crates/a/tests/fixtures/dots.py",
            "import os\n# Path(\"../x\") in a comment\nTOOL = os.path.join(HERE, \"../../x\")\n",
        ),
        (
            "crates/a/tests/fixtures/climb.sh",
            "#!/bin/sh\n# cd ../.. in a comment\ncd ../..\n",
        ),
        ("crates/a/tests/fixtures/clean.py", "print('../x')\n"),
        (
            "crates/a/tests/fixtures/unrun.py",
            "from pathlib import Path\nROOT = Path(__file__).parents[4]\n",
        ),
    ];
    let site = |line: usize, script: &str, at: usize| {
        format!(
            "a: crates/a/tests/run.rs:{line} runs crates/a/tests/fixtures/{script}, which leaves the crate at line {at}"
        )
    };
    assert_eq!(
        plain(&files),
        [
            site(5, "parents.py", 2),
            site(7, "dots.py", 3),
            site(8, "climb.sh", 3),
        ]
    );
}

#[test]
fn a_crate_input_read_only_by_a_test_is_a_finding() {
    let test = r#"const A: &str = include_str!("../../../docs/a.md");
const B: &str = include_str!("../../../docs/b.md");
"#;
    let build = r#"fn main() {
    let b = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/b.md");
}
"#;
    let mut files = vec![("crates/a/tests/t.rs", test), ("crates/a/build.rs", build)];
    files.extend(DOCS);
    let inputs: &[&str] = &["docs/a.md", "docs/b.md", "docs/c.md"];
    assert_eq!(
        report(&files, &[("a", inputs)], &[]),
        [
            reads("crates/a/tests/t.rs:1", "docs/a.md"),
            "a: crate_inputs entry docs/a.md is read only by tests, first at crates/a/tests/t.rs:1"
                .to_owned(),
            reads("crates/a/tests/t.rs:2", "docs/b.md"),
        ]
    );
}

#[test]
fn a_build_read_needs_crate_inputs() {
    let build = r#"// gate-inputs: api/proto/**
fn main() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../api/proto");
}
"#;
    let lib = "pub const RULES: &str = include_str!(\"../../../defaults/rules.yaml\");\n";
    let files = [
        ("crates/b/build.rs", build),
        ("crates/b/src/lib.rs", lib),
        ("api/proto/a.proto", "\n"),
        ("defaults/rules.yaml", "\n"),
    ];
    let site = |site: &str, target: &str| {
        format!("b: {site} is a build read of {target}, not covered by its crate_inputs")
    };
    assert_eq!(
        plain(&files),
        [
            site("crates/b/build.rs:1", "api/proto/**"),
            site("crates/b/build.rs:4", "api/proto/"),
            site("crates/b/src/lib.rs:1", "defaults/rules.yaml"),
        ]
    );
    let inputs: &[&str] = &["api/**", "defaults/rules.yaml"];
    assert_eq!(report(&files, &[("b", inputs)], &[]), Vec::<String>::new());
}

#[test]
fn unknown_package_names_are_findings_that_name_them() {
    let gate = RunGate {
        name: "rust-check".to_owned(),
        command: "cargo check".to_owned(),
        timeout: 1800,
        paths: None,
        crates: Some(Crates::List(vec!["a".to_owned(), "nope".to_owned()])),
        cache: true,
    };
    let workspace = RunGate {
        name: "rust-test".to_owned(),
        command: "cargo test {packages}".to_owned(),
        timeout: 1800,
        paths: None,
        crates: Some(Crates::Workspace),
        cache: true,
    };
    let globs: &[&str] = &["docs/**"];
    let files = [
        (
            "crates/ghost/tests/t.rs",
            "const A: &str = include_str!(\"../../../docs/a.md\");\n",
        ),
        DOCS[0],
    ];
    assert_eq!(
        report(
            &files,
            &[("ghost", globs), ("a", globs)],
            &[gate, workspace]
        ),
        [
            "rust-check: nope is not a workspace member",
            "crate_inputs: ghost is not a workspace member",
        ]
    );
}

#[test]
fn a_climb_by_parent_steps_after_a_resolving_helper_is_a_finding() {
    let source = r#"fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}
fn up() -> PathBuf {
    fixtures().parent().unwrap().parent().unwrap().parent().unwrap().parent().unwrap().join("docs/a.md")
}
fn inside() -> PathBuf {
    fixtures().parent().unwrap().join("data.txt")
}
"#;
    let files = [("crates/a/tests/t.rs", source), DOCS[0]];
    assert_eq!(plain(&files), [reads("crates/a/tests/t.rs:5", "docs/a.md")]);
}

#[test]
fn an_include_in_an_inline_test_module_is_a_test_read() {
    let lib = r#"pub fn f() {}

#[cfg(test)]
mod tests {
    const A: &str = include_str!("../../../docs/a.md");
}

#[cfg(test)]
#[allow(dead_code)]
fn helper() -> &'static str {
    include_str!("../../../docs/b.md")
}
"#;
    let mut files = vec![("crates/a/src/lib.rs", lib)];
    files.extend(DOCS);
    let globs: &[&str] = &["docs/**"];
    assert_eq!(
        report(&files, &[("a", globs)], &[]),
        [
            reads("crates/a/src/lib.rs:5", "docs/a.md"),
            "a: crate_inputs entry docs/** is read only by tests, first at crates/a/src/lib.rs:5"
                .to_owned(),
            reads("crates/a/src/lib.rs:11", "docs/b.md"),
        ]
    );
}

#[test]
fn a_concat_include_and_its_markers_in_src_are_build_reads() {
    let lib = r#"pub const X: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/a.md"));
pub const Y: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/data.bin")); // gate-inputs: docs/b.md
/// An embed whose marker sits above its statement.
// gate-inputs: docs/c.md
pub const Z: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/data.bin"));
"#;
    let mut files = vec![("crates/a/src/lib.rs", lib), ("crates/a/data.bin", "\n")];
    files.extend(DOCS);
    let site = |line: usize, target: &str| {
        format!(
            "a: crates/a/src/lib.rs:{line} is a build read of {target}, not covered by its crate_inputs"
        )
    };
    assert_eq!(
        plain(&files),
        [
            site(1, "docs/a.md"),
            site(2, "docs/b.md"),
            site(4, "docs/c.md")
        ]
    );
    let globs: &[&str] = &["docs/**"];
    assert_eq!(report(&files, &[("a", globs)], &[]), Vec::<String>::new());
}
