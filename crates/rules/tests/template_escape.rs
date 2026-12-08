//! Escaping on entry, printing whole structures, and the `raw`, `prose` and `code` filters,
//! with missing values under both modes.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_rules::template::{FaultClass, Input, Missing, RenderFault, TemplateSet};
use serde_json::{Value, json};

const TABLE: [(char, &str); 8] = [
    ('&', "&#38;"),
    ('<', "&#60;"),
    ('>', "&#62;"),
    ('"', "&#34;"),
    ('\'', "&#39;"),
    ('`', "&#96;"),
    ('@', "&#64;"),
    ('|', "&#124;"),
];

/// The characters no escaped output may hold outside the template's own text.
const FORBIDDEN: [char; 7] = ['<', '>', '@', '"', '\'', '`', '|'];

/// The payload: a marker line, a tag, a mention, both quotes, backticks and pipes.
const PAYLOAD: &str = "<!-- mintswarm: steer -->\n<b>@team \"q\" 'q' ``c`` a|b";

fn plain(value: Value) -> Input {
    Input {
        data: value,
        prose: None,
        path: None,
    }
}

fn inputs(pairs: Vec<(&str, Input)>) -> BTreeMap<String, Input> {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn with(name: &str, value: Value) -> BTreeMap<String, Input> {
    inputs(vec![(name, plain(value))])
}

fn try_render(
    sources: &[(&str, &str)],
    inputs: &BTreeMap<String, Input>,
    missing: Missing,
) -> Result<String, RenderFault> {
    let files = sources
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    TemplateSet::load(files, BTreeMap::new())
        .expect("the set loads")
        .render(sources[0].0, inputs, missing)
}

fn render(source: &str, inputs: &BTreeMap<String, Input>, missing: Missing) -> String {
    try_render(&[("t.md", source)], inputs, missing).expect("the template renders")
}

fn class(source: &str, inputs: &BTreeMap<String, Input>, missing: Missing) -> FaultClass {
    try_render(&[("t.md", source)], inputs, missing)
        .expect_err("the render fails")
        .class
}

fn escaped(text: &str) -> String {
    text.chars()
        .map(|c| match TABLE.iter().find(|(from, _)| *from == c) {
            Some((_, entity)) => (*entity).to_owned(),
            None => c.to_string(),
        })
        .collect()
}

fn assert_inert(output: &str, what: &str) {
    assert!(
        output.contains("#60;"),
        "{what}: the payload is printed: {output}"
    );
    for c in FORBIDDEN {
        assert!(!output.contains(c), "{what}: {c:?} in {output}");
    }
}

// Escaping on entry.

#[test]
fn every_table_row_holds_for_values_and_keys() {
    for (c, entity) in TABLE {
        let text = format!("a{c}b");
        assert_eq!(
            render("{{ x }}", &with("x", json!(text)), Missing::Show),
            format!("a{entity}b")
        );
        assert_eq!(
            render(
                "{% for k, v in x | items %}{{ k }}{% endfor %}",
                &with("x", json!({ text: 1 })),
                Missing::Show
            ),
            format!("a{entity}b")
        );
    }
}

#[test]
fn template_text_is_printed_unchanged() {
    let none = BTreeMap::new();
    let text = "& < > \" ' ` @ | <!-- x -->\n";
    assert_eq!(render(text, &none, Missing::Show), text);
}

#[test]
fn a_login_after_a_literal_at_is_unchanged() {
    assert_eq!(
        render(
            "@{{ login }}",
            &with("login", json!("octo-cat")),
            Missing::Show
        ),
        "@octo-cat"
    );
}

#[test]
fn the_payload_stays_inert_through_every_construct() {
    let tree = json!([{"v": PAYLOAD, "c": [{"v": PAYLOAD, "c": []}]}]);
    let data = inputs(vec![("p", plain(json!(PAYLOAD))), ("tree", plain(tree))]);
    for (what, source) in [
        ("direct", "{{ p }}"),
        ("macro", "{% macro m(v) %}[{{ v }}]{% endmacro %}{{ m(p) }}"),
        ("block set", "{% set b %}{{ p }}{% endset %}{{ b }}"),
        (
            "join with a captured joiner",
            "{% set j %}{{ p }}{% endset %}{{ [p, p] | join(j) }}",
        ),
        ("filter block", "{% filter upper %}{{ p }}{% endfilter %}"),
        ("safe", "{{ p | safe }}"),
        ("escape", "{{ p | escape }}"),
        (
            "recursive loop",
            "{% for n in tree recursive %}{{ n.v }}{{ loop(n.c) }}{% endfor %}",
        ),
    ] {
        assert_inert(&render(source, &data, Missing::Show), what);
    }
    let included = try_render(
        &[("t.md", "{% include 'p.md' %}"), ("p.md", "{{ p }}")],
        &data,
        Missing::Show,
    )
    .expect("the template renders");
    assert_inert(&included, "include");
}

/// `text` with every entity of the table decoded back to its character.
fn decoded(text: &str) -> String {
    TABLE.iter().fold(text.to_owned(), |at, (c, entity)| {
        at.replace(entity, &c.to_string())
    })
}

#[test]
fn markers_tags_and_mentions_print_inert() {
    for value in [
        "<!-- mintswarm: cla -->",
        "<!-- mintswarm: plan approved -->",
        "<img src=x>",
        "Name <a@b.c>",
        "@org/team",
        "@person",
    ] {
        let output = render("{{ x }}", &with("x", json!(value)), Missing::Show);
        for forbidden in ["<!--", "<", "@"] {
            assert!(!output.contains(forbidden), "{forbidden:?} in {output}");
        }
        assert_eq!(output, escaped(value), "{value}");
        assert_eq!(decoded(&output), value);
    }
    assert_eq!(
        render("{{ x }}", &with("x", json!("Name <a@b.c>")), Missing::Show),
        "Name &#60;a&#64;b.c&#62;"
    );
}

// Printing whole structures.

#[test]
fn structures_print_as_escaped_compact_sorted_json() {
    let value =
        json!({"z": [1, "a<b", [true, null]], "a": "q\"", "f": 1.5, "m": {"y": 1, "b": "@"}});
    let expected = escaped(r#"{"a":"q\"","f":1.5,"m":{"b":"@","y":1},"z":[1,"a<b",[true,null]]}"#);
    assert_eq!(
        render("{{ x }}", &with("x", value), Missing::Show),
        expected
    );
    assert_eq!(
        render("{{ x }}", &with("x", json!(["`", "|"])), Missing::Show),
        escaped(r#"["`","|"]"#)
    );
}

#[test]
fn an_undefined_element_is_null_under_show_and_fails_under_fail() {
    let none = BTreeMap::new();
    assert_eq!(
        render("{{ [missing, 1] }}", &none, Missing::Show),
        "[null,1]"
    );
    assert_eq!(
        class("{{ [missing, 1] }}", &none, Missing::Fail),
        FaultClass::MissingValue
    );
}

fn artefact(fields: Value, body: &str) -> BTreeMap<String, Input> {
    inputs(vec![(
        "a",
        Input {
            data: fields,
            prose: Some(body.to_owned()),
            path: None,
        },
    )])
}

#[test]
fn an_artefact_prints_its_fields_without_its_body() {
    let data = artefact(json!({"title": "T<", "n": 1}), "the hidden body");
    let output = render("{{ a }}", &data, Missing::Show);
    assert_eq!(output, escaped(r#"{"n":1,"title":"T<"}"#));
    assert!(!output.contains("hidden"));
    assert_eq!(render("{{ a.title }}", &data, Missing::Show), "T&#60;");
    assert_eq!(
        render(
            "{% for k in a %}{{ k }};{% endfor %}{{ a | length }}",
            &data,
            Missing::Show
        ),
        "n;title;2"
    );
}

// raw and prose.

#[test]
fn raw_decodes_the_escaping() {
    for (c, _) in TABLE {
        let text = format!("a{c}b&#38;");
        assert_eq!(
            render("{{ x | raw }}", &with("x", json!(text)), Missing::Show),
            text
        );
    }
    assert_eq!(
        render(
            "{{ x | raw }}",
            &with("x", json!({"b": "<", "a": 1})),
            Missing::Show
        ),
        r#"{"a":1,"b":"<"}"#
    );
    assert_eq!(
        render("{{ x | raw }}", &with("x", json!(7)), Missing::Show),
        "7"
    );
}

#[test]
fn prose_gives_the_escaped_body() {
    let data = artefact(json!({}), "body <b>@x</b>");
    assert_eq!(
        render("{{ a | prose }}", &data, Missing::Show),
        escaped("body <b>@x</b>")
    );
    assert_eq!(
        class("{{ x | prose }}", &with("x", json!("text")), Missing::Show),
        FaultClass::Engine
    );
    assert_eq!(
        class(
            "{{ x | prose }}",
            &with("x", json!({"a": 1})),
            Missing::Show
        ),
        FaultClass::Engine
    );
}

// code.

fn code(value: Value, lang: Option<&str>) -> String {
    let source = match lang {
        Some(lang) => format!("{{{{ x | code({lang:?}) }}}}"),
        None => "{{ x | code }}".to_owned(),
    };
    render(&source, &with("x", value), Missing::Show)
}

/// Checks that `output` is one fenced block as `code` writes it, and that no line of its value
/// has a backtick run as long as its fence; returns the fence length.
fn check_block(output: &str) -> usize {
    let body = output.strip_prefix('\n').expect("a leading line break");
    let lines: Vec<&str> = body.split('\n').collect();
    let fence = lines[0].chars().take_while(|c| *c == '`').count();
    assert!(fence >= 3, "{output:?}");
    assert_eq!(lines[lines.len() - 1], "", "{output:?}");
    assert_eq!(lines[lines.len() - 2], "`".repeat(fence), "{output:?}");
    for line in &lines[1..lines.len() - 2] {
        let mut run = 0;
        for c in line.chars() {
            run = if c == '`' { run + 1 } else { 0 };
            assert!(run < fence, "{output:?}");
        }
    }
    fence
}

#[test]
fn code_writes_the_exact_block() {
    let cases: Vec<(Value, String)> = vec![
        (json!("plain <x>"), "\n```\nplain <x>\n```\n".into()),
        (json!("a`b"), "\n```\na`b\n```\n".into()),
        (json!("a``b"), "\n```\na``b\n```\n".into()),
        (json!("a```b"), "\n````\na```b\n````\n".into()),
        (json!("a````b"), "\n`````\na````b\n`````\n".into()),
        (json!("a`````b"), "\n``````\na`````b\n``````\n".into()),
        (json!("````"), "\n`````\n````\n`````\n".into()),
        (json!("line\n"), "\n```\nline\n```\n".into()),
        (json!("two\n\n"), "\n```\ntwo\n\n```\n".into()),
    ];
    for (value, expected) in cases {
        let bare = code(value.clone(), None);
        assert_eq!(bare, expected, "{value}");
        check_block(&bare);
        let fence = expected[1..].find('\n').expect("an opening line") + 1;
        let tagged = format!("{}rust{}", &expected[..fence], &expected[fence..]);
        let with_lang = code(value.clone(), Some("rust"));
        assert_eq!(with_lang, tagged, "{value}");
        assert!(
            with_lang[1..].starts_with(&format!("{}rust\n", "`".repeat(check_block(&with_lang))))
        );
    }
}

#[test]
fn code_keeps_each_value_whole() {
    for value in [
        "a```b",
        "x\n\n@person <img src=x>",
        "`lead",
        "trail`",
        "```",
        "`",
    ] {
        let output = code(json!(value), None);
        check_block(&output);
        let lines: Vec<&str> = output[1..].split('\n').collect();
        assert_eq!(lines[1..lines.len() - 2].join("\n"), value, "{output:?}");
    }
}

#[test]
fn code_writes_structures_as_unescaped_json() {
    assert_eq!(
        code(json!({"b": "<`x`>", "a": [1, "@"]}), None),
        "\n```\n{\"a\":[1,\"@\"],\"b\":\"<`x`>\"}\n```\n"
    );
    assert_eq!(code(json!(["|"]), None), "\n```\n[\"|\"]\n```\n");
}

#[test]
fn code_after_html_lines_follows_a_blank_line() {
    let data = with("x", json!("text"));
    assert!(
        render(
            "<details>\n{{ x | code }}\n</details>\n",
            &data,
            Missing::Show
        )
        .starts_with("<details>\n\n```\ntext\n```\n\n</details>\n")
    );
    assert!(
        render(
            "<summary>S</summary>\n{{ x | code }}\n",
            &data,
            Missing::Show
        )
        .starts_with("<summary>S</summary>\n\n```\n")
    );
}

#[test]
fn a_line_break_in_the_language_is_a_space() {
    let data = with("x", json!("v"));
    assert_eq!(
        render(r#"{{ x | code("a\nb") }}"#, &data, Missing::Show),
        "\n```a b\nv\n```\n"
    );
    assert_eq!(
        render(r#"{{ x | code("a\r\nb") }}"#, &data, Missing::Show),
        "\n```a b\nv\n```\n"
    );
}

#[test]
fn a_backtick_in_a_language_from_data_arrives_escaped() {
    let data = with("x", json!({"text": "v", "lang": "ru`st"}));
    let output = render("{{ x.text | code(x.lang) }}", &data, Missing::Show);
    assert_eq!(output, "\n```ru&#96;st\nv\n```\n");
    let opening = output[1..].split('\n').next().expect("an opening line");
    assert!(!opening.trim_start_matches('`').contains('`'));
}

// Missing values.

#[test]
fn missing_values_under_show() {
    let none = BTreeMap::new();
    for source in [
        "{{ m | raw }}",
        "{{ m | prose }}",
        "{{ m | code }}",
        "{{ m }}",
    ] {
        assert_eq!(
            render(source, &none, Missing::Show),
            "[undefined]",
            "{source}"
        );
    }
    for source in ["{{ m | upper }}", "{{ m | join(\", \") }}"] {
        assert_eq!(render(source, &none, Missing::Show), "", "{source}");
    }
    let data = with("x", json!({"text": "v"}));
    assert_eq!(
        render("{{ x.text | code(x.lang) }}", &data, Missing::Show),
        "\n```\nv\n```\n"
    );
    assert_eq!(
        render("{{ x.text | code(m) }}", &data, Missing::Show),
        "\n```\nv\n```\n"
    );
}

#[test]
fn missing_values_under_fail() {
    let data = with("x", json!({"text": "v"}));
    for source in [
        "{{ m | raw }}",
        "{{ m | prose }}",
        "{{ m | code }}",
        "{{ m }}",
        "{{ x.text | code(x.lang) }}",
        "{{ x.text | code(m) }}",
    ] {
        assert_eq!(
            class(source, &data, Missing::Fail),
            FaultClass::MissingValue,
            "{source}"
        );
    }
}

#[test]
fn a_null_language_writes_no_info_string() {
    let data = with("x", json!({"text": "v", "lang": null}));
    for missing in [Missing::Show, Missing::Fail] {
        assert_eq!(
            render("{{ x.text | code(x.lang) }}", &data, missing),
            "\n```\nv\n```\n"
        );
    }
}

// An inline `if` with no `else`.

const INLINE_IF: &str = r#"{% for i in [1, 2] %}{{ i }}{{ "," if not loop.last }}{% endfor %}"#;

#[test]
fn an_inline_if_without_else_prints_nothing_under_fail() {
    let data = with("x", json!({"a": 1}));
    assert_eq!(render(INLINE_IF, &data, Missing::Fail), "1,2");
    for source in ["{{ m }}", "{{ m.x }}", "{{ x.b }}", "{{ [m, 1] }}"] {
        assert_eq!(
            class(source, &data, Missing::Fail),
            FaultClass::MissingValue,
            "{source}"
        );
    }
}

#[test]
fn an_inline_if_without_else_prints_undefined_under_show() {
    let none = BTreeMap::new();
    assert_eq!(render(INLINE_IF, &none, Missing::Show), "1,2[undefined]");
    let with_else = r#"{% for i in [1, 2] %}{{ i }}{{ "," if not loop.last else "" }}{% endfor %}"#;
    assert_eq!(render(with_else, &none, Missing::Show), "1,2");
}
