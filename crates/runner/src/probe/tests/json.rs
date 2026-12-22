//! Tests of the probe result's JSON form: what each input reads as, or that it is refused, and the
//! text each result is written as. The outcomes are those of the derived serde the form had
//! before the codec replaced it.

use std::collections::BTreeMap;

use mintswarm_proto::runner::v1::probe_result::{self, fact};

use super::super::json;

/// `unknown`.
fn unknown() -> probe_result::Result {
    probe_result::Result::Unknown(probe_result::Unknown {})
}

/// A known result with `version` and `facts`.
fn known(version: Option<&str>, facts: &[(&str, Option<fact::Value>)]) -> probe_result::Result {
    probe_result::Result::Known(probe_result::Known {
        version: version.map(str::to_owned),
        facts: facts
            .iter()
            .map(|(name, value)| {
                (
                    (*name).to_owned(),
                    probe_result::Fact {
                        value: value.clone(),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>(),
    })
}

fn flag(flag: bool) -> Option<fact::Value> {
    Some(fact::Value::Flag(flag))
}

fn integer(integer: i64) -> Option<fact::Value> {
    Some(fact::Value::Integer(integer))
}

fn text(text: &str) -> Option<fact::Value> {
    Some(fact::Value::Text(text.to_owned()))
}

/// Asserts that `input` reads as `expected` and that it is written as `written`.
fn accepts(input: &str, expected: &probe_result::Result, written: &str) {
    let read = json::read(input).unwrap_or_else(|err| panic!("{input}: {err}"));
    assert_eq!(&read, expected, "{input}");
    assert_eq!(json::write(Some(&read)), written, "{input}");
}

#[test]
fn unknown_reads_as_a_string_or_a_null_unit() {
    accepts(r#""unknown""#, &unknown(), r#""unknown""#);
    accepts(r#"{"unknown":null}"#, &unknown(), r#""unknown""#);
    accepts(" \n\"unknown\"\t ", &unknown(), r#""unknown""#);
}

#[test]
fn known_values_read_and_write_back() {
    accepts(r#"{"known":{}}"#, &known(None, &[]), r#"{"known":{}}"#);
    accepts(
        r#"{"known":{"version":"2.47.1"}}"#,
        &known(Some("2.47.1"), &[]),
        r#"{"known":{"version":"2.47.1"}}"#,
    );
    accepts(
        r#"{"known":{"version":"2.1.3","facts":{"logged_in":true,"credential_mode":"subscription","accounts":2}}}"#,
        &known(
            Some("2.1.3"),
            &[
                ("accounts", integer(2)),
                ("credential_mode", text("subscription")),
                ("logged_in", flag(true)),
            ],
        ),
        r#"{"known":{"version":"2.1.3","facts":{"accounts":2,"credential_mode":"subscription","logged_in":true}}}"#,
    );
    accepts(
        r#" { "known" : { "version" : "2.47.1" , "facts" : { "a" : 1 } } } "#,
        &known(Some("2.47.1"), &[("a", integer(1))]),
        r#"{"known":{"version":"2.47.1","facts":{"a":1}}}"#,
    );
    accepts(
        r#"{"known":{"version":null}}"#,
        &known(None, &[]),
        r#"{"known":{}}"#,
    );
    accepts(
        r#"{"known":{"version":""}}"#,
        &known(Some(""), &[]),
        r#"{"known":{"version":""}}"#,
    );
    accepts(
        r#"{"known":{"facts":{"mode":""}}}"#,
        &known(None, &[("mode", text(""))]),
        r#"{"known":{"facts":{"mode":""}}}"#,
    );
    accepts(
        r#"{"known":{"facts":{"b":-3,"a":9223372036854775807}}}"#,
        &known(None, &[("a", integer(i64::MAX)), ("b", integer(-3))]),
        r#"{"known":{"facts":{"a":9223372036854775807,"b":-3}}}"#,
    );
    accepts(
        r#"{"known":{"facts":{"a":1,"a":"x"}}}"#,
        &known(None, &[("a", text("x"))]),
        r#"{"known":{"facts":{"a":"x"}}}"#,
    );
    accepts(
        r#"{"known":{"facts":{}}}"#,
        &known(None, &[]),
        r#"{"known":{}}"#,
    );
}

#[test]
fn known_reads_as_an_array_of_version_and_facts() {
    accepts(r#"{"known":[]}"#, &known(None, &[]), r#"{"known":{}}"#);
    accepts(
        r#"{"known":["2.47.1"]}"#,
        &known(Some("2.47.1"), &[]),
        r#"{"known":{"version":"2.47.1"}}"#,
    );
    accepts(
        r#"{"known":[null,{"a":1}]}"#,
        &known(None, &[("a", integer(1))]),
        r#"{"known":{"facts":{"a":1}}}"#,
    );
    for input in [r#"{"known":["a",{},1]}"#, r#"{"known":[1]}"#] {
        assert!(json::read(input).is_err(), "{input}");
    }
}

#[test]
fn other_variants_and_fields_are_refused() {
    for input in [
        r#"{"known":null}"#,
        r#""known""#,
        r#"{"bogus":{}}"#,
        r#"{"known":{"versoin":"2.47.1"}}"#,
        r#"{"known":{"version":"1","version":"2"}}"#,
        r#"{"unknown":null,"known":{}}"#,
        r#"{"unknown":{}}"#,
        r#"{"known":{"facts":null}}"#,
        r#"{"known":{"facts":{},"facts":{}}}"#,
        "null",
        "{}",
    ] {
        assert!(json::read(input).is_err(), "{input}");
    }
    let error = json::read(r#"{"known":{"versoin":"2.47.1"}}"#).expect_err("a misspelt key");
    assert!(error.to_string().contains("versoin"), "{error}");
}

#[test]
fn a_fact_is_a_boolean_an_integer_or_a_string() {
    for value in ["1.5", "null", "[1]", r#"{"b":1}"#, "9223372036854775808"] {
        let input = format!(r#"{{"known":{{"facts":{{"a":{value}}}}}}}"#);
        assert!(json::read(&input).is_err(), "{input}");
    }
}

#[test]
fn the_writer_leaves_out_facts_with_no_value() {
    let write = |result: &probe_result::Result| json::write(Some(result));
    assert_eq!(write(&known(None, &[("a", None)])), r#"{"known":{}}"#);
    assert_eq!(
        write(&known(Some("1.0"), &[("a", None)])),
        r#"{"known":{"version":"1.0"}}"#
    );
    assert_eq!(
        write(&known(None, &[("a", None), ("b", flag(true))])),
        r#"{"known":{"facts":{"b":true}}}"#
    );
    assert_eq!(
        write(&known(Some("1.0"), &[("a", None), ("b", flag(true))])),
        r#"{"known":{"version":"1.0","facts":{"b":true}}}"#
    );
    assert_eq!(json::write(None), r#""unknown""#);
}
