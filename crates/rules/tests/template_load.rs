//! The template set: loading with overrides, rendering, name resolution by origin, and value
//! paths through bindings.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_rules::template::{
    FaultClass, Input, LoadFaultKind, Missing, PathFault, TemplateSet, ValuePath,
};
use serde_json::{Value, json};

fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn set(pairs: &[(&str, &str)]) -> TemplateSet {
    TemplateSet::load(files(pairs), BTreeMap::new()).expect("the set loads")
}

fn data(name: &str, value: Value) -> BTreeMap<String, Input> {
    BTreeMap::from([(
        name.to_owned(),
        Input {
            data: value,
            prose: None,
            path: None,
        },
    )])
}

fn bound(name: &str, value: Value, path: &str) -> BTreeMap<String, Input> {
    BTreeMap::from([(
        name.to_owned(),
        Input {
            data: value,
            prose: None,
            path: Some(ValuePath::parse(path).expect("the path parses")),
        },
    )])
}

fn render(set: &TemplateSet, name: &str, inputs: &BTreeMap<String, Input>) -> String {
    set.render(name, inputs, Missing::Show)
        .expect("the template renders")
}

fn one(source: &str, inputs: &BTreeMap<String, Input>, missing: Missing) -> String {
    set(&[("t.md", source)])
        .render("t.md", inputs, missing)
        .expect("the template renders")
}

// Load.

#[test]
fn a_parse_fault_names_the_file_and_line() {
    let faults = TemplateSet::load(
        files(&[("@o/p/templates/a.md", "one\ntwo\n{% if %}\n")]),
        BTreeMap::new(),
    )
    .expect_err("the file does not parse");
    assert_eq!(faults.len(), 1);
    assert_eq!(faults[0].kind, LoadFaultKind::Syntax);
    assert_eq!(faults[0].key, "@o/p/templates/a.md");
    assert!(!faults[0].from_override);
    assert_eq!(faults[0].line, Some(3));
    assert!(faults[0].engine_error().is_some());
}

#[test]
fn a_parse_fault_in_an_override_names_its_target_and_line() {
    let faults = TemplateSet::load(
        files(&[("@o/p/templates/a.md", "fine\n")]),
        files(&[("@o/p/templates/a.md", "one\ntwo\n{{ x \n")]),
    )
    .expect_err("the override does not parse");
    assert_eq!(faults.len(), 1);
    assert_eq!(faults[0].kind, LoadFaultKind::Syntax);
    assert_eq!(faults[0].key, "@o/p/templates/a.md");
    assert!(faults[0].from_override);
    assert_eq!(faults[0].line, Some(3));
}

#[test]
fn an_override_of_an_unknown_key_is_a_fault() {
    let faults = TemplateSet::load(
        files(&[("@o/p/templates/a.md", "a")]),
        files(&[("@o/p/templates/z.md", "z")]),
    )
    .expect_err("the override names no file");
    assert_eq!(faults.len(), 1);
    assert_eq!(faults[0].kind, LoadFaultKind::UnknownOverrideTarget);
    assert_eq!(faults[0].key, "@o/p/templates/z.md");
}

#[test]
fn an_override_replaces_its_target_in_renders_and_includes() {
    let set = TemplateSet::load(
        files(&[
            ("@o/p/templates/a.md", "A[{% include 'templates/b.md' %}]"),
            ("@o/p/templates/b.md", "pack b"),
        ]),
        files(&[("@o/p/templates/b.md", "override b")]),
    )
    .expect("the set loads");
    let none = BTreeMap::new();
    assert_eq!(render(&set, "@o/p/templates/b.md", &none), "override b");
    assert_eq!(render(&set, "@o/p/templates/a.md", &none), "A[override b]");
}

// Render.

#[test]
fn inputs_are_top_level_variables() {
    let mut inputs = data("first", json!("one"));
    inputs.extend(data("second", json!({"n": 2})));
    assert_eq!(
        one("{{ first }} {{ second.n }}", &inputs, Missing::Show),
        "one 2"
    );
}

#[test]
fn renders_are_byte_identical() {
    let set = set(&[(
        "t.md",
        "{{ d }} {% for k, v in d | items %}{{ k }}={{ v }};{% endfor %}",
    )]);
    let inputs = data(
        "d",
        json!({"z": [1, "a<b"], "a": {"y": 1, "b": 2}, "m": null}),
    );
    let first = render(&set, "t.md", &inputs);
    let second = render(&set, "t.md", &inputs);
    assert_eq!(first.as_bytes(), second.as_bytes());
}

#[test]
fn crlf_sources_render_as_lf() {
    let lf = "a\n  {% if true %}\n  b\n  {% endif %}\nc {{ x }}\n";
    let crlf = lf.replace('\n', "\r\n");
    let inputs = data("x", json!(1));
    assert_eq!(
        one(&crlf, &inputs, Missing::Show),
        one(lf, &inputs, Missing::Show)
    );
}

#[test]
fn block_tags_on_their_own_lines_leave_nothing() {
    let none = BTreeMap::new();
    assert_eq!(
        one(
            "a\n  {% if true %}\n  b\n  {% endif %}\nc\n",
            &none,
            Missing::Show
        ),
        "a\n  b\nc\n"
    );
    assert_eq!(
        one(
            "a\n  {% for i in [1] %}\n  b\n  {% endfor %}\nc\n",
            &none,
            Missing::Show
        ),
        "a\n  b\nc\n"
    );
}

#[test]
fn the_final_line_break_is_kept() {
    let none = BTreeMap::new();
    assert_eq!(one("text\n", &none, Missing::Show), "text\n");
}

// Names.

const PARTIAL: &str = "{% macro m() %}M{% endmacro %}B";

fn by_origin(main: &str, main_source: &str, partial: &str) -> TemplateSet {
    set(&[(main, main_source), (partial, PARTIAL)])
}

#[test]
fn a_pack_file_names_files_inside_its_pack() {
    let none = BTreeMap::new();
    let partial = "@o/p/templates/partials/b.md";
    for (source, expected) in [
        ("{% include 'templates/partials/b.md' %}", "B"),
        (
            "{% import 'templates/partials/b.md' as p %}{{ p.m() }}",
            "M",
        ),
        ("{% extends 'templates/partials/b.md' %}", "B"),
    ] {
        let set = by_origin("@o/p/templates/a.md", source, partial);
        assert_eq!(
            render(&set, "@o/p/templates/a.md", &none),
            expected,
            "{source}"
        );
    }
}

#[test]
fn a_project_file_names_local_files() {
    let none = BTreeMap::new();
    let partial = "pipelines/templates/partials/b.md";
    for (source, expected) in [
        ("{% include 'pipelines/templates/partials/b.md' %}", "B"),
        (
            "{% import 'pipelines/templates/partials/b.md' as p %}{{ p.m() }}",
            "M",
        ),
        ("{% extends 'pipelines/templates/partials/b.md' %}", "B"),
    ] {
        let set = by_origin("pipelines/templates/a.md", source, partial);
        assert_eq!(
            render(&set, "pipelines/templates/a.md", &none),
            expected,
            "{source}"
        );
    }
}

#[test]
fn an_override_names_files_in_its_targets_pack() {
    let none = BTreeMap::new();
    for (source, expected, overridden) in [
        ("{% include 'templates/partials/b.md' %}", "B", "X"),
        (
            "{% import 'templates/partials/b.md' as p %}{{ p.m() }}",
            "M",
            "Y",
        ),
        ("{% extends 'templates/partials/b.md' %}", "B", "X"),
    ] {
        let base = files(&[
            ("@o/p/templates/a.md", "original"),
            ("@o/p/templates/partials/b.md", PARTIAL),
        ]);
        let plain = TemplateSet::load(base.clone(), files(&[("@o/p/templates/a.md", source)]))
            .expect("the set loads");
        assert_eq!(
            render(&plain, "@o/p/templates/a.md", &none),
            expected,
            "{source}"
        );

        let both = TemplateSet::load(
            base,
            files(&[
                ("@o/p/templates/a.md", source),
                (
                    "@o/p/templates/partials/b.md",
                    "{% macro m() %}Y{% endmacro %}X",
                ),
            ]),
        )
        .expect("the set loads");
        assert_eq!(
            render(&both, "@o/p/templates/a.md", &none),
            overridden,
            "{source}"
        );
    }
}

#[test]
fn a_full_reference_names_a_pack_file_from_any_origin() {
    let set = set(&[
        (
            "pipelines/templates/a.md",
            "{% include '@o/p/templates/partials/b.md' %}",
        ),
        ("@o/p/templates/partials/b.md", "B"),
    ]);
    assert_eq!(
        render(&set, "pipelines/templates/a.md", &BTreeMap::new()),
        "B"
    );
}

#[test]
fn a_name_outside_the_set_is_not_found() {
    let set = set(&[(
        "@o/p/templates/a.md",
        "{% include 'pipelines/templates/partials/b.md' %}",
    )]);
    let fault = set
        .render("@o/p/templates/a.md", &BTreeMap::new(), Missing::Show)
        .expect_err("the include is outside the set");
    assert_eq!(fault.class, FaultClass::TemplateNotFound);
}

// Value paths.

#[test]
fn every_path_form_parses() {
    for text in [
        "a",
        "_a1",
        "[0]",
        r#"["k"]"#,
        "['k']",
        "a.b",
        "a[12]",
        r#"a["k y"]"#,
        "a['k']",
        r#"a["q\"\\"]"#,
        r#"a['q\'\\']"#,
        r#"a['"']"#,
        r#"a["'"]"#,
    ] {
        let path = ValuePath::parse(text).expect("the path parses");
        assert_eq!(path.to_string(), text);
    }
}

#[test]
fn refused_paths_give_the_offset_where_parsing_stops() {
    for (text, offset) in [
        (r#"["a\n"]"#, 3),
        (r#"['a\"']"#, 3),
        ("", 0),
        ("a.", 2),
        ("a[", 2),
        ("a[-1]", 2),
        ("a b", 1),
        ("a()", 1),
        ("a|f", 1),
        ("1a", 0),
        ("a[1", 3),
        (r#"a["k"#, 4),
        ("a[99999999999999999999999]", 2),
        ("a..b", 2),
    ] {
        assert_eq!(
            ValuePath::parse(text),
            Err(PathFault { offset }),
            "{text:?}"
        );
    }
}

#[test]
fn a_key_with_an_at_is_raw_in_a_binding_and_escaped_in_a_template() {
    let value = json!({"a@b": "found"});
    assert_eq!(
        one(
            "{{ x }}",
            &bound("x", value.clone(), r#"["a@b"]"#),
            Missing::Show
        ),
        "found"
    );
    assert_eq!(
        one(r#"{{ y["a&#64;b"] }}"#, &data("y", value), Missing::Show),
        "found"
    );
}

#[test]
fn bindings_and_template_paths_agree() {
    let value = json!({"a": {"b": [{"c": "deep"}, 2]}, "n": [10, 20]});
    for (path, expression) in [
        (r#"a.b[0]["c"]"#, r#"y.a.b[0]["c"]"#),
        ("a.b[1]", "y.a.b[1]"),
        ("n", "y.n"),
        (r#"["a"]['b'][0].c"#, r#"y["a"]['b'][0].c"#),
    ] {
        let through_binding = one("{{ x }}", &bound("x", value.clone(), path), Missing::Show);
        let through_template = one(
            &format!("{{{{ {expression} }}}}"),
            &data("y", value.clone()),
            Missing::Show,
        );
        assert_eq!(through_binding, through_template, "{path}");
    }
}

#[test]
fn a_path_into_an_artefact_gives_plain_data() {
    let inputs = BTreeMap::from([(
        "x".to_owned(),
        Input {
            data: json!({"f": {"g": 1}}),
            prose: Some("the body".into()),
            path: Some(ValuePath::parse("f").expect("the path parses")),
        },
    )]);
    let set = set(&[("t.md", "{{ x }}"), ("p.md", "{{ x | prose }}")]);
    assert_eq!(render(&set, "t.md", &inputs), "{&#34;g&#34;:1}");
    let fault = set
        .render("p.md", &inputs, Missing::Show)
        .expect_err("prose applies only to an artefact");
    assert_eq!(fault.class, FaultClass::Engine);
}

#[test]
fn a_null_at_the_paths_end_is_present() {
    let inputs = bound("x", json!({"a": null}), "a");
    assert_eq!(one("{{ x }}", &inputs, Missing::Show), "None");
    assert_eq!(one("{{ x }}", &inputs, Missing::Fail), "None");
}

#[test]
fn a_missing_path_is_undefined_under_show() {
    let value = json!({"a": {"b": 1}, "n": [1], "s": "text", "z": null});
    for path in ["a.c", "n[1]", "s.x", "z.x", "a.b.c", "n[0][0]"] {
        assert_eq!(
            one("{{ x }}", &bound("x", value.clone(), path), Missing::Show),
            "[undefined]",
            "{path}"
        );
    }
}

#[test]
fn a_missing_path_fails_before_the_template_runs_under_fail() {
    let value = json!({"a": {"b": 1}, "n": [1], "s": "text", "z": null});
    let set = set(&[("t.md", "{% include 'nowhere.md' %}{{ x }}")]);
    for path in ["a.c", "n[1]", "s.x", "z.x"] {
        let fault = set
            .render("t.md", &bound("x", value.clone(), path), Missing::Fail)
            .expect_err("the path misses");
        assert_eq!(fault.class, FaultClass::MissingValue, "{path}");
        assert_eq!(fault.binding, Some(("x".to_owned(), path.to_owned())));
        assert!(fault.engine_error().is_none());
    }
}
