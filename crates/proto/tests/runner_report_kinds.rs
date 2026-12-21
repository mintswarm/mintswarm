//! The frontmatter schemas of the data-only `access_request` and `gate_report` kinds and the
//! frontmatter reader's `read_data` agree. Each kind is evidence and data-only, and its schema is its data
//! message alone, with its field set, `required` list and enum values pinned. Both readers accept
//! the same samples, `null` optional gate fields and an absent gates list included, and refuse
//! the same mutations: an unknown key at the top level or in a gate, the header's `artefact` key,
//! a line break or an empty value in a line field, an empty `reason` or `output`, a `null` gates
//! list, a missing required field, an unknown enum value, and a negative, too large or string
//! count. `AccessRequestData` shares no field with the runner's `CredentialRequest`.

#![cfg(test)]

mod subset;

use mintswarm_domain::ArtefactKind;
use mintswarm_proto::frontmatter::read_data;
use mintswarm_proto::schema;
use prost_reflect::{Kind, MessageDescriptor};
use serde_json::{Value, json};
use subset::problems;

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The generated frontmatter schema of `kind`, checked to be in `<kind>.schema.json`.
fn schema_of(kind: ArtefactKind) -> Value {
    let files = schema::frontmatter_schemas().expect("the frontmatter schemas generate");
    let file = files
        .iter()
        .find(|file| file.kind == kind.as_str())
        .unwrap_or_else(|| panic!("{kind:?} has a frontmatter schema"));
    assert_eq!(file.file_name, format!("{}.schema.json", kind.as_str()));
    serde_json::from_str(&file.text).expect("the schema is JSON")
}

/// The message `name` from the descriptor pool.
fn message(name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
}

/// The field names of the message `name`, in declaration order.
fn fields(name: &str) -> Vec<String> {
    message(name)
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
}

/// The keys of the schema object `object`, sorted.
fn keys(object: &Value) -> Vec<String> {
    let mut keys: Vec<String> = object
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect();
    keys.sort_unstable();
    keys
}

/// The sorted strings of the JSON list `list`.
fn sorted(list: &Value) -> Vec<String> {
    let mut items: Vec<String> = list
        .as_array()
        .expect("a list")
        .iter()
        .map(|item| item.as_str().expect("a string").to_owned())
        .collect();
    items.sort_unstable();
    items
}

/// Asserts that `sample` is accepted by both the schema of `kind` and `read_data`.
fn both_accept(kind: ArtefactKind, schema: &Value, name: &str, sample: Value) {
    assert_eq!(
        problems(&sample, schema),
        Vec::<String>::new(),
        "{kind:?}: {name}"
    );
    assert!(
        read_data(kind, sample).is_ok(),
        "{kind:?}: {name}: the domain refuses it"
    );
}

/// Asserts that `sample` is refused by both the schema of `kind` and `read_data`.
fn both_refuse(kind: ArtefactKind, schema: &Value, name: &str, sample: Value) {
    assert!(
        !problems(&sample, schema).is_empty(),
        "{kind:?}: {name}: the schema accepts it"
    );
    assert!(
        read_data(kind, sample).is_err(),
        "{kind:?}: {name}: the domain accepts it"
    );
}

/// A change to a sample that both readers refuse.
type Mutation = (&'static str, fn(&mut Value));

#[test]
fn both_kinds_are_data_only_evidence_over_their_messages() {
    for (kind, message) in [
        (
            ArtefactKind::AccessRequest,
            "mintswarm.runner.v1.AccessRequestData",
        ),
        (
            ArtefactKind::GateReport,
            "mintswarm.runner.v1.GateReportData",
        ),
    ] {
        assert!(kind.is_data_only(), "{kind:?}");
        assert!(kind.is_evidence(), "{kind:?}");
        assert_eq!(kind.data_message(), Some(message), "{kind:?}");
    }
}

#[test]
fn the_access_request_schema_is_its_data_message_alone() {
    let schema = schema_of(ArtefactKind::AccessRequest);
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(keys(&schema["properties"]), ["access", "purpose", "reason"]);
    assert_eq!(sorted(&schema["required"]), ["access", "purpose", "reason"]);
    assert_eq!(
        fields("mintswarm.runner.v1.AccessRequestData"),
        ["access", "purpose", "reason"]
    );
}

#[test]
fn access_request_shares_no_field_with_credential_request() {
    let access = message("mintswarm.runner.v1.AccessRequestData");
    assert_eq!(
        access.parent_file().name(),
        "mintswarm/runner/v1/artefact.proto"
    );
    let credential = fields("mintswarm.runner.v1.CredentialRequest");
    assert!(!credential.is_empty(), "CredentialRequest has fields");
    let names: Vec<String> = access
        .fields()
        .map(|field| {
            assert_eq!(field.kind(), Kind::String, "{}", field.name());
            assert!(!field.is_list(), "{}", field.name());
            field.name().to_owned()
        })
        .collect();
    assert_eq!(names, ["access", "purpose", "reason"]);
    for name in &names {
        assert!(
            !credential.contains(name),
            "{name} is also a CredentialRequest field"
        );
    }
}

/// An access request whose reason spans lines.
fn access_request() -> Value {
    json!({
        "access": "contents: write on mintswarm/tenets",
        "purpose": "Push the tenet branch",
        "reason": "The job edits tenets.\nIts token only reads.",
    })
}

/// The mutations of [`access_request`] both readers refuse.
const ACCESS_MUTATIONS: [Mutation; 10] = [
    ("an unknown top-level key", |value| {
        value["target"] = json!("x");
    }),
    ("the header's artefact key", |value| {
        value["artefact"] = json!("access_request");
    }),
    ("a line break in access", |value| {
        value["access"] = json!("two\nlines");
    }),
    ("an empty access", |value| {
        value["access"] = json!("");
    }),
    ("a line break in purpose", |value| {
        value["purpose"] = json!("two\nlines");
    }),
    ("an empty purpose", |value| {
        value["purpose"] = json!("");
    }),
    ("an empty reason", |value| {
        value["reason"] = json!("");
    }),
    ("a missing access", |value| {
        value.as_object_mut().expect("an object").remove("access");
    }),
    ("a missing reason", |value| {
        value.as_object_mut().expect("an object").remove("reason");
    }),
    ("a null purpose", |value| {
        value["purpose"] = Value::Null;
    }),
];

#[test]
fn both_readers_accept_the_access_request_samples() {
    let schema = schema_of(ArtefactKind::AccessRequest);
    both_accept(
        ArtefactKind::AccessRequest,
        &schema,
        "a full request",
        access_request(),
    );
    both_accept(
        ArtefactKind::AccessRequest,
        &schema,
        "one-line strings",
        json!({ "access": "a", "purpose": "p", "reason": "r" }),
    );
}

#[test]
fn both_readers_refuse_the_access_request_mutations() {
    let schema = schema_of(ArtefactKind::AccessRequest);
    for (name, mutate) in ACCESS_MUTATIONS {
        let mut mutated = access_request();
        mutate(&mut mutated);
        both_refuse(ArtefactKind::AccessRequest, &schema, name, mutated);
    }
}

#[test]
fn the_gate_report_schema_is_its_data_message_alone() {
    let schema = schema_of(ArtefactKind::GateReport);
    assert_eq!(schema["additionalProperties"], false);
    let top = [
        "commit", "failed", "gates", "passed", "round", "skipped", "verdict",
    ];
    assert_eq!(keys(&schema["properties"]), top);
    assert_eq!(
        sorted(&schema["required"]),
        ["commit", "failed", "passed", "round", "skipped", "verdict"]
    );
    assert_eq!(
        sorted(&schema["properties"]["verdict"]["enum"]),
        ["failed", "passed"]
    );
    let gate = &schema["properties"]["gates"]["items"];
    assert_eq!(gate["additionalProperties"], false);
    assert_eq!(
        keys(&gate["properties"]),
        ["message", "name", "output", "status"]
    );
    assert_eq!(sorted(&gate["required"]), ["name", "status"]);
    assert_eq!(
        sorted(&gate["properties"]["status"]["enum"]),
        ["failed", "passed", "skipped"]
    );
    let mut declared = fields("mintswarm.runner.v1.GateReportData");
    declared.sort_unstable();
    assert_eq!(declared, top);
}

/// A failed gate report with a passed, a failed and a skipped gate.
fn gate_report() -> Value {
    json!({
        "round": 2,
        "commit": "abc123",
        "verdict": "failed",
        "passed": 1,
        "failed": 1,
        "skipped": 1,
        "gates": [
            { "name": "rust-format", "status": "passed" },
            {
                "name": "rust-test",
                "status": "failed",
                "message": "1 of 3 failed",
                "output": "test\tresult\n```diff\n- a\n",
            },
            { "name": "typescript-test", "status": "skipped", "message": "no change" },
        ],
    })
}

/// The mutations of [`gate_report`] both readers refuse.
const GATE_MUTATIONS: [Mutation; 17] = [
    ("an unknown top-level key", |value| {
        value["extra"] = json!(1);
    }),
    ("the header's artefact key", |value| {
        value["artefact"] = json!("gate_report");
    }),
    ("an unknown key in a gate", |value| {
        value["gates"][0]["extra"] = json!(1);
    }),
    ("an unknown verdict", |value| {
        value["verdict"] = json!("flaky");
    }),
    ("an unknown status", |value| {
        value["gates"][0]["status"] = json!("flaky");
    }),
    ("a line break in the commit", |value| {
        value["commit"] = json!("two\nlines");
    }),
    ("an empty commit", |value| {
        value["commit"] = json!("");
    }),
    ("a line break in a gate's name", |value| {
        value["gates"][0]["name"] = json!("two\nlines");
    }),
    ("an empty gate name", |value| {
        value["gates"][0]["name"] = json!("");
    }),
    ("a line break in a message", |value| {
        value["gates"][1]["message"] = json!("two\nlines");
    }),
    ("an empty output", |value| {
        value["gates"][1]["output"] = json!("");
    }),
    ("a null gates list", |value| {
        value["gates"] = Value::Null;
    }),
    ("a missing round", |value| {
        value.as_object_mut().expect("an object").remove("round");
    }),
    ("a missing gate status", |value| {
        value["gates"][0]
            .as_object_mut()
            .expect("a gate")
            .remove("status");
    }),
    ("a negative count", |value| {
        value["passed"] = json!(-1);
    }),
    ("a count above u32::MAX", |value| {
        value["failed"] = json!(u64::from(u32::MAX) + 1);
    }),
    ("a string count", |value| {
        value["skipped"] = json!("1");
    }),
];

#[test]
fn both_readers_accept_the_gate_report_samples() {
    let schema = schema_of(ArtefactKind::GateReport);
    both_accept(
        ArtefactKind::GateReport,
        &schema,
        "a full report",
        gate_report(),
    );
    both_accept(
        ArtefactKind::GateReport,
        &schema,
        "null optional gate fields",
        json!({
            "round": 1, "commit": "abc", "verdict": "passed",
            "passed": 1, "failed": 0, "skipped": 0,
            "gates": [{ "name": "g", "status": "passed", "message": null, "output": null }],
        }),
    );
    both_accept(
        ArtefactKind::GateReport,
        &schema,
        "an absent gates list and the largest count",
        json!({
            "round": 0, "commit": "abc", "verdict": "passed",
            "passed": u32::MAX, "failed": 0, "skipped": 0,
        }),
    );
    both_accept(
        ArtefactKind::GateReport,
        &schema,
        "an empty gates list",
        json!({
            "round": 1, "commit": "abc", "verdict": "passed",
            "passed": 0, "failed": 0, "skipped": 0, "gates": [],
        }),
    );
}

#[test]
fn both_readers_refuse_the_gate_report_mutations() {
    let schema = schema_of(ArtefactKind::GateReport);
    for (name, mutate) in GATE_MUTATIONS {
        let mut mutated = gate_report();
        mutate(&mut mutated);
        both_refuse(ArtefactKind::GateReport, &schema, name, mutated);
    }
}
