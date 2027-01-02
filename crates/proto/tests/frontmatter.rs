//! The frontmatter schemas `schema::frontmatter_schemas` generates and the frontmatter reader,
//! `mintswarm_proto::frontmatter`, agree: for every kind with frontmatter, both accept the same
//! YAML samples and refuse the same mutations, unknown keys inside a question and its options
//! included, a header key or a question's, an option's, a recommendation's or a reference's
//! required key absent or `null` among them, and a decomposition child's `existing` that is 0,
//! negative, a string or a fraction among them, the schema holds the header keys with their serde
//! names and the kind's data keys, and the reader's header is the generated `StageResult`, its keys
//! the fields of `StageResult` but the saver-filled ones. Only the reader refuses an empty
//! question id or option id in the header, which the schema takes as any single-line string. The related list of an analysis, a design,
//! a plan and a decomposition reads the same way in both, every relation included, and both
//! refuse it on any other kind. Both readers refuse a decomposition without `children`, or with
//! them `null`, since the field is `present`. The divergences the domain alone refuses
//! are pinned here: a complete assessment or landing document
//! without `envelope`, an envelope band that is none of the five band identifiers, a safety
//! verdict without a subject or a reason, or whose result is neither `safe` nor `unsafe`, and an
//! analysis that is not failed without `split`, `size` or `short_title`, or whose size value, size
//! reasons, proposed split or short title break the rules the schema cannot express, and a plan
//! that is not failed without `footprint` or `size`, or whose footprint or size breaks the rules
//! the schema cannot express, a failed plan's footprint included. A review's findings, an
//! address round's responses and a handoff's verification rows read the same way in both, every
//! severity, finding route and response included; the domain alone refuses such a list absent or `null` on a
//! reply that is not failed, a finding id given twice, a blank `detail` on a `disputed` or `left`
//! response and a blank verification criterion. The glossary changes of an analysis, a design
//! and a plan read the same way in both, their entries inlined from the `GlossaryEntry` message;
//! the schema and the domain both refuse a line break in an entry's `refs` or `symbols`, which the
//! glossary schema's `Entry` allows, and each of the six kinds that embed the changes flips there.
//! The domain alone refuses the key absent or `null` on a reply that is not failed, a line break
//! in a `definition`, and a carriage return in a `term`, an alias or a `remove` item, which the
//! `line` rule allows, since a stage result's values never span lines. A merge
//! triage's verdict and points read the same way in both, both verdicts included; the domain
//! alone refuses an absent `verdict` or `points` on a reply that is not failed, a `clean` verdict
//! with points, an `investigate` verdict without one, and a blank or repeated point id. An
//! external triage's verdict and points read the same way in both, both verdicts included, and
//! both refuse an unknown verdict, a point without `fix`, an unknown key in a point and a line
//! break in a point; the domain alone refuses an absent `verdict` or `points` on a reply that is
//! not failed, a `clean` verdict with points, a `decline` verdict without one, and a blank or
//! repeated point id. A memory assessment's score, score reason and lists read the same way in
//! both, and both refuse an unknown key, a line break in the score reason, a score reason that is
//! not a string and a fractional score; the domain alone refuses an absent score or score reason
//! on a complete reply, a blank score reason and a score outside -100 to 100.
//!
//! The data-only `plan_data`, `analysis_data`, `decomposition_data` and `design_data` kinds are
//! evidence over the very `PlanData`, `AnalysisData`, `DecompositionData` and `DesignData` messages
//! of the `plan`, `analysis`, `decomposition` and `design` kinds, the one message of each shape,
//! the first three with the fields #886, #885 and #865 name,
//! the default single-line string rule throughout, apart from the glossary changes, which follow
//! the `GlossaryEntry` and `GlossaryChanges` rules, and `present` on `children` alone. Each
//! data-only schema's properties and required keys are its header schema's without the header
//! keys, and the schema and `read_data` accept the same samples and refuse the same mutations; the
//! domain alone refuses, as for a reply that is not failed, a missing `split`, `size`,
//! `short_title`, `footprint` or `glossary`, a design's `glossary` among them, a bad size name or reason count, a bad short title
//! and a bad footprint path.
//!
//! The data-only `address_data` kind is evidence over the `AddressData` message of the `address`
//! kind, with its header schema's properties without the header keys. The schema and `read_data`
//! accept every response and an empty list and refuse the same mutations; the domain alone refuses
//! an absent or `null` list, a blank or repeated finding and a `disputed` or `left` response
//! without a detail, as for a reply that is not failed.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::artefact::{NullRule, StringRule, message_rules};
use mintswarm_domain::{ArtefactKind, FindingRoute, SafetyResult, SteerResult};
use mintswarm_proto::check::Rule;
use mintswarm_proto::frontmatter::{
    FrontmatterError, KindFrontmatter, header_keys, read_data, read_kind,
};
use mintswarm_proto::prost_types::field_descriptor_proto::{Label, Type};
use mintswarm_proto::prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto};
use mintswarm_proto::runner::v1::StageResult;
use mintswarm_proto::schema::{self, Error, SAVER_FIELDS, SINGLE_LINE, SchemaFile};
use prost_reflect::DescriptorPool;
use serde_json::{Map, Number, Value};
use subset::{problems, resolve};
use yaml_rust2::{Yaml, YamlLoader};

/// The header keys, as the criteria name them.
const HEADER: [&str; 6] = [
    "status",
    "artefact",
    "questions",
    "reason",
    "commit",
    "pr_title",
];

fn pool() -> &'static DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

fn schemas() -> Vec<SchemaFile> {
    schema::frontmatter_schemas().expect("the frontmatter schemas generate")
}

/// The kinds with frontmatter, each with its parsed schema.
fn kinds() -> Vec<(ArtefactKind, Value)> {
    schemas()
        .into_iter()
        .map(|generated| {
            let kind: ArtefactKind = serde_json::from_value(Value::from(generated.kind.clone()))
                .expect("the schema's kind is a domain kind");
            let value = serde_json::from_str(&generated.text).expect("the schema is JSON");
            (kind, value)
        })
        .filter(|(kind, _)| !kind.is_data_only())
        .collect()
}

/// A YAML node as JSON; panics on anything a frontmatter cannot hold.
fn to_json(yaml: &Yaml) -> Value {
    match yaml {
        Yaml::Hash(entries) => {
            let mut map = Map::new();
            for (key, value) in entries {
                let Yaml::String(key) = key else {
                    panic!("a mapping key is not a string: {key:?}");
                };
                map.insert(key.clone(), to_json(value));
            }
            Value::Object(map)
        }
        Yaml::Array(items) => Value::Array(items.iter().map(to_json).collect()),
        Yaml::String(text) => Value::String(text.clone()),
        Yaml::Integer(number) => Value::Number(Number::from(*number)),
        Yaml::Boolean(flag) => Value::Bool(*flag),
        Yaml::Null => Value::Null,
        other => panic!("a frontmatter cannot hold {other:?}"),
    }
}

/// The one document of `text`, as JSON.
fn yaml(text: &str) -> Value {
    let documents = YamlLoader::load_from_str(text).expect("the sample is YAML");
    let [document] = documents.as_slice() else {
        panic!("the sample holds {} documents", documents.len());
    };
    to_json(document)
}

/// The envelope of the minimal assessment and landing samples.
const ENVELOPE: &str = "envelope:\n\
    \x20 confidence: 72\n\
    \x20 band: needs-review\n\
    \x20 hard_triggers: [config]\n\
    \x20 reason: It changes the config.\n\
    \x20 doubts:\n\
    \x20   - { statement: The gate may miss it., consequence: A broken gate lands., \
    resolution: Run the gate. }\n";

/// Whether `kind` carries an envelope.
fn judged(kind: ArtefactKind) -> bool {
    matches!(kind, ArtefactKind::Assessment | ArtefactKind::Landing)
}

/// The split, size and short title of the minimal analysis sample.
const ANALYSIS: &str = "split: { proposed: false, reason: none, components: [domain], finding: \"\" }\n\
    size:\n\
    \x20 value: M\n\
    \x20 reasons: [One reader moves.]\n\
    short_title: Command line\n\
    glossary: { terms: [], remove: [] }\n";

/// The footprint and size of the minimal plan sample.
const PLAN: &str = "footprint:\n\
    \x20 files: [crates/domain/src/plan.rs, crates/domain/src/lib.rs]\n\
    \x20 new_files: [crates/domain/src/plan.rs]\n\
    \x20 estimated_lines: 300\n\
    \x20 production_lines: 200\n\
    \x20 new_dependencies: [{ name: serde, manifest: crates/domain/Cargo.toml }]\n\
    \x20 external_steps: []\n\
    \x20 gate_changes: []\n\
    \x20 overridden_assumptions: [{ assumption: Which reader?, reason: The domain owns it. }]\n\
    size:\n\
    \x20 value: M\n\
    \x20 reasons: [One reader moves.]\n\
    glossary: { terms: [], remove: [] }\n";

/// The empty glossary changes of the minimal design sample.
const DESIGN: &str = "glossary: { terms: [], remove: [] }\n";

/// The required list of the review loop's kinds: `findings`, `responses` or `verification`.
fn loop_list(kind: ArtefactKind) -> Option<&'static str> {
    match kind {
        ArtefactKind::Review => Some("findings"),
        ArtefactKind::Address => Some("responses"),
        ArtefactKind::Handoff => Some("verification"),
        _ => None,
    }
}

/// The minimal sample for `kind`: no `questions` key, `commit` null, one child for a
/// decomposition, an envelope for an assessment or a landing document, a split, a size and a
/// short title for an analysis, a footprint and a size for a plan, empty glossary changes for an
/// analysis, a design and a plan, an empty list for a review, an address round and a handoff,
/// a `clean` verdict with no point for a merge triage and an external triage, and a score and its
/// reason for a memory assessment.
fn minimal(kind: ArtefactKind) -> String {
    let sample = format!(
        "status: complete\nartefact: {}\nreason: \"\"\npr_title: \"feat(api): a title\"\ncommit: null\n",
        kind.as_str()
    );
    if kind == ArtefactKind::Decomposition {
        sample
            + "children:\n\
               \x20 - { key: a, kind: implementation, title: \"A child\", components: [domain], \
               depends_on: [], external_waits: [859] }\n"
    } else if judged(kind) {
        sample + ENVELOPE
    } else if kind == ArtefactKind::Analysis {
        sample + ANALYSIS
    } else if kind == ArtefactKind::Plan {
        sample + PLAN
    } else if kind == ArtefactKind::Design {
        sample + DESIGN
    } else if let Some(key) = loop_list(kind) {
        format!("{sample}{key}: []\n")
    } else if matches!(
        kind,
        ArtefactKind::MergeTriage | ArtefactKind::ExternalTriage
    ) {
        sample + "verdict: clean\npoints: []\n"
    } else if kind == ArtefactKind::MemoryAssessment {
        sample + "score: 80\nscore_reason: A lesson about the gates.\n"
    } else {
        sample
    }
}

/// The minimal sample for `kind`, failed and without an envelope, for an analysis without a
/// split, a size, a short title or glossary changes, for a design without glossary changes, for
/// a plan without a footprint, a size or glossary changes, for a review, an address round or a
/// handoff without its list, or for a merge triage or an external triage without its verdict and
/// points.
fn failed_without_envelope(kind: ArtefactKind) -> String {
    format!(
        "status: failed\nartefact: {}\nreason: An input is missing.\n",
        kind.as_str()
    )
}

/// The minimal sample for `kind` with one assumption.
fn with_questions(kind: ArtefactKind) -> String {
    minimal(kind)
        + "questions:\n\
           \x20 - id: q1\n\
           \x20   kind: assumption\n\
           \x20   question: Which one?\n\
           \x20   why: It decides the layout.\n\
           \x20   shape: one\n\
           \x20   options:\n\
           \x20     - { id: a, label: First, consequence: One way, trade_off: Slower, recommended: 70, selected: true }\n\
           \x20     - { id: b, label: Second, consequence: Another way, recommended: 30 }\n\
           \x20   recommendation: { reason: Simpler }\n\
           \x20   references:\n\
           \x20     - { kind: file, target: crates/proto/src/schema.rs, lines: \"1-10\" }\n"
}

/// Whether `kind` carries a related list.
fn related(kind: ArtefactKind) -> bool {
    matches!(
        kind,
        ArtefactKind::Analysis
            | ArtefactKind::Design
            | ArtefactKind::Plan
            | ArtefactKind::Decomposition
    )
}

/// The minimal sample for `kind` with a related list holding one row per relation.
fn with_related(kind: ArtefactKind) -> String {
    minimal(kind)
        + "related:\n\
           \x20 - { item: \"#12\", relation: duplicate, evidence: Same change. }\n\
           \x20 - { item: \"#13\", relation: overlaps, evidence: Part of it. }\n\
           \x20 - { item: \"acme/tools#4\", relation: depends_on, evidence: Needs the store. }\n\
           \x20 - { item: \"#15\", relation: blocks, evidence: Waits on this. }\n\
           \x20 - { item: \"#16\", relation: contradicts, evidence: Asks the opposite. }\n\
           \x20 - { item: \"#17\", relation: supersedes, evidence: \"Replaces it: `old`.\" }\n"
}

/// The kinds that carry a related list, each with its parsed schema.
fn related_kinds() -> Vec<(ArtefactKind, Value)> {
    let related: Vec<(ArtefactKind, Value)> = kinds()
        .into_iter()
        .filter(|(kind, _)| related(*kind))
        .collect();
    assert_eq!(
        related.len(),
        4,
        "the analysis, design, plan and decomposition schemas"
    );
    related
}

/// Whether the frontmatter reader reads `value` as a `kind` frontmatter, with the kind's data
/// type.
fn domain(kind: ArtefactKind, value: &Value) -> Result<KindFrontmatter, FrontmatterError> {
    read_kind(kind, value.clone())
}

#[test]
fn each_kind_with_frontmatter_has_one_schema() {
    let generated: Vec<String> = schemas().into_iter().map(|s| s.kind).collect();
    let expected: Vec<String> = ArtefactKind::ALL
        .iter()
        .filter(|kind| kind.has_frontmatter())
        .map(|kind| kind.as_str().to_owned())
        .collect();
    assert_eq!(generated, expected);
    for generated in schemas() {
        assert_eq!(
            generated.file_name,
            format!("{}.schema.json", generated.kind)
        );
        assert!(generated.text.ends_with("}\n"), "{}", generated.kind);
    }
}

/// Every string schema under `schema` that lists no enum carries [`SINGLE_LINE`], and every
/// enum value is lower case. The glossary changes are left out: their strings follow the
/// `GlossaryEntry` and `GlossaryChanges` rules, and
/// `each_glossary_embedder_holds_the_glossary_changes_schema` checks that each kind embedding them
/// holds the `glossary_changes` schema, which `tests/glossary_changes.rs` checks against the
/// glossary schema.
fn check_strings(schema: &Value, at: &str) {
    if schema.get("$ref").is_some() || at.ends_with(".glossary") {
        return;
    }
    let is_string = match &schema["type"] {
        Value::String(name) => name == "string",
        Value::Array(names) => names.contains(&Value::from("string")),
        _ => false,
    };
    if let Some(names) = schema.get("enum").and_then(Value::as_array) {
        for name in names.iter().filter_map(Value::as_str) {
            assert_eq!(name, name.to_ascii_lowercase(), "{at}");
        }
    } else if is_string {
        assert_eq!(schema["pattern"], SINGLE_LINE, "{at}");
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, property) in properties {
            check_strings(property, &format!("{at}.{key}"));
        }
    }
    if let Some(items) = schema.get("items") {
        check_strings(items, &format!("{at}[]"));
    }
}

#[test]
fn each_schema_holds_the_header_and_the_data_keys() {
    for (kind, schema) in kinds() {
        let mut expected: BTreeSet<String> = HEADER.iter().map(|&key| key.to_owned()).collect();
        if let Some(data) = kind.data_message() {
            let message = pool()
                .get_message_by_name(data)
                .expect("the data message is defined");
            expected.extend(message.fields().map(|field| field.name().to_owned()));
        }
        let keys: BTreeSet<String> = schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, expected, "{kind:?}");
        assert_eq!(schema["additionalProperties"], false, "{kind:?}");
        assert_eq!(
            schema["properties"]["artefact"]["enum"],
            serde_json::json!([kind.as_str()]),
            "{kind:?}"
        );
        check_strings(&schema, kind.as_str());
        let status = &schema["properties"]["status"]["enum"];
        assert!(
            status
                .as_array()
                .expect("status enum")
                .contains(&Value::from("complete"))
        );
        let question_kind = &schema["properties"]["questions"]["items"]["properties"]["kind"];
        assert!(
            question_kind["enum"]
                .as_array()
                .expect("question kind enum")
                .contains(&Value::from("must_decide"))
        );
    }
}

#[test]
fn both_readers_accept_the_samples() {
    for (kind, schema) in kinds() {
        for sample in [minimal(kind), with_questions(kind)] {
            let value = yaml(&sample);
            assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{sample}");
            domain(kind, &value).unwrap_or_else(|error| panic!("{sample}: {error}"));
        }
        if judged(kind)
            || loop_list(kind).is_some()
            || glossary(kind)
            || matches!(
                kind,
                ArtefactKind::MergeTriage | ArtefactKind::ExternalTriage
            )
        {
            let sample = failed_without_envelope(kind);
            let value = yaml(&sample);
            assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{sample}");
            let read = domain(kind, &value).unwrap_or_else(|error| panic!("{sample}: {error}"));
            assert_eq!(read.envelope(), None, "{sample}");
        }
        if related(kind) {
            let sample = with_related(kind);
            let value = yaml(&sample);
            assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{sample}");
            let read = domain(kind, &value).unwrap_or_else(|error| panic!("{sample}: {error}"));
            assert_eq!(read.related().map(<[_]>::len), Some(6), "{sample}");
            for list in ["[]", "null"] {
                let sample = format!("{}related: {list}\n", minimal(kind));
                let value = yaml(&sample);
                assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{sample}");
                let read = domain(kind, &value).unwrap_or_else(|error| panic!("{sample}: {error}"));
                assert_eq!(read.related(), Some(&[][..]), "{sample}");
            }
        }
    }
}

/// A named change to the minimal sample of a kind.
type Mutation = (&'static str, fn(&mut Map<String, Value>, ArtefactKind));

#[test]
fn both_readers_refuse_the_mutations() {
    let mutations: [Mutation; 16] = [
        ("an unknown key", |object, _| {
            object.insert("unknown".to_owned(), Value::Bool(true));
        }),
        ("a missing artefact", |object, _| {
            object.remove("artefact");
        }),
        ("a null status", |object, _| {
            object.insert("status".to_owned(), Value::Null);
        }),
        ("a missing reason", |object, _| {
            object.remove("reason");
        }),
        ("a question without why", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]
                .as_object_mut()
                .expect("a question")
                .remove("why");
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("an option with a null label", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["options"][1]["label"] = Value::Null;
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("a recommendation without reason", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["recommendation"]
                .as_object_mut()
                .expect("a recommendation")
                .remove("reason");
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("a reference with a null target", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["references"][0]["target"] = Value::Null;
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("another kind's artefact", |object, kind| {
            let other = ArtefactKind::ALL
                .into_iter()
                .find(|other| *other != kind && other.has_frontmatter())
                .expect("another kind");
            object.insert("artefact".to_owned(), Value::from(other.as_str()));
        }),
        ("prTitle", |object, _| {
            let title = object.remove("pr_title").expect("pr_title");
            object.insert("prTitle".to_owned(), title);
        }),
        ("an upper-case enum value", |object, _| {
            object.insert("status".to_owned(), Value::from("COMPLETE"));
        }),
        ("a line break", |object, _| {
            object.insert("reason".to_owned(), Value::from("one\ntwo"));
        }),
        ("an unknown key inside a question", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["extra"] = Value::Bool(true);
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("an unknown key inside an option", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["options"][0]["extra"] = Value::Bool(true);
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("a rating of -1", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["options"][0]["recommended"] = Value::from(-1);
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
        ("a rating of 2.5", |object, kind| {
            let mut sample = yaml(&with_questions(kind));
            sample["questions"][0]["options"][0]["recommended"] = Value::from(2.5);
            object.insert("questions".to_owned(), sample["questions"].clone());
        }),
    ];
    for (kind, schema) in kinds() {
        for (name, mutate) in mutations {
            let mut value = yaml(&minimal(kind));
            mutate(value.as_object_mut().expect("a mapping"), kind);
            assert!(
                !problems(&value, &schema).is_empty(),
                "{kind:?}: the schema accepts {name}"
            );
            let error = domain(kind, &value).expect_err(name);
            let expected = match name {
                "an unknown key"
                | "prTitle"
                | "an unknown key inside a question"
                | "an unknown key inside an option" => {
                    matches!(error, FrontmatterError::UnknownKey { .. })
                }
                "a missing artefact"
                | "an upper-case enum value"
                | "a null status"
                | "a missing reason"
                | "a question without why"
                | "an option with a null label"
                | "a recommendation without reason"
                | "a reference with a null target"
                | "a rating of -1"
                | "a rating of 2.5" => {
                    matches!(error, FrontmatterError::Header(_))
                }
                "another kind's artefact" => matches!(error, FrontmatterError::WrongKind { .. }),
                _ => matches!(error, FrontmatterError::LineBreak { .. }),
            };
            assert!(expected, "{kind:?}: {name} gave {error:?}");
        }
    }
}

#[test]
fn the_header_is_stage_result_without_the_saver_fields() {
    let stage_result = pool()
        .get_message_by_name("mintswarm.runner.v1.StageResult")
        .expect("StageResult is defined");
    let expected: BTreeSet<String> = stage_result
        .fields()
        .map(|field| field.name().to_owned())
        .filter(|name| !SAVER_FIELDS.contains(&name.as_str()))
        .collect();
    let read: BTreeSet<String> = header_keys().iter().cloned().collect();
    assert_eq!(read, expected);
    assert_eq!(
        read,
        HEADER
            .iter()
            .map(|&key| key.to_owned())
            .collect::<BTreeSet<_>>()
    );
    let frontmatter = read_kind(ArtefactKind::Review, yaml(&minimal(ArtefactKind::Review)))
        .expect("the minimal review reads");
    let header: &StageResult = frontmatter.header();
    assert_eq!(header.round, 0);
    assert!(header.outputs.is_empty());
}

/// A divergence between the two readers: the schema takes a header question's `id` as any
/// single-line string, and only the reader refuses an empty one, under the stage result's field
/// rules.
#[test]
fn only_the_reader_refuses_an_empty_question_id() {
    for (kind, schema) in kinds() {
        let mut value = yaml(&with_questions(kind));
        value["questions"][0]["id"] = Value::from("");
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{kind:?}");
        match domain(kind, &value) {
            Err(FrontmatterError::HeaderRules(errors)) => {
                let fields: Vec<(&str, &Rule)> = errors
                    .iter()
                    .map(|error| (error.field.as_str(), &error.rule))
                    .collect();
                assert_eq!(fields, [("questions[0].id", &Rule::EmptyId)], "{kind:?}");
            }
            other => panic!("{kind:?}: {other:?}"),
        }
    }
}

/// A divergence between the two readers: the schema takes a header option's `id` as any
/// single-line string, and only the reader refuses an empty one, under the stage result's field
/// rules.
#[test]
fn only_the_reader_refuses_an_empty_option_id() {
    for (kind, schema) in kinds() {
        let mut value = yaml(&with_questions(kind));
        value["questions"][0]["options"][1]["id"] = Value::from("");
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{kind:?}");
        match domain(kind, &value) {
            Err(FrontmatterError::HeaderRules(errors)) => {
                let fields: Vec<(&str, &Rule)> = errors
                    .iter()
                    .map(|error| (error.field.as_str(), &error.rule))
                    .collect();
                assert_eq!(
                    fields,
                    [("questions[0].options[1].id", &Rule::EmptyId)],
                    "{kind:?}"
                );
            }
            other => panic!("{kind:?}: {other:?}"),
        }
    }
}

/// A string field named `name`.
fn string_field(name: &str) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.to_owned()),
        number: Some(1),
        label: Some(Label::Optional.into()),
        r#type: Some(Type::String.into()),
        ..FieldDescriptorProto::default()
    }
}

#[test]
fn a_data_field_named_like_a_header_field_fails_generation() {
    let mut pool = pool().clone();
    pool.add_file_descriptor_proto(FileDescriptorProto {
        name: Some("test/clash.proto".to_owned()),
        package: Some("test".to_owned()),
        syntax: Some("proto3".to_owned()),
        message_type: vec![DescriptorProto {
            name: Some("ClashData".to_owned()),
            field: vec![string_field("reason")],
            ..DescriptorProto::default()
        }],
        ..FileDescriptorProto::default()
    })
    .expect("the test file builds");
    let header = pool
        .get_message_by_name("mintswarm.runner.v1.StageResult")
        .expect("StageResult is defined");
    let kind = pool
        .get_enum_by_name("mintswarm.runner.v1.ArtefactKind")
        .and_then(|kinds| kinds.get_value_by_name("ARTEFACT_KIND_PLAN"))
        .expect("ARTEFACT_KIND_PLAN is defined");
    let data = pool
        .get_message_by_name("test.ClashData")
        .expect("ClashData is defined");
    assert!(matches!(
        schema::frontmatter_schema(&header, &kind, Some(&data)),
        Err(Error::HeaderClash { .. })
    ));
    assert!(schema::frontmatter_schema(&header, &kind, None).is_ok());
}

/// A named change to the first child of the minimal decomposition sample.
type ChildMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_refuse_the_decomposition_mutations() {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::Decomposition)
        .expect("the decomposition has a schema");
    let mutations: [ChildMutation; 8] = [
        ("a body field", |child| {
            child["problem"] = Value::from("A body")
        }),
        ("a non-integer wait", |child| {
            child["external_waits"] = serde_json::json!(["x"]);
        }),
        ("a negative wait", |child| {
            child["external_waits"] = serde_json::json!([-1]);
        }),
        ("kind design", |child| child["kind"] = Value::from("design")),
        ("a zero existing", |child| {
            child["existing"] = Value::from(0)
        }),
        ("a negative existing", |child| {
            child["existing"] = Value::from(-1)
        }),
        ("a string existing", |child| {
            child["existing"] = Value::from("x")
        }),
        ("a fractional existing", |child| {
            child["existing"] = Value::from(1.5);
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = yaml(&minimal(ArtefactKind::Decomposition));
        mutate(&mut value["children"][0]);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        let error = domain(ArtefactKind::Decomposition, &value).expect_err(name);
        assert!(
            matches!(error, FrontmatterError::Data(_)),
            "{name} gave {error:?}"
        );
    }
}

#[test]
fn both_readers_accept_a_child_existing_issue() {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::Decomposition)
        .expect("the decomposition has a schema");
    assert_eq!(
        schema["properties"]["children"]["items"]["properties"]["existing"]["minimum"],
        1
    );
    for (name, existing, read) in [
        ("1299", Value::from(1299), std::num::NonZeroU32::new(1299)),
        ("null", Value::Null, None),
    ] {
        let mut value = yaml(&minimal(ArtefactKind::Decomposition));
        value["children"][0]["existing"] = existing;
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        let frontmatter = domain(ArtefactKind::Decomposition, &value)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let KindFrontmatter::Decomposition(decomposition) = frontmatter else {
            panic!("{name}: not a decomposition");
        };
        assert_eq!(decomposition.data.children[0].existing, read, "{name}");
    }
}

/// The `children` field is `present`, so the generated schema refuses a decomposition whose
/// `children` is missing or `null`, as the domain's rule table does.
#[test]
fn both_readers_refuse_a_decomposition_without_children() {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::Decomposition)
        .expect("the decomposition has a schema");
    let mut missing = yaml(&minimal(ArtefactKind::Decomposition));
    missing
        .as_object_mut()
        .expect("a mapping")
        .remove("children");
    let mut null = yaml(&minimal(ArtefactKind::Decomposition));
    null["children"] = Value::Null;
    for (name, value) in [("missing", missing), ("null", null)] {
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        let error = domain(ArtefactKind::Decomposition, &value).expect_err(name);
        assert!(
            matches!(
                error,
                FrontmatterError::Absent { .. } | FrontmatterError::Null { .. }
            ),
            "{name} gave {error:?}"
        );
    }
}

/// The kinds that carry an envelope, each with its parsed schema.
fn judged_kinds() -> Vec<(ArtefactKind, Value)> {
    let judged: Vec<(ArtefactKind, Value)> = kinds()
        .into_iter()
        .filter(|(kind, _)| judged(*kind))
        .collect();
    assert_eq!(judged.len(), 2, "the assessment and landing schemas");
    judged
}

/// A named change to the envelope or a safety verdict of an assessment or landing sample.
type EnvelopeMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_refuse_the_envelope_mutations() {
    let mutations: [EnvelopeMutation; 6] = [
        ("an unknown envelope key", |envelope| {
            envelope["extra"] = Value::Bool(true);
        }),
        ("an unknown doubt key", |envelope| {
            envelope["doubts"][0]["extra"] = Value::Bool(true);
        }),
        ("a string confidence", |envelope| {
            envelope["confidence"] = Value::from("72");
        }),
        ("a negative confidence", |envelope| {
            envelope["confidence"] = Value::from(-1);
        }),
        ("a doubt without a resolution", |envelope| {
            envelope["doubts"][0]
                .as_object_mut()
                .expect("a doubt")
                .remove("resolution");
        }),
        ("a line break in the reason", |envelope| {
            envelope["reason"] = Value::from("one\ntwo");
        }),
    ];
    for (kind, schema) in judged_kinds() {
        for (name, mutate) in mutations {
            let mut value = yaml(&minimal(kind));
            mutate(&mut value["envelope"]);
            assert!(
                !problems(&value, &schema).is_empty(),
                "{kind:?}: the schema accepts {name}"
            );
            let error = domain(kind, &value).expect_err(name);
            let expected = match name {
                "a line break in the reason" => matches!(error, FrontmatterError::LineBreak { .. }),
                _ => matches!(error, FrontmatterError::Data(_)),
            };
            assert!(expected, "{kind:?}: {name} gave {error:?}");
        }
    }
}

/// A divergence between the two readers: the generated schema cannot require a singular message
/// field, so it accepts a complete assessment or landing document whose `envelope` is missing or
/// `null`, and only the domain refuses both.
#[test]
fn only_the_domain_refuses_a_complete_reply_without_an_envelope() {
    for (kind, schema) in judged_kinds() {
        let mut missing = yaml(&minimal(kind));
        missing
            .as_object_mut()
            .expect("a mapping")
            .remove("envelope");
        let mut null = yaml(&minimal(kind));
        null["envelope"] = Value::Null;
        for (name, value) in [("missing", missing), ("null", null)] {
            assert_eq!(
                problems(&value, &schema),
                Vec::<String>::new(),
                "{kind:?}: {name}"
            );
            assert!(
                matches!(domain(kind, &value), Err(FrontmatterError::Data(_))),
                "{kind:?}: {name}"
            );
        }
    }
}

/// A divergence between the two readers: the envelope's band is a string to the schema, so it
/// accepts any single-line band, and only the domain refuses one that is none of the five band
/// identifiers.
#[test]
fn only_the_domain_refuses_an_unknown_band() {
    for (kind, schema) in judged_kinds() {
        for band in ["likely_safe", "Needs review", "60-79"] {
            let mut value = yaml(&minimal(kind));
            value["envelope"]["band"] = Value::from(band);
            assert_eq!(
                problems(&value, &schema),
                Vec::<String>::new(),
                "{kind:?}: {band}"
            );
            assert!(
                matches!(domain(kind, &value), Err(FrontmatterError::Data(_))),
                "{kind:?}: {band}"
            );
        }
    }
}

/// The minimal assessment or landing sample with one safe and one unsafe verdict.
fn with_safety_verdicts(kind: ArtefactKind) -> Value {
    yaml(
        &(minimal(kind)
            + "safety_verdicts:\n\
               \x20 - { subjects: [crates/core/src/keeper/checks.rs, credentials], result: safe, \
               reason: The check still refuses. }\n\
               \x20 - { subjects: [Makefile], result: unsafe, reason: The gate is skipped. }\n"),
    )
}

#[test]
fn both_readers_accept_the_safety_verdicts() {
    for (kind, schema) in judged_kinds() {
        let value = with_safety_verdicts(kind);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{kind:?}");
        let read = domain(kind, &value).expect("the safety verdicts read");
        let verdicts = read.safety_verdicts().expect("a judged kind");
        assert_eq!(
            verdicts
                .iter()
                .map(|verdict| (verdict.subjects.len(), verdict.result))
                .collect::<Vec<_>>(),
            [(2, SafetyResult::Safe), (1, SafetyResult::Unsafe)],
            "{kind:?}"
        );

        let mut null = value;
        null["safety_verdicts"] = Value::Null;
        for value in [null, yaml(&minimal(kind))] {
            assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{kind:?}");
            let read = domain(kind, &value).expect("an absent or null list reads");
            assert_eq!(read.safety_verdicts(), Some(&[][..]), "{kind:?}");
        }
    }
}

#[test]
fn both_readers_refuse_the_safety_verdict_mutations() {
    let mutations: [EnvelopeMutation; 4] = [
        ("an unknown key", |verdict| {
            verdict["extra"] = Value::Bool(true);
        }),
        ("no result", |verdict| {
            verdict.as_object_mut().expect("a verdict").remove("result");
        }),
        ("no reason", |verdict| {
            verdict.as_object_mut().expect("a verdict").remove("reason");
        }),
        ("a line break in the reason", |verdict| {
            verdict["reason"] = Value::from("one\ntwo");
        }),
    ];
    for (kind, schema) in judged_kinds() {
        for (name, mutate) in mutations {
            let mut value = with_safety_verdicts(kind);
            mutate(&mut value["safety_verdicts"][0]);
            assert!(
                !problems(&value, &schema).is_empty(),
                "{kind:?}: the schema accepts {name}"
            );
            let error = domain(kind, &value).expect_err(name);
            let expected = match name {
                "a line break in the reason" => matches!(error, FrontmatterError::LineBreak { .. }),
                _ => matches!(error, FrontmatterError::Data(_)),
            };
            assert!(expected, "{kind:?}: {name} gave {error:?}");
        }
    }
}

/// A divergence between the two readers: the schema reads a safety verdict's result as any
/// single-line string and cannot refuse an empty list or a blank value.
#[test]
fn only_the_domain_refuses_the_safety_verdict_divergences() {
    let mutations: [EnvelopeMutation; 6] = [
        ("an unknown result", |verdict| {
            verdict["result"] = Value::from("unknown");
        }),
        ("a capitalised result", |verdict| {
            verdict["result"] = Value::from("Safe");
        }),
        ("no subjects", |verdict| {
            verdict["subjects"] = Value::Array(Vec::new());
        }),
        ("absent subjects", |verdict| {
            verdict
                .as_object_mut()
                .expect("a verdict")
                .remove("subjects");
        }),
        ("a blank subject", |verdict| {
            verdict["subjects"][1] = Value::from(" ");
        }),
        ("a blank reason", |verdict| {
            verdict["reason"] = Value::from(" ");
        }),
    ];
    for (kind, schema) in judged_kinds() {
        for (name, mutate) in mutations {
            let mut value = with_safety_verdicts(kind);
            mutate(&mut value["safety_verdicts"][0]);
            assert_eq!(
                problems(&value, &schema),
                Vec::<String>::new(),
                "{kind:?}: {name}"
            );
            assert!(
                matches!(domain(kind, &value), Err(FrontmatterError::Data(_))),
                "{kind:?}: {name}"
            );
        }
    }
}

/// The schema of `kind`.
fn schema_of(kind: ArtefactKind) -> Value {
    kinds()
        .into_iter()
        .find_map(|(of, schema)| (of == kind).then_some(schema))
        .expect("a schema of the kind")
}

/// The minimal landing sample with one steer verdict of each result.
fn with_steer_verdicts() -> Value {
    yaml(
        &(minimal(ArtefactKind::Landing)
            + "steer_verdicts:\n\
               \x20 - { steer: 'https://x/1', result: followed, evidence: Nothing is asked. }\n\
               \x20 - { steer: 'https://x/2', result: not_followed, evidence: No test of it. }\n\
               \x20 - { steer: 'https://x/3', result: for_a_person, evidence: It says to wait. }\n"),
    )
}

#[test]
fn both_readers_accept_the_steer_verdicts() {
    let kind = ArtefactKind::Landing;
    let schema = schema_of(kind);
    let value = with_steer_verdicts();
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(kind, &value).expect("the steer verdicts read");
    assert_eq!(
        read.steer_verdicts()
            .expect("a landing document")
            .iter()
            .map(|verdict| (verdict.steer.as_str(), verdict.result))
            .collect::<Vec<_>>(),
        [
            ("https://x/1", SteerResult::Followed),
            ("https://x/2", SteerResult::NotFollowed),
            ("https://x/3", SteerResult::ForAPerson),
        ]
    );
    let mut null = value;
    null["steer_verdicts"] = Value::Null;
    for value in [null, yaml(&minimal(kind))] {
        assert_eq!(problems(&value, &schema), Vec::<String>::new());
        let read = domain(kind, &value).expect("an absent or null list reads");
        assert_eq!(read.steer_verdicts(), Some(&[][..]));
    }
}

#[test]
fn both_readers_refuse_the_steer_verdict_mutations() {
    let mutations: [EnvelopeMutation; 5] = [
        ("an unknown key", |verdict| {
            verdict["extra"] = Value::Bool(true);
        }),
        ("no steer", |verdict| {
            verdict.as_object_mut().expect("a verdict").remove("steer");
        }),
        ("no result", |verdict| {
            verdict.as_object_mut().expect("a verdict").remove("result");
        }),
        ("no evidence", |verdict| {
            verdict
                .as_object_mut()
                .expect("a verdict")
                .remove("evidence");
        }),
        ("a line break in the evidence", |verdict| {
            verdict["evidence"] = Value::from("one\ntwo");
        }),
    ];
    let kind = ArtefactKind::Landing;
    let schema = schema_of(kind);
    for (name, mutate) in mutations {
        let mut value = with_steer_verdicts();
        mutate(&mut value["steer_verdicts"][0]);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        domain(kind, &value).expect_err(name);
    }
    // an assessment carries none
    let mut value = yaml(&minimal(ArtefactKind::Assessment));
    value["steer_verdicts"] = with_steer_verdicts()["steer_verdicts"].clone();
    assert!(!problems(&value, &schema_of(ArtefactKind::Assessment)).is_empty());
    domain(ArtefactKind::Assessment, &value).expect_err("an assessment with steer verdicts");
}

/// A divergence between the two readers: the schema reads a steer verdict's result as any
/// single-line string and cannot refuse a blank value or a repeated steer.
#[test]
fn only_the_domain_refuses_the_steer_verdict_divergences() {
    let mutations: [EnvelopeMutation; 5] = [
        ("an unknown result", |verdict| {
            verdict["result"] = Value::from("unknown");
        }),
        ("a hyphenated result", |verdict| {
            verdict["result"] = Value::from("not-followed");
        }),
        ("a blank steer", |verdict| {
            verdict["steer"] = Value::from(" ");
        }),
        ("blank evidence", |verdict| {
            verdict["evidence"] = Value::from(" ");
        }),
        ("a repeated steer", |verdict| {
            verdict["steer"] = Value::from("https://x/2");
        }),
    ];
    let kind = ArtefactKind::Landing;
    let schema = schema_of(kind);
    for (name, mutate) in mutations {
        let mut value = with_steer_verdicts();
        mutate(&mut value["steer_verdicts"][0]);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(domain(kind, &value), Err(FrontmatterError::Data(_))),
            "{name}"
        );
    }
}

/// A named change to the second row of the related sample.
type RelatedMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_refuse_the_related_mutations() {
    let mutations: [RelatedMutation; 8] = [
        ("an unknown relation", |row| {
            row["relation"] = Value::from("related_to");
        }),
        ("the unspecified relation", |row| {
            row["relation"] = Value::from("unspecified");
        }),
        ("an upper-case relation", |row| {
            row["relation"] = Value::from("OVERLAPS");
        }),
        ("a missing item", |row| {
            row.as_object_mut().expect("a row").remove("item");
        }),
        ("a missing relation", |row| {
            row.as_object_mut().expect("a row").remove("relation");
        }),
        ("a missing evidence", |row| {
            row.as_object_mut().expect("a row").remove("evidence");
        }),
        ("an unknown row key", |row| row["note"] = Value::from("x")),
        ("a line break in the evidence", |row| {
            row["evidence"] = Value::from("one\ntwo");
        }),
    ];
    for (kind, schema) in related_kinds() {
        for (name, mutate) in mutations {
            let mut value = yaml(&with_related(kind));
            mutate(&mut value["related"][1]);
            assert!(
                !problems(&value, &schema).is_empty(),
                "{kind:?}: the schema accepts {name}"
            );
            let error = domain(kind, &value).expect_err(name);
            let expected = match name {
                "a line break in the evidence" => {
                    matches!(error, FrontmatterError::LineBreak { .. })
                }
                _ => matches!(error, FrontmatterError::Data(_)),
            };
            assert!(expected, "{kind:?}: {name} gave {error:?}");
        }
    }
}

#[test]
fn both_readers_refuse_related_on_other_kinds() {
    let others: Vec<(ArtefactKind, Value)> = kinds()
        .into_iter()
        .filter(|(kind, _)| !related(*kind))
        .collect();
    assert!(!others.is_empty(), "other kinds have frontmatter");
    for (kind, schema) in others {
        let value = yaml(&format!("{}related: []\n", minimal(kind)));
        assert!(
            !problems(&value, &schema).is_empty(),
            "{kind:?}: the schema accepts related"
        );
        assert_eq!(
            domain(kind, &value),
            Err(FrontmatterError::UnknownKey {
                key: "related".to_owned()
            }),
            "{kind:?}"
        );
    }
}

/// The minimal analysis sample, with its parsed schema.
fn analysis() -> (Value, Value) {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::Analysis)
        .expect("the analysis has a schema");
    (yaml(&minimal(ArtefactKind::Analysis)), schema)
}

/// A named change to the minimal analysis sample.
type AnalysisMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_accept_a_split_without_components() {
    let (sample, schema) = analysis();
    let mutations: [AnalysisMutation; 2] = [
        ("absent components", |value| {
            value["split"]
                .as_object_mut()
                .expect("a split")
                .remove("components");
        }),
        ("null components", |value| {
            value["split"]["components"] = Value::Null;
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = sample.clone();
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        let read = domain(ArtefactKind::Analysis, &value)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let split = read
            .analysis()
            .and_then(|data| data.split.as_ref())
            .expect("a split");
        assert!(split.components.is_empty(), "{name}");
    }
}

#[test]
fn both_readers_refuse_the_analysis_mutations() {
    let (sample, schema) = analysis();
    let mutations: [AnalysisMutation; 5] = [
        ("an unknown split key", |value| {
            value["split"]["extra"] = Value::Bool(true);
        }),
        ("an unknown reason", |value| {
            value["split"]["reason"] = Value::from("size");
        }),
        ("a split without proposed", |value| {
            value["split"]
                .as_object_mut()
                .expect("a split")
                .remove("proposed");
        }),
        ("a size without value", |value| {
            value["size"]
                .as_object_mut()
                .expect("a size")
                .remove("value");
        }),
        ("a line break in the finding", |value| {
            value["split"]["finding"] = Value::from("one\ntwo");
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = sample.clone();
        mutate(&mut value);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        let error = domain(ArtefactKind::Analysis, &value).expect_err(name);
        let expected = match name {
            "a line break in the finding" => matches!(error, FrontmatterError::LineBreak { .. }),
            _ => matches!(error, FrontmatterError::Data(_)),
        };
        assert!(expected, "{name} gave {error:?}");
    }
}

/// The divergences of the analysis: the generated schema cannot require a singular message or
/// proto3 `optional` field, reads the size value as a string, and cannot count or check the size
/// reasons, tie the split's reason and finding to `proposed`, or check a short title's words; the
/// domain alone refuses each of these.
#[test]
fn only_the_domain_refuses_the_analysis_divergences() {
    let (sample, schema) = analysis();
    let mutations: [AnalysisMutation; 12] = [
        ("a complete analysis without split", |value| {
            value.as_object_mut().expect("a mapping").remove("split");
        }),
        ("a complete analysis without size", |value| {
            value.as_object_mut().expect("a mapping").remove("size");
        }),
        ("a complete analysis without short_title", |value| {
            value
                .as_object_mut()
                .expect("a mapping")
                .remove("short_title");
        }),
        ("a lower-case size value", |value| {
            value["size"]["value"] = Value::from("m");
        }),
        ("an unknown size value", |value| {
            value["size"]["value"] = Value::from("5XL");
        }),
        ("a proposed split with reason none", |value| {
            value["split"]["proposed"] = Value::Bool(true);
            value["split"]["finding"] = Value::from("Two changes.");
        }),
        ("a size with absent reasons", |value| {
            value["size"]
                .as_object_mut()
                .expect("a size")
                .remove("reasons");
        }),
        ("a size with no reasons", |value| {
            value["size"]["reasons"] = serde_json::json!([]);
        }),
        ("a size with null reasons", |value| {
            value["size"]["reasons"] = Value::Null;
        }),
        ("four size reasons", |value| {
            value["size"]["reasons"] = serde_json::json!(["a", "b", "c", "d"]);
        }),
        ("a blank size reason", |value| {
            value["size"]["reasons"] = serde_json::json!(["a", " "]);
        }),
        ("a one-word short title", |value| {
            value["short_title"] = Value::from("Command");
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = sample.clone();
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(
                domain(ArtefactKind::Analysis, &value),
                Err(FrontmatterError::Data(_))
            ),
            "{name}"
        );
    }
}

/// The minimal plan sample, with its parsed schema.
fn plan() -> (Value, Value) {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::Plan)
        .expect("the plan has a schema");
    (yaml(&minimal(ArtefactKind::Plan)), schema)
}

#[test]
fn both_readers_accept_a_footprint_without_lists() {
    let (sample, schema) = plan();
    for null in [false, true] {
        let mut value = sample.clone();
        let footprint = value["footprint"].as_object_mut().expect("a footprint");
        for key in [
            "new_files",
            "new_dependencies",
            "external_steps",
            "gate_changes",
            "overridden_assumptions",
        ] {
            if null {
                footprint.insert(key.to_owned(), Value::Null);
            } else {
                footprint.remove(key);
            }
        }
        assert_eq!(
            problems(&value, &schema),
            Vec::<String>::new(),
            "null={null}"
        );
        let read = domain(ArtefactKind::Plan, &value)
            .unwrap_or_else(|error| panic!("null={null}: {error}"));
        let footprint = read
            .plan()
            .and_then(|data| data.footprint.as_ref())
            .expect("a footprint");
        assert!(footprint.new_files.is_empty() && footprint.new_dependencies.is_empty());
    }
}

#[test]
fn both_readers_refuse_the_plan_mutations() {
    let (sample, schema) = plan();
    let mutations: [AnalysisMutation; 6] = [
        ("an unknown footprint key", |value| {
            value["footprint"]["extra"] = Value::Bool(true);
        }),
        ("a string line count", |value| {
            value["footprint"]["estimated_lines"] = Value::from("300");
        }),
        ("a negative line count", |value| {
            value["footprint"]["production_lines"] = Value::from(-1);
        }),
        ("a footprint without estimated_lines", |value| {
            value["footprint"]
                .as_object_mut()
                .expect("a footprint")
                .remove("estimated_lines");
        }),
        ("an unknown dependency key", |value| {
            value["footprint"]["new_dependencies"][0]["version"] = Value::from("1");
        }),
        ("a size without value", |value| {
            value["size"]
                .as_object_mut()
                .expect("a size")
                .remove("value");
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = sample.clone();
        mutate(&mut value);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        assert!(
            matches!(
                domain(ArtefactKind::Plan, &value),
                Err(FrontmatterError::Data(_))
            ),
            "{name}"
        );
    }
}

/// The divergences of the plan: the generated schema cannot require a singular message, reads
/// the size value as a string, and cannot count the size reasons, check a path, find a value
/// listed twice, tie `new_files` to `files` or compare the line counts; the domain alone refuses
/// each of these, a failed plan's footprint included.
#[test]
fn only_the_domain_refuses_the_plan_divergences() {
    let (sample, schema) = plan();
    let mutations: [AnalysisMutation; 13] = [
        ("a complete plan without footprint", |value| {
            value
                .as_object_mut()
                .expect("a mapping")
                .remove("footprint");
        }),
        ("a complete plan without size", |value| {
            value.as_object_mut().expect("a mapping").remove("size");
        }),
        ("a needs_input plan without footprint", |value| {
            value["status"] = Value::from("needs_input");
            value
                .as_object_mut()
                .expect("a mapping")
                .remove("footprint");
        }),
        ("an empty files", |value| {
            value["footprint"]["files"] = serde_json::json!([]);
            value["footprint"]["new_files"] = serde_json::json!([]);
        }),
        ("an absolute path", |value| {
            value["footprint"]["files"][1] = Value::from("/etc/passwd");
        }),
        ("a path under the job directory", |value| {
            value["footprint"]["files"][1] = Value::from(".mintswarm/job/outputs/plan.md");
        }),
        ("a failed plan with a bad path", |value| {
            value["status"] = Value::from("failed");
            value["reason"] = Value::from("An input is missing.");
            value["footprint"]["files"][1] = Value::from("src/*.rs");
        }),
        ("a duplicate file", |value| {
            value["footprint"]["files"][1] = Value::from("crates/domain/src/plan.rs");
        }),
        ("a new file outside files", |value| {
            value["footprint"]["new_files"] = serde_json::json!(["README.md"]);
        }),
        ("production_lines above estimated_lines", |value| {
            value["footprint"]["production_lines"] = Value::from(301);
        }),
        ("a lower-case size value", |value| {
            value["size"]["value"] = Value::from("m");
        }),
        ("a size with no reasons", |value| {
            value["size"]["reasons"] = serde_json::json!([]);
        }),
        ("four size reasons", |value| {
            value["size"]["reasons"] = serde_json::json!(["a", "b", "c", "d"]);
        }),
    ];
    for (name, mutate) in mutations {
        let mut value = sample.clone();
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(
                domain(ArtefactKind::Plan, &value),
                Err(FrontmatterError::Data(_))
            ),
            "{name}"
        );
    }
}

/// A named change to a review loop kind's sample.
type LoopMutation = (ArtefactKind, &'static str, fn(&mut Value));

/// A review sample with one finding per severity.
const FINDINGS: &str = "findings:\n\
    \x20 - { id: F1, severity: blocker, location: \"crates/a.rs:1\", claim: It breaks., \
    evidence: A test fails., suggested_fix: Fix it. }\n\
    \x20 - { id: F2, severity: major, location: crates/b.rs, claim: It is wrong., \
    evidence: \"A read: `x`.\", suggested_fix: Change it. }\n\
    \x20 - { id: F3, severity: minor, location: docs/a.md, claim: It is stale., \
    evidence: The text., suggested_fix: Update it. }\n\
    \x20 - { id: F4, severity: nit, location: docs/b.md, claim: A typo., evidence: The word., \
    suggested_fix: Spell it. }\n";

/// An address sample with every response, a fixed one with and one without a commit.
const RESPONSES: &str = "responses:\n\
    \x20 - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }\n\
    \x20 - { finding: F2, response: fixed, detail: Fixed in the staged work. }\n\
    \x20 - { finding: F3, response: disputed, detail: It holds as written. }\n\
    \x20 - { finding: F4, response: left, detail: Below the setting. }\n";

/// A handoff sample with one verification row.
const VERIFICATION: &str = "verification:\n\
    \x20 - { criterion: The schema holds the list., evidence: \"`check` passes.\" }\n";

/// The kind's sample with its list filled, and the kind's parsed schema.
fn looped(kind: ArtefactKind) -> (Value, Value) {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(other, _)| *other == kind)
        .expect("the kind has a schema");
    let key = loop_list(kind).expect("a loop kind");
    let list = match kind {
        ArtefactKind::Review => FINDINGS,
        ArtefactKind::Address => RESPONSES,
        _ => VERIFICATION,
    };
    let sample = minimal(kind).replace(&format!("{key}: []\n"), list);
    (yaml(&sample), schema)
}

#[test]
fn both_readers_accept_every_severity_response_and_row() {
    let (value, schema) = looped(ArtefactKind::Review);
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::Review, &value).expect("the review reads");
    let severities: Vec<&str> = read
        .findings()
        .expect("findings")
        .iter()
        .map(|finding| finding.severity.as_str())
        .collect();
    assert_eq!(severities, ["blocker", "major", "minor", "nit"]);

    let (value, schema) = looped(ArtefactKind::Address);
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::Address, &value).expect("the address round reads");
    let responses = read.responses().expect("responses");
    let kinds: Vec<&str> = responses
        .iter()
        .map(|answer| answer.response.as_str())
        .collect();
    assert_eq!(kinds, ["fixed", "fixed", "disputed", "left"]);
    assert_eq!(responses[0].commit.as_deref(), Some("abc1234"));
    assert_eq!(responses[1].commit, None);

    let (value, schema) = looped(ArtefactKind::Handoff);
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::Handoff, &value).expect("the handoff reads");
    assert_eq!(read.verification().map(<[_]>::len), Some(1));
}

#[test]
fn both_readers_accept_each_finding_route_and_none() {
    let mut routes: Vec<(Value, Option<FindingRoute>)> = FindingRoute::ALL
        .into_iter()
        .map(|route| (Value::from(route.as_str()), Some(route)))
        .collect();
    routes.push((Value::Null, None));
    for (written, expected) in routes {
        let (mut value, schema) = looped(ArtefactKind::Review);
        value["findings"][0]["route"] = written.clone();
        assert_eq!(
            problems(&value, &schema),
            Vec::<String>::new(),
            "{written:?}"
        );
        let read = domain(ArtefactKind::Review, &value).expect("the review reads");
        let findings = read.findings().expect("findings");
        assert_eq!(findings[0].route, expected, "{written:?}");
        assert_eq!(findings[1].route, None, "an absent route");
    }
}

#[test]
fn both_readers_refuse_the_loop_mutations() {
    let mutations: [LoopMutation; 8] = [
        (ArtefactKind::Review, "an unknown route", |value| {
            value["findings"][0]["route"] = Value::from("implement");
        }),
        (ArtefactKind::Review, "an unknown severity", |value| {
            value["findings"][0]["severity"] = Value::from("critical");
        }),
        (ArtefactKind::Review, "a finding without claim", |value| {
            value["findings"][0]
                .as_object_mut()
                .expect("a finding")
                .remove("claim");
        }),
        (
            ArtefactKind::Review,
            "an unknown key in a finding",
            |value| {
                value["findings"][0]["extra"] = Value::Bool(true);
            },
        ),
        (ArtefactKind::Review, "a line break in a finding", |value| {
            value["findings"][0]["claim"] = Value::from("one\ntwo");
        }),
        (ArtefactKind::Address, "an unknown response", |value| {
            value["responses"][0]["response"] = Value::from("maybe");
        }),
        (
            ArtefactKind::Address,
            "a response without detail",
            |value| {
                value["responses"][0]
                    .as_object_mut()
                    .expect("a response")
                    .remove("detail");
            },
        ),
        (ArtefactKind::Handoff, "a row without evidence", |value| {
            value["verification"][0]
                .as_object_mut()
                .expect("a row")
                .remove("evidence");
        }),
    ];
    for (kind, name, mutate) in mutations {
        let (mut value, schema) = looped(kind);
        mutate(&mut value);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        let error = domain(kind, &value).expect_err(name);
        let expected = if name.contains("line break") {
            matches!(error, FrontmatterError::LineBreak { .. })
        } else {
            matches!(error, FrontmatterError::Data(_))
        };
        assert!(expected, "{name} gave {error:?}");
    }
}

/// The divergences of the review loop: the generated schema cannot require a repeated field,
/// keep ids unique or tie `detail` to the response, so the domain alone refuses an absent or
/// `null` list on a reply that is not failed, a finding id given twice, a blank `detail` on a
/// `disputed` response and a blank verification criterion.
#[test]
fn only_the_domain_refuses_the_loop_divergences() {
    let mutations: [LoopMutation; 9] = [
        (
            ArtefactKind::Review,
            "a complete review without findings",
            |value| {
                value.as_object_mut().expect("a mapping").remove("findings");
            },
        ),
        (
            ArtefactKind::Review,
            "a needs_input review with null findings",
            |value| {
                value["status"] = Value::from("needs_input");
                value["findings"] = Value::Null;
            },
        ),
        (
            ArtefactKind::Address,
            "a complete address round without responses",
            |value| {
                value
                    .as_object_mut()
                    .expect("a mapping")
                    .remove("responses");
            },
        ),
        (ArtefactKind::Address, "null responses", |value| {
            value["responses"] = Value::Null;
        }),
        (
            ArtefactKind::Handoff,
            "a complete handoff without verification",
            |value| {
                value
                    .as_object_mut()
                    .expect("a mapping")
                    .remove("verification");
            },
        ),
        (ArtefactKind::Handoff, "null verification", |value| {
            value["verification"] = Value::Null;
        }),
        (ArtefactKind::Review, "a repeated finding id", |value| {
            value["findings"][1]["id"] = Value::from("F1");
        }),
        (
            ArtefactKind::Address,
            "a blank detail on disputed",
            |value| {
                value["responses"][2]["detail"] = Value::from("");
            },
        ),
        (
            ArtefactKind::Handoff,
            "a blank verification criterion",
            |value| {
                value["verification"][0]["criterion"] = Value::from(" ");
            },
        ),
    ];
    for (kind, name, mutate) in mutations {
        let (mut value, schema) = looped(kind);
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(domain(kind, &value), Err(FrontmatterError::Data(_))),
            "{name}"
        );
    }
}

/// Whether `kind` carries glossary changes.
fn glossary(kind: ArtefactKind) -> bool {
    matches!(
        kind,
        ArtefactKind::Analysis | ArtefactKind::Design | ArtefactKind::Plan
    )
}

/// The kinds that carry glossary changes, each with its parsed schema.
fn glossary_kinds() -> Vec<(ArtefactKind, Value)> {
    let kinds: Vec<(ArtefactKind, Value)> = kinds()
        .into_iter()
        .filter(|(kind, _)| glossary(*kind))
        .collect();
    assert_eq!(kinds.len(), 3, "the analysis, design and plan schemas");
    kinds
}

/// The minimal sample for `kind` with one full entry, every optional field included, and one
/// term to remove.
fn with_changes(kind: ArtefactKind) -> Value {
    let mut value = yaml(&minimal(kind));
    value["glossary"] = yaml(
        "terms:\n\
         \x20 - term: bee\n\
         \x20   aliases: [the bee]\n\
         \x20   definition: >-\n\
         \x20     The App that writes a project's\n\
         \x20     branches and PRs.\n\
         \x20   kind: project\n\
         \x20   see: [keeper]\n\
         \x20   not: [runner]\n\
         \x20   refs: [\"docs/architecture/runner-protocol.md#frontmatter\"]\n\
         \x20   symbols: [Bee]\n\
         \x20   replaces: [worker]\n\
         remove: [steward]\n",
    );
    value
}

#[test]
fn both_readers_accept_the_glossary_samples() {
    for (kind, schema) in glossary_kinds() {
        let full = with_changes(kind);
        assert_eq!(problems(&full, &schema), Vec::<String>::new(), "{kind:?}");
        let read = domain(kind, &full).unwrap_or_else(|error| panic!("{kind:?}: {error}"));
        let changes = read.glossary().expect("glossary changes");
        assert_eq!(
            changes.terms[0].definition, "The App that writes a project's branches and PRs.",
            "{kind:?}"
        );
        assert_eq!(changes.remove[0].as_str(), "steward", "{kind:?}");
        for empty in ["{ terms: null }", "{}", "{ terms: [], remove: null }"] {
            let mut value = yaml(&minimal(kind));
            value["glossary"] = yaml(empty);
            assert_eq!(
                problems(&value, &schema),
                Vec::<String>::new(),
                "{kind:?} {empty}"
            );
            let read =
                domain(kind, &value).unwrap_or_else(|error| panic!("{kind:?} {empty}: {error}"));
            assert!(
                read.glossary().is_some_and(|changes| changes.is_empty()),
                "{kind:?} {empty}"
            );
        }
    }
}

/// A named change to the glossary changes of a sample with one full entry.
type GlossaryMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_refuse_the_glossary_mutations() {
    let mutations: [GlossaryMutation; 8] = [
        ("an unknown glossary key", |glossary| {
            glossary["add"] = serde_json::json!([]);
        }),
        ("an unknown entry key", |glossary| {
            glossary["terms"][0]["note"] = Value::from("x");
        }),
        ("a missing definition", |glossary| {
            glossary["terms"][0]
                .as_object_mut()
                .expect("an entry")
                .remove("definition");
        }),
        ("an unknown term kind", |glossary| {
            glossary["terms"][0]["kind"] = Value::from("system");
        }),
        ("an empty term", |glossary| {
            glossary["terms"][0]["term"] = Value::from("");
        }),
        ("an empty remove item", |glossary| {
            glossary["remove"][0] = Value::from("");
        }),
        ("an empty definition", |glossary| {
            glossary["terms"][0]["definition"] = Value::from("");
        }),
        ("a term that is not a string", |glossary| {
            glossary["terms"][0]["term"] = Value::from(3);
        }),
    ];
    for (kind, schema) in glossary_kinds() {
        for (name, mutate) in mutations {
            let mut value = with_changes(kind);
            mutate(&mut value["glossary"]);
            assert!(
                !problems(&value, &schema).is_empty(),
                "the schema accepts {name} on {kind:?}"
            );
            let read = domain(kind, &value);
            assert!(
                matches!(
                    read,
                    Err(FrontmatterError::Data(_)
                        | FrontmatterError::Empty { .. }
                        | FrontmatterError::Null { .. })
                ),
                "{kind:?} {name}: {read:?}"
            );
        }
    }
}

/// The divergences of the glossary changes: the generated schema cannot require a singular
/// message field, and the entry's rules allow a line break in its `definition` and a carriage
/// return in a `term`, an alias and a `remove` item; the domain alone refuses each of these in a
/// stage result.
#[test]
fn only_the_domain_refuses_the_glossary_divergences() {
    let mutations: [GlossaryMutation; 6] = [
        ("a missing glossary", |value| {
            value.as_object_mut().expect("a mapping").remove("glossary");
        }),
        ("a null glossary", |value| {
            value["glossary"] = Value::Null;
        }),
        ("a line break in a definition", |value| {
            value["glossary"]["terms"][0]["definition"] = Value::from("One.\nTwo.");
        }),
        ("a carriage return in a term", |value| {
            value["glossary"]["terms"][0]["term"] = Value::from("bee\r");
        }),
        ("a carriage return in an alias", |value| {
            value["glossary"]["terms"][0]["aliases"][0] = Value::from("the\rbee");
        }),
        ("a carriage return in a remove item", |value| {
            value["glossary"]["remove"][0] = Value::from("steward\r");
        }),
    ];
    for (kind, schema) in glossary_kinds() {
        for (name, mutate) in mutations {
            let mut value = with_changes(kind);
            mutate(&mut value);
            assert_eq!(
                problems(&value, &schema),
                Vec::<String>::new(),
                "{kind:?} {name}"
            );
            let error = domain(kind, &value).expect_err(name);
            let expected = if name.contains("glossary") {
                matches!(error, FrontmatterError::Data(_))
            } else {
                matches!(error, FrontmatterError::LineBreak { .. })
            };
            assert!(expected, "{kind:?} {name} gave {error:?}");
        }
    }
}

/// The glossary schema's `Entry`, which the frontmatter schemas referenced before the entry was
/// inlined from `GlossaryEntry`.
fn glossary_entry_schema() -> Value {
    serde_json::json!({ "$ref": "../../../glossary/v1/glossary.schema.yaml#/$defs/Entry" })
}

/// The kinds that embed the glossary changes, each with its sample holding [`with_changes`]'s
/// changes and its generated schema.
fn glossary_embedders() -> Vec<(ArtefactKind, Value, Value)> {
    let changes = with_changes(ArtefactKind::Plan)["glossary"].clone();
    let mut embedders: Vec<(ArtefactKind, Value, Value)> = glossary_kinds()
        .into_iter()
        .map(|(kind, schema)| (kind, with_changes(kind), schema))
        .collect();
    for kind in [
        ArtefactKind::AnalysisData,
        ArtefactKind::PlanData,
        ArtefactKind::DesignData,
    ] {
        let mut sample = prose_data_sample(kind);
        sample["glossary"] = changes.clone();
        embedders.push((kind, sample, data_schema(kind)));
    }
    embedders
}

/// Reads `value` as `kind`, a header kind by `read_kind` and a data-only kind by `read_data`,
/// keeping only the error.
fn read_either(kind: ArtefactKind, value: &Value) -> Result<(), FrontmatterError> {
    if kind.is_data_only() {
        read_data(kind, value.clone()).map(|_| ())
    } else {
        domain(kind, value).map(|_| ())
    }
}

/// The `glossary_changes` kind's generated schema.
fn glossary_changes_schema() -> Value {
    serde_json::from_str(
        &schemas()
            .into_iter()
            .find(|generated| generated.kind == ArtefactKind::GlossaryChanges.as_str())
            .expect("glossary_changes has a frontmatter schema")
            .text,
    )
    .expect("the schema is JSON")
}

#[test]
fn each_glossary_embedder_holds_the_glossary_changes_schema() {
    let expected = glossary_changes_schema()["properties"].clone();
    assert!(expected.is_object(), "the glossary_changes properties");
    let embedders = glossary_embedders();
    assert_eq!(
        embedders.len(),
        6,
        "analysis, design, plan and their data kinds"
    );
    for (kind, _, schema) in embedders {
        assert_eq!(
            schema["properties"]["glossary"]["properties"], expected,
            "{kind:?}"
        );
    }
}

/// The answers that flip when the entry is inlined: a line feed and a carriage return in an
/// entry's `refs` and `symbols`, which the glossary schema's `Entry` accepts, are refused by the
/// generated schema of each kind that embeds the changes and by the domain.
#[test]
fn the_glossary_refs_and_symbols_line_break_flips() {
    let embedders = glossary_embedders();
    assert_eq!(
        embedders.len(),
        6,
        "analysis, design, plan and their data kinds"
    );
    for (kind, sample, schema) in embedders {
        assert_eq!(problems(&sample, &schema), Vec::<String>::new(), "{kind:?}");
        assert_eq!(read_either(kind, &sample), Ok(()), "{kind:?}");
        for field in ["refs", "symbols"] {
            for line_break in ["\n", "\r"] {
                let mut value = sample.clone();
                value["glossary"]["terms"][0][field][0] = Value::from(format!("a{line_break}b"));
                let name = format!("{kind:?} {field} {line_break:?}");
                assert_eq!(
                    problems(&value["glossary"]["terms"][0], &glossary_entry_schema()),
                    Vec::<String>::new(),
                    "the glossary Entry refuses {name}"
                );
                assert!(
                    !problems(&value, &schema).is_empty(),
                    "the schema accepts {name}"
                );
                let read = read_either(kind, &value);
                assert!(
                    matches!(read, Err(FrontmatterError::LineBreak { .. })),
                    "{name}: {read:?}"
                );
            }
        }
    }
}

#[test]
fn a_reference_to_a_missing_file_or_fragment_fails() {
    let schema = serde_json::json!({});
    for reference in [
        "../../../glossary/v1/missing.schema.yaml#/$defs/Entry",
        "../../../glossary/v1/glossary.schema.yaml#/$defs/Missing",
        "#/$defs/Entry",
    ] {
        assert!(resolve(reference, &schema).is_err(), "{reference}");
    }
    let value = serde_json::json!(["x"]);
    let missing = serde_json::json!({
        "type": "array",
        "items": { "$ref": "../../../glossary/v1/glossary.schema.yaml#/$defs/Missing" }
    });
    assert!(!problems(&value, &missing).is_empty());
}

/// A merge triage sample to investigate, with two points, and the kind's parsed schema.
fn triage() -> (Value, Value) {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::MergeTriage)
        .expect("the merge triage has a schema");
    let sample = minimal(ArtefactKind::MergeTriage).replace(
        "verdict: clean\npoints: []\n",
        "verdict: investigate\n\
         points:\n\
         \x20 - { id: P1, location: \"crates/domain/src/review.rs:10\", concern: A check is lost. }\n\
         \x20 - { id: P2, location: AGENTS.md, concern: A convention changed. }\n",
    );
    (yaml(&sample), schema)
}

#[test]
fn both_readers_accept_both_verdicts() {
    let (value, schema) = triage();
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::MergeTriage, &value).expect("the merge triage reads");
    let data = read.merge_triage().expect("merge triage data");
    assert_eq!(
        data.verdict.map(|verdict| verdict.as_str()),
        Some("investigate")
    );
    assert_eq!(data.points.as_deref().map(<[_]>::len), Some(2));
    let clean = yaml(&minimal(ArtefactKind::MergeTriage));
    assert_eq!(problems(&clean, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::MergeTriage, &clean).expect("the clean triage reads");
    let data = read.merge_triage().expect("merge triage data");
    assert_eq!(data.verdict.map(|verdict| verdict.as_str()), Some("clean"));
}

/// A named change to the merge triage sample.
type TriageMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_refuse_the_merge_triage_mutations() {
    let mutations: [TriageMutation; 4] = [
        ("an unknown verdict", |value| {
            value["verdict"] = Value::from("maybe");
        }),
        ("a point without concern", |value| {
            value["points"][0]
                .as_object_mut()
                .expect("a point")
                .remove("concern");
        }),
        ("an unknown key in a point", |value| {
            value["points"][0]["extra"] = Value::Bool(true);
        }),
        ("a line break in a point", |value| {
            value["points"][0]["concern"] = Value::from("one\ntwo");
        }),
    ];
    for (name, mutate) in mutations {
        let (mut value, schema) = triage();
        mutate(&mut value);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        let error = domain(ArtefactKind::MergeTriage, &value).expect_err(name);
        let expected = if name.contains("line break") {
            matches!(error, FrontmatterError::LineBreak { .. })
        } else {
            matches!(error, FrontmatterError::Data(_))
        };
        assert!(expected, "{name} gave {error:?}");
    }
}

/// The divergences of the merge triage: the generated schema cannot require an `optional` or a
/// repeated field, tie the points to the verdict or keep ids unique, so the domain alone refuses
/// an absent `verdict` or `points` on a reply that is not failed, a `clean` verdict with points,
/// an `investigate` verdict without one, and a blank or repeated point id.
#[test]
fn only_the_domain_refuses_the_merge_triage_divergences() {
    let mutations: [TriageMutation; 7] = [
        ("a complete triage without a verdict", |value| {
            value.as_object_mut().expect("a mapping").remove("verdict");
        }),
        ("a needs_input triage with null points", |value| {
            value["status"] = Value::from("needs_input");
            value["points"] = Value::Null;
        }),
        ("a complete triage without points", |value| {
            value.as_object_mut().expect("a mapping").remove("points");
        }),
        ("a clean triage with points", |value| {
            value["verdict"] = Value::from("clean");
        }),
        ("an investigate triage without a point", |value| {
            value["points"] = Value::Array(Vec::new());
        }),
        ("a blank point id", |value| {
            value["points"][0]["id"] = Value::from(" ");
        }),
        ("a repeated point id", |value| {
            value["points"][1]["id"] = Value::from("P1");
        }),
    ];
    for (name, mutate) in mutations {
        let (mut value, schema) = triage();
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(
                domain(ArtefactKind::MergeTriage, &value),
                Err(FrontmatterError::Data(_))
            ),
            "{name}"
        );
    }
}

/// An external triage sample that declines, with two points, and the kind's parsed schema.
fn external_triage() -> (Value, Value) {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::ExternalTriage)
        .expect("the external triage has a schema");
    let sample = minimal(ArtefactKind::ExternalTriage).replace(
        "verdict: clean\npoints: []\n",
        "verdict: decline\n\
         points:\n\
         \x20 - { id: P1, location: \".github/workflows/ci.yaml:12\", concern: A token leaves., \
         fix: Drop the step. }\n\
         \x20 - { id: P2, location: build.rs, concern: The build fetches a script., \
         fix: Vendor the script. }\n",
    );
    (yaml(&sample), schema)
}

#[test]
fn both_readers_accept_both_external_triage_verdicts() {
    let (value, schema) = external_triage();
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::ExternalTriage, &value).expect("the external triage reads");
    let data = read.external_triage().expect("external triage data");
    assert_eq!(
        data.verdict.map(|verdict| verdict.as_str()),
        Some("decline")
    );
    assert_eq!(data.points.as_deref().map(<[_]>::len), Some(2));
    let clean = yaml(&minimal(ArtefactKind::ExternalTriage));
    assert_eq!(problems(&clean, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::ExternalTriage, &clean).expect("the clean triage reads");
    let data = read.external_triage().expect("external triage data");
    assert_eq!(data.verdict.map(|verdict| verdict.as_str()), Some("clean"));
}

#[test]
fn both_readers_refuse_the_external_triage_mutations() {
    let mutations: [TriageMutation; 4] = [
        ("an unknown verdict", |value| {
            value["verdict"] = Value::from("maybe");
        }),
        ("a point without fix", |value| {
            value["points"][0]
                .as_object_mut()
                .expect("a point")
                .remove("fix");
        }),
        ("an unknown key in a point", |value| {
            value["points"][0]["extra"] = Value::Bool(true);
        }),
        ("a line break in a point", |value| {
            value["points"][0]["fix"] = Value::from("one\ntwo");
        }),
    ];
    for (name, mutate) in mutations {
        let (mut value, schema) = external_triage();
        mutate(&mut value);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        let error = domain(ArtefactKind::ExternalTriage, &value).expect_err(name);
        let expected = if name.contains("line break") {
            matches!(error, FrontmatterError::LineBreak { .. })
        } else {
            matches!(error, FrontmatterError::Data(_))
        };
        assert!(expected, "{name} gave {error:?}");
    }
}

/// The divergences of the external triage: the generated schema cannot require an `optional` or
/// a repeated field, tie the points to the verdict or keep ids unique, so the domain alone
/// refuses an absent `verdict` or `points` on a reply that is not failed, a `clean` verdict with
/// points, a `decline` verdict without one, and a blank or repeated point id.
#[test]
fn only_the_domain_refuses_the_external_triage_divergences() {
    let mutations: [TriageMutation; 7] = [
        ("a complete triage without a verdict", |value| {
            value.as_object_mut().expect("a mapping").remove("verdict");
        }),
        ("a needs_input triage with null points", |value| {
            value["status"] = Value::from("needs_input");
            value["points"] = Value::Null;
        }),
        ("a complete triage without points", |value| {
            value.as_object_mut().expect("a mapping").remove("points");
        }),
        ("a clean triage with points", |value| {
            value["verdict"] = Value::from("clean");
        }),
        ("a declining triage without a point", |value| {
            value["points"] = Value::Array(Vec::new());
        }),
        ("a blank point id", |value| {
            value["points"][0]["id"] = Value::from(" ");
        }),
        ("a repeated point id", |value| {
            value["points"][1]["id"] = Value::from("P1");
        }),
    ];
    for (name, mutate) in mutations {
        let (mut value, schema) = external_triage();
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(
                domain(ArtefactKind::ExternalTriage, &value),
                Err(FrontmatterError::Data(_))
            ),
            "{name}"
        );
    }
}

/// A memory assessment sample with its three lists, and the kind's parsed schema.
fn memory_assessment() -> (Value, Value) {
    let (_, schema) = kinds()
        .into_iter()
        .find(|(kind, _)| *kind == ArtefactKind::MemoryAssessment)
        .expect("the memory assessment has a schema");
    let sample = minimal(ArtefactKind::MemoryAssessment)
        + "hard_triggers: [secret]\n\
           supersedes: [stage/implement/gates.md]\n\
           conflicts_with: [\"tenet:small-prs\"]\n";
    (yaml(&sample), schema)
}

#[test]
fn both_readers_accept_a_memory_assessment() {
    let (value, schema) = memory_assessment();
    assert_eq!(problems(&value, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::MemoryAssessment, &value).expect("the assessment reads");
    let data = read.memory_assessment().expect("memory assessment data");
    assert_eq!(data.score, Some(80));
    assert_eq!(
        data.score_reason.as_deref(),
        Some("A lesson about the gates.")
    );
    assert_eq!(data.hard_triggers, ["secret"]);
    assert_eq!(data.supersedes, ["stage/implement/gates.md"]);
    assert_eq!(data.conflicts_with, ["tenet:small-prs"]);
    let minimal = yaml(&minimal(ArtefactKind::MemoryAssessment));
    assert_eq!(problems(&minimal, &schema), Vec::<String>::new());
    let read = domain(ArtefactKind::MemoryAssessment, &minimal).expect("the minimal one reads");
    assert!(
        read.memory_assessment()
            .is_some_and(|data| data.hard_triggers.is_empty())
    );
}

#[test]
fn both_readers_refuse_the_memory_assessment_mutations() {
    let mutations: [TriageMutation; 4] = [
        ("an unknown key", |value| {
            value["extra"] = Value::Bool(true);
        }),
        ("a line break in the score reason", |value| {
            value["score_reason"] = Value::from("one\ntwo");
        }),
        ("a score reason that is a number", |value| {
            value["score_reason"] = Value::from(3);
        }),
        ("a fractional score", |value| {
            value["score"] = Value::from(1.5);
        }),
    ];
    for (name, mutate) in mutations {
        let (mut value, schema) = memory_assessment();
        mutate(&mut value);
        assert!(
            !problems(&value, &schema).is_empty(),
            "the schema accepts {name}"
        );
        domain(ArtefactKind::MemoryAssessment, &value).expect_err(name);
    }
}

/// The divergences of the memory assessment: the generated schema cannot require an `optional`
/// field, bound an integer or refuse a blank string, so the domain alone refuses a complete reply
/// without a score or a score reason, a score outside -100 to 100 and a blank score reason.
#[test]
fn only_the_domain_refuses_the_memory_assessment_divergences() {
    let mutations: [TriageMutation; 5] = [
        ("a complete assessment without a score", |value| {
            value.as_object_mut().expect("a mapping").remove("score");
        }),
        ("a complete assessment without a score reason", |value| {
            value
                .as_object_mut()
                .expect("a mapping")
                .remove("score_reason");
        }),
        ("a score of 101", |value| {
            value["score"] = Value::from(101);
        }),
        ("a score of -101", |value| {
            value["score"] = Value::from(-101);
        }),
        ("a blank score reason", |value| {
            value["score_reason"] = Value::from(" ");
        }),
    ];
    for (name, mutate) in mutations {
        let (mut value, schema) = memory_assessment();
        mutate(&mut value);
        assert_eq!(problems(&value, &schema), Vec::<String>::new(), "{name}");
        assert!(
            matches!(
                domain(ArtefactKind::MemoryAssessment, &value),
                Err(FrontmatterError::Data(_))
            ),
            "{name}"
        );
    }
}

/// The data-only kinds of the prose kinds, each with the header kind whose data it is and the
/// data message both name.
const PROSE_DATA: [(ArtefactKind, ArtefactKind, &str); 4] = [
    (
        ArtefactKind::PlanData,
        ArtefactKind::Plan,
        "mintswarm.runner.v1.PlanData",
    ),
    (
        ArtefactKind::AnalysisData,
        ArtefactKind::Analysis,
        "mintswarm.runner.v1.AnalysisData",
    ),
    (
        ArtefactKind::DecompositionData,
        ArtefactKind::Decomposition,
        "mintswarm.runner.v1.DecompositionData",
    ),
    (
        ArtefactKind::DesignData,
        ArtefactKind::Design,
        "mintswarm.runner.v1.DesignData",
    ),
];

/// The generated schema of the data-only `kind`, checked to be its own file.
fn data_schema(kind: ArtefactKind) -> Value {
    let generated = schemas()
        .into_iter()
        .find(|generated| generated.kind == kind.as_str())
        .unwrap_or_else(|| panic!("{kind:?} has a frontmatter schema"));
    assert_eq!(
        generated.file_name,
        format!("{}.schema.json", kind.as_str())
    );
    serde_json::from_str(&generated.text).expect("the schema is JSON")
}

/// The generated schema of the header kind `kind`.
fn header_schema(kind: ArtefactKind) -> Value {
    kinds()
        .into_iter()
        .find(|(each, _)| *each == kind)
        .map(|(_, schema)| schema)
        .unwrap_or_else(|| panic!("{kind:?} has a schema"))
}

/// The field names of the proto message `name`.
fn message_fields(name: &str) -> BTreeSet<String> {
    pool()
        .get_message_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
}

/// `names` as a set.
fn name_set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

#[test]
fn the_prose_data_kinds_are_evidence_over_the_header_kinds_messages() {
    for (kind, header, message) in PROSE_DATA {
        assert!(kind.is_data_only(), "{kind:?}");
        assert!(kind.is_evidence(), "{kind:?}");
        assert!(!kind.is_approvable(), "{kind:?}");
        assert_eq!(kind.data_message(), Some(message), "{kind:?}");
        assert_eq!(header.data_message(), Some(message), "{header:?}");
        data_schema(kind);
    }
}

#[test]
fn each_prose_data_message_holds_the_fields_its_issue_names() {
    let expected: [(&str, &[&str]); 6] = [
        (
            "mintswarm.runner.v1.PlanData",
            &["related", "footprint", "size", "glossary"],
        ),
        (
            "mintswarm.runner.v1.PlanFootprint",
            &[
                "files",
                "new_files",
                "estimated_lines",
                "production_lines",
                "new_dependencies",
                "external_steps",
                "gate_changes",
                "overridden_assumptions",
            ],
        ),
        (
            "mintswarm.runner.v1.AnalysisData",
            &["related", "split", "size", "short_title", "glossary"],
        ),
        (
            "mintswarm.runner.v1.DecompositionData",
            &["children", "related"],
        ),
        (
            "mintswarm.runner.v1.DecompositionChild",
            &[
                "key",
                "kind",
                "title",
                "components",
                "depends_on",
                "external_waits",
                "existing",
            ],
        ),
        ("mintswarm.runner.v1.SizeJudgement", &["value", "reasons"]),
    ];
    for (message, fields) in expected {
        assert_eq!(message_fields(message), name_set(fields), "{message}");
    }
}

/// The messages of the three prose data shapes, their nested ones included; the related list and
/// the glossary changes are `DesignData`'s, embedded unchanged.
const PROSE_MESSAGES: [&str; 9] = [
    "mintswarm.runner.v1.PlanData",
    "mintswarm.runner.v1.PlanFootprint",
    "mintswarm.runner.v1.FootprintDependency",
    "mintswarm.runner.v1.FootprintAssumption",
    "mintswarm.runner.v1.SizeJudgement",
    "mintswarm.runner.v1.AnalysisData",
    "mintswarm.runner.v1.AnalysisSplit",
    "mintswarm.runner.v1.DecompositionData",
    "mintswarm.runner.v1.DecompositionChild",
];

#[test]
fn the_prose_data_messages_keep_the_default_rules_but_present_children() {
    for message in PROSE_MESSAGES {
        let rules = message_rules(message).unwrap_or_else(|| panic!("{message} has rules"));
        for field in rules.fields {
            if let Some(rule) = field.string {
                assert_eq!(rule, StringRule::SingleLine, "{message}.{}", field.name);
            }
            let expected =
                if message == "mintswarm.runner.v1.DecompositionData" && field.name == "children" {
                    NullRule::Present
                } else {
                    NullRule::Allowed
                };
            assert_eq!(field.null, expected, "{message}.{}", field.name);
        }
    }
}

#[test]
fn each_prose_data_schema_is_its_header_schema_without_the_header() {
    for (kind, header, _) in PROSE_DATA {
        let data = data_schema(kind);
        let mut properties = header_schema(header)["properties"]
            .as_object()
            .expect("properties")
            .clone();
        for key in HEADER {
            properties.remove(key);
        }
        assert_eq!(data["properties"], Value::Object(properties), "{kind:?}");
        let required: Vec<Value> = header_schema(header)["required"]
            .as_array()
            .expect("a required list")
            .iter()
            .filter(|key| !HEADER.iter().any(|header| *key == *header))
            .cloned()
            .collect();
        let data_required = data
            .get("required")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        assert_eq!(data_required, Value::Array(required), "{kind:?}");
        assert_eq!(data["additionalProperties"], false, "{kind:?}");
    }
}

/// The related list of the prose data samples.
const RELATED: &str = "related:\n\
    \x20 - { item: \"#12\", relation: overlaps, evidence: Part of it. }\n";

/// A valid sample of the data-only `kind`: its header kind's minimal data with a related list.
fn prose_data_sample(kind: ArtefactKind) -> Value {
    let data = match kind {
        ArtefactKind::PlanData => PLAN.to_owned(),
        ArtefactKind::AnalysisData => ANALYSIS.to_owned(),
        ArtefactKind::DesignData => DESIGN.to_owned(),
        ArtefactKind::DecompositionData => "children:\n\
               \x20 - { key: a, kind: implementation, title: \"A child\", components: [domain], \
               depends_on: [], external_waits: [859], existing: 7 }\n\
               \x20 - { key: b, kind: plan, title: \"B child\", depends_on: [a] }\n"
            .to_owned(),
        other => panic!("{other:?} is no prose data kind"),
    };
    yaml(&(data + RELATED))
}

#[test]
fn both_readers_accept_the_prose_data_samples() {
    for (kind, _, _) in PROSE_DATA {
        let mut empty = prose_data_sample(kind);
        empty["related"] = serde_json::json!([]);
        if kind == ArtefactKind::DecompositionData {
            empty["children"] = serde_json::json!([]);
        }
        for (name, sample) in [("full", prose_data_sample(kind)), ("empty lists", empty)] {
            assert_eq!(
                problems(&sample, &data_schema(kind)),
                Vec::<String>::new(),
                "{kind:?}: {name}"
            );
            let read =
                read_data(kind, sample).unwrap_or_else(|error| panic!("{kind:?}: {name}: {error}"));
            assert_eq!(read.kind(), kind);
        }
    }
}

/// A change to a prose data kind's sample.
type ProseMutation = (ArtefactKind, &'static str, fn(&mut Value));

/// The mutations both readers refuse.
const PROSE_MUTATIONS: [ProseMutation; 19] = [
    (ArtefactKind::PlanData, "an unknown key", |value| {
        value["status"] = Value::from("complete");
    }),
    (
        ArtefactKind::PlanData,
        "an unknown footprint key",
        |value| {
            value["footprint"]["extra"] = Value::Bool(true);
        },
    ),
    (ArtefactKind::PlanData, "a line break in a file", |value| {
        value["footprint"]["files"][1] = Value::from("crates/a\nb.rs");
    }),
    (ArtefactKind::PlanData, "an unknown relation", |value| {
        value["related"][0]["relation"] = Value::from("related");
    }),
    (ArtefactKind::PlanData, "a string line count", |value| {
        value["footprint"]["estimated_lines"] = Value::from("300");
    }),
    (ArtefactKind::PlanData, "a fractional line count", |value| {
        value["footprint"]["production_lines"] = Value::from(1.5);
    }),
    (ArtefactKind::AnalysisData, "an unknown key", |value| {
        value["artefact"] = Value::from("analysis");
    }),
    (
        ArtefactKind::AnalysisData,
        "an unknown split key",
        |value| {
            value["split"]["extra"] = Value::Bool(true);
        },
    ),
    (
        ArtefactKind::AnalysisData,
        "a line break in the finding",
        |value| {
            value["split"]["finding"] = Value::from("one\r\ntwo");
        },
    ),
    (
        ArtefactKind::AnalysisData,
        "an unknown split reason",
        |value| {
            value["split"]["reason"] = Value::from("size");
        },
    ),
    (
        ArtefactKind::AnalysisData,
        "a line break in the short title",
        |value| {
            value["short_title"] = Value::from("Command\nline");
        },
    ),
    (ArtefactKind::DecompositionData, "an unknown key", |value| {
        value["reason"] = Value::from("");
    }),
    (
        ArtefactKind::DecompositionData,
        "an unknown child key",
        |value| {
            value["children"][0]["problem"] = Value::from("A body");
        },
    ),
    (
        ArtefactKind::DecompositionData,
        "a line break in a title",
        |value| {
            value["children"][0]["title"] = Value::from("A\nchild");
        },
    ),
    (ArtefactKind::DecompositionData, "kind design", |value| {
        value["children"][0]["kind"] = Value::from("design");
    }),
    (ArtefactKind::DecompositionData, "a string wait", |value| {
        value["children"][0]["external_waits"] = serde_json::json!(["x"]);
    }),
    (ArtefactKind::DecompositionData, "existing 0", |value| {
        value["children"][0]["existing"] = Value::from(0);
    }),
    (
        ArtefactKind::DecompositionData,
        "missing children",
        |value| {
            value.as_object_mut().expect("a mapping").remove("children");
        },
    ),
    (ArtefactKind::DecompositionData, "null children", |value| {
        value["children"] = Value::Null;
    }),
];

#[test]
fn both_readers_refuse_the_prose_data_mutations() {
    for (kind, name, mutate) in PROSE_MUTATIONS {
        let mut value = prose_data_sample(kind);
        mutate(&mut value);
        assert!(
            !problems(&value, &data_schema(kind)).is_empty(),
            "{kind:?}: the schema accepts {name}"
        );
        assert!(
            read_data(kind, value).is_err(),
            "{kind:?}: the domain accepts {name}"
        );
    }
}

/// The divergences of the prose data kinds: the schema cannot require a singular message or a
/// proto3 `optional` field, reads the size value as a string, and cannot count the size reasons,
/// check a short title's words or check a path; `read_data` alone refuses each of these, with the
/// contract of a reply that is not failed.
const PROSE_DIVERGENCES: [ProseMutation; 15] = [
    (ArtefactKind::PlanData, "no footprint", |value| {
        value
            .as_object_mut()
            .expect("a mapping")
            .remove("footprint");
    }),
    (ArtefactKind::PlanData, "no size", |value| {
        value.as_object_mut().expect("a mapping").remove("size");
    }),
    (ArtefactKind::PlanData, "no glossary", |value| {
        value.as_object_mut().expect("a mapping").remove("glossary");
    }),
    (ArtefactKind::PlanData, "a lower-case size", |value| {
        value["size"]["value"] = Value::from("m");
    }),
    (ArtefactKind::PlanData, "four size reasons", |value| {
        value["size"]["reasons"] = serde_json::json!(["a", "b", "c", "d"]);
    }),
    (ArtefactKind::PlanData, "an absolute path", |value| {
        value["footprint"]["files"][1] = Value::from("/etc/passwd");
    }),
    (ArtefactKind::AnalysisData, "no split", |value| {
        value.as_object_mut().expect("a mapping").remove("split");
    }),
    (ArtefactKind::AnalysisData, "no size", |value| {
        value.as_object_mut().expect("a mapping").remove("size");
    }),
    (ArtefactKind::AnalysisData, "no short title", |value| {
        value
            .as_object_mut()
            .expect("a mapping")
            .remove("short_title");
    }),
    (ArtefactKind::AnalysisData, "no glossary", |value| {
        value.as_object_mut().expect("a mapping").remove("glossary");
    }),
    (ArtefactKind::AnalysisData, "an unknown size", |value| {
        value["size"]["value"] = Value::from("5XL");
    }),
    (ArtefactKind::AnalysisData, "no size reasons", |value| {
        value["size"]["reasons"] = serde_json::json!([]);
    }),
    (
        ArtefactKind::AnalysisData,
        "a one-word short title",
        |value| {
            value["short_title"] = Value::from("Command");
        },
    ),
    (ArtefactKind::AnalysisData, "a blank size reason", |value| {
        value["size"]["reasons"] = serde_json::json!(["a", " "]);
    }),
    (ArtefactKind::DesignData, "no glossary", |value| {
        value.as_object_mut().expect("a mapping").remove("glossary");
    }),
];

#[test]
fn only_read_data_refuses_the_prose_data_divergences() {
    for (kind, name, mutate) in PROSE_DIVERGENCES {
        let mut value = prose_data_sample(kind);
        mutate(&mut value);
        assert_eq!(
            problems(&value, &data_schema(kind)),
            Vec::<String>::new(),
            "{kind:?}: the schema refuses {name}"
        );
        assert!(
            matches!(read_data(kind, value), Err(FrontmatterError::Data(_))),
            "{kind:?}: the domain accepts {name}"
        );
    }
}

/// The `address_data` sample: an address round's responses, without the header.
fn address_data_sample() -> Value {
    yaml(RESPONSES)
}

#[test]
fn address_data_is_evidence_over_the_address_message() {
    let (kind, header) = (ArtefactKind::AddressData, ArtefactKind::Address);
    assert!(kind.is_data_only());
    assert!(kind.is_evidence());
    assert!(!kind.is_approvable());
    assert_eq!(kind.data_message(), Some("mintswarm.runner.v1.AddressData"));
    assert_eq!(header.data_message(), kind.data_message());
    let data = data_schema(kind);
    let mut properties = header_schema(header)["properties"]
        .as_object()
        .expect("properties")
        .clone();
    for key in HEADER {
        properties.remove(key);
    }
    assert_eq!(data["properties"], Value::Object(properties));
    assert_eq!(data["additionalProperties"], false);
}

#[test]
fn both_readers_accept_the_address_data_samples() {
    let kind = ArtefactKind::AddressData;
    for sample in [
        address_data_sample(),
        serde_json::json!({ "responses": [] }),
    ] {
        assert_eq!(
            problems(&sample, &data_schema(kind)),
            Vec::<String>::new(),
            "{sample}"
        );
        let read = read_data(kind, sample).expect("the address data reads");
        assert_eq!(read.kind(), kind);
    }
}

/// A change to the `address_data` sample, by what it does.
type AddressMutation = (&'static str, fn(&mut Value));

#[test]
fn both_readers_refuse_the_address_data_mutations() {
    let mutations: [AddressMutation; 6] = [
        ("a header key", |value| {
            value["status"] = Value::from("complete");
        }),
        ("an unknown response", |value| {
            value["responses"][0]["response"] = Value::from("ignored");
        }),
        ("an unknown key in a response", |value| {
            value["responses"][0]["extra"] = Value::Bool(true);
        }),
        ("a response without its finding", |value| {
            value["responses"][0]
                .as_object_mut()
                .expect("a response")
                .remove("finding");
        }),
        ("a line break in a detail", |value| {
            value["responses"][0]["detail"] = Value::from("one\ntwo");
        }),
        ("responses that are no list", |value| {
            value["responses"] = Value::from("F1");
        }),
    ];
    let kind = ArtefactKind::AddressData;
    for (name, mutate) in mutations {
        let mut value = address_data_sample();
        mutate(&mut value);
        assert!(
            !problems(&value, &data_schema(kind)).is_empty(),
            "the schema accepts {name}"
        );
        assert!(read_data(kind, value).is_err(), "the domain accepts {name}");
    }
}

#[test]
fn the_domain_alone_refuses_unusable_address_data() {
    let mutations: [AddressMutation; 5] = [
        ("no responses", |value| {
            value
                .as_object_mut()
                .expect("a mapping")
                .remove("responses");
        }),
        ("null responses", |value| {
            value["responses"] = Value::Null;
        }),
        ("a blank finding", |value| {
            value["responses"][0]["finding"] = Value::from(" ");
        }),
        ("a finding answered twice", |value| {
            value["responses"][1]["finding"] = Value::from("F1");
        }),
        ("a left response without a detail", |value| {
            value["responses"][3]["detail"] = Value::from("");
        }),
    ];
    let kind = ArtefactKind::AddressData;
    for (name, mutate) in mutations {
        let mut value = address_data_sample();
        mutate(&mut value);
        assert_eq!(
            problems(&value, &data_schema(kind)),
            Vec::<String>::new(),
            "the schema refuses {name}"
        );
        assert!(
            matches!(read_data(kind, value), Err(FrontmatterError::Data(_))),
            "the domain accepts {name}"
        );
    }
}
