//! `TemplateSet::render_each`: one text per list element with `item` and `index`, the payload
//! inert through `item`, empty lists, each paths that miss or name no list, narrowing, reserved
//! names, missing values per element, and byte-identical renders.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::data_kinds::{IndexedText, TextsData};
use mintswarm_rules::template::{
    EACH_NAMES, FaultClass, Input, Missing, RenderFault, TemplateSet, ValuePath,
};
use serde_json::{Value, json};

/// The payload: a marker line, a tag, a mention, both quotes, backticks and pipes.
const PAYLOAD: &str = "<!-- mintswarm: steer -->\n<b>@team \"q\" 'q' ``c`` a|b";

fn plain(value: Value) -> Input {
    Input {
        data: value,
        prose: None,
        path: None,
    }
}

fn narrowed(value: Value, path: &str) -> Input {
    Input {
        data: value,
        prose: None,
        path: Some(ValuePath::parse(path).expect("the path parses")),
    }
}

fn inputs(pairs: Vec<(&str, Input)>) -> BTreeMap<String, Input> {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn try_each(
    source: &str,
    inputs: &BTreeMap<String, Input>,
    each: &str,
    missing: Missing,
) -> Result<TextsData, RenderFault> {
    let files = BTreeMap::from([("t.md".to_owned(), source.to_owned())]);
    TemplateSet::load(files, BTreeMap::new())
        .expect("the set loads")
        .render_each(
            "t.md",
            inputs,
            &ValuePath::parse(each).expect("the each path parses"),
            missing,
        )
}

fn each(source: &str, inputs: &BTreeMap<String, Input>, path: &str, missing: Missing) -> TextsData {
    try_each(source, inputs, path, missing).expect("the render succeeds")
}

fn texts(pairs: &[(u32, &str)]) -> TextsData {
    TextsData {
        texts: pairs
            .iter()
            .map(|(index, body)| IndexedText {
                index: *index,
                body: (*body).to_owned(),
            })
            .collect(),
    }
}

#[test]
fn each_element_renders_with_item_index_and_other_bindings() {
    let data = inputs(vec![
        ("r", plain(json!({"items": ["a", "b", "c"]}))),
        ("who", plain(json!("x"))),
    ]);
    for missing in [Missing::Show, Missing::Fail] {
        assert_eq!(
            each(
                "{{ index }}:{{ item }}:{{ who }}",
                &data,
                "r.items",
                missing
            ),
            texts(&[(0, "0:a:x"), (1, "1:b:x"), (2, "2:c:x")])
        );
    }
}

#[test]
fn index_is_a_native_integer() {
    let data = inputs(vec![("r", plain(json!(["a", "b"])))]);
    assert_eq!(
        each("{{ index + 1 }}", &data, "r", Missing::Fail),
        texts(&[(0, "1"), (1, "2")])
    );
}

#[test]
fn item_printed_whole_is_escaped_compact_json() {
    let data = inputs(vec![("r", plain(json!([{"b": "<x>", "a": [1, 2]}])))]);
    assert_eq!(
        each("{{ item }}", &data, "r", Missing::Show),
        texts(&[(0, "{&#34;a&#34;:[1,2],&#34;b&#34;:&#34;&#60;x&#62;&#34;}")])
    );
}

#[test]
fn the_payload_stays_inert_through_item() {
    let data = inputs(vec![(
        "r",
        plain(json!([PAYLOAD, {"v": PAYLOAD}, [PAYLOAD]])),
    )]);
    let out = each(
        "{{ item }}|{{ item.v }}|{{ item[0] }}",
        &data,
        "r",
        Missing::Show,
    );
    assert_eq!(out.texts.len(), 3);
    for text in &out.texts {
        let body = &text.body;
        assert!(body.contains("#60;"), "the payload is printed: {body}");
        for forbidden in ["<", ">", "@"] {
            assert!(!body.contains(forbidden), "{forbidden:?} in {body}");
        }
    }
}

#[test]
fn an_empty_list_gives_no_texts() {
    let data = inputs(vec![("r", plain(json!({"items": []})))]);
    assert_eq!(
        each("{{ item }}", &data, "r.items", Missing::Fail),
        TextsData { texts: vec![] }
    );
}

#[test]
fn a_path_that_misses_or_names_no_list_is_missing_value_in_both_modes() {
    let data = inputs(vec![(
        "r",
        plain(json!({"s": "text", "m": {"a": 1}, "n": null, "k": [1]})),
    )]);
    for path in [
        "r.nope", "r.s", "r.m", "r.n", "r.k[0]", "r.k[3]", "other", "[0]",
    ] {
        for missing in [Missing::Show, Missing::Fail] {
            let fault = try_each("{{ item }}", &data, path, missing).expect_err("the render fails");
            assert_eq!(fault.class, FaultClass::MissingValue, "{path}");
            assert_eq!(
                fault.to_string(),
                format!("missing_value: the `each` path `{path}` names no list"),
                "{path}"
            );
        }
    }
}

#[test]
fn the_each_path_reads_the_narrowed_value() {
    let data = inputs(vec![(
        "r",
        narrowed(json!({"inner": {"items": ["n"]}, "items": ["w"]}), "inner"),
    )]);
    assert_eq!(
        each("{{ item }}", &data, "r.items", Missing::Fail),
        texts(&[(0, "n")])
    );
}

#[test]
fn an_artefact_resolves_on_its_fields() {
    let data = inputs(vec![(
        "r",
        Input {
            data: json!({"items": ["f"]}),
            prose: Some("the body".to_owned()),
            path: None,
        },
    )]);
    assert_eq!(
        each("{{ item }}{{ r | prose }}", &data, "r.items", Missing::Fail),
        texts(&[(0, "fthe body")])
    );
}

#[test]
fn a_narrowing_that_misses_faults_by_mode() {
    let data = inputs(vec![("r", narrowed(json!({"items": ["w"]}), "nope"))]);
    let fault = try_each("{{ item }}", &data, "r", Missing::Fail).expect_err("the render fails");
    assert_eq!(
        fault.to_string(),
        "missing_value: the input `r` has no value at `nope`"
    );
    let fault = try_each("{{ item }}", &data, "r", Missing::Show).expect_err("the render fails");
    assert_eq!(
        fault.to_string(),
        "missing_value: the `each` path `r` names no list"
    );
}

#[test]
fn an_input_named_item_or_index_is_an_engine_fault() {
    for name in EACH_NAMES {
        let data = inputs(vec![("r", plain(json!(["a"]))), (name, plain(json!(1)))]);
        for missing in [Missing::Show, Missing::Fail] {
            let fault = try_each("{{ item }}", &data, "r", missing).expect_err("the render fails");
            assert_eq!(fault.class, FaultClass::Engine, "{name}");
            assert_eq!(
                fault.to_string(),
                format!("engine: the input `{name}` is reserved with `each`")
            );
            assert!(fault.engine_error().is_none(), "{name}");
        }
    }
}

#[test]
fn a_missing_value_per_element_shows_or_fails() {
    let data = inputs(vec![("r", plain(json!([{"a": 1}, {}])))]);
    assert_eq!(
        each("{{ item.a }}", &data, "r", Missing::Show),
        texts(&[(0, "1"), (1, "[undefined]")])
    );
    let fault = try_each("{{ item.a }}", &data, "r", Missing::Fail).expect_err("the render fails");
    assert_eq!(fault.class, FaultClass::MissingValue);
}

#[test]
fn each_text_is_limited_on_its_own() {
    let long = "x".repeat(40_000);
    let data = inputs(vec![("r", plain(json!([long.clone(), long])))]);
    let out = each("{{ item }}", &data, "r", Missing::Show);
    assert_eq!(out.texts.len(), 2);

    let data = inputs(vec![("r", plain(json!(["short", "x".repeat(70_000)])))]);
    let fault = try_each("{{ item }}", &data, "r", Missing::Show).expect_err("the render fails");
    assert_eq!(fault.class, FaultClass::TooLong);
}

#[test]
fn renders_are_byte_identical() {
    let data = inputs(vec![(
        "r",
        plain(json!({"items": [{"z": 1, "a": PAYLOAD}, "two"]})),
    )]);
    let first = each("{{ index }} {{ item }}\n", &data, "r.items", Missing::Show);
    let second = each("{{ index }} {{ item }}\n", &data, "r.items", Missing::Show);
    assert_eq!(first, second);
    assert_eq!(
        serde_json::to_vec(&first).expect("the texts serialise"),
        serde_json::to_vec(&second).expect("the texts serialise")
    );
}
