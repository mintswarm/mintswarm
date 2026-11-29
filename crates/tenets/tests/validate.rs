//! `validate`: every cross-document rule fails once in a scratch repository, and this repository's
//! own tenets validate clean.

#![cfg(test)]

use std::path::Path;

use mintswarm_tenets::validate;

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("a file has a parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

const GOOD_TENET: &str = "---\nid: \"@acme/neg:good/fine\"\nstatement: \"Be fine.\"\nstrength: \"should\"\n---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n";

/// A repository breaking each rule once, with one clean pack beside the broken ones.
fn scratch() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let root = dir.path();
    write(
        root,
        ".mintswarm/tenets.yaml",
        r#"namespace: "@acme/neg"
packs:
  good: { path: "good", intent: "public" }
  listpack: { path: "listpack", intent: "public" }
  bad: { path: "packs/bad", intent: "internal" }
  away: { path: "../elsewhere", intent: "public" }
  missing: { path: "missing", intent: "public" }
"#,
    );
    write(root, "good/pack.yaml", "id: \"good\"\nname: \"Good\"\n");
    write(root, "good/tenets/fine.md", GOOD_TENET);
    write(root, "listpack/pack.yaml", "- just\n- a list\n");
    write(
        root,
        "packs/bad/pack.yaml",
        r#"id: "wrong"
name: "Bad"
applies: { kind: ["code"], system: { lang: ["typescript"] } }
parameters:
  - { name: "width", type: "integer", default: "wide" }
  - { name: "width", type: "integer", default: 80 }
  - { name: "mode", type: "string", choices: ["a", 1], default: "c" }
context: ["Uses {{ nope }}."]
tools:
  - { id: "lint", package: { npm: "eslint" } }
  - { id: "lint", package: { npm: "eslint" } }
  - { id: "fmt", choices: { x: { package: { npm: "x" } }, y: { package: { npm: "y" } } } }
gates:
  - { id: "format", run: "x --check", output: "text", uses: ["fmt"] }
  - { id: "partial", run: { x: "x", z: "z" }, output: "text", uses: ["fmt"] }
  - { id: "plain", run: "tsc", output: "text", report: "out.sarif" }
  - { id: "ghost", run: "g", output: "text", uses: ["missing-tool"] }
  - { id: "plain", run: "tsc", output: "text" }
"#,
    );
    write(
        root,
        "packs/bad/tenets/wide.md",
        "---\nid: \"@acme/neg:bad/other\"\nstatement: \"Wrap at {{ width2 }}.\"\nstrength: \"should\"\napplies: { kind: [\"code\", \"plan\"], system: { lang: [\"typescript\", \"javascript\"] } }\ncheck: { gate: \"nowhere\" }\n---\n## Rationale\nr\n",
    );
    write(root, "packs/bad/tenets/nofront.md", "# no front matter\n");
    write(
        root,
        "packs/bad/tenets/abbreviated.md",
        "---\nid: \"@acme/neg:bad/abbreviated\"\nstatement: \"S.\"\nstrength: \"should\"\napplies: { system: { lang: [\"ts\"] } }\n---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n",
    );
    write(
        root,
        ".mintswarm/config.yaml",
        "tenets:\n  sources:\n    - { pack: \"@acme/neg:good\", from: \"self\" }\n    - { pack: \"@acme/neg:absent\", from: \"self\" }\n",
    );
    dir
}

fn problems() -> Vec<String> {
    let dir = scratch();
    validate(dir.path())
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn has(problems: &[String], path: &str, fragment: &str) {
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with(&format!("{path}: ")) && p.contains(fragment)),
        "no problem at {path} containing {fragment:?} in\n{}",
        problems.join("\n")
    );
}

#[test]
fn every_rule_is_reported_where_it_breaks() {
    let p = problems();
    has(
        &p,
        ".mintswarm/tenets.yaml",
        "pack away path ../elsewhere is outside the repository",
    );
    has(
        &p,
        ".mintswarm/tenets.yaml",
        "pack missing has no missing/pack.yaml",
    );
    has(&p, "listpack/pack.yaml", "must be a mapping, not a list");
    let pack = "packs/bad/pack.yaml";
    has(&p, pack, "id wrong is not its key");
    has(&p, pack, "tool lint is declared twice");
    has(&p, pack, "gate plain is declared twice");
    has(
        &p,
        pack,
        "gate format uses a role, so it gives one command per choice",
    );
    has(&p, pack, "gate partial has commands for");
    has(
        &p,
        pack,
        "gate plain names a report, which only a sarif gate writes",
    );
    has(&p, pack, "gate ghost uses tool missing-tool");
    has(
        &p,
        pack,
        "parameter width has the default String(\"wide\"), which is not of type integer",
    );
    has(&p, pack, "parameter width is declared twice");
    has(
        &p,
        pack,
        "parameter mode has the choice Integer(1), which is not of type string",
    );
    has(
        &p,
        pack,
        "parameter mode has the default String(\"c\"), which is not one of its choices",
    );
    has(&p, pack, "context uses undeclared parameter nope");
    let tenet = "packs/bad/tenets/wide.md";
    has(
        &p,
        tenet,
        "id @acme/neg:bad/other should be @acme/neg:bad/wide",
    );
    has(&p, tenet, "statement uses undeclared parameter width2");
    has(&p, tenet, "check names gate nowhere");
    has(&p, tenet, "applies.kind adds [Plan]");
    has(&p, tenet, "applies.system.lang adds [\"javascript\"]");
    has(&p, tenet, "no '## Compliant' section");
    has(&p, tenet, "no '## Contradicting' section");
    has(&p, "packs/bad/tenets/nofront.md", "no YAML front matter");
    has(
        &p,
        "packs/bad/tenets/abbreviated.md",
        "lang \"ts\" is not a canonical language name; write \"typescript\"",
    );
    has(
        &p,
        ".mintswarm/config.yaml",
        "@acme/neg:absent is imported from self",
    );
}

#[test]
fn a_clean_pack_reports_nothing() {
    let p = problems();
    assert!(!p.iter().any(|p| p.starts_with("good/")), "{p:#?}");
    assert!(
        !p.iter().any(|p| p.contains("@acme/neg:good is imported")),
        "{p:#?}"
    );
}

#[test]
fn a_broken_imports_section_is_reported() {
    let dir = scratch();
    write(
        dir.path(),
        ".mintswarm/config.yaml",
        "tenets:\n  - not a mapping\n",
    );
    let p: Vec<String> = validate(dir.path())
        .iter()
        .map(ToString::to_string)
        .collect();
    has(
        &p,
        ".mintswarm/config.yaml",
        "must be a mapping, not a list",
    );
}

#[test]
fn a_repository_without_tenets_has_no_problems() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    assert!(validate(dir.path()).is_empty());
}

#[test]
fn this_repository_validates_clean() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let problems = validate(&root);
    assert!(problems.is_empty(), "{problems:#?}");
}
