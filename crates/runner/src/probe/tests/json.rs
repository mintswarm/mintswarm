//! Differential run of the JSON codec against the domain `ProbeValue`'s derived serde.

use std::collections::BTreeMap;

use mintswarm_domain::probe::ProbeValue;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};

use super::super::json;
use super::super::{result_of, value_of};

const INPUTS: &[&str] = &[
    // Accepted forms.
    r#""unknown""#,
    r#"{"unknown":null}"#,
    r#"{"known":{}}"#,
    r#"{"known":{"version":"2.47.1"}}"#,
    r#"{"known":{"version":"2.1.3","facts":{"logged_in":true,"credential_mode":"subscription","accounts":2}}}"#,
    " \n\"unknown\"\t ",
    r#" { "known" : { "version" : "2.47.1" , "facts" : { "a" : 1 } } } "#,
    r#"{"known":{"version":null}}"#,
    r#"{"known":{"version":""}}"#,
    r#"{"known":{"facts":{"mode":""}}}"#,
    r#"{"known":{"facts":{"b":-3,"a":9223372036854775807}}}"#,
    r#"{"known":{"facts":{"a":1,"a":"x"}}}"#,
    r#"{"known":{"facts":{}}}"#,
    // Variant refusals.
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
    // Array forms.
    r#"{"known":[]}"#,
    r#"{"known":["2.47.1"]}"#,
    r#"{"known":[null,{"a":1}]}"#,
    r#"{"known":["a",{},1]}"#,
    r#"{"known":[1]}"#,
    // Fact refusals.
    r#"{"known":{"facts":{"a":1.5}}}"#,
    r#"{"known":{"facts":{"a":null}}}"#,
    r#"{"known":{"facts":{"a":[1]}}}"#,
    r#"{"known":{"facts":{"a":{"b":1}}}}"#,
    r#"{"known":{"facts":{"a":9223372036854775808}}}"#,
];

#[test]
fn the_codec_agrees_with_the_derived_serde() {
    for input in INPUTS {
        let base = serde_json::from_str::<ProbeValue>(input);
        let read = json::read(input);
        match (&base, &read) {
            (Ok(value), Ok(result)) => {
                assert_eq!(&result_of(value.clone()), result, "{input}");
                let written = json::write(Some(result));
                assert_eq!(written, serde_json::to_string(value).unwrap(), "{input}");
                println!("DIFF {input:?} => accept {result:?} writes {written}");
            }
            (Err(base), Err(read)) => {
                println!("DIFF {input:?} => refuse base: {base} | codec: {read}");
            }
            _ => panic!("{input}: base {base:?}, codec {read:?}"),
        }
    }
}

#[test]
fn the_writer_agrees_with_the_derived_serde() {
    let fact = |value| probe_result::Fact { value };
    let cases = [
        BTreeMap::from([("a".to_owned(), fact(None))]),
        BTreeMap::from([
            ("a".to_owned(), fact(None)),
            (
                "b".to_owned(),
                fact(Some(probe_result::fact::Value::Flag(true))),
            ),
        ]),
    ];
    for (n, facts) in cases.into_iter().enumerate() {
        for version in [None, Some("1.0".to_owned())] {
            let result = ProbeResult {
                result: Some(probe_result::Result::Known(probe_result::Known {
                    version: version.clone(),
                    facts: facts.clone(),
                })),
                ..ProbeResult::default()
            };
            let written = json::write(result.result.as_ref());
            assert_eq!(
                written,
                serde_json::to_string(&value_of(&result)).unwrap(),
                "{n} {version:?}"
            );
            println!("DIFF writer {n} {version:?} => {written}");
        }
    }
    let none = ProbeResult::default();
    assert_eq!(
        json::write(none.result.as_ref()),
        serde_json::to_string(&value_of(&none)).unwrap()
    );
    println!("DIFF writer none => {}", json::write(none.result.as_ref()));
}
