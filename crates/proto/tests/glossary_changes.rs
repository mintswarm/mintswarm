//! The drift test of the data-only `glossary_changes` kind: the `GlossaryEntry` message, the
//! glossary schema's `Entry` that `mintswarm-tenets schema` renders from `domain::glossary::Entry`,
//! and the frontmatter reader's `read_data` stay in step.
//!
//! The kind is evidence and data-only over `GlossaryChanges`, with its generated schema in its
//! file. Three judges, the generated entry schema, the glossary `Entry` and `read_data`, give the
//! same answer on every sample of the matrix: empty and line-broken values for each `line` field,
//! an empty and a multi-line definition, each list absent, empty and `null`, an unknown key, each
//! required field missing and an unknown kind. The one tolerated difference is a line feed or a
//! carriage return in an item of `refs` or `symbols`, which the generated schema and `read_data`
//! refuse and the glossary `Entry` accepts. Each `remove` sample answers as the glossary `Line`
//! does. The entry message's fields, the two schemas' properties and a full `Entry`'s serde keys
//! are one set, and a key added to any one of them fails the comparison; the term kinds are one
//! set too. A valid sample reads into the expected `Entry` values.
//!
//! The glossary schema is read from `test_fixtures::GLOSSARY_SCHEMA` through the shared `subset`
//! validator, so no test reads outside the crate.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::glossary::{Changes, Entry, TermKind};
use mintswarm_domain::tenets::Line;
use mintswarm_proto::frontmatter::{DataFrontmatter, read_data};
use mintswarm_proto::schema;
use serde_json::{Map, Value, json};
use subset::{problems, resolve};

/// The kind's data message.
const MESSAGE: &str = "mintswarm.runner.v1.GlossaryChanges";

/// The entry message.
const ENTRY_MESSAGE: &str = "mintswarm.runner.v1.GlossaryEntry";

/// The term kind enum.
const TERM_KIND: &str = "mintswarm.runner.v1.GlossaryTermKind";

/// The glossary schema's definitions, relative to the frontmatter schema directory.
const GLOSSARY_DEFS: &str = "../../../glossary/v1/glossary.schema.yaml#/$defs";

/// The fields whose values are a `line`, the glossary `Line`: the term and four lists.
const LINE_FIELDS: [&str; 5] = ["term", "aliases", "see", "not", "replaces"];

/// The six lists of an entry.
const LISTS: [&str; 6] = ["aliases", "see", "not", "refs", "symbols", "replaces"];

/// The lists the glossary schema leaves as plain strings, the tolerated difference.
const PLAIN_LISTS: [&str; 2] = ["refs", "symbols"];

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

/// The generated `glossary_changes` schema, checked to be in its file.
fn kind_schema() -> Value {
    let files = schema::frontmatter_schemas().expect("the frontmatter schemas generate");
    let file = files
        .iter()
        .find(|file| file.kind == ArtefactKind::GlossaryChanges.as_str())
        .expect("glossary_changes has a frontmatter schema");
    assert_eq!(file.file_name, "glossary_changes.schema.json");
    serde_json::from_str(&file.text).expect("the schema is JSON")
}

/// The generated entry schema: the items of the kind's `terms`.
fn generated_entry() -> Value {
    kind_schema()["properties"]["terms"]["items"].clone()
}

/// The generated removal schema: the items of the kind's `remove`.
fn generated_removal() -> Value {
    kind_schema()["properties"]["remove"]["items"].clone()
}

/// A reference to the glossary schema's definition `name`.
fn glossary_ref(name: &str) -> Value {
    json!({ "$ref": format!("{GLOSSARY_DEFS}/{name}") })
}

/// The glossary schema's definition `name`, resolved.
fn glossary_def(name: &str) -> Value {
    let (target, _) = resolve(&format!("{GLOSSARY_DEFS}/{name}"), &json!({}))
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    target
}

/// A full entry: every field set, every list holding one item.
fn full_entry() -> Value {
    json!({
        "term": "bee",
        "aliases": ["the bee"],
        "definition": "The App that writes a project's branches.",
        "kind": "project",
        "see": ["keeper"],
        "not": ["runner"],
        "refs": ["docs/architecture/runner-protocol.md#frontmatter"],
        "symbols": ["Bee"],
        "replaces": ["worker"],
    })
}

/// The three answers on an entry sample: whether the generated entry schema, the glossary `Entry`
/// and `read_data` accept it.
#[derive(Debug, PartialEq, Eq)]
struct Answers {
    generated: bool,
    glossary: bool,
    domain: bool,
}

/// The answers on the entry `sample`.
fn entry_answers(sample: &Value) -> Answers {
    Answers {
        generated: problems(sample, &generated_entry()).is_empty(),
        glossary: problems(sample, &glossary_ref("Entry")).is_empty(),
        domain: read_data(
            ArtefactKind::GlossaryChanges,
            json!({ "terms": [sample.clone()] }),
        )
        .is_ok(),
    }
}

/// The answers on the removal `sample`.
fn removal_answers(sample: &Value) -> Answers {
    Answers {
        generated: problems(sample, &generated_removal()).is_empty(),
        glossary: problems(sample, &glossary_ref("Line")).is_empty(),
        domain: read_data(
            ArtefactKind::GlossaryChanges,
            json!({ "remove": [sample.clone()] }),
        )
        .is_ok(),
    }
}

/// One entry sample: a name, the sample, and whether it is the tolerated difference.
struct Sample {
    name: String,
    value: Value,
    tolerated: bool,
}

/// [`full_entry`] with `field` set to `value`, or removed when `value` is `None`; a list field
/// takes `value` as its only item when `item` is true.
fn mutated(field: &str, value: Option<Value>, item: bool) -> Value {
    let mut entry = full_entry();
    let object = entry.as_object_mut().expect("an entry");
    match value {
        Some(value) if item => {
            object.insert(field.to_owned(), Value::Array(vec![value]));
        }
        Some(value) => {
            object.insert(field.to_owned(), value);
        }
        None => {
            object.remove(field);
        }
    }
    entry
}

/// Every sample of the matrix.
fn samples() -> Vec<Sample> {
    let mut samples = vec![Sample {
        name: "the full entry".to_owned(),
        value: full_entry(),
        tolerated: false,
    }];
    for field in LINE_FIELDS {
        let item = field != "term";
        for (what, value) in [
            ("empty", ""),
            ("a line feed", "a\nb"),
            ("a carriage return", "a\rb"),
        ] {
            samples.push(Sample {
                name: format!("{what} in {field}"),
                value: mutated(field, Some(Value::from(value)), item),
                tolerated: false,
            });
        }
    }
    for (what, value) in [("an empty", ""), ("a multi-line", "One.\nTwo.")] {
        samples.push(Sample {
            name: format!("{what} definition"),
            value: mutated("definition", Some(Value::from(value)), false),
            tolerated: false,
        });
    }
    for field in PLAIN_LISTS {
        for (what, value) in [("a line feed", "a\nb"), ("a carriage return", "a\rb")] {
            samples.push(Sample {
                name: format!("{what} in {field}"),
                value: mutated(field, Some(Value::from(value)), true),
                tolerated: true,
            });
        }
    }
    for field in LISTS {
        samples.push(Sample {
            name: format!("{field} absent"),
            value: mutated(field, None, false),
            tolerated: false,
        });
        samples.push(Sample {
            name: format!("{field} empty"),
            value: mutated(field, Some(json!([])), false),
            tolerated: false,
        });
        samples.push(Sample {
            name: format!("{field} null"),
            value: mutated(field, Some(Value::Null), false),
            tolerated: false,
        });
    }
    samples.push(Sample {
        name: "an unknown key".to_owned(),
        value: mutated("note", Some(Value::from("x")), false),
        tolerated: false,
    });
    for field in ["term", "definition", "kind"] {
        samples.push(Sample {
            name: format!("{field} missing"),
            value: mutated(field, None, false),
            tolerated: false,
        });
    }
    samples.push(Sample {
        name: "an unknown kind".to_owned(),
        value: mutated("kind", Some(Value::from("system")), false),
        tolerated: false,
    });
    samples
}

#[test]
fn the_kind_is_data_only_evidence_over_glossary_changes() {
    let kind = ArtefactKind::GlossaryChanges;
    assert!(kind.is_data_only());
    assert!(kind.is_evidence());
    assert!(!kind.is_approvable());
    assert_eq!(kind.data_message(), Some(MESSAGE));
    kind_schema();
}

#[test]
fn the_three_judges_agree_on_every_entry_sample_but_the_tolerated_one() {
    for sample in samples() {
        let answers = entry_answers(&sample.value);
        if sample.tolerated {
            assert_eq!(
                answers,
                Answers {
                    generated: false,
                    glossary: true,
                    domain: false,
                },
                "{}",
                sample.name
            );
        } else {
            assert_eq!(
                answers.generated, answers.glossary,
                "{}: the generated schema and the glossary Entry disagree",
                sample.name
            );
            assert_eq!(
                answers.domain, answers.glossary,
                "{}: read_data and the glossary Entry disagree",
                sample.name
            );
        }
    }
}

#[test]
fn the_matrix_holds_accepted_and_refused_samples() {
    let answers: Vec<(String, bool)> = samples()
        .into_iter()
        .filter(|sample| !sample.tolerated)
        .map(|sample| {
            let accepted = entry_answers(&sample.value).glossary;
            (sample.name, accepted)
        })
        .collect();
    let accepted = |name: &str| {
        answers
            .iter()
            .find(|(each, _)| each == name)
            .unwrap_or_else(|| panic!("{name} is a sample"))
            .1
    };
    for name in [
        "the full entry",
        "a carriage return in term",
        "a multi-line definition",
        "refs absent",
        "see empty",
    ] {
        assert!(accepted(name), "{name}");
    }
    for name in [
        "empty in term",
        "a line feed in aliases",
        "an empty definition",
        "not null",
        "an unknown key",
        "kind missing",
        "an unknown kind",
    ] {
        assert!(!accepted(name), "{name}");
    }
}

#[test]
fn each_removal_answers_as_the_glossary_line() {
    for (name, sample, accepted) in [
        ("a term", Value::from("steward"), true),
        ("an empty term", Value::from(""), false),
        ("a line feed", Value::from("a\nb"), false),
        ("a carriage return", Value::from("a\rb"), true),
        ("a null item", Value::Null, false),
    ] {
        let expected = Answers {
            generated: accepted,
            glossary: accepted,
            domain: accepted,
        };
        assert_eq!(removal_answers(&sample), expected, "{name}");
    }
}

/// The names of `object`'s keys.
fn keys(object: &Value) -> BTreeSet<String> {
    object
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default()
}

/// The names of the `required` list of `schema`.
fn required(schema: &Value) -> BTreeSet<String> {
    schema["required"]
        .as_array()
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A full `domain::glossary::Entry`, every list holding one item: a field added to `Entry` does
/// not compile here until it is set.
fn full_domain_entry() -> Entry {
    let line = |text: &str| Line::try_from(text.to_owned()).expect("a line");
    Entry {
        term: line("bee"),
        aliases: vec![line("the bee")],
        definition: "The App that writes a project's branches.".to_owned(),
        kind: TermKind::Project,
        see: vec![line("keeper")],
        not: vec![line("runner")],
        refs: vec!["docs/architecture/runner-protocol.md".to_owned()],
        symbols: vec!["Bee".to_owned()],
        replaces: vec![line("worker")],
    }
}

/// The four field sets of the entry: the message's fields, the generated entry schema's
/// properties, the glossary `Entry`'s properties and a full domain `Entry`'s serde keys.
fn field_sets() -> Vec<(&'static str, BTreeSet<String>)> {
    let message: BTreeSet<String> = pool()
        .get_message_by_name(ENTRY_MESSAGE)
        .expect("GlossaryEntry is defined")
        .fields()
        .map(|field| field.name().to_owned())
        .collect();
    let domain = serde_json::to_value(full_domain_entry()).expect("the entry serialises");
    vec![
        ("the GlossaryEntry message", message),
        (
            "the generated entry schema",
            keys(&generated_entry()["properties"]),
        ),
        (
            "the glossary Entry",
            keys(&glossary_def("Entry")["properties"]),
        ),
        ("the domain Entry", keys(&domain)),
    ]
}

/// The mismatches among `sets`: each set that differs from the first, with the names it lacks
/// and the names it adds.
fn mismatches(sets: &[(&str, BTreeSet<String>)]) -> Vec<String> {
    let Some((first_name, first)) = sets.first() else {
        return Vec::new();
    };
    sets.iter()
        .skip(1)
        .filter(|(_, set)| set != first)
        .map(|(name, set)| {
            format!(
                "{name} lacks {:?} and adds {:?} against {first_name}",
                first.difference(set).collect::<Vec<_>>(),
                set.difference(first).collect::<Vec<_>>()
            )
        })
        .collect()
}

#[test]
fn the_entry_field_sets_are_one_set() {
    let sets = field_sets();
    assert_eq!(mismatches(&sets), Vec::<String>::new());
    let expected: BTreeSet<String> = ["term", "definition", "kind"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        required(&generated_entry()),
        expected,
        "the generated schema"
    );
    assert_eq!(
        required(&glossary_def("Entry")),
        expected,
        "the glossary Entry"
    );
}

#[test]
fn a_key_added_to_any_one_field_set_is_a_mismatch() {
    for index in 0..field_sets().len() {
        let mut sets = field_sets();
        sets[index].1.insert("extra".to_owned());
        let found = mismatches(&sets);
        assert!(!found.is_empty(), "{}", sets[index].0);
    }
}

/// The serde name of `kind`, through an exhaustive match: a third variant does not compile here.
const fn term_kind_name(kind: TermKind) -> &'static str {
    match kind {
        TermKind::Domain => "domain",
        TermKind::Project => "project",
    }
}

#[test]
fn the_term_kinds_are_one_set() {
    let proto: BTreeSet<String> = pool()
        .get_enum_by_name(TERM_KIND)
        .expect("GlossaryTermKind is defined")
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| {
            value
                .name()
                .strip_prefix("GLOSSARY_TERM_KIND_")
                .expect("the value carries the enum prefix")
                .to_ascii_lowercase()
        })
        .collect();
    let glossary: BTreeSet<String> = glossary_def("TermKind")["oneOf"]
        .as_array()
        .expect("the term kinds are a oneOf")
        .iter()
        .map(|kind| kind["const"].as_str().expect("a const").to_owned())
        .collect();
    let domain: BTreeSet<String> = [TermKind::Domain, TermKind::Project]
        .into_iter()
        .map(|kind| {
            let name = serde_json::to_value(kind).expect("the kind serialises");
            assert_eq!(name, term_kind_name(kind), "{kind:?}");
            term_kind_name(kind).to_owned()
        })
        .collect();
    assert_eq!(proto, glossary);
    assert_eq!(domain, glossary);
}

#[test]
fn a_valid_sample_reads_into_entries() {
    let mut second = Map::new();
    second.insert("term".to_owned(), Value::from("keeper"));
    second.insert(
        "definition".to_owned(),
        Value::from("The App that lands.\nIt merges."),
    );
    second.insert("kind".to_owned(), Value::from("domain"));
    let read = read_data(
        ArtefactKind::GlossaryChanges,
        json!({ "terms": [full_entry(), Value::Object(second)], "remove": ["steward"] }),
    )
    .expect("the changes read");
    assert_eq!(read.kind(), ArtefactKind::GlossaryChanges);
    let line = |text: &str| Line::try_from(text.to_owned()).expect("a line");
    let mut first = full_domain_entry();
    first.definition = "The App that writes a project's branches.".to_owned();
    first.refs = vec!["docs/architecture/runner-protocol.md#frontmatter".to_owned()];
    assert_eq!(
        read,
        DataFrontmatter::GlossaryChanges(Changes {
            terms: vec![
                first,
                Entry {
                    term: line("keeper"),
                    aliases: Vec::new(),
                    definition: "The App that lands.\nIt merges.".to_owned(),
                    kind: TermKind::Domain,
                    see: Vec::new(),
                    not: Vec::new(),
                    refs: Vec::new(),
                    symbols: Vec::new(),
                    replaces: Vec::new(),
                },
            ],
            remove: vec![line("steward")],
        })
    );
}
