//! The guideline pack render over an in-memory pack root: the whole JSON text of one fixture
//! pack rendered with its defaults and with given integer, boolean and string values, the
//! single-pass rule, a derived pack rendered alone, given values that break rules, and unusable
//! requests.
//!
//! The expected texts were recorded from `packs/pack.py render` on the same fixture.

// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use mintswarm_rules::guideline_pack::{EntryKind, Rendered, Tree, render};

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

const RENDERED_WITH_DEFAULTS: &str = r##"{
  "pack": "alpha",
  "version": 1,
  "values": {
    "package_root": ".",
    "line_length": 100,
    "strict": true,
    "greeting": "hello",
    "other": "world",
    "flavour": "mild"
  },
  "conventions": "# Alpha conventions\n\nSay hello to world, mild.\n",
  "settings": [
    {
      "template": "settings/pyproject.toml",
      "target": "pyproject.toml",
      "kind": "formatter",
      "mode": "fragment",
      "section": "tool.alpha",
      "optional": false,
      "alternatives": [],
      "text": "[tool.alpha]\nline-length = 100\n\n[tool.alpha.extra]\nstrict = true\n"
    },
    {
      "template": "settings/editor/alpha.toml",
      "target": ".alpha.toml",
      "kind": "linter",
      "mode": "file",
      "section": null,
      "optional": true,
      "alternatives": [
        "setup.cfg"
      ],
      "text": "flavour = \"mild\"\n"
    }
  ],
  "gates": [
    {
      "name": "alpha-format",
      "command": "alpha fmt --check ."
    },
    {
      "name": "alpha-lint",
      "command": "alpha lint --strict=true .",
      "timeout": 600
    }
  ]
}"##;

const RENDERED_WITH_VALUES: &str = r##"{
  "pack": "alpha",
  "version": 1,
  "values": {
    "package_root": "src/app",
    "line_length": 120,
    "strict": false,
    "greeting": "héllo",
    "other": "world",
    "flavour": "mild"
  },
  "conventions": "# Alpha conventions\n\nSay héllo to world, mild.\n",
  "settings": [
    {
      "template": "settings/pyproject.toml",
      "target": "src/app/pyproject.toml",
      "kind": "formatter",
      "mode": "fragment",
      "section": "tool.alpha",
      "optional": false,
      "alternatives": [],
      "text": "[tool.alpha]\nline-length = 120\n\n[tool.alpha.extra]\nstrict = false\n"
    },
    {
      "template": "settings/editor/alpha.toml",
      "target": "src/app/.alpha.toml",
      "kind": "linter",
      "mode": "file",
      "section": null,
      "optional": true,
      "alternatives": [
        "src/app/setup.cfg"
      ],
      "text": "flavour = \"mild\"\n"
    }
  ],
  "gates": [
    {
      "name": "alpha-format",
      "command": "alpha fmt --check src/app"
    },
    {
      "name": "alpha-lint",
      "command": "alpha lint --strict=false src/app",
      "timeout": 600
    }
  ]
}"##;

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
gates:
  - name: "beta-lint"
    command: "beta lint {{ beta_root }}"
    kind: "lint"
"#;

fn file(tree: &mut Tree, path: &str, text: &str) {
    tree.insert(path, EntryKind::File(text.as_bytes().to_vec()));
}

fn tree() -> Tree {
    let mut tree = Tree::new();
    for dir in ["alpha", "alpha/settings", "alpha/settings/editor", "beta"] {
        tree.insert(dir, EntryKind::Dir);
    }
    file(&mut tree, "alpha/pack.yaml", ALPHA_YAML);
    file(
        &mut tree,
        "alpha/conventions.md",
        "# Alpha conventions\n\nSay {{ greeting }} to {{other}}, {{ flavour }}.\n",
    );
    file(
        &mut tree,
        "alpha/settings/pyproject.toml",
        "[tool.alpha]\nline-length = {{ line_length }}\n\n[tool.alpha.extra]\nstrict = {{ strict }}\n",
    );
    file(
        &mut tree,
        "alpha/settings/editor/alpha.toml",
        "flavour = \"{{ flavour }}\"\n",
    );
    file(&mut tree, "beta/pack.yaml", BETA_YAML);
    file(&mut tree, "beta/conventions.md", "# Beta conventions\n");
    tree
}

fn given(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn rendered(id: &str, pairs: &[(&str, &str)]) -> String {
    match render(&tree(), id, &given(pairs)) {
        Ok(Rendered::Json(text)) => text,
        other => panic!("{id} {pairs:?} does not render: {other:?}"),
    }
}

fn violations(pairs: &[(&str, &str)]) -> Vec<String> {
    match render(&tree(), "alpha", &given(pairs)) {
        Ok(Rendered::Violations(found)) => found.iter().map(ToString::to_string).collect(),
        other => panic!("{pairs:?} renders: {other:?}"),
    }
}

fn unusable(id: &str, pairs: &[(&str, &str)]) -> String {
    match render(&tree(), id, &given(pairs)) {
        Err(error) => error.message().to_owned(),
        other => panic!("{id} {pairs:?} is usable: {other:?}"),
    }
}

#[test]
fn render_with_defaults_gives_the_recorded_text() {
    assert_eq!(rendered("alpha", &[]), RENDERED_WITH_DEFAULTS);
}

#[test]
fn render_with_typed_values_gives_the_recorded_text() {
    let text = rendered(
        "alpha",
        &[
            ("line_length", "120"),
            ("strict", "false"),
            ("greeting", "h\u{e9}llo"),
            ("package_root", "src/app"),
        ],
    );
    assert_eq!(text, RENDERED_WITH_VALUES);
}

#[test]
fn the_keys_come_in_order() {
    let text = rendered("alpha", &[]);
    let keys: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("  \"") && !line.starts_with("   "))
        .filter_map(|line| line.trim_start().strip_prefix('"')?.split('"').next())
        .collect();
    assert_eq!(
        keys,
        [
            "pack",
            "version",
            "values",
            "conventions",
            "settings",
            "gates"
        ]
    );
}

#[test]
fn render_is_a_single_pass() {
    let text = rendered("alpha", &[("greeting", "{{ other }}")]);
    let expected = r##""conventions": "# Alpha conventions\n\nSay {{ other }} to world, mild.\n""##;
    assert!(text.contains(expected), "{text}");
}

#[test]
fn a_derived_pack_renders_alone() {
    let text = rendered("beta", &[]);
    assert!(text.contains(r#""settings": []"#), "{text}");
    assert!(text.contains(r#""command": "beta lint web""#), "{text}");
    assert!(!text.contains("alpha"), "{text}");
}

#[test]
fn given_values_that_break_rules_are_violations() {
    assert_eq!(
        violations(&[("flavour", "spicy")]),
        ["alpha: param-choices: flavour='spicy' is not one of ['mild', 'hot']"]
    );
    assert_eq!(
        violations(&[("other", "World")]),
        ["alpha: value-string: other='World' does not fully match the pattern '[a-z]+'"]
    );
    assert_eq!(
        violations(&[("package_root", "../x")]),
        [
            "alpha: path-target: pack.yaml:39:13: settings[0].target: renders to '../x/pyproject.toml', which has a '..' segment",
            "alpha: path-target: pack.yaml:44:13: settings[1].target: renders to '../x/.alpha.toml', which has a '..' segment",
            "alpha: path-alternatives: pack.yaml:47:20: settings[1].alternatives[0]: renders to '../x/setup.cfg', which has a '..' segment",
        ]
    );
    let dash = violations(&[("package_root", "-x")]);
    assert!(
        dash.iter().any(|line| line
            .starts_with("alpha: value-string: package_root='-x' is used in a path or command")),
        "{dash:?}"
    );
}

#[test]
fn a_pack_with_violations_does_not_render() {
    let mut tree = tree();
    file(
        &mut tree,
        "alpha/conventions.md",
        "Alpha {{ greeting }} {{ other }} {{ flavour }}\n",
    );
    match render(&tree, "alpha", &[]) {
        Ok(Rendered::Violations(found)) => {
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].rule, "conventions-title");
        }
        other => panic!("renders: {other:?}"),
    }
}

#[test]
fn unusable_requests_are_unusable() {
    assert_eq!(unusable("gamma", &[]), "no pack 'gamma' under the root");
    assert_eq!(unusable("..", &[]), "no pack '..' under the root");
    assert_eq!(
        unusable("alpha", &[("nobody", "x")]),
        "alpha declares no parameter 'nobody'"
    );
    for value in ["1.5", "010", "-0", "2147483648", " 1"] {
        assert_eq!(
            unusable("alpha", &[("line_length", value)]),
            format!("line_length='{value}' is not a plain decimal integer within +-2147483647")
        );
    }
    for value in ["yes", "True", ""] {
        assert_eq!(
            unusable("alpha", &[("strict", value)]),
            format!("strict='{value}' is not true or false")
        );
    }
}
