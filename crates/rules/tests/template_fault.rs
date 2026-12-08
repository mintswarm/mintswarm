//! Render faults: classes from inside a partial and a macro, the innermost template and line,
//! fault text free of data, the engine error accessor, and the length limit.

#![cfg(test)]

use std::collections::BTreeMap;

use minijinja::ErrorKind;
use mintswarm_rules::template::{FaultClass, Input, Missing, RenderFault, TemplateSet, ValuePath};
use serde_json::{Value, json};

const SENTINEL: &str = "Zq7sentinelXv";

fn set(pairs: &[(&str, &str)]) -> TemplateSet {
    let files = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    TemplateSet::load(files, BTreeMap::new()).expect("the set loads")
}

fn with(name: &str, value: Value) -> BTreeMap<String, Input> {
    BTreeMap::from([(
        name.to_owned(),
        Input {
            data: value,
            prose: None,
            path: None,
        },
    )])
}

fn fault(
    pairs: &[(&str, &str)],
    inputs: &BTreeMap<String, Input>,
    missing: Missing,
) -> RenderFault {
    set(pairs)
        .render(pairs[0].0, inputs, missing)
        .expect_err("the render fails")
}

const RUNAWAY: &str = "{% for i in range(1000) %}{% for j in range(1000) %}\
{% for k in range(1000) %}{% endfor %}{% endfor %}{% endfor %}";

/// Each fault raised on line 2 of a partial, and on line 2 of a macro defined in an imported
/// partial, with its class and the engine error kind.
fn cases() -> Vec<(&'static str, String, Missing, FaultClass, Option<ErrorKind>)> {
    vec![
        (
            "missing value",
            "{{ m.x }}".to_owned(),
            Missing::Fail,
            FaultClass::MissingValue,
            Some(ErrorKind::UndefinedError),
        ),
        (
            "fuel",
            RUNAWAY.to_owned(),
            Missing::Show,
            FaultClass::Budget,
            Some(ErrorKind::OutOfFuel),
        ),
        (
            "missing include",
            "{% include 'nowhere.md' %}".to_owned(),
            Missing::Show,
            FaultClass::TemplateNotFound,
            Some(ErrorKind::TemplateNotFound),
        ),
    ]
}

fn check(what: &str, fault: &RenderFault, class: FaultClass, kind: Option<ErrorKind>, at: &str) {
    assert_eq!(fault.class, class, "{what}");
    assert_eq!(fault.template.as_deref(), Some(at), "{what}");
    assert_eq!(fault.line, Some(2), "{what}");
    assert_eq!(fault.engine_error().map(|e| e.kind()), kind, "{what}");
}

#[test]
fn faults_inside_a_partial_name_the_partial_and_line() {
    let none = BTreeMap::new();
    for (what, body, missing, class, kind) in cases() {
        let partial = format!("first line\n{body}\n");
        let fault = fault(
            &[("t.md", "top\n{% include 'p.md' %}\n"), ("p.md", &partial)],
            &none,
            missing,
        );
        check(what, &fault, class, kind, "p.md");
    }
}

#[test]
fn faults_inside_a_macro_name_its_template_and_line() {
    let none = BTreeMap::new();
    for (what, body, missing, class, kind) in cases() {
        let library = format!("{{% macro f() %}}\n{body}\n{{% endmacro %}}\n");
        let fault = fault(
            &[
                ("t.md", "{% import 'm.md' as l %}\n{{ l.f() }}\n"),
                ("m.md", &library),
            ],
            &none,
            missing,
        );
        check(what, &fault, class, kind, "m.md");
    }
}

#[test]
fn a_recursion_overflow_is_an_engine_fault() {
    let none = BTreeMap::new();
    let include = fault(
        &[
            ("t.md", "{% include 'r.md' %}"),
            ("r.md", "x\n{% include 'r.md' %}\n"),
        ],
        &none,
        Missing::Show,
    );
    assert_eq!(include.class, FaultClass::Engine);
    assert_eq!(include.template.as_deref(), Some("r.md"));
    assert_eq!(include.line, Some(2));

    let r#macro = fault(
        &[
            ("t.md", "{% import 'm.md' as l %}{{ l.f() }}"),
            ("m.md", "{% macro f() %}\n{{ f() }}\n{% endmacro %}\n"),
        ],
        &none,
        Missing::Show,
    );
    assert_eq!(r#macro.class, FaultClass::Engine);
    assert_eq!(r#macro.template.as_deref(), Some("m.md"));
    assert_eq!(r#macro.line, Some(2));
}

#[test]
fn no_fault_text_holds_data() {
    let data = json!({
        "s": SENTINEL,
        SENTINEL: SENTINEL,
        "include": format!("{SENTINEL}.md"),
        "long": SENTINEL.repeat(6000),
    });
    let inputs = with("d", data);
    let mut texts = Vec::new();
    for (source, missing, class) in [
        (
            "{{ d }}{{ d.s.x }}{{ d.nothing }}",
            Missing::Fail,
            FaultClass::MissingValue,
        ),
        (
            "{{ d }}{% include d.include %}",
            Missing::Show,
            FaultClass::TemplateNotFound,
        ),
        (
            "{{ d }}{{ d.s | prose }}",
            Missing::Show,
            FaultClass::Engine,
        ),
        ("{{ d.s }}{{ d.s(1) }}", Missing::Show, FaultClass::Engine),
        ("{{ d.long }}", Missing::Show, FaultClass::TooLong),
    ] {
        let fault = fault(&[("t.md", source)], &inputs, missing);
        assert_eq!(fault.class, class, "{source}");
        texts.push(fault.to_string());
    }
    let budget = fault(
        &[("t.md", &format!("{{{{ d.s }}}}{RUNAWAY}"))],
        &inputs,
        Missing::Show,
    );
    assert_eq!(budget.class, FaultClass::Budget);
    texts.push(budget.to_string());

    let binding = set(&[("t.md", "{{ x }}")])
        .render(
            "t.md",
            &BTreeMap::from([(
                "x".to_owned(),
                Input {
                    data: json!({"a": SENTINEL}),
                    prose: None,
                    path: Some(ValuePath::parse("b").expect("the path parses")),
                },
            )]),
            Missing::Fail,
        )
        .expect_err("the path misses");
    texts.push(binding.to_string());

    let load = TemplateSet::load(
        BTreeMap::from([("t.md".to_owned(), format!("{{{{ '{SENTINEL}' "))]),
        BTreeMap::new(),
    )
    .expect_err("the template does not parse");
    texts.extend(load.iter().map(ToString::to_string));
    texts.push(
        ValuePath::parse(&format!("a {SENTINEL}"))
            .expect_err("the path does not parse")
            .to_string(),
    );

    for text in texts {
        assert!(!text.contains(SENTINEL), "{text}");
    }
}

#[test]
fn each_fault_texts_name_the_path_or_input_only() {
    let template = set(&[("t.md", "{{ item }}")]);
    let each = |inputs: &BTreeMap<String, Input>, path: &str| {
        template
            .render_each(
                "t.md",
                inputs,
                &ValuePath::parse(path).expect("the path parses"),
                Missing::Fail,
            )
            .expect_err("the render fails")
    };
    let data = with(
        "d",
        json!({"s": SENTINEL, "l": [format!("<!-- mintswarm: cla --> {SENTINEL}")]}),
    );
    let missing = each(&data, "d.nope");
    assert_eq!(
        missing.to_string(),
        "missing_value: the `each` path `d.nope` names no list"
    );
    let not_list = each(&data, "d.l[0]");
    assert_eq!(
        not_list.to_string(),
        "missing_value: the `each` path `d.l[0]` names no list"
    );
    let mut reserved_inputs = data.clone();
    reserved_inputs.insert(
        "item".to_owned(),
        Input {
            data: json!(SENTINEL),
            prose: None,
            path: None,
        },
    );
    let reserved = each(&reserved_inputs, "d.l");
    assert_eq!(
        reserved.to_string(),
        "engine: the input `item` is reserved with `each`"
    );
    for fault in [&missing, &not_list, &reserved] {
        let text = fault.to_string();
        assert!(!text.contains(SENTINEL), "{text}");
        assert!(!text.contains("<!--"), "{text}");
        assert!(fault.engine_error().is_none(), "{text}");
    }
}

#[test]
fn the_engine_error_is_returned_inside_an_include() {
    let none = BTreeMap::new();
    for (body, missing, kind) in [
        ("{{ m.x }}", Missing::Fail, ErrorKind::UndefinedError),
        (
            "{% include 'nowhere.md' %}",
            Missing::Show,
            ErrorKind::TemplateNotFound,
        ),
        (RUNAWAY, Missing::Show, ErrorKind::OutOfFuel),
    ] {
        let fault = fault(
            &[("t.md", "{% include 'p.md' %}"), ("p.md", body)],
            &none,
            missing,
        );
        assert_eq!(fault.engine_error().map(|e| e.kind()), Some(kind), "{body}");
    }
}

#[test]
fn the_length_limit_counts_characters() {
    let template = set(&[("t.md", "{{ x }}")]);
    for c in ["a", "é", "語"] {
        let fits = template
            .render("t.md", &with("x", json!(c.repeat(65_279))), Missing::Show)
            .expect("65,279 characters render");
        assert_eq!(fits.chars().count(), 65_279);
        let fault = template
            .render("t.md", &with("x", json!(c.repeat(65_280))), Missing::Show)
            .expect_err("65,280 characters are too long");
        assert_eq!(fault.class, FaultClass::TooLong);
        assert!(fault.engine_error().is_none());
    }
}
