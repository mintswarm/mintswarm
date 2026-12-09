//! The frontmatter schemas of the data-only `floor_record` and `ticket_refs` kinds and the domain
//! `read_data` agree. Each kind is evidence and data-only over its own message, and its committed
//! schema file is the generated one. The proto `FloorOutcome` values are the domain's serde
//! names. Both readers accept the same samples, a hit's multi-line detail and an empty ticket
//! list among them, and refuse the same mutations.

#![cfg(test)]

mod subset;

use std::path::Path;

use mintswarm_domain::{ArtefactKind, DataFrontmatter, FloorOutcome, read_data};
use mintswarm_proto::schema;
use serde_json::{Value, json};
use subset::problems;

/// The two kinds, each with its data message and its schema file.
const KINDS: [(ArtefactKind, &str, &str); 2] = [
    (
        ArtefactKind::FloorRecord,
        "mintswarm.runner.v1.FloorRecordData",
        "floor_record.schema.json",
    ),
    (
        ArtefactKind::TicketRefs,
        "mintswarm.runner.v1.TicketRefsData",
        "ticket_refs.schema.json",
    ),
];

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The generated frontmatter schema text of `kind`, checked to be in the file `file_name`.
fn kind_schema_text(kind: ArtefactKind, file_name: &str) -> String {
    let files = schema::frontmatter_schemas().expect("the frontmatter schemas generate");
    let file = files
        .iter()
        .find(|file| file.kind == kind.as_str())
        .unwrap_or_else(|| panic!("{kind:?} has a frontmatter schema"));
    assert_eq!(file.file_name, file_name);
    file.text.clone()
}

/// The schema of `kind`.
fn schema_of(kind: ArtefactKind) -> Value {
    let (_, _, file_name) = KINDS
        .into_iter()
        .find(|(k, _, _)| *k == kind)
        .expect("one of the two kinds");
    serde_json::from_str(&kind_schema_text(kind, file_name)).expect("the schema is JSON")
}

#[test]
fn the_kinds_are_data_only_evidence_over_their_messages() {
    for (kind, message, _) in KINDS {
        assert!(kind.is_data_only(), "{kind:?}");
        assert!(kind.is_evidence(), "{kind:?}");
        assert!(!kind.is_approvable(), "{kind:?}");
        assert_eq!(kind.data_message(), Some(message), "{kind:?}");
    }
}

#[test]
fn each_committed_schema_is_the_generated_one() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../api/schemas/runner/v1/frontmatter");
    for (kind, _, file_name) in KINDS {
        let committed = std::fs::read_to_string(dir.join(file_name))
            .unwrap_or_else(|error| panic!("{file_name} reads: {error}"));
        assert_eq!(committed, kind_schema_text(kind, file_name), "{kind:?}");
    }
}

/// The serde name of `outcome`, through an exhaustive match: a third variant does not compile
/// here.
const fn outcome_name(outcome: FloorOutcome) -> &'static str {
    match outcome {
        FloorOutcome::Clean => "clean",
        FloorOutcome::Hit => "hit",
    }
}

#[test]
fn the_proto_outcomes_are_the_domain_serde_names() {
    let outcomes: Vec<String> = pool()
        .get_enum_by_name("mintswarm.runner.v1.FloorOutcome")
        .expect("FloorOutcome is defined")
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| {
            value
                .name()
                .trim_start_matches("FLOOR_OUTCOME_")
                .to_lowercase()
        })
        .collect();
    assert_eq!(outcomes, ["clean", "hit"]);
    for value in &outcomes {
        let read: FloorOutcome = serde_json::from_value(json!(value)).expect("a domain value");
        assert_eq!(outcome_name(read), value);
        assert_eq!(
            serde_json::to_value(read).expect("serialises"),
            json!(value)
        );
    }
}

/// A hit record with a multi-line detail.
fn hit_sample() -> Value {
    json!({
        "outcome": "hit",
        "evaluated": 12,
        "hit": 1,
        "not_evaluated": 2,
        "hits": [
            { "rule": "size", "detail": "The change is L.\nThe ceiling is M." },
        ],
    })
}

/// Two tickets, filing partial.
fn tickets_sample() -> Value {
    json!({
        "tickets": [
            {
                "key": "record-kinds",
                "number": 1284,
                "url": "https://github.com/mintswarm/mintswarm/issues/1284",
            },
            {
                "key": "prose-kinds",
                "number": 1285,
                "url": "https://github.com/mintswarm/mintswarm/issues/1285",
            },
        ],
        "partial": true,
    })
}

/// The samples both readers accept, by kind; each kind's first is the one the mutations change.
fn accepted() -> Vec<(ArtefactKind, &'static str, Value)> {
    let mut complete = tickets_sample();
    complete["partial"] = json!(false);
    vec![
        (
            ArtefactKind::FloorRecord,
            "a hit record with a multi-line detail",
            hit_sample(),
        ),
        (
            ArtefactKind::FloorRecord,
            "a clean record with no hits",
            json!({ "outcome": "clean", "evaluated": 12, "hit": 0, "not_evaluated": 0, "hits": [] }),
        ),
        (
            ArtefactKind::FloorRecord,
            "a clean record with hits left out",
            json!({ "outcome": "clean", "evaluated": 3, "hit": 0, "not_evaluated": 1 }),
        ),
        (
            ArtefactKind::TicketRefs,
            "two tickets, filing partial",
            tickets_sample(),
        ),
        (
            ArtefactKind::TicketRefs,
            "two tickets, filing complete",
            complete,
        ),
        (
            ArtefactKind::TicketRefs,
            "no tickets",
            json!({ "tickets": [], "partial": true }),
        ),
    ]
}

/// Removes `key` from the object `value`.
fn remove(value: &mut Value, key: &str) {
    value.as_object_mut().expect("an object").remove(key);
}

/// A change to a kind's first accepted sample that both readers refuse.
type Mutation = (ArtefactKind, &'static str, fn(&mut Value));

/// The mutations both readers refuse.
const MUTATIONS: [Mutation; 28] = [
    (ArtefactKind::FloorRecord, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (
        ArtefactKind::FloorRecord,
        "an unknown key in a hit",
        |value| {
            value["hits"][0]["unknown"] = json!(true);
        },
    ),
    (
        ArtefactKind::FloorRecord,
        "an unspecified outcome",
        |value| {
            value["outcome"] = json!("unspecified");
        },
    ),
    (ArtefactKind::FloorRecord, "an unknown outcome", |value| {
        value["outcome"] = json!("maybe");
    }),
    (ArtefactKind::FloorRecord, "a missing outcome", |value| {
        remove(value, "outcome");
    }),
    (
        ArtefactKind::FloorRecord,
        "a missing evaluated count",
        |value| {
            remove(value, "evaluated");
        },
    ),
    (ArtefactKind::FloorRecord, "a missing hit count", |value| {
        remove(value, "hit");
    }),
    (
        ArtefactKind::FloorRecord,
        "a missing not_evaluated count",
        |value| {
            remove(value, "not_evaluated");
        },
    ),
    (ArtefactKind::FloorRecord, "a negative count", |value| {
        value["evaluated"] = json!(-1);
    }),
    (ArtefactKind::FloorRecord, "a string count", |value| {
        value["hit"] = json!("1");
    }),
    (ArtefactKind::FloorRecord, "null hits", |value| {
        value["hits"] = Value::Null;
    }),
    (ArtefactKind::FloorRecord, "an empty rule", |value| {
        value["hits"][0]["rule"] = json!("");
    }),
    (ArtefactKind::FloorRecord, "a multi-line rule", |value| {
        value["hits"][0]["rule"] = json!("si\nze");
    }),
    (ArtefactKind::FloorRecord, "an empty detail", |value| {
        value["hits"][0]["detail"] = json!("");
    }),
    (ArtefactKind::FloorRecord, "a missing detail", |value| {
        remove(&mut value["hits"][0], "detail");
    }),
    (ArtefactKind::TicketRefs, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (
        ArtefactKind::TicketRefs,
        "an unknown key in a ticket",
        |value| {
            value["tickets"][0]["unknown"] = json!(true);
        },
    ),
    (ArtefactKind::TicketRefs, "null tickets", |value| {
        value["tickets"] = Value::Null;
    }),
    (ArtefactKind::TicketRefs, "a zero number", |value| {
        value["tickets"][0]["number"] = json!(0);
    }),
    (ArtefactKind::TicketRefs, "a missing number", |value| {
        remove(&mut value["tickets"][0], "number");
    }),
    (ArtefactKind::TicketRefs, "a string number", |value| {
        value["tickets"][0]["number"] = json!("1284");
    }),
    (ArtefactKind::TicketRefs, "an empty key", |value| {
        value["tickets"][0]["key"] = json!("");
    }),
    (ArtefactKind::TicketRefs, "a multi-line key", |value| {
        value["tickets"][0]["key"] = json!("record\nkinds");
    }),
    (ArtefactKind::TicketRefs, "a multi-line url", |value| {
        value["tickets"][0]["url"] = json!("https://github.com/\nmintswarm");
    }),
    (ArtefactKind::TicketRefs, "a missing url", |value| {
        remove(&mut value["tickets"][0], "url");
    }),
    (ArtefactKind::TicketRefs, "a missing partial", |value| {
        remove(value, "partial");
    }),
    (ArtefactKind::TicketRefs, "a string partial", |value| {
        value["partial"] = json!("yes");
    }),
    (ArtefactKind::TicketRefs, "a null partial", |value| {
        value["partial"] = Value::Null;
    }),
];

#[test]
fn both_readers_accept_the_samples() {
    for (kind, name, sample) in accepted() {
        assert_eq!(
            problems(&sample, &schema_of(kind)),
            Vec::<String>::new(),
            "{kind:?}: {name}"
        );
        let read = read_data(kind, sample);
        assert!(
            read.is_ok(),
            "{kind:?}: {name}: the domain refuses it: {read:?}"
        );
    }
}

#[test]
fn absent_lists_read_as_empty() {
    match read_data(
        ArtefactKind::FloorRecord,
        json!({ "outcome": "clean", "evaluated": 3, "hit": 0, "not_evaluated": 1 }),
    )
    .expect("the record reads")
    {
        DataFrontmatter::FloorRecord(record) => assert!(record.hits.is_empty()),
        other => panic!("read as {other:?}"),
    }
    match read_data(ArtefactKind::TicketRefs, json!({ "partial": false })).expect("the refs read") {
        DataFrontmatter::TicketRefs(refs) => assert!(refs.tickets.is_empty()),
        other => panic!("read as {other:?}"),
    }
}

#[test]
fn a_hit_detail_reads_across_lines() {
    match read_data(ArtefactKind::FloorRecord, hit_sample()).expect("the record reads") {
        DataFrontmatter::FloorRecord(record) => {
            assert_eq!(record.outcome, FloorOutcome::Hit);
            assert_eq!(record.hits[0].detail.lines().count(), 2);
        }
        other => panic!("read as {other:?}"),
    }
}

#[test]
fn both_readers_refuse_the_mutations() {
    for (kind, name, mutate) in MUTATIONS {
        let (_, _, sample) = accepted()
            .into_iter()
            .find(|(k, _, _)| *k == kind)
            .expect("a sample of the kind");
        let mut mutated = sample;
        mutate(&mut mutated);
        assert!(
            !problems(&mutated, &schema_of(kind)).is_empty(),
            "{kind:?}: {name}: the schema accepts it"
        );
        assert!(
            read_data(kind, mutated).is_err(),
            "{kind:?}: {name}: the domain accepts it"
        );
    }
}
