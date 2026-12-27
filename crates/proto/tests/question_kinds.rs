//! The frontmatter schemas of the data-only `questions` and `assumptions` kinds and the
//! frontmatter reader's `read_data` agree, the reader reading them into the generated
//! `QuestionsData` and `AssumptionsData`. Each kind is evidence and data-only, and its data message holds one
//! repeated field of the existing `Question` message, so its schema's items are the header's
//! `questions` items unchanged. Both readers accept the same samples, `null` inner lists and an
//! empty or absent list included, and refuse the same mutations: an unknown key at the top level
//! or inside a question, an option, a recommendation or a reference, the header's `artefact` and
//! `status` keys, a line break in a question, a `null` list, a missing `why`, an unknown or
//! upper-case kind and an unknown shape. The one divergence is pinned: the schema accepts an
//! `assumptions` item of another kind, and the reader refuses it.

#![cfg(test)]

mod subset;

use mintswarm_domain::ArtefactKind;
use mintswarm_proto::frontmatter::{DataFrontmatter, read_data};
use mintswarm_proto::runner::v1::{QuestionKind, QuestionShape};
use mintswarm_proto::schema;
use prost_reflect::{Cardinality, Kind};
use serde_json::{Value, json};
use subset::problems;

/// The two kinds, each with its list key, its data message and its schema file.
const KINDS: [(ArtefactKind, &str, &str, &str); 2] = [
    (
        ArtefactKind::Questions,
        "questions",
        "mintswarm.runner.v1.QuestionsData",
        "questions.schema.json",
    ),
    (
        ArtefactKind::Assumptions,
        "assumptions",
        "mintswarm.runner.v1.AssumptionsData",
        "assumptions.schema.json",
    ),
];

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The generated frontmatter schema of `kind`, checked to be in the file `file_name`.
fn kind_schema(kind: ArtefactKind, file_name: &str) -> Value {
    let files = schema::frontmatter_schemas().expect("the frontmatter schemas generate");
    let file = files
        .iter()
        .find(|file| file.kind == kind.as_str())
        .unwrap_or_else(|| panic!("{kind:?} has a frontmatter schema"));
    assert_eq!(file.file_name, file_name);
    serde_json::from_str(&file.text).expect("the schema is JSON")
}

/// The generated frontmatter schema of the header-only `gates` kind.
fn gates_schema() -> Value {
    kind_schema(ArtefactKind::Gates, "gates.schema.json")
}

#[test]
fn both_kinds_are_data_only_evidence_over_their_wrappers() {
    for (kind, _, message, _) in KINDS {
        assert!(kind.is_data_only(), "{kind:?}");
        assert!(kind.is_evidence(), "{kind:?}");
        assert_eq!(kind.data_message(), Some(message), "{kind:?}");
    }
}

#[test]
fn each_wrapper_holds_one_repeated_question() {
    for (_, key, message, _) in KINDS {
        let descriptor = pool()
            .get_message_by_name(message)
            .unwrap_or_else(|| panic!("{message} is defined"));
        let fields: Vec<_> = descriptor.fields().collect();
        assert_eq!(fields.len(), 1, "{message}");
        let field = &fields[0];
        assert_eq!(field.name(), key, "{message}");
        assert_eq!(field.cardinality(), Cardinality::Repeated, "{message}");
        match field.kind() {
            Kind::Message(item) => {
                assert_eq!(
                    item.full_name(),
                    "mintswarm.runner.v1.Question",
                    "{message}"
                );
            }
            other => panic!("{message}: the field is {other:?}"),
        }
    }
}

#[test]
fn each_schema_is_its_list_of_the_header_questions() {
    let header_items = gates_schema()["properties"]["questions"]["items"].clone();
    assert!(header_items.is_object(), "the header has question items");
    for (kind, key, _, file_name) in KINDS {
        let schema = kind_schema(kind, file_name);
        let properties = schema["properties"].as_object().expect("properties");
        assert_eq!(
            properties.keys().collect::<Vec<_>>(),
            vec![key],
            "{file_name}"
        );
        assert_eq!(schema["additionalProperties"], false, "{file_name}");
        assert_eq!(
            schema["properties"][key]["type"],
            json!("array"),
            "{file_name}"
        );
        assert_eq!(
            schema["properties"][key]["items"], header_items,
            "{file_name}"
        );
    }
}

/// An assumption with options, a recommendation and a reference.
fn full() -> Value {
    json!({
        "id": "q1",
        "kind": "assumption",
        "question": "Which reader?",
        "why": "It decides where the arms go.",
        "shape": "one",
        "options": [
            { "id": "a", "label": "Domain", "consequence": "one place", "trade_off": "domain grows", "recommended": 80, "selected": true },
            { "id": "b", "label": "Runner", "consequence": "no domain change", "recommended": 20 },
        ],
        "recommendation": { "reason": "The types live in domain." },
        "references": [
            { "kind": "file", "target": "crates/domain/src/frontmatter.rs", "lines": "40-72" },
            { "kind": "ticket", "target": "#1279" },
        ],
    })
}

/// The samples both readers accept for the list `key`.
fn accepted(key: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("a full assumption", json!({ key: [full()] })),
        (
            "null inner lists",
            json!({ key: [{
                "id": "q1",
                "kind": "assumption",
                "question": "Refuse it?",
                "why": "It decides what the reader accepts.",
                "shape": "yes_no",
                "options": [
                    { "id": "yes", "label": "Yes", "consequence": "one form", "trade_off": null, "recommended": 80, "selected": true },
                    { "id": "no", "label": "No", "consequence": "two forms", "trade_off": null, "recommended": 20, "selected": null },
                ],
                "recommendation": { "answer": null, "confidence": null, "reason": "One form." },
                "references": null,
            }] }),
        ),
        ("an empty list", json!({ key: [] })),
        ("an absent list", json!({})),
    ]
}

/// A change to the full sample, with its list `key`, that both readers refuse.
type Mutation = (&'static str, fn(&mut Value, &str));

/// The mutations both readers refuse.
const MUTATIONS: [Mutation; 13] = [
    ("an unknown top-level key", |value, _| {
        value["unknown"] = json!(true);
    }),
    ("the header's artefact key", |value, _| {
        value["artefact"] = json!("questions");
    }),
    ("the header's status key", |value, _| {
        value["status"] = json!("complete");
    }),
    ("an unknown key in a question", |value, key| {
        value[key][0]["extra"] = json!("x");
    }),
    ("an unknown key in an option", |value, key| {
        value[key][0]["options"][0]["extra"] = json!("x");
    }),
    ("an unknown key in a recommendation", |value, key| {
        value[key][0]["recommendation"]["extra"] = json!("x");
    }),
    ("an unknown key in a reference", |value, key| {
        value[key][0]["references"][0]["extra"] = json!("x");
    }),
    ("a line break in the question", |value, key| {
        value[key][0]["question"] = json!("two\nlines");
    }),
    ("a null list", |value, key| {
        value[key] = Value::Null;
    }),
    ("a missing why", |value, key| {
        value[key][0]
            .as_object_mut()
            .expect("a question")
            .remove("why");
    }),
    ("an unknown kind", |value, key| {
        value[key][0]["kind"] = json!("maybe");
    }),
    ("an upper-case kind", |value, key| {
        value[key][0]["kind"] = json!("QUESTION_KIND_ASSUMPTION");
    }),
    ("an unknown shape", |value, key| {
        value[key][0]["shape"] = json!("many");
    }),
];

#[test]
fn both_readers_accept_the_samples() {
    for (kind, key, _, file_name) in KINDS {
        let schema = kind_schema(kind, file_name);
        for (name, sample) in accepted(key) {
            assert_eq!(
                problems(&sample, &schema),
                Vec::<String>::new(),
                "{key}: {name}"
            );
            assert!(
                read_data(kind, sample).is_ok(),
                "{key}: {name}: the reader refuses it"
            );
        }
    }
}

#[test]
fn both_readers_refuse_the_mutations() {
    for (kind, key, _, file_name) in KINDS {
        let schema = kind_schema(kind, file_name);
        let (_, sample) = accepted(key).remove(0);
        for (name, mutate) in MUTATIONS {
            let mut mutated = sample.clone();
            mutate(&mut mutated, key);
            assert!(
                !problems(&mutated, &schema).is_empty(),
                "{key}: {name}: the schema accepts it"
            );
            assert!(
                read_data(kind, mutated).is_err(),
                "{key}: {name}: the reader accepts it"
            );
        }
    }
}

#[test]
fn only_the_reader_refuses_an_assumption_of_another_kind() {
    let schema = kind_schema(ArtefactKind::Assumptions, "assumptions.schema.json");
    for kind in ["must_decide", "recommended"] {
        let mut question = full();
        question["kind"] = json!(kind);
        let sample = json!({ "assumptions": [question] });
        assert_eq!(
            problems(&sample, &schema),
            Vec::<String>::new(),
            "{kind}: the schema refuses it"
        );
        assert!(
            read_data(ArtefactKind::Assumptions, sample.clone()).is_err(),
            "{kind}: the reader accepts it"
        );
        let questions = json!({ "questions": sample["assumptions"].clone() });
        assert!(
            read_data(ArtefactKind::Questions, questions).is_ok(),
            "{kind}: a questions document refuses it"
        );
    }
}

#[test]
fn the_samples_read_into_the_generated_types() {
    for (kind, key, _, _) in KINDS {
        let (_, sample) = accepted(key).remove(0);
        let questions = match read_data(kind, sample) {
            Ok(DataFrontmatter::Questions(data)) => data.questions,
            Ok(DataFrontmatter::Assumptions(data)) => data.assumptions,
            other => panic!("{key}: {other:?}"),
        };
        assert_eq!(questions.len(), 1, "{key}");
        assert_eq!(questions[0].kind(), QuestionKind::Assumption, "{key}");
        assert_eq!(questions[0].shape(), QuestionShape::One, "{key}");
    }
}
