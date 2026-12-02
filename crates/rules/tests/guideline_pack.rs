//! The guideline pack rules over in-memory pack roots: one breaking case per rule, the exact set
//! of rules each case reports, positions, the base rule and the version rule.
//!
//! The fixtures follow `packs/selftest.py`'s: `alpha`, a valid base pack with string, integer and
//! boolean parameters, a fragment and a file setting (its template in a subdirectory of
//! `settings/`) and two gates; `beta`, a valid pack derived from it; and `plain`, a valid pack
//! with no parameters, settings or gates. Each case edits them and names every
//! `<pack>: <rule>` pair the check must report.

// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_rules::exit::{self, Verdict};
use mintswarm_rules::guideline_pack::{
    EntryKind, Histories, History, NO_BASE_LINE, RULES, Tree, check,
};

const ALPHA_YAML: &str = r#"id: "alpha"
version: 1
name: "Alpha"
description: "A fixture base pack."
detect:
  files: ["**/*.alp"]
  shebangs: ["alpha"]
parameters:
  - name: "package_root"
    type: "string"
    default: "."
    description: "Where is the package?"
  - name: "line_length"
    type: "integer"
    default: 100
    description: "How long may a line be?"
    choices: [80, 100, 120]
  - name: "strict"
    type: "boolean"
    default: true
    description: "Is the linter strict?"
  - name: "greeting"
    type: "string"
    default: "hello"
    description: "How to greet?"
  - name: "other"
    type: "string"
    default: "world"
    description: "Whom?"
    pattern: "[a-z]+"
  - name: "flavour"
    type: "string"
    default: "mild"
    description: "Which flavour?"
    choices: ["mild", "hot"]
    pattern: "[a-z]+"
settings:
  - template: "settings/pyproject.toml"
    target: "{{ package_root }}/pyproject.toml"
    kind: "formatter"
    mode: "fragment"
    section: "tool.alpha"
  - template: "settings/editor/alpha.toml"
    target: "{{ package_root }}/.alpha.toml"
    kind: "linter"
    optional: true
    alternatives: ["{{ package_root }}/setup.cfg"]
gates:
  - name: "alpha-format"
    command: "alpha fmt --check {{ package_root }}"
    kind: "format"
  - name: "alpha-lint"
    command: "alpha lint --strict={{ strict }} {{ package_root }}"
    kind: "lint"
    timeout: 600
"#;

const BETA_YAML: &str = r#"id: "beta"
version: 1
name: "Beta"
base: "alpha"
detect:
  files: ["**/*.bet"]
parameters:
  - name: "beta_root"
    type: "string"
    default: "web"
    description: "Where is Beta?"
settings:
  - template: "settings/pyproject.toml"
    target: "{{ beta_root }}/pyproject.toml"
    kind: "linter"
    mode: "fragment"
    section: "tool.beta"
gates:
  - name: "beta-lint"
    command: "beta lint {{ beta_root }}"
    kind: "lint"
"#;

const PLAIN_YAML: &str = r#"id: "plain"
version: 1
name: "Plain"
detect:
  shebangs: ["plain"]
"#;

/// A file of a fixture pack.
#[derive(Clone)]
enum Content {
    Bytes(Vec<u8>),
    Dir,
    Link,
    Other,
}

fn text(content: &str) -> Content {
    Content::Bytes(content.as_bytes().to_vec())
}

/// The three fixture packs, by id, each a map from relative path to content.
#[derive(Clone)]
struct Fixture {
    packs: BTreeMap<&'static str, BTreeMap<String, Content>>,
}

impl Fixture {
    fn new() -> Self {
        let mut packs = BTreeMap::new();
        packs.insert(
            "alpha",
            BTreeMap::from([
                ("pack.yaml".to_owned(), text(ALPHA_YAML)),
                (
                    "conventions.md".to_owned(),
                    text("# Alpha conventions\n\nSay {{ greeting }} to {{other}}, {{ flavour }}.\n"),
                ),
                (
                    "settings/pyproject.toml".to_owned(),
                    text(
                        "[tool.alpha]\nline-length = {{ line_length }}\n\n[tool.alpha.extra]\nstrict = {{ strict }}\n",
                    ),
                ),
                (
                    "settings/editor/alpha.toml".to_owned(),
                    text("flavour = \"{{ flavour }}\"\n"),
                ),
            ]),
        );
        packs.insert(
            "beta",
            BTreeMap::from([
                ("pack.yaml".to_owned(), text(BETA_YAML)),
                ("conventions.md".to_owned(), text("# Beta conventions\n")),
                ("settings/pyproject.toml".to_owned(), text("[tool.beta]\n")),
            ]),
        );
        packs.insert(
            "plain",
            BTreeMap::from([
                ("pack.yaml".to_owned(), text(PLAIN_YAML)),
                ("conventions.md".to_owned(), text("# Plain conventions\n")),
            ]),
        );
        Fixture { packs }
    }

    fn files(&mut self, pack: &str) -> &mut BTreeMap<String, Content> {
        self.packs.get_mut(pack).expect("a fixture pack")
    }

    /// Replaces the first `old` in `pack`'s file `rel` with `new`.
    fn edit(&mut self, pack: &str, rel: &str, old: &str, new: &str) {
        let Some(Content::Bytes(bytes)) = self.files(pack).get_mut(rel) else {
            panic!("{pack}/{rel} is not a file");
        };
        let current = String::from_utf8(bytes.clone()).expect("UTF-8 fixture text");
        assert!(current.contains(old), "{old:?} is not in {pack}/{rel}");
        *bytes = current.replacen(old, new, 1).into_bytes();
    }

    fn yaml(&mut self, pack: &str, old: &str, new: &str) {
        self.edit(pack, "pack.yaml", old, new);
    }

    fn set(&mut self, pack: &str, rel: &str, content: Content) {
        self.files(pack).insert(rel.to_owned(), content);
    }

    fn remove(&mut self, pack: &str, rel: &str) {
        self.files(pack).remove(rel);
    }

    fn tree(&self) -> Tree {
        let mut tree = Tree::new();
        for (id, files) in &self.packs {
            tree.insert(*id, EntryKind::Dir);
            for (rel, content) in files {
                let path = format!("{id}/{rel}");
                let mut parent = path.as_str();
                while let Some((dir, _)) = parent.rsplit_once('/') {
                    tree.insert(dir, EntryKind::Dir);
                    parent = dir;
                }
                let kind = match content {
                    Content::Bytes(bytes) => EntryKind::File(bytes.clone()),
                    Content::Dir => EntryKind::Dir,
                    Content::Link => EntryKind::Symlink { to_dir: false },
                    Content::Other => EntryKind::Other,
                };
                tree.insert(path, kind);
            }
        }
        tree
    }
}

/// The `<pack>: <rule>` pairs of a check of `fixture`, after checking its summary line.
fn found(fixture: &Fixture) -> (BTreeSet<String>, u8, Vec<String>) {
    let report = check(&fixture.tree(), None).expect("a check without history is usable");
    let lines = report.lines();
    assert_eq!(
        lines.last().map(|l| l.starts_with("check: 3 packs, ")),
        Some(true),
        "{lines:?}"
    );
    let pairs = report
        .violations
        .iter()
        .map(|v| format!("{}: {}", v.pack, v.rule))
        .collect();
    (pairs, exit::code(&Ok(report.verdict())), lines)
}

/// The pairs `expected` names: `rule` for alpha's, `pack:rule` for another pack's.
fn pairs(expected: &str) -> BTreeSet<String> {
    expected
        .split_whitespace()
        .map(|word| match word.split_once(':') {
            Some((pack, rule)) => format!("{pack}: {rule}"),
            None => format!("alpha: {word}"),
        })
        .collect()
}

/// An edit of the fixtures.
type Edit = fn(&mut Fixture);

type Case = (&'static str, Edit, &'static str);

const DESC: &str = "\"A fixture base pack.\"";

/// The second settings entry of alpha, from its `target` line on.
fn setting_one(f: &mut Fixture, old: &str, new: &str) {
    let start = ALPHA_YAML
        .find("  - template: \"settings/editor")
        .expect("setting 1");
    let current = ALPHA_YAML[start..].replacen(old, new, 1);
    let Some(Content::Bytes(bytes)) = f.files("alpha").get_mut("pack.yaml") else {
        panic!("alpha/pack.yaml");
    };
    let mut yaml = String::from_utf8(bytes.clone()).expect("UTF-8");
    let at = yaml
        .find("  - template: \"settings/editor")
        .expect("setting 1");
    let end = at + (ALPHA_YAML.len() - start);
    yaml.replace_range(at..end, &current);
    *bytes = yaml.into_bytes();
}

fn cases() -> Vec<Case> {
    vec![
        // layout
        (
            "pack.yaml missing",
            |f| f.remove("alpha", "pack.yaml"),
            "layout-files",
        ),
        (
            "an extra file",
            |f| f.set("alpha", "notes.txt", text("x\n")),
            "layout-files",
        ),
        (
            "an extra directory",
            |f| f.set("alpha", "docs/x.md", text("x\n")),
            "layout-files",
        ),
        (
            "a symlink under settings/",
            |f| f.set("alpha", "settings/link.toml", Content::Link),
            "layout-files",
        ),
        (
            "a symlink at the top",
            |f| f.set("alpha", "notes.md", Content::Link),
            "layout-files",
        ),
        (
            "a FIFO under settings/",
            |f| f.set("alpha", "settings/fifo", Content::Other),
            "layout-files",
        ),
        (
            "an empty directory under settings/",
            |f| f.set("alpha", "settings/empty", Content::Dir),
            "layout-files",
        ),
        (
            "settings/, no entries",
            |f| f.set("plain", "settings/x.toml", text("x\n")),
            "plain:layout-settings-dir plain:layout-unreferenced",
        ),
        (
            "an empty settings/ without entries",
            |f| f.set("plain", "settings", Content::Dir),
            "plain:layout-settings-dir",
        ),
        (
            "entries without settings/",
            |f| f.remove("beta", "settings/pyproject.toml"),
            "beta:layout-settings-dir beta:path-template",
        ),
        (
            "an unreferenced settings file",
            |f| f.set("alpha", "settings/extra.toml", text("x\n")),
            "layout-unreferenced",
        ),
        (
            "a BOM",
            |f| f.edit("alpha", "conventions.md", "#", "\u{feff}#"),
            "encoding",
        ),
        (
            "a CR byte",
            |f| f.edit("alpha", "conventions.md", "\n\n", "\r\n\r\n"),
            "encoding",
        ),
        (
            "not UTF-8",
            |f| {
                f.set(
                    "alpha",
                    "settings/editor/alpha.toml",
                    Content::Bytes(b"flavour = \"\xff{{ flavour }}\"\n".to_vec()),
                )
            },
            "encoding",
        ),
        (
            "a BOM in pack.yaml",
            |f| f.yaml("alpha", "id: \"alpha\"", "\u{feff}id: \"alpha\""),
            "encoding",
        ),
        (
            "no title",
            |f| f.edit("alpha", "conventions.md", "# Alpha", "Alpha"),
            "conventions-title",
        ),
        (
            "a copy header",
            |f| {
                f.edit(
                    "alpha",
                    "conventions.md",
                    "# ",
                    "<!-- mintswarm-pack: alpha 1 -->\n# ",
                )
            },
            "conventions-title",
        ),
        // YAML
        (
            "unparsable YAML",
            |f| f.yaml("alpha", "name: \"Alpha\"", "name: [\"Alpha\""),
            "yaml-parse",
        ),
        (
            "a list at the top level",
            |f| f.set("plain", "pack.yaml", text("- \"plain\"\n")),
            "plain:yaml-parse",
        ),
        (
            "an empty pack.yaml",
            |f| f.set("plain", "pack.yaml", text("")),
            "plain:yaml-parse",
        ),
        (
            "a duplicate key",
            |f| {
                f.yaml(
                    "alpha",
                    "name: \"Alpha\"",
                    "name: \"Alpha\"\nname: \"Alpha\"",
                )
            },
            "yaml-duplicate-key",
        ),
        (
            "a nested repeat",
            |f| {
                f.yaml(
                    "alpha",
                    "  kind: \"lint\"",
                    "  kind: \"lint\"\n    kind: \"lint\"",
                )
            },
            "yaml-duplicate-key",
        ),
        (
            "a --- line",
            |f| f.yaml("alpha", "id: \"alpha\"", "---\nid: \"alpha\""),
            "yaml-marker",
        ),
        (
            "a ... line",
            |f| f.yaml("alpha", "timeout: 600\n", "timeout: 600\n...\n"),
            "yaml-marker",
        ),
        (
            "two documents",
            |f| {
                f.set(
                    "plain",
                    "pack.yaml",
                    text(&format!("{PLAIN_YAML}---\nid: \"plain\"\n")),
                )
            },
            "plain:yaml-marker",
        ),
        (
            "content on a marker line",
            |f| {
                f.set(
                    "plain",
                    "pack.yaml",
                    text("--- {id: \"plain\", version: 1, name: \"Plain\", detect: {shebangs: [\"plain\"]}}\n"),
                )
            },
            "plain:yaml-marker",
        ),
        (
            "an escape after a comment line",
            |f| {
                f.yaml("alpha", "id: \"alpha\"", "# Alpha\nid: \"alpha\"");
                f.yaml("alpha", DESC, "\"A\\tb\"");
            },
            "yaml-escape",
        ),
        (
            "a two-line string after two comment lines",
            |f| {
                f.yaml("alpha", "id: \"alpha\"", "# Alpha\n# pack\n\nid: \"alpha\"");
                f.yaml("alpha", DESC, "\"A\n  b\"");
            },
            "yaml-multiline-string",
        ),
        (
            "anchor, alias",
            |f| {
                f.yaml("alpha", "name: \"Alpha\"", "name: &n \"Alpha\"");
                f.yaml("alpha", DESC, "*n");
            },
            "yaml-anchor-alias",
        ),
        (
            "a merge key",
            |f| f.yaml("alpha", "detect:\n", "detect:\n  <<: {}\n"),
            "yaml-merge-key",
        ),
        (
            "a flow merge key",
            |f| {
                f.yaml(
                    "plain",
                    "detect:\n  shebangs: [\"plain\"]",
                    "detect: {<<: {}, shebangs: [\"plain\"]}",
                )
            },
            "plain:yaml-merge-key",
        ),
        (
            "a !!int tag",
            |f| f.yaml("alpha", "version: 1", "version: !!int 1"),
            "yaml-tag",
        ),
        (
            "a !!str tag",
            |f| f.yaml("alpha", "name: \"Alpha\"", "name: !!str \"Alpha\""),
            "yaml-tag",
        ),
        (
            "a custom tag",
            |f| f.yaml("alpha", "name: \"Alpha\"", "name: !x \"Alpha\""),
            "yaml-tag",
        ),
        (
            "an unquoted string",
            |f| f.yaml("alpha", "name: \"Alpha\"", "name: Alpha"),
            "yaml-unquoted-string",
        ),
        (
            "an unquoted list item",
            |f| f.yaml("alpha", "\"alpha\"]", "alpha]"),
            "yaml-unquoted-string",
        ),
        (
            "a timestamp",
            |f| f.yaml("alpha", DESC, "2026-11-22"),
            "yaml-unquoted-string",
        ),
        (
            "a literal block scalar",
            |f| f.yaml("alpha", DESC, "|\n  A fixture."),
            "yaml-block-scalar",
        ),
        (
            "a folded block scalar",
            |f| f.yaml("alpha", DESC, ">-\n  A fixture."),
            "yaml-block-scalar",
        ),
        (
            "a string over two lines",
            |f| f.yaml("alpha", DESC, "\"A fixture\n  base pack.\""),
            "yaml-multiline-string",
        ),
        (
            "a single-quoted string over two lines",
            |f| f.yaml("alpha", DESC, "'A\n  b'"),
            "yaml-multiline-string",
        ),
        (
            "a string holding U+0085",
            |f| f.yaml("alpha", "name: \"Alpha\"", "name: \"Al\u{85}pha\""),
            "yaml-multiline-string",
        ),
        (
            "a string holding U+2028",
            |f| f.yaml("alpha", DESC, "\"A fixture\u{2028}base pack.\""),
            "yaml-multiline-string",
        ),
        (
            "a single-quoted string holding U+2029",
            |f| f.yaml("alpha", DESC, "'A fixture\u{2029}base pack.'"),
            "yaml-multiline-string",
        ),
        (
            "a target holding U+2029",
            |f| setting_one(f, "/.alpha.toml", "/a\u{2029}b.toml"),
            "yaml-multiline-string",
        ),
        (
            "a \\t escape",
            |f| f.yaml("alpha", DESC, "\"A fixture\\tbase pack.\""),
            "yaml-escape",
        ),
        (
            "a \\u escape",
            |f| f.yaml("alpha", DESC, "\"A fixture \\u0041\""),
            "yaml-escape",
        ),
        (
            "a leading zero",
            |f| f.yaml("alpha", "version: 1", "version: 01"),
            "yaml-integer",
        ),
        (
            "-0",
            |f| f.yaml("alpha", "default: 100", "default: -0"),
            "yaml-integer param-choices",
        ),
        (
            "a + sign",
            |f| f.yaml("alpha", "version: 1", "version: +1"),
            "yaml-integer",
        ),
        (
            "a hex integer",
            |f| f.yaml("alpha", "version: 1", "version: 0x1"),
            "yaml-integer",
        ),
        (
            "an integer over 2147483647",
            |f| f.yaml("alpha", "version: 1", "version: 2147483648"),
            "yaml-integer",
        ),
        (
            "True",
            |f| f.yaml("alpha", "default: true", "default: True"),
            "yaml-boolean",
        ),
        (
            "a float",
            |f| f.yaml("alpha", "version: 1", "version: 1.5"),
            "yaml-float-null field-type",
        ),
        (
            "a null",
            |f| f.yaml("alpha", DESC, "null"),
            "yaml-float-null field-type",
        ),
        (
            "an exponent",
            |f| f.yaml("alpha", "version: 1", "version: 1e3"),
            "yaml-float-null field-type",
        ),
        // fields
        (
            "an unknown top-level field",
            |f| {
                f.yaml(
                    "alpha",
                    "name: \"Alpha\"",
                    "name: \"Alpha\"\ncolour: \"blue\"",
                )
            },
            "field-unknown",
        ),
        (
            "an unknown gate field",
            |f| {
                f.yaml(
                    "alpha",
                    "    kind: \"format\"",
                    "    kind: \"format\"\n    shell: \"bash\"",
                )
            },
            "field-unknown",
        ),
        (
            "name missing",
            |f| f.yaml("alpha", "name: \"Alpha\"\n", ""),
            "field-missing",
        ),
        (
            "a parameter description missing",
            |f| f.yaml("alpha", "    description: \"How to greet?\"\n", ""),
            "field-missing",
        ),
        (
            "detect missing",
            |f| f.yaml("plain", "detect:\n  shebangs: [\"plain\"]\n", ""),
            "plain:field-missing",
        ),
        (
            "name an integer",
            |f| f.yaml("alpha", "name: \"Alpha\"", "name: 3"),
            "field-type",
        ),
        (
            "version a boolean",
            |f| f.yaml("alpha", "version: 1", "version: true"),
            "field-type",
        ),
        (
            "optional a string",
            |f| f.yaml("alpha", "optional: true", "optional: \"yes\""),
            "field-type",
        ),
        (
            "detect files a string",
            |f| f.yaml("alpha", "[\"**/*.alp\"]", "\"**/*.alp\""),
            "field-type",
        ),
        (
            "a parameter that is a string",
            |f| f.yaml("plain", "detect:", "parameters: [\"x\"]\ndetect:"),
            "plain:field-type",
        ),
        (
            "a parameter type outside the enum",
            |f| {
                f.yaml(
                    "alpha",
                    "type: \"string\"\n    default: \"hello\"",
                    "type: \"text\"\n    default: \"hello\"",
                )
            },
            "field-enum",
        ),
        (
            "a settings kind outside the enum",
            |f| f.yaml("alpha", "kind: \"formatter\"", "kind: \"beautifier\""),
            "field-enum",
        ),
        (
            "a settings mode outside the enum",
            |f| setting_one(f, "optional: true", "optional: true\n    mode: \"partial\""),
            "field-enum",
        ),
        (
            "a gate kind outside the enum",
            |f| f.yaml("alpha", "kind: \"format\"", "kind: \"style\""),
            "field-enum",
        ),
        (
            "an id other than the directory",
            |f| f.yaml("plain", "id: \"plain\"", "id: \"other\""),
            "plain:id",
        ),
        (
            "an id with capitals",
            |f| f.yaml("plain", "id: \"plain\"", "id: \"Plain\""),
            "plain:id",
        ),
        (
            "version 0",
            |f| f.yaml("alpha", "version: 1", "version: 0"),
            "version-min",
        ),
        (
            "detect empty",
            |f| {
                f.yaml(
                    "alpha",
                    "detect:\n  files: [\"**/*.alp\"]\n  shebangs: [\"alpha\"]",
                    "detect: {}",
                )
            },
            "detect-empty",
        ),
        (
            "detect lists empty",
            |f| {
                f.yaml(
                    "alpha",
                    "detect:\n  files: [\"**/*.alp\"]\n  shebangs: [\"alpha\"]",
                    "detect:\n  files: []\n  shebangs: []",
                )
            },
            "detect-empty",
        ),
        // parameters
        (
            "name Greeting",
            |f| {
                f.yaml("alpha", "name: \"greeting\"", "name: \"Greeting\"");
                f.edit("alpha", "conventions.md", "{{ greeting }}", "");
            },
            "param-name",
        ),
        (
            "a parameter name repeated",
            |f| {
                f.yaml(
                    "alpha",
                    "settings:\n",
                    "  - name: \"other\"\n    type: \"string\"\n    default: \"world\"\n    description: \"Whom?\"\nsettings:\n",
                )
            },
            "param-unique",
        ),
        (
            "a default of another type",
            |f| f.yaml("alpha", "default: 100", "default: \"100\""),
            "param-default",
        ),
        (
            "a boolean default 1",
            |f| f.yaml("alpha", "default: true", "default: 1"),
            "param-default",
        ),
        (
            "choices on a boolean",
            |f| {
                f.yaml(
                    "alpha",
                    "default: true",
                    "default: true\n    choices: [true, false]",
                )
            },
            "param-choices",
        ),
        (
            "choices empty",
            |f| f.yaml("alpha", "choices: [80, 100, 120]", "choices: []"),
            "param-choices",
        ),
        (
            "a choice repeated",
            |f| f.yaml("alpha", "choices: [80, 100, 120]", "choices: [80, 80, 100]"),
            "param-choices",
        ),
        (
            "choices without the default",
            |f| f.yaml("alpha", "choices: [80, 100, 120]", "choices: [80, 120]"),
            "param-choices",
        ),
        (
            "a choice of another type",
            |f| {
                f.yaml(
                    "alpha",
                    "choices: [80, 100, 120]",
                    "choices: [80, \"100\", 100]",
                )
            },
            "param-choices",
        ),
        (
            "a pattern on an integer",
            |f| {
                f.yaml(
                    "alpha",
                    "choices: [80, 100, 120]",
                    "choices: [80, 100, 120]\n    pattern: \"[0-9]+\"",
                )
            },
            "param-pattern",
        ),
        (
            "a pattern on a boolean",
            |f| {
                f.yaml(
                    "alpha",
                    "default: true",
                    "default: true\n    pattern: \"true\"",
                )
            },
            "param-pattern",
        ),
        (
            "a pattern that does not compile under regex",
            |f| {
                f.yaml(
                    "alpha",
                    "description: \"Whom?\"\n    pattern: \"[a-z]+\"",
                    "description: \"Whom?\"\n    pattern: \"[a-\"",
                )
            },
            "param-pattern",
        ),
        (
            "a lookahead, which regex refuses",
            |f| {
                f.yaml(
                    "alpha",
                    "description: \"Whom?\"\n    pattern: \"[a-z]+\"",
                    "description: \"Whom?\"\n    pattern: \"(?=w)[a-z]+\"",
                )
            },
            "param-pattern",
        ),
        (
            "a choice not matching the pattern",
            |f| {
                f.yaml(
                    "alpha",
                    "    choices: [\"mild\", \"hot\"]\n    pattern: \"[a-z]+\"",
                    "    choices: [\"mild\", \"hot\"]\n    pattern: \"[a-z]{4}\"",
                )
            },
            "value-string",
        ),
        (
            "a default not matching the pattern",
            |f| f.yaml("alpha", "default: \"world\"", "default: \"World\""),
            "value-string",
        ),
        (
            "a default with a Cf character",
            |f| f.yaml("alpha", "default: \"hello\"", "default: \"hi\u{200b}\""),
            "value-string",
        ),
        (
            "a default with U+2028",
            |f| {
                f.yaml(
                    "alpha",
                    "default: \"hello\"",
                    "default: \"hi\u{2028}there\"",
                )
            },
            "value-string yaml-multiline-string",
        ),
        (
            "a path value with a space",
            |f| f.yaml("alpha", "default: \".\"", "default: \"my dir\""),
            "value-string",
        ),
        (
            "a path value starting with -",
            |f| f.yaml("alpha", "default: \".\"", "default: \"-x\""),
            "value-string",
        ),
        // settings
        (
            "a fragment without a section",
            |f| f.yaml("alpha", "    section: \"tool.alpha\"\n", ""),
            "section",
        ),
        (
            "a file with a section",
            |f| {
                setting_one(
                    f,
                    "optional: true",
                    "optional: true\n    section: \"tool.alpha\"",
                )
            },
            "section",
        ),
        (
            "a placeholder inside a segment",
            |f| {
                f.yaml(
                    "alpha",
                    "\"{{ package_root }}/pyproject.toml\"",
                    "\"{{ package_root }}pyproject.toml\"",
                )
            },
            "path-placeholder-segment",
        ),
        (
            "a last-segment placeholder",
            |f| {
                setting_one(
                    f,
                    "[\"{{ package_root }}/setup.cfg\"]",
                    "[\"{{ package_root }}\"]",
                )
            },
            "path-placeholder-segment path-alternatives",
        ),
        (
            "a placeholder after text",
            |f| {
                setting_one(
                    f,
                    "[\"{{ package_root }}/setup.cfg\"]",
                    "[\"x{{ package_root }}/setup.cfg\"]",
                )
            },
            "path-placeholder-segment",
        ),
        (
            "a target with ..",
            |f| {
                f.yaml(
                    "alpha",
                    "\"{{ package_root }}/pyproject.toml\"",
                    "\"../pyproject.toml\"",
                )
            },
            "path-target",
        ),
        (
            "a target under .GIT",
            |f| setting_one(f, "/.alpha.toml", "/.GIT/alpha.toml"),
            "path-target",
        ),
        (
            "an absolute target",
            |f| {
                setting_one(
                    f,
                    "\"{{ package_root }}/.alpha.toml\"",
                    "\"/{{ package_root }}/alpha.toml\"",
                )
            },
            "path-target",
        ),
        (
            "a target with an empty segment",
            |f| setting_one(f, "/.alpha.toml", "//alpha.toml"),
            "path-target",
        ),
        (
            "a target with a backslash",
            |f| setting_one(f, "/.alpha.toml", "/a\\\\b.toml"),
            "path-target",
        ),
        (
            "a target with a glob",
            |f| setting_one(f, "/.alpha.toml", "/*.toml"),
            "path-target",
        ),
        (
            "a target of only .",
            |f| setting_one(f, "/.alpha.toml", "/."),
            "path-target",
        ),
        (
            "an alternative with ..",
            |f| setting_one(f, "/setup.cfg", "/../setup.cfg"),
            "path-alternatives",
        ),
        (
            "template ./",
            |f| {
                f.yaml(
                    "alpha",
                    "\"settings/editor/alpha.toml\"",
                    "\"settings/./editor/alpha.toml\"",
                )
            },
            "path-template layout-unreferenced",
        ),
        (
            "a template outside settings/",
            |f| {
                f.yaml(
                    "alpha",
                    "\"settings/editor/alpha.toml\"",
                    "\"conventions.md\"",
                )
            },
            "path-template layout-unreferenced",
        ),
        (
            "template of no file",
            |f| {
                f.yaml(
                    "alpha",
                    "\"settings/editor/alpha.toml\"",
                    "\"settings/editor/beta.toml\"",
                )
            },
            "path-template layout-unreferenced",
        ),
        (
            "template glob",
            |f| {
                f.yaml(
                    "alpha",
                    "\"settings/editor/alpha.toml\"",
                    "\"settings/editor/*.toml\"",
                )
            },
            "path-template layout-unreferenced",
        ),
        (
            "a fragment not starting with a header",
            |f| {
                f.edit(
                    "alpha",
                    "settings/pyproject.toml",
                    "[tool.alpha]\n",
                    "# x\n[tool.alpha]\n",
                )
            },
            "fragment-header",
        ),
        (
            "a fragment header of another section",
            |f| {
                f.edit(
                    "alpha",
                    "settings/pyproject.toml",
                    "[tool.alpha.extra]",
                    "[tool.other]",
                )
            },
            "fragment-header",
        ),
        (
            "a fragment header sharing a prefix",
            |f| {
                f.edit(
                    "alpha",
                    "settings/pyproject.toml",
                    "[tool.alpha.extra]",
                    "[tool.alphabet]",
                )
            },
            "fragment-header",
        ),
        (
            "a fragment header with an empty rest",
            |f| {
                f.edit(
                    "alpha",
                    "settings/pyproject.toml",
                    "[tool.alpha.extra]",
                    "[tool.alpha.]",
                )
            },
            "fragment-header",
        ),
        (
            "a fragment header repeated",
            |f| {
                f.edit(
                    "alpha",
                    "settings/pyproject.toml",
                    "[tool.alpha.extra]",
                    "[ tool.alpha ] # x",
                )
            },
            "fragment-header",
        ),
        (
            "a [[...]] header",
            |f| {
                f.edit(
                    "alpha",
                    "settings/pyproject.toml",
                    "[tool.alpha.extra]",
                    "[[tool.alpha.extra]]",
                )
            },
            "fragment-header",
        ),
        (
            "a file entry sharing a target",
            |f| {
                setting_one(
                    f,
                    "\"{{ package_root }}/.alpha.toml\"",
                    "\"{{ package_root }}/pyproject.toml\"",
                )
            },
            "settings-unique",
        ),
        (
            "a target and section repeated",
            |f| {
                f.yaml(
                    "alpha",
                    "gates:\n",
                    "  - template: \"settings/pyproject.toml\"\n    target: \"{{ package_root }}/pyproject.toml\"\n    kind: \"formatter\"\n    mode: \"fragment\"\n    section: \"tool.alpha\"\ngates:\n",
                )
            },
            "settings-unique",
        ),
        (
            "repeated once rendered",
            |f| {
                f.yaml(
                    "alpha",
                    "gates:\n",
                    "  - template: \"settings/pyproject.toml\"\n    target: \"./pyproject.toml\"\n    kind: \"formatter\"\n    mode: \"fragment\"\n    section: \"tool.alpha\"\ngates:\n",
                )
            },
            "settings-unique",
        ),
        (
            "a derived entry repeating the base's",
            |f| {
                f.yaml("beta", "section: \"tool.beta\"", "section: \"tool.alpha\"");
                f.yaml("beta", "default: \"web\"", "default: \".\"");
                f.edit(
                    "beta",
                    "settings/pyproject.toml",
                    "[tool.beta]",
                    "[tool.alpha]",
                );
            },
            "beta:settings-unique",
        ),
        // gates
        (
            "a gate name without the id",
            |f| f.yaml("alpha", "name: \"alpha-format\"", "name: \"format\""),
            "gate-name",
        ),
        (
            "a gate name of another pack",
            |f| f.yaml("alpha", "name: \"alpha-format\"", "name: \"beta-format\""),
            "gate-name",
        ),
        (
            "a gate name repeated",
            |f| f.yaml("alpha", "name: \"alpha-format\"", "name: \"alpha-lint\""),
            "gate-unique",
        ),
        (
            "a timeout of 0",
            |f| f.yaml("alpha", "timeout: 600", "timeout: 0"),
            "gate-timeout",
        ),
        (
            "a command shlex refuses",
            |f| {
                f.yaml(
                    "alpha",
                    "\"alpha fmt --check {{ package_root }}\"",
                    "\"alpha 'fmt {{ package_root }}\"",
                )
            },
            "gate-command",
        ),
        (
            "a command of no word",
            |f| {
                f.yaml("alpha", "    timeout: 600\n", "    timeout: 600\n  - name: \"alpha-x\"\n    command: \" \"\n    kind: \"test\"\n")
            },
            "gate-command",
        ),
        // templates
        (
            "an undeclared placeholder",
            |f| f.edit("alpha", "conventions.md", "Say", "{{ nobody }} Say"),
            "placeholder-undeclared",
        ),
        (
            "${{ false }}",
            |f| f.edit("alpha", "conventions.md", "Say", "${{ false }} Say"),
            "placeholder-undeclared",
        ),
        (
            "an undeclared placeholder in a command",
            |f| {
                f.yaml(
                    "alpha",
                    "\"alpha fmt --check {{ package_root }}\"",
                    "\"alpha {{ nobody }}\"",
                )
            },
            "placeholder-undeclared",
        ),
        (
            "a base parameter used",
            |f| {
                f.yaml(
                    "beta",
                    "\"beta lint {{ beta_root }}\"",
                    "\"beta {{ beta_root }} {{ strict }}\"",
                )
            },
            "beta:placeholder-undeclared",
        ),
        (
            "an unused parameter",
            |f| {
                f.yaml(
                    "alpha",
                    "settings:\n",
                    "  - name: \"spare\"\n    type: \"boolean\"\n    default: false\n    description: \"Spare?\"\nsettings:\n",
                )
            },
            "placeholder-unused",
        ),
        (
            "a placeholder in description",
            |f| f.yaml("alpha", DESC, "\"{{ greeting }}\""),
            "placeholder-not-allowed",
        ),
        (
            "a placeholder in detect",
            |f| f.yaml("alpha", "\"**/*.alp\"", "\"{{ package_root }}/*.alp\""),
            "placeholder-not-allowed",
        ),
        (
            "section placeholder",
            |f| {
                f.yaml(
                    "alpha",
                    "section: \"tool.alpha\"",
                    "section: \"{{ greeting }}\"",
                )
            },
            "placeholder-not-allowed fragment-header",
        ),
        (
            "a placeholder in a default",
            |f| f.yaml("alpha", "default: \"hello\"", "default: \"{{ other }}\""),
            "placeholder-not-allowed",
        ),
        // base packs
        (
            "a base naming the pack itself",
            |f| {
                f.yaml(
                    "plain",
                    "name: \"Plain\"",
                    "name: \"Plain\"\nbase: \"plain\"",
                )
            },
            "plain:base",
        ),
        (
            "a base naming no pack",
            |f| f.yaml("beta", "base: \"alpha\"", "base: \"gamma\""),
            "beta:base",
        ),
        (
            "a base with a base",
            |f| {
                f.yaml(
                    "plain",
                    "name: \"Plain\"",
                    "name: \"Plain\"\nbase: \"beta\"",
                )
            },
            "plain:base",
        ),
    ]
}

#[test]
fn the_fixtures_comply() {
    let (found, code, lines) = found(&Fixture::new());
    assert!(found.is_empty(), "{lines:?}");
    assert_eq!(code, 0);
    assert_eq!(lines, [NO_BASE_LINE, "check: 3 packs, 0 violations"]);
}

#[test]
fn passing_edge_cases_report_nothing() {
    let edits: Vec<(&str, Edit)> = vec![
        ("integer 0", |f| {
            f.yaml(
                "alpha",
                "settings:\n",
                "  - name: \"retries\"\n    type: \"integer\"\n    default: 0\n    description: \"How many retries?\"\nsettings:\n",
            );
            f.edit(
                "alpha",
                "settings/pyproject.toml",
                "\n\n",
                "\nr = {{ retries }}\n\n",
            );
        }),
        ("a single-quoted pattern with \\d", |f| {
            f.yaml("alpha", "pattern: \"[a-z]+\"", "pattern: '[a-z]+|\\d+'")
        }),
        ("${{ secrets.TOKEN }}, {{- x }}, {{ Name }}", |f| {
            f.edit(
                "alpha",
                "conventions.md",
                "Say",
                "${{ secrets.TOKEN }} {{- x }} {{ Name }}",
            )
        }),
        ("an integer at the 32-bit limit", |f| {
            f.yaml("alpha", "version: 1", "version: 2147483647")
        }),
        ("one leading comment line", |f| {
            f.yaml("alpha", "id: \"alpha\"", "# Alpha\nid: \"alpha\"");
            f.yaml("alpha", DESC, "\"A, <<: b\"");
        }),
        ("two leading comment lines and a blank", |f| {
            f.yaml("alpha", "id: \"alpha\"", "# Alpha\n# pack\n\nid: \"alpha\"");
            f.yaml("alpha", DESC, "\"A, \\\"<<: b\\\"\"");
        }),
        ("a single-quoted string with a doubled quote", |f| {
            f.yaml("alpha", DESC, "'it''s a pack'")
        }),
    ];
    for (name, edit) in edits {
        let mut fixture = Fixture::new();
        edit(&mut fixture);
        let (found, code, lines) = found(&fixture);
        assert!(found.is_empty(), "{name}: {lines:?}");
        assert_eq!(code, 0, "{name}");
    }
}

#[test]
fn each_breaking_case_reports_exactly_its_rules_and_exits_1() {
    for (name, edit, expected) in cases() {
        let mut fixture = Fixture::new();
        edit(&mut fixture);
        let (found, code, lines) = found(&fixture);
        assert_eq!(found, pairs(expected), "{name}: {lines:#?}");
        assert_eq!(code, 1, "{name}");
    }
}

#[test]
fn every_rule_but_version_bump_has_a_breaking_case() {
    let covered: BTreeSet<String> = cases()
        .into_iter()
        .flat_map(|(_, _, expected)| pairs(expected))
        .map(|pair| {
            pair.split_once(": ")
                .map(|(_, rule)| rule.to_owned())
                .unwrap_or_default()
        })
        .collect();
    let rules: BTreeSet<String> = RULES
        .iter()
        .filter(|rule| **rule != "version-bump")
        .map(|rule| (*rule).to_owned())
        .collect();
    assert_eq!(covered, rules);
}

#[test]
fn param_pattern_has_both_halves() {
    let mut on_integer = Fixture::new();
    on_integer.yaml(
        "alpha",
        "choices: [80, 100, 120]",
        "choices: [80, 100, 120]\n    pattern: \"[0-9]+\"",
    );
    let (_, _, lines) = found(&on_integer);
    assert!(
        lines.iter().any(|l| l.starts_with("alpha: param-pattern: pack.yaml:18:14: parameters[1].pattern: is not allowed for integer")),
        "{lines:?}"
    );
    let mut not_compiling = Fixture::new();
    not_compiling.yaml("alpha", "pattern: \"[a-z]+\"", "pattern: \"[a-\"");
    let (_, _, lines) = found(&not_compiling);
    assert!(
        lines.iter().any(|l| l.starts_with(
            "alpha: param-pattern: pack.yaml:30:14: parameters[4].pattern: does not compile: "
        )),
        "{lines:?}"
    );
}

#[test]
fn positions_count_leading_comment_lines() {
    let mut fixture = Fixture::new();
    fixture.yaml("alpha", "id: \"alpha\"", "# Alpha\n# pack\n\nid: \"alpha\"");
    fixture.yaml("alpha", "version: 1", "version: 0");
    let (_, _, lines) = found(&fixture);
    assert!(
        lines.contains(&"alpha: version-min: pack.yaml:5:10: version: 0 is below 1".to_owned()),
        "{lines:?}"
    );
}

#[test]
fn two_file_entries_sharing_a_target_give_one_line() {
    let mut fixture = Fixture::new();
    setting_one(
        &mut fixture,
        "\"{{ package_root }}/.alpha.toml\"",
        "\"{{ package_root }}/pyproject.toml\"",
    );
    fixture.yaml(
        "alpha",
        "    mode: \"fragment\"\n    section: \"tool.alpha\"\n",
        "",
    );
    let (_, _, lines) = found(&fixture);
    let unique: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("settings-unique"))
        .collect();
    assert_eq!(
        unique,
        [
            "alpha: settings-unique: pack.yaml: settings[0] is a file entry whose target 'pyproject.toml' settings[1] also use"
        ],
        "{lines:?}"
    );
}

#[test]
fn a_symlink_to_a_directory_in_the_root_is_reported_and_not_a_pack() {
    let mut tree = Fixture::new().tree();
    tree.insert("link", EntryKind::Symlink { to_dir: true });
    tree.insert("notes.md", EntryKind::File(b"x".to_vec()));
    tree.insert("file-link", EntryKind::Symlink { to_dir: false });
    let report = check(&tree, None).unwrap();
    assert_eq!(
        report.lines(),
        [
            "link: layout-files: link: a symlink to a directory in the pack root",
            NO_BASE_LINE,
            "check: 3 packs, 1 violations",
        ]
    );
}

#[test]
fn a_root_without_packs_complies() {
    let report = check(&Tree::new(), None).unwrap();
    assert_eq!(report.verdict(), Verdict::Clean);
    assert_eq!(
        report.lines(),
        [NO_BASE_LINE, "check: 0 packs, 0 violations"]
    );
}

// --- the version rule --------------------------------------------------------

fn alpha_at(version: i64) -> Vec<u8> {
    ALPHA_YAML
        .replacen("version: 1", &format!("version: {version}"), 1)
        .into_bytes()
}

fn with_alpha_version(version: i64) -> Tree {
    let mut fixture = Fixture::new();
    fixture.yaml("alpha", "version: 1", &format!("version: {version}"));
    fixture.tree()
}

fn version_lines(tree: &Tree, history: History) -> Result<Vec<String>, String> {
    let histories: Histories = BTreeMap::from([("alpha".to_owned(), history)]);
    check(tree, Some(&histories))
        .map(|report| report.lines())
        .map_err(|unusable| unusable.message().to_owned())
}

fn changed(version: i64) -> History {
    History::Changed {
        name: "abc:packs/alpha/pack.yaml".to_owned(),
        pack_yaml: alpha_at(version),
    }
}

#[test]
fn version_bump_accepts_a_bump_by_one() {
    let lines = version_lines(&with_alpha_version(3), changed(2)).unwrap();
    assert_eq!(lines, ["check: 3 packs, 0 violations"]);
}

#[test]
fn version_bump_refuses_another_bump() {
    for version in [2, 4] {
        let lines = version_lines(&with_alpha_version(version), changed(2)).unwrap();
        let expected = format!(
            "alpha: version-bump: pack.yaml: version {version}; the pack changed since 2, so it is 3"
        );
        assert_eq!(lines, [expected.as_str(), "check: 3 packs, 1 violations"]);
    }
}

#[test]
fn version_bump_accepts_a_new_pack_at_1() {
    let lines = version_lines(&with_alpha_version(1), History::New).unwrap();
    assert_eq!(lines, ["check: 3 packs, 0 violations"]);
}

#[test]
fn version_bump_refuses_a_new_pack_not_at_1() {
    let lines = version_lines(&with_alpha_version(2), History::New).unwrap();
    assert_eq!(
        lines,
        [
            "alpha: version-bump: pack.yaml: a new pack starts at version 1, not 2",
            "check: 3 packs, 1 violations"
        ]
    );
}

#[test]
fn version_bump_ignores_an_unchanged_pack() {
    let lines = version_lines(&with_alpha_version(7), History::Unchanged).unwrap();
    assert_eq!(lines, ["check: 3 packs, 0 violations"]);
}

#[test]
fn version_bump_finds_an_unreadable_merge_base_version_unusable() {
    for bytes in [
        b"version: \"two\"\n".to_vec(),
        b"- 1\n".to_vec(),
        b"\xff".to_vec(),
    ] {
        let history = History::Changed {
            name: "abc:packs/alpha/pack.yaml".to_owned(),
            pack_yaml: bytes,
        };
        let error = version_lines(&with_alpha_version(2), history).unwrap_err();
        assert_eq!(
            error,
            "cannot read the version of abc:packs/alpha/pack.yaml"
        );
    }
}

#[test]
fn version_bump_without_facts_is_not_evaluated() {
    let report = check(&with_alpha_version(9), None).unwrap();
    assert!(!report.version_evaluated);
    assert_eq!(
        report.lines(),
        [NO_BASE_LINE, "check: 3 packs, 0 violations"]
    );
}
