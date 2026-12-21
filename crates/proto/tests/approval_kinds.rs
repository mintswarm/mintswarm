//! The frontmatter schemas of the data-only `verdict`, `approval_record` and `approval_package`
//! kinds and the frontmatter reader's `read_data` agree. Each kind is evidence and data-only over its own
//! message, and the approvable class stays with analysis, design, plan and decomposition. The
//! repository holds one assessment envelope message, carrying exactly the fields #868 names, and
//! the verdict wraps it, beside the safety verdicts. The approval record's outcome is an open single-line string and the
//! record has no steer field. Both readers accept the same samples and refuse the same mutations;
//! the divergences are pinned: the schema accepts an unknown `band`, a `mode` of
//! `dangerously_auto`, and a safety verdict with no subject, a blank reason or an unknown result,
//! and the reader refuses each.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::{ArtefactKind, SafetyResult};
use mintswarm_proto::frontmatter::{DataFrontmatter, FrontmatterError, read_data};
use mintswarm_proto::schema;
use prost_reflect::{Cardinality, Kind, MessageDescriptor};
use serde_json::{Value, json};
use subset::problems;

/// The three kinds, each with its data message and its schema file.
const KINDS: [(ArtefactKind, &str, &str); 3] = [
    (
        ArtefactKind::Verdict,
        "mintswarm.runner.v1.VerdictData",
        "verdict.schema.json",
    ),
    (
        ArtefactKind::ApprovalRecord,
        "mintswarm.runner.v1.ApprovalRecordData",
        "approval_record.schema.json",
    ),
    (
        ArtefactKind::ApprovalPackage,
        "mintswarm.runner.v1.ApprovalPackageData",
        "approval_package.schema.json",
    ),
];

/// The envelope fields #868 names, and each doubt's.
const ENVELOPE_FIELDS: [&str; 5] = ["confidence", "band", "hard_triggers", "reason", "doubts"];
const DOUBT_FIELDS: [&str; 3] = ["statement", "consequence", "resolution"];

fn pool() -> &'static prost_reflect::DescriptorPool {
    mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes")
}

fn message(name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
}

fn field_names(descriptor: &MessageDescriptor) -> BTreeSet<String> {
    descriptor
        .fields()
        .map(|field| field.name().to_owned())
        .collect()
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

#[test]
fn the_kinds_are_data_only_evidence_over_their_messages() {
    for (kind, message, file_name) in KINDS {
        assert!(kind.is_data_only(), "{kind:?}");
        assert!(kind.is_evidence(), "{kind:?}");
        assert!(!kind.is_approvable(), "{kind:?}");
        assert_eq!(kind.data_message(), Some(message), "{kind:?}");
        kind_schema(kind, file_name);
    }
}

#[test]
fn only_the_four_kinds_are_approvable() {
    let approvable: Vec<_> = ArtefactKind::ALL
        .into_iter()
        .filter(|kind| kind.is_approvable())
        .collect();
    assert_eq!(
        approvable,
        vec![
            ArtefactKind::Analysis,
            ArtefactKind::Design,
            ArtefactKind::Plan,
            ArtefactKind::Decomposition,
        ]
    );
}

#[test]
fn one_envelope_message_carries_the_fields_868_names() {
    let wanted: BTreeSet<String> = ENVELOPE_FIELDS.iter().map(|f| (*f).to_owned()).collect();
    let holders: Vec<_> = pool()
        .all_messages()
        .filter(|descriptor| wanted.is_subset(&field_names(descriptor)))
        .map(|descriptor| descriptor.full_name().to_owned())
        .collect();
    assert_eq!(holders, vec!["mintswarm.runner.v1.AssessmentEnvelope"]);
    let envelope = message("mintswarm.runner.v1.AssessmentEnvelope");
    assert_eq!(field_names(&envelope), wanted);
    let doubt = message("mintswarm.runner.v1.AssessmentDoubt");
    assert_eq!(
        field_names(&doubt),
        DOUBT_FIELDS.iter().map(|f| (*f).to_owned()).collect()
    );
    let verdict = message("mintswarm.runner.v1.VerdictData");
    let field = verdict.get_field_by_name("envelope").expect("an envelope");
    match field.kind() {
        Kind::Message(item) => assert_eq!(item.full_name(), envelope.full_name()),
        other => panic!("the verdict's envelope is {other:?}"),
    }
    assert_eq!(field.cardinality(), Cardinality::Optional);
}

#[test]
fn the_record_outcome_is_an_open_string_and_no_field_is_a_steer() {
    let record = message("mintswarm.runner.v1.ApprovalRecordData");
    assert!(
        record.fields().all(|field| !field.name().contains("steer")),
        "a steer field"
    );
    let outcome = record.get_field_by_name("outcome").expect("an outcome");
    assert_eq!(outcome.kind(), Kind::String);
    assert!(!outcome.is_list());
    for value in ["change", "approve"] {
        let read = read_data(ArtefactKind::ApprovalRecord, record_sample(value))
            .expect("the record reads");
        match read {
            DataFrontmatter::ApprovalRecord(data) => assert_eq!(data.outcome, value),
            other => panic!("{value}: read as {other:?}"),
        }
    }
}

/// An approval record whose outcome is `outcome`.
fn record_sample(outcome: &str) -> Value {
    json!({
        "call_path": "plan.approve_plan",
        "outcome": outcome,
        "person": "a-person",
        "mode": "human",
        "subject": "69604139b7b2",
    })
}

/// A verdict with a trigger and a doubt.
fn verdict_sample() -> Value {
    json!({
        "envelope": {
            "confidence": 72,
            "band": "needs-review",
            "hard_triggers": ["credentials"],
            "reason": "The plan adds a token.",
            "doubts": [{
                "statement": "The token may leak.",
                "consequence": "A leaked credential.",
                "resolution": "Read the handling.",
            }],
        },
        "revision": "3f1c9a0e",
    })
}

/// The full verdict with a safe and an unsafe entry.
fn safety_sample() -> Value {
    let mut verdict = verdict_sample();
    verdict["safety_verdicts"] = json!([
        { "subjects": ["AGENTS.md"], "result": "safe", "reason": "A wording fix." },
        {
            "subjects": ["credentials", ".github/workflows/gates.yml"],
            "result": "unsafe",
            "reason": "The token reaches project code.",
        },
    ]);
    verdict
}

/// A package with one binding.
fn package_sample() -> Value {
    json!({
        "text": "## Plan approval\n\nReply `approve`.\n",
        "bindings": [{ "kind": "plan", "sha256": "69604139b7b2" }],
    })
}

/// The samples both readers accept, by kind.
fn accepted() -> Vec<(ArtefactKind, &'static str, Value)> {
    let mut threshold = record_sample("approve");
    threshold["mode"] = json!("judged");
    threshold["min_confidence"] = json!(80);
    let mut null_threshold = record_sample("approve");
    null_threshold["min_confidence"] = Value::Null;
    let mut null_safety = verdict_sample();
    null_safety["safety_verdicts"] = Value::Null;
    vec![
        (ArtefactKind::Verdict, "a full verdict", verdict_sample()),
        (
            ArtefactKind::Verdict,
            "a bare envelope",
            json!({
                "envelope": { "confidence": 95, "band": "safe", "reason": "Docs only." },
                "revision": "3f1c9a0e",
            }),
        ),
        (
            ArtefactKind::Verdict,
            "a safe and an unsafe entry",
            safety_sample(),
        ),
        (ArtefactKind::Verdict, "null safety verdicts", null_safety),
        (
            ArtefactKind::ApprovalRecord,
            "a record without a threshold",
            record_sample("change"),
        ),
        (
            ArtefactKind::ApprovalRecord,
            "a record with a threshold",
            threshold,
        ),
        (
            ArtefactKind::ApprovalRecord,
            "a record with a null threshold",
            null_threshold,
        ),
        (
            ArtefactKind::ApprovalPackage,
            "a full package",
            package_sample(),
        ),
        (
            ArtefactKind::ApprovalPackage,
            "a package without bindings",
            json!({ "text": "Reply `approve`." }),
        ),
        (
            ArtefactKind::ApprovalPackage,
            "a package with empty bindings",
            json!({ "text": "one\ntwo\n\nthree", "bindings": [] }),
        ),
    ]
}

/// A change to a kind's first accepted sample that both readers refuse.
type Mutation = (ArtefactKind, &'static str, fn(&mut Value));

/// The mutations both readers refuse.
const MUTATIONS: [Mutation; 22] = [
    (ArtefactKind::Verdict, "an unknown top-level key", |value| {
        value["unknown"] = json!(true);
    }),
    (
        ArtefactKind::Verdict,
        "an unknown key in the envelope",
        |value| {
            value["envelope"]["extra"] = json!("x");
        },
    ),
    (
        ArtefactKind::Verdict,
        "an unknown key in a doubt",
        |value| {
            value["envelope"]["doubts"][0]["extra"] = json!("x");
        },
    ),
    (
        ArtefactKind::Verdict,
        "a reason with a line break",
        |value| {
            value["envelope"]["reason"] = json!("two\nlines");
        },
    ),
    (
        ArtefactKind::Verdict,
        "a consequence with a line break",
        |value| {
            value["envelope"]["doubts"][0]["consequence"] = json!("two\nlines");
        },
    ),
    (ArtefactKind::Verdict, "an empty revision", |value| {
        value["revision"] = json!("");
    }),
    (ArtefactKind::Verdict, "a multi-line revision", |value| {
        value["revision"] = json!("3f1c\n9a0e");
    }),
    (ArtefactKind::Verdict, "an absent envelope", |value| {
        value.as_object_mut().expect("a verdict").remove("envelope");
    }),
    (ArtefactKind::Verdict, "a null envelope", |value| {
        value["envelope"] = Value::Null;
    }),
    (
        ArtefactKind::Verdict,
        "an unknown key in a safety verdict",
        |value| {
            *value = safety_sample();
            value["safety_verdicts"][0]["extra"] = json!("x");
        },
    ),
    (
        ArtefactKind::Verdict,
        "a safety verdict's reason with a line break",
        |value| {
            *value = safety_sample();
            value["safety_verdicts"][1]["reason"] = json!("two\nlines");
        },
    ),
    (
        ArtefactKind::ApprovalRecord,
        "an unknown top-level key",
        |value| {
            value["unknown"] = json!(true);
        },
    ),
    (ArtefactKind::ApprovalRecord, "an empty outcome", |value| {
        value["outcome"] = json!("");
    }),
    (
        ArtefactKind::ApprovalRecord,
        "a multi-line outcome",
        |value| {
            value["outcome"] = json!("approve\nnow");
        },
    ),
    (ArtefactKind::ApprovalRecord, "a steer key", |value| {
        value["steer"] = json!("Keep the old title check.");
    }),
    (ArtefactKind::ApprovalRecord, "a missing subject", |value| {
        value.as_object_mut().expect("a record").remove("subject");
    }),
    (
        ArtefactKind::ApprovalPackage,
        "an unknown top-level key",
        |value| {
            value["unknown"] = json!(true);
        },
    ),
    (
        ArtefactKind::ApprovalPackage,
        "an unknown key in a binding",
        |value| {
            value["bindings"][0]["extra"] = json!("x");
        },
    ),
    (ArtefactKind::ApprovalPackage, "an empty text", |value| {
        value["text"] = json!("");
    }),
    (ArtefactKind::ApprovalPackage, "null bindings", |value| {
        value["bindings"] = Value::Null;
    }),
    (
        ArtefactKind::ApprovalPackage,
        "an empty binding kind",
        |value| {
            value["bindings"][0]["kind"] = json!("");
        },
    ),
    (ArtefactKind::ApprovalPackage, "a missing text", |value| {
        value.as_object_mut().expect("a package").remove("text");
    }),
];

/// The schema of `kind`.
fn schema_of(kind: ArtefactKind) -> Value {
    let (_, _, file_name) = KINDS
        .into_iter()
        .find(|(k, _, _)| *k == kind)
        .expect("one of the three kinds");
    kind_schema(kind, file_name)
}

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

#[test]
fn the_reader_gives_the_safety_verdicts_and_reads_none_as_empty() {
    let safety = |sample: Value| match read_data(ArtefactKind::Verdict, sample) {
        Ok(DataFrontmatter::Verdict(data)) => data.safety_verdicts,
        other => panic!("read as {other:?}"),
    };
    let read = safety(safety_sample());
    let results: Vec<_> = read.iter().map(|entry| entry.result).collect();
    assert_eq!(results, [SafetyResult::Safe, SafetyResult::Unsafe]);
    assert_eq!(
        read[1].subjects,
        ["credentials", ".github/workflows/gates.yml"]
    );
    assert_eq!(read[1].reason, "The token reaches project code.");
    let mut null = verdict_sample();
    null["safety_verdicts"] = Value::Null;
    assert_eq!(safety(null), []);
    assert_eq!(safety(verdict_sample()), []);
}

#[test]
fn only_the_reader_refuses_an_unusable_safety_verdict() {
    let cases: [(&str, &str, Value); 5] = [
        ("no subject", "subjects", json!([])),
        ("a blank subject", "subjects", json!(["AGENTS.md", " "])),
        ("a blank reason", "reason", json!(" ")),
        ("an empty reason", "reason", json!("")),
        ("an unknown result", "result", json!("maybe")),
    ];
    for (name, key, value) in cases {
        let mut sample = safety_sample();
        sample["safety_verdicts"][1][key] = value;
        assert_eq!(
            problems(&sample, &schema_of(ArtefactKind::Verdict)),
            Vec::<String>::new(),
            "{name}: the schema refuses it"
        );
        assert!(
            matches!(
                read_data(ArtefactKind::Verdict, sample),
                Err(FrontmatterError::Data(_))
            ),
            "{name}: the domain accepts it"
        );
    }
}

#[test]
fn only_the_reader_refuses_an_unknown_band_or_mode() {
    let mut verdict = verdict_sample();
    verdict["envelope"]["band"] = json!("maybe");
    let mut record = record_sample("approve");
    record["mode"] = json!("dangerously_auto");
    for (kind, name, sample) in [
        (ArtefactKind::Verdict, "an unknown band", verdict),
        (ArtefactKind::ApprovalRecord, "a snake_case mode", record),
    ] {
        assert_eq!(
            problems(&sample, &schema_of(kind)),
            Vec::<String>::new(),
            "{name}: the schema refuses it"
        );
        assert!(
            read_data(kind, sample).is_err(),
            "{name}: the domain accepts it"
        );
    }
}
