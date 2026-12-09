//! `validate`: every cross-document rule fails once in a scratch repository.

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
    write(
        root,
        "good/pack.yaml",
        "id: \"good\"\nname: \"Good\"\nparameters:\n  - { name: \"strict\", type: \"boolean\", default: false }\n  - { name: \"level\", type: \"integer\", default: 20 }\n",
    );
    write(root, "good/tenets/fine.md", GOOD_TENET);
    write(
        root,
        "good/tenets/conditioned.md",
        "---\nid: \"@acme/neg:good/conditioned\"\nstatement: \"Only when strict.\"\nstrength: \"should\"\nwhen: { strict: true, level: { min: 20 } }\n---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n",
    );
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
  - { id: "partial", run: { x: "x {{ px }}", z: "z" }, output: "text", uses: ["fmt"] }
  - { id: "plain", run: "tsc -p {{ project }}", output: "text", report: "{{ outdir }}/out.sarif" }
  - { id: "ghost", run: "g", output: "text", uses: ["missing-tool"] }
  - { id: "plain", run: "tsc", output: "text" }
"#,
    );
    write(
        root,
        "packs/bad/tenets/wide.md",
        "---\nid: \"@acme/neg:bad/other\"\nstatement: \"Wrap at {{ width2 }}.\"\nstrength: \"should\"\napplies: { kind: [\"code\", \"plan\"], system: { lang: [\"typescript\", \"javascript\"] } }\ncheck: { gate: \"nowhere\" }\n---\n## Rationale\nr\n",
    );
    let conditioned = |slug: &str, when: &str| {
        format!(
            "---\nid: \"@acme/neg:bad/{slug}\"\nstatement: \"S.\"\nstrength: \"should\"\napplies: {{ kind: [\"code\"] }}\nwhen: {when}\n---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n"
        )
    };
    write(
        root,
        "packs/bad/tenets/when-names.md",
        &conditioned(
            "when-names",
            "{ ghost: true, width: { min: 9, max: 1 }, mode: \"z\" }",
        ),
    );
    write(
        root,
        "packs/bad/tenets/when-types.md",
        &conditioned("when-types", "{ mode: { min: 1 }, width: [\"x\"] }"),
    );
    write(
        root,
        "packs/bad/tenets/when-empty.md",
        &conditioned("when-empty", "{ width: {}, mode: [] }"),
    );
    write(
        root,
        "packs/bad/tenets/when-shape.md",
        &conditioned("when-shape", "{ width: { min: 1, foo: 2 } }"),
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
    has(&p, pack, "gate plain uses undeclared parameter project");
    has(&p, pack, "gate plain uses undeclared parameter outdir");
    has(&p, pack, "gate partial uses undeclared parameter px");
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
    let names = "packs/bad/tenets/when-names.md";
    has(&p, names, "when names undeclared parameter ghost");
    has(&p, names, "when.width has min 9 above max 1");
    has(
        &p,
        names,
        "when.mode compares with String(\"z\"), which is not one of its choices",
    );
    let types = "packs/bad/tenets/when-types.md";
    has(
        &p,
        types,
        "when.mode gives bounds, but mode is of type string",
    );
    has(
        &p,
        types,
        "when.width compares with String(\"x\"), which is not of type integer",
    );
    let empty = "packs/bad/tenets/when-empty.md";
    has(&p, empty, "when.width gives neither min nor max");
    has(&p, empty, "when.mode lists no value");
    has(
        &p,
        "packs/bad/tenets/when-shape.md",
        "a value, a list of values, or { min, max } bounds on an integer",
    );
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
