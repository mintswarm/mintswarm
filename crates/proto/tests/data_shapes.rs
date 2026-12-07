//! The data-shape schemas `schema::data_schemas` generates and the domain types of
//! `domain::data_kinds` agree. The generated kinds are exactly the seven shapes. For each, a
//! full sample, every optional field set, fits the schema, sets every schema property at every
//! depth, and reads into the domain type and writes back unchanged. Removing any required key at
//! any depth, adding an unknown key to any object, and setting a positive field to 0 are refused
//! by both, and a multi-line value in a `multiline` field passes both.
//!
//! One divergence is pinned: a line break in a one-line string is refused by the schema alone,
//! since the domain types keep plain strings and logins there.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::data_kinds::{
    ClaSignaturesData, ClaStatusData, CommentRefData, PullRequestData, TextData, TextsData,
    WorkflowRunsData,
};
use mintswarm_proto::schema::{self, SINGLE_LINE};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use subset::problems;

/// Reads `value` as the domain type and writes it back, or says why it does not read.
type RoundTrip = fn(&Value) -> Result<Value, String>;

/// `value` read as `T` and written back.
fn round_trip<T: DeserializeOwned + Serialize>(value: &Value) -> Result<Value, String> {
    let read: T = serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
    serde_json::to_value(read).map_err(|error| error.to_string())
}

/// The seven shapes: each kind with its full sample and its domain type's round trip.
fn shapes() -> [(&'static str, Value, RoundTrip); 7] {
    [
        (
            "pull_request",
            json!({
                "number": 1428,
                "url": "https://github.com/octo/widgets/pull/1428",
                "title": "Fix the widget",
                "body": "It fixes the widget.\n\nI agree to the CLA, version 1.0.",
                "body_sha256": "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
                "body_edited_at": "2026-12-07T10:00:00Z",
                "author": { "login": "octocat", "id": 583231, "type": "User" },
                "head": {
                    "sha": "4502c562",
                    "ref": "fix-widget",
                    "repository": "octocat/widgets"
                },
                "base": { "ref": "main" },
                "state": "open",
                "labels": ["bug", "external"],
                "source": "fork"
            }),
            round_trip::<PullRequestData>,
        ),
        (
            "cla_status",
            json!({
                "version": "1.0",
                "head": "4502c562",
                "complete": false,
                "signers": [{
                    "identity": "octocat",
                    "login": "octocat",
                    "user_id": 583231,
                    "roles": ["pr_author", "author", "co_author"],
                    "state": "signed",
                    "required_version": "1.0",
                    "line": "Co-authored-by: Octo Cat <octo@example.com>",
                    "reason": "Signed in the PR description.",
                    "signature": {
                        "version": "1.0",
                        "source": "pr_body",
                        "url": "https://github.com/octo/widgets/pull/1428",
                        "sha256": "2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae",
                        "edited_at": "2026-12-07T10:00:00Z"
                    }
                }]
            }),
            round_trip::<ClaStatusData>,
        ),
        (
            "cla_signatures",
            json!({
                "signatures": [{
                    "login": "octocat",
                    "user_id": 583231,
                    "version": "1.0",
                    "source": "comment",
                    "url": "https://github.com/octo/widgets/pull/1428#issuecomment-1",
                    "sha256": "2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae",
                    "edited_at": "2026-12-07T10:00:00Z",
                    "recorded_at": "2026-12-07T10:05:00Z"
                }]
            }),
            round_trip::<ClaSignaturesData>,
        ),
        (
            "comment_ref",
            json!({
                "id": 7485811522_u64,
                "url": "https://github.com/octo/widgets/pull/1428#issuecomment-7485811522"
            }),
            round_trip::<CommentRefData>,
        ),
        (
            "workflow_runs",
            json!({
                "approved": [{
                    "id": 12345678901_u64,
                    "name": "ci",
                    "url": "https://github.com/octo/widgets/actions/runs/12345678901"
                }]
            }),
            round_trip::<WorkflowRunsData>,
        ),
        (
            "text",
            json!({ "body": "Thank you for the contribution.\n\nPlease sign the CLA." }),
            round_trip::<TextData>,
        ),
        (
            "texts",
            json!({
                "texts": [
                    { "index": 0, "body": "The first finding.\nIt spans lines." },
                    { "index": 1, "body": "The second finding." }
                ]
            }),
            round_trip::<TextsData>,
        ),
    ]
}

/// The generated schema of `kind`, parsed.
fn schema_of(kind: &str) -> Value {
    let generated = schema::data_schemas().expect("the data schemas generate");
    let file = generated
        .iter()
        .find(|file| file.kind == kind)
        .unwrap_or_else(|| panic!("no {kind} schema"));
    serde_json::from_str(&file.text).expect("the schema is JSON")
}

/// Every object of `value` at any depth, as a JSON pointer, with the schema it is checked by.
fn objects(value: &Value, schema: &Value, at: &str, found: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(object) => {
            found.push((at.to_owned(), schema.clone()));
            for (key, field) in object {
                let property = &schema["properties"][key];
                objects(field, property, &format!("{at}/{key}"), found);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                objects(item, &schema["items"], &format!("{at}/{index}"), found);
            }
        }
        _ => {}
    }
}

/// The objects of a shape's sample, with their schemas.
fn objects_of(sample: &Value, schema: &Value) -> Vec<(String, Value)> {
    let mut found = Vec::new();
    objects(sample, schema, "", &mut found);
    found
}

/// The properties of the object schema `schema` that `keep` selects, by name.
fn properties(schema: &Value, keep: impl Fn(&Value) -> bool) -> Vec<String> {
    schema["properties"]
        .as_object()
        .expect("an object schema has properties")
        .iter()
        .filter(|(_, property)| keep(property))
        .map(|(name, _)| name.clone())
        .collect()
}

/// `sample` with `change` applied to the object at `pointer`.
fn changed(sample: &Value, pointer: &str, change: impl FnOnce(&mut Value)) -> Value {
    let mut copy = sample.clone();
    change(
        copy.pointer_mut(pointer)
            .expect("the pointer names an object"),
    );
    copy
}

/// Whether the schema type `property` allows is `name`, alone or beside `null`.
fn is_typed(property: &Value, name: &str) -> bool {
    match &property["type"] {
        Value::String(single) => single == name,
        Value::Array(names) => names.iter().any(|each| each == name),
        _ => false,
    }
}

#[test]
fn the_generated_kinds_are_the_seven_shapes() {
    let generated: BTreeSet<String> = schema::data_schemas()
        .expect("the data schemas generate")
        .into_iter()
        .map(|file| file.kind)
        .collect();
    let expected: BTreeSet<String> = shapes()
        .iter()
        .map(|(kind, _, _)| (*kind).to_owned())
        .collect();
    assert_eq!(generated, expected);
}

/// Asserts that `value` sets every property `schema` declares, at every depth, with every list
/// holding at least one item.
fn assert_covers(value: &Value, schema: &Value, at: &str) {
    if let Some(declared) = schema["properties"].as_object() {
        let object = value
            .as_object()
            .unwrap_or_else(|| panic!("{at} is an object"));
        for (name, property) in declared {
            let field = object
                .get(name)
                .unwrap_or_else(|| panic!("{at} leaves out {name}"));
            assert!(!field.is_null(), "{at}.{name} is null");
            assert_covers(field, property, &format!("{at}.{name}"));
        }
    }
    if is_typed(schema, "array") {
        let items = value
            .as_array()
            .unwrap_or_else(|| panic!("{at} is an array"));
        assert!(!items.is_empty(), "{at} is empty");
        for (index, item) in items.iter().enumerate() {
            assert_covers(item, &schema["items"], &format!("{at}[{index}]"));
        }
    }
}

#[test]
fn each_full_sample_fits_its_schema_and_round_trips_unchanged() {
    for (kind, sample, round) in shapes() {
        let schema = schema_of(kind);
        assert_eq!(problems(&sample, &schema), Vec::<String>::new(), "{kind}");
        assert_covers(&sample, &schema, kind);
        assert_eq!(round(&sample), Ok(sample.clone()), "{kind}");
    }
}

#[test]
fn both_refuse_a_missing_required_key() {
    for (kind, sample, round) in shapes() {
        let schema = schema_of(kind);
        let mut checked = 0;
        for (pointer, object_schema) in objects_of(&sample, &schema) {
            let required = object_schema["required"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            for key in required {
                let key = key.as_str().expect("a required key is a string");
                let value = changed(&sample, &pointer, |object| {
                    object
                        .as_object_mut()
                        .expect("an object")
                        .remove(key)
                        .expect("the sample sets every required key");
                });
                let at = format!("{kind}{pointer} without {key}");
                assert!(!problems(&value, &schema).is_empty(), "the schema: {at}");
                assert!(round(&value).is_err(), "the domain type: {at}");
                checked += 1;
            }
        }
        assert!(checked > 0, "{kind} has no required key");
    }
}

#[test]
fn both_refuse_an_unknown_key_in_any_object() {
    for (kind, sample, round) in shapes() {
        let schema = schema_of(kind);
        for (pointer, _) in objects_of(&sample, &schema) {
            let value = changed(&sample, &pointer, |object| {
                object["unknown_key"] = Value::Bool(true);
            });
            let at = format!("{kind}{pointer} with an unknown key");
            assert!(!problems(&value, &schema).is_empty(), "the schema: {at}");
            assert!(round(&value).is_err(), "the domain type: {at}");
        }
    }
}

#[test]
fn both_refuse_a_positive_field_set_to_zero() {
    let mut checked = 0;
    for (kind, sample, round) in shapes() {
        let schema = schema_of(kind);
        for (pointer, object_schema) in objects_of(&sample, &schema) {
            for name in properties(&object_schema, |property| property["minimum"] == 1) {
                let value = changed(&sample, &pointer, |object| object[&name] = json!(0));
                let at = format!("{kind}{pointer}/{name} set to 0");
                assert!(!problems(&value, &schema).is_empty(), "the schema: {at}");
                assert!(round(&value).is_err(), "the domain type: {at}");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 6, "the positive fields of the seven shapes");
}

#[test]
fn only_the_schema_refuses_a_line_break_in_a_one_line_field() {
    for (kind, sample, round) in shapes() {
        let schema = schema_of(kind);
        for (pointer, object_schema) in objects_of(&sample, &schema) {
            for name in properties(&object_schema, |property| {
                property["pattern"] == SINGLE_LINE
            }) {
                let value = changed(&sample, &pointer, |object| {
                    object[&name] = Value::from("one\ntwo");
                });
                let at = format!("{kind}{pointer}/{name} with a line break");
                assert!(!problems(&value, &schema).is_empty(), "the schema: {at}");
                assert_eq!(round(&value), Ok(value.clone()), "the domain type: {at}");
            }
        }
    }
}

#[test]
fn both_accept_a_multi_line_value_in_a_multiline_field() {
    let mut checked = 0;
    for (kind, sample, round) in shapes() {
        let schema = schema_of(kind);
        for (pointer, object_schema) in objects_of(&sample, &schema) {
            let multiline = properties(&object_schema, |property| {
                is_typed(property, "string")
                    && property.get("pattern").is_none()
                    && property.get("enum").is_none()
            });
            for name in multiline {
                let value = changed(&sample, &pointer, |object| {
                    object[&name] = Value::from("one\r\ntwo\n\nthree\n");
                });
                let at = format!("{kind}{pointer}/{name} over lines");
                assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{at}");
                assert_eq!(round(&value), Ok(value.clone()), "the domain type: {at}");
                checked += 1;
            }
        }
    }
    assert_eq!(
        checked, 4,
        "the body of a PR, a text and each of the two texts"
    );
}
