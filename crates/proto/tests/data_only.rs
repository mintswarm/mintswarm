//! The frontmatter schema of the data-only `result` kind and the frontmatter reader's `read_data` agree. The
//! schema holds exactly the fields of `ResultData` in serde naming and none of the `StageResult`
//! header's other keys, `artefact` among them, and both accept the same samples, every status
//! included, and refuse the same mutations: an unknown status, an unknown key at the top level
//! or in an artefact, the header's `artefact` key, a line break or an empty `outcome`, a `null`
//! artefacts list, an artefact without a name, and no status.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::ArtefactKind;
use mintswarm_proto::frontmatter::read_data;
use mintswarm_proto::schema;
use serde_json::{Value, json};
use subset::problems;

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The generated schema of the `result` kind.
fn result_schema() -> Value {
    let files = schema::frontmatter_schemas().expect("the frontmatter schemas generate");
    let file = files
        .iter()
        .find(|file| file.kind == ArtefactKind::Result.as_str())
        .expect("result has a frontmatter schema");
    assert_eq!(file.file_name, "result.schema.json");
    serde_json::from_str(&file.text).expect("the schema is JSON")
}

/// The field names of the message `name`.
fn fields(name: &str) -> BTreeSet<String> {
    pool()
        .get_message_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
}

#[test]
fn the_schema_is_the_data_message_alone() {
    let schema = result_schema();
    let keys: BTreeSet<String> = schema["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .cloned()
        .collect();
    let data = fields(
        ArtefactKind::Result
            .data_message()
            .expect("result has a data message"),
    );
    assert_eq!(keys, data);
    assert_eq!(
        keys,
        BTreeSet::from(["artefacts", "outcome", "status"].map(str::to_owned))
    );
    let header = fields("mintswarm.runner.v1.StageResult");
    let header_only: Vec<&String> = header.difference(&data).collect();
    assert!(header_only.iter().all(|key| !keys.contains(*key)));
    assert!(!keys.contains("artefact"));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], json!(["status"]));
    assert_eq!(
        schema["properties"]["status"]["enum"],
        json!(["complete", "failed", "suspended", "cannot_proceed"])
    );
}

/// The samples both readers accept.
fn accepted() -> Vec<(&'static str, Value)> {
    vec![
        (
            "a complete result with an outcome and artefacts",
            json!({
                "status": "complete",
                "outcome": "change",
                "artefacts": [
                    { "kind": "plan", "name": "plan" },
                    { "kind": "release_notes", "name": "notes" },
                ],
            }),
        ),
        ("a suspended result", json!({ "status": "suspended" })),
        ("a failed result", json!({ "status": "failed" })),
        (
            "a cannot_proceed result with an empty list",
            json!({ "status": "cannot_proceed", "artefacts": [] }),
        ),
        (
            "a null outcome",
            json!({ "status": "complete", "outcome": null }),
        ),
    ]
}

/// A change to the complete sample that both readers refuse.
type Mutation = (&'static str, fn(&mut Value));

/// The mutations both readers refuse.
const MUTATIONS: [Mutation; 10] = [
    ("an unknown status", |value| {
        value["status"] = json!("done");
    }),
    ("an upper-case status", |value| {
        value["status"] = json!("RESULT_STATUS_COMPLETE");
    }),
    ("an unknown top-level key", |value| {
        value["unknown"] = json!(true);
    }),
    ("the header's artefact key", |value| {
        value["artefact"] = json!("result");
    }),
    ("an unknown key in an artefact", |value| {
        value["artefacts"][0]["extra"] = json!("x");
    }),
    ("a line break in the outcome", |value| {
        value["outcome"] = json!("two\nlines");
    }),
    ("an empty outcome", |value| {
        value["outcome"] = json!("");
    }),
    ("a null artefacts list", |value| {
        value["artefacts"] = Value::Null;
    }),
    ("an artefact without a name", |value| {
        value["artefacts"][0]
            .as_object_mut()
            .expect("an artefact")
            .remove("name");
    }),
    ("no status", |value| {
        value.as_object_mut().expect("a mapping").remove("status");
    }),
];

#[test]
fn both_readers_accept_the_samples() {
    let schema = result_schema();
    for (name, sample) in accepted() {
        assert_eq!(problems(&sample, &schema), Vec::<String>::new(), "{name}");
        assert!(
            read_data(ArtefactKind::Result, sample).is_ok(),
            "{name}: the domain refuses it"
        );
    }
}

#[test]
fn both_readers_refuse_the_mutations() {
    let schema = result_schema();
    let (_, complete) = accepted().remove(0);
    for (name, mutate) in MUTATIONS {
        let mut sample = complete.clone();
        mutate(&mut sample);
        assert!(
            !problems(&sample, &schema).is_empty(),
            "{name}: the schema accepts it"
        );
        assert!(
            read_data(ArtefactKind::Result, sample).is_err(),
            "{name}: the domain accepts it"
        );
    }
}
