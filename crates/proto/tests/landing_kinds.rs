//! The frontmatter schemas of the data-only `candidate`, `pr_ref` and `refusal` kinds and the
//! frontmatter reader's `read_data` agree. Each kind is evidence and data-only over its own message, and the
//! candidate's message holds exactly the six fields the issue lists. Both readers accept the same
//! samples, the candidate's with a multi-line diff, and refuse the same mutations, among them a
//! refusal kind of `unspecified` and of `opened`, a `pr` trigger's lifecycle event. The refusal
//! kinds are the proto enum's values, and each is also a refusal event of the `pr` trigger.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::pipeline::PrEvent;
use mintswarm_domain::{ArtefactKind, RefusalKind};
use mintswarm_proto::frontmatter::read_data;
use mintswarm_proto::schema;
use prost_reflect::MessageDescriptor;
use serde_json::{Value, json};
use subset::problems;

/// The three kinds, each with its data message and its schema file.
const KINDS: [(ArtefactKind, &str, &str); 3] = [
    (
        ArtefactKind::Candidate,
        "mintswarm.runner.v1.CandidateData",
        "candidate.schema.json",
    ),
    (
        ArtefactKind::PrRef,
        "mintswarm.runner.v1.PrRefData",
        "pr_ref.schema.json",
    ),
    (
        ArtefactKind::Refusal,
        "mintswarm.runner.v1.RefusalData",
        "refusal.schema.json",
    ),
];

/// The candidate's fields: the PR, its head and base, the diff and its digest, and the plan
/// revision.
const CANDIDATE_FIELDS: [&str; 6] = ["pr", "head", "base", "diff", "diff_sha256", "plan_sha256"];

/// The refusal kinds' serde names.
const REFUSAL_KINDS: [&str; 3] = ["checks_failed", "conflict", "changes_requested"];

fn message(name: &str) -> MessageDescriptor {
    mintswarm_proto::descriptor_pool()
        .expect("the embedded descriptor set decodes")
        .get_message_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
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

/// The schema of `kind`.
fn schema_of(kind: ArtefactKind) -> Value {
    let (_, _, file_name) = KINDS
        .into_iter()
        .find(|(k, _, _)| *k == kind)
        .expect("one of the three kinds");
    kind_schema(kind, file_name)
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
fn the_candidate_holds_exactly_the_six_fields() {
    let fields: BTreeSet<String> = message("mintswarm.runner.v1.CandidateData")
        .fields()
        .map(|field| field.name().to_owned())
        .collect();
    assert_eq!(
        fields,
        CANDIDATE_FIELDS
            .iter()
            .map(|field| (*field).to_owned())
            .collect()
    );
}

/// The serde name of `kind`, through an exhaustive match: a fourth variant does not compile here.
const fn refusal_name(kind: RefusalKind) -> &'static str {
    match kind {
        RefusalKind::ChecksFailed => "checks_failed",
        RefusalKind::Conflict => "conflict",
        RefusalKind::ChangesRequested => "changes_requested",
    }
}

#[test]
fn the_refusal_kinds_are_the_proto_values_and_pr_refusal_events() {
    let proto: Vec<String> = mintswarm_proto::descriptor_pool()
        .expect("the embedded descriptor set decodes")
        .get_enum_by_name("mintswarm.runner.v1.RefusalKind")
        .expect("RefusalKind is defined")
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| {
            value
                .name()
                .trim_start_matches("REFUSAL_KIND_")
                .to_lowercase()
        })
        .collect();
    assert_eq!(proto, REFUSAL_KINDS);
    for name in REFUSAL_KINDS {
        let kind: RefusalKind = serde_json::from_value(json!(name)).expect("a refusal kind");
        assert_eq!(refusal_name(kind), name);
        assert_eq!(serde_json::to_value(kind).expect("serialises"), json!(name));
        let _: PrEvent = serde_json::from_value(json!(name)).expect("a pr event");
    }
}

/// A candidate with a multi-line diff.
fn candidate_sample() -> Value {
    json!({
        "pr": 1548,
        "head": "3f1c9a0e",
        "base": "bb06fb09",
        "diff": "--- a/x.md\n+++ b/x.md\n@@ -1 +1 @@\n-old\n+new\n",
        "diff_sha256": "0a1b2c3d4e5f",
        "plan_sha256": "69604139b7b2",
    })
}

/// A pr_ref.
fn pr_ref_sample() -> Value {
    json!({
        "repository": "mintswarm/mintswarm",
        "number": 1548,
        "head": "mintswarm/1282-landing-kinds",
        "run": "run-42",
    })
}

/// A refusal of `kind`.
fn refusal_sample(kind: &str) -> Value {
    json!({ "kind": kind, "content": "rust-test failed\n\tassertion failed" })
}

/// The samples both readers accept, by kind; each kind's first is the one the mutations change.
fn accepted() -> Vec<(ArtefactKind, String, Value)> {
    let mut samples = vec![
        (
            ArtefactKind::Candidate,
            "a candidate with a multi-line diff".to_owned(),
            candidate_sample(),
        ),
        (ArtefactKind::PrRef, "a pr_ref".to_owned(), pr_ref_sample()),
    ];
    for kind in REFUSAL_KINDS {
        samples.push((
            ArtefactKind::Refusal,
            format!("a {kind} refusal"),
            refusal_sample(kind),
        ));
    }
    samples
}

/// A change to a kind's first accepted sample that both readers refuse.
type Mutation = (ArtefactKind, &'static str, fn(&mut Value));

/// The mutations both readers refuse.
const MUTATIONS: [Mutation; 17] = [
    (ArtefactKind::Candidate, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (ArtefactKind::Candidate, "a missing diff", |value| {
        value.as_object_mut().expect("a candidate").remove("diff");
    }),
    (ArtefactKind::Candidate, "an empty diff", |value| {
        value["diff"] = json!("");
    }),
    (ArtefactKind::Candidate, "a multi-line head", |value| {
        value["head"] = json!("3f1c\n9a0e");
    }),
    (
        ArtefactKind::Candidate,
        "a multi-line diff digest",
        |value| {
            value["diff_sha256"] = json!("0a1b\n2c3d");
        },
    ),
    (ArtefactKind::Candidate, "a zero pr", |value| {
        value["pr"] = json!(0);
    }),
    (ArtefactKind::Candidate, "a missing plan digest", |value| {
        value
            .as_object_mut()
            .expect("a candidate")
            .remove("plan_sha256");
    }),
    (ArtefactKind::PrRef, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (ArtefactKind::PrRef, "a missing run", |value| {
        value.as_object_mut().expect("a pr_ref").remove("run");
    }),
    (ArtefactKind::PrRef, "a zero number", |value| {
        value["number"] = json!(0);
    }),
    (ArtefactKind::PrRef, "a multi-line repository", |value| {
        value["repository"] = json!("mintswarm/\nmintswarm");
    }),
    (ArtefactKind::PrRef, "an empty head", |value| {
        value["head"] = json!("");
    }),
    (ArtefactKind::Refusal, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (ArtefactKind::Refusal, "a missing kind", |value| {
        value.as_object_mut().expect("a refusal").remove("kind");
    }),
    (ArtefactKind::Refusal, "an empty content", |value| {
        value["content"] = json!("");
    }),
    (ArtefactKind::Refusal, "an unspecified kind", |value| {
        value["kind"] = json!("unspecified");
    }),
    (ArtefactKind::Refusal, "a lifecycle event kind", |value| {
        value["kind"] = json!("opened");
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
