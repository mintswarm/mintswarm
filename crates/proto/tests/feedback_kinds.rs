//! The frontmatter schemas of the data-only `steer` and `review_result` kinds and the domain
//! `read_data` agree. Each kind is evidence and data-only over its own message. The runner protocol
//! holds one findings message, `Finding`, carrying exactly the six fields #887 names and the
//! optional `route`, and both the `review` kind and the `review_result` kind hold it; the Control
//! API's `ReviewFinding` serves a stored finding back with its texts as untrusted text. The proto
//! `SteerSource`, `SteerVia`, `ReviewVerdict` and `FindingRoute` values are the domain's serde names. Both readers accept the same samples, a
//! steer's multi-line text among them, and refuse the same mutations, among them a line break in
//! each finding field; the one divergence is pinned: only the reader refuses a blank finding id
//! and one given twice. The `review` kind is untouched: a failed review with `null` findings still
//! reads, and its findings items are the review_result's.

#![cfg(test)]

mod subset;

use std::collections::BTreeSet;

use mintswarm_domain::records::{ReviewVerdict, SteerVia};
use mintswarm_domain::{ArtefactKind, FindingRoute, SteerSource};
use mintswarm_proto::frontmatter::{DataFrontmatter, read_data, read_kind};
use mintswarm_proto::schema;
use prost_reflect::{Cardinality, Kind, MessageDescriptor};
use serde_json::{Value, json};
use subset::problems;

/// The two kinds, each with its data message and its schema file.
const KINDS: [(ArtefactKind, &str, &str); 2] = [
    (
        ArtefactKind::Steer,
        "mintswarm.runner.v1.SteerData",
        "steer.schema.json",
    ),
    (
        ArtefactKind::ReviewResult,
        "mintswarm.runner.v1.ReviewResultData",
        "review_result.schema.json",
    ),
];

/// The finding fields #887 names.
const FINDING_FIELDS: [&str; 6] = [
    "id",
    "severity",
    "location",
    "claim",
    "evidence",
    "suggested_fix",
];

/// The finding fields that are strings, each held to one line.
const FINDING_STRINGS: [&str; 5] = ["id", "location", "claim", "evidence", "suggested_fix"];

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

/// The schema of `kind`.
fn schema_of(kind: ArtefactKind) -> Value {
    let (_, _, file_name) = KINDS
        .into_iter()
        .find(|(k, _, _)| *k == kind)
        .expect("one of the two kinds");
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
fn one_findings_message_carries_the_fields_887_names_and_the_route() {
    let mut wanted: BTreeSet<String> = FINDING_FIELDS.iter().map(|f| (*f).to_owned()).collect();
    // The Control API's `ReviewFinding` serves a stored finding back, its texts wrapped as
    // untrusted, and is not a second findings message.
    let holders: Vec<_> = pool()
        .all_messages()
        .filter(|descriptor| descriptor.full_name() != "mintswarm.control.v1.ReviewFinding")
        .filter(|descriptor| wanted.is_subset(&field_names(descriptor)))
        .map(|descriptor| descriptor.full_name().to_owned())
        .collect();
    assert_eq!(holders, vec!["mintswarm.runner.v1.Finding"]);
    wanted.insert("route".to_owned());
    assert_eq!(field_names(&message("mintswarm.runner.v1.Finding")), wanted);
    for holder in [
        "mintswarm.runner.v1.ReviewData",
        "mintswarm.runner.v1.ReviewResultData",
    ] {
        let field = message(holder)
            .get_field_by_name("findings")
            .unwrap_or_else(|| panic!("{holder} has findings"));
        assert_eq!(field.cardinality(), Cardinality::Repeated, "{holder}");
        match field.kind() {
            Kind::Message(item) => {
                assert_eq!(item.full_name(), "mintswarm.runner.v1.Finding", "{holder}");
            }
            other => panic!("{holder}'s findings are {other:?}"),
        }
    }
}

/// The non-zero values of the proto enum `name`, each without `prefix` and in lower case.
fn proto_names(name: &str, prefix: &str) -> Vec<String> {
    pool()
        .get_enum_by_name(name)
        .unwrap_or_else(|| panic!("{name} is defined"))
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| value.name().trim_start_matches(prefix).to_lowercase())
        .collect()
}

/// The serde name of `source`, through an exhaustive match: a sixth variant does not compile here.
const fn source_name(source: SteerSource) -> &'static str {
    match source {
        SteerSource::IssueComment => "issue_comment",
        SteerSource::PrComment => "pr_comment",
        SteerSource::Review => "review",
        SteerSource::ReviewComment => "review_comment",
        SteerSource::Answer => "answer",
    }
}

/// The serde name of `via`, through an exhaustive match.
const fn via_name(via: SteerVia) -> &'static str {
    match via {
        SteerVia::Account => "account",
        SteerVia::Marker => "marker",
    }
}

/// The serde name of `verdict`, through an exhaustive match.
const fn verdict_name(verdict: ReviewVerdict) -> &'static str {
    match verdict {
        ReviewVerdict::Pass => "pass",
        ReviewVerdict::ChangesRequired => "changes_required",
    }
}

/// Checks that every name of `proto` reads as `T` and serialises back to itself, and that `name`
/// gives it back.
fn agrees<T>(proto: &[String], name: fn(T) -> &'static str)
where
    T: serde::de::DeserializeOwned + serde::Serialize + Copy,
{
    for value in proto {
        let read: T = serde_json::from_value(json!(value)).expect("a domain value");
        assert_eq!(name(read), value);
        assert_eq!(
            serde_json::to_value(read).expect("serialises"),
            json!(value)
        );
    }
}

#[test]
fn the_proto_enums_are_the_domain_serde_names() {
    let sources = proto_names("mintswarm.runner.v1.SteerSource", "STEER_SOURCE_");
    assert_eq!(
        sources,
        [
            "issue_comment",
            "pr_comment",
            "review",
            "review_comment",
            "answer"
        ]
    );
    agrees(&sources, source_name);
    let vias = proto_names("mintswarm.runner.v1.SteerVia", "STEER_VIA_");
    assert_eq!(vias, ["account", "marker"]);
    agrees(&vias, via_name);
    let verdicts = proto_names("mintswarm.runner.v1.ReviewVerdict", "REVIEW_VERDICT_");
    assert_eq!(verdicts, ["pass", "changes_required"]);
    agrees(&verdicts, verdict_name);
    let routes = proto_names("mintswarm.runner.v1.FindingRoute", "FINDING_ROUTE_");
    assert_eq!(routes, FindingRoute::ALL.map(FindingRoute::as_str));
    agrees(&routes, FindingRoute::as_str);
}

/// A steer with multi-line text and an edit time.
fn steer_sample() -> Value {
    json!({
        "text": "Keep the reader.\n\n## Not a heading\n<!-- mintswarm: steer -->",
        "kind": "pr_comment",
        "author": "a-person",
        "time": "2026-12-05T07:55:41Z",
        "edited_at": "2026-12-05T08:01:02Z",
        "url": "https://github.com/mintswarm/mintswarm/pull/1553#issuecomment-1",
        "via": "marker",
    })
}

/// One finding with the id `id`.
fn finding(id: &str) -> Value {
    json!({
        "id": id,
        "severity": "major",
        "location": "crates/domain/src/review.rs:52",
        "claim": "The id check is copied.",
        "evidence": "Two loops hold it.",
        "suggested_fix": "Share one function.",
    })
}

/// A `changes_required` result with two findings.
fn review_result_sample() -> Value {
    json!({ "verdict": "changes_required", "findings": [finding("F1"), finding("F2")] })
}

/// The samples both readers accept, by kind; each kind's first is the one the mutations change.
fn accepted() -> Vec<(ArtefactKind, &'static str, Value)> {
    let mut unedited = steer_sample();
    unedited
        .as_object_mut()
        .expect("a steer")
        .remove("edited_at");
    unedited["kind"] = json!("issue_comment");
    unedited["via"] = json!("account");
    let mut answered = steer_sample();
    let fields = answered.as_object_mut().expect("a steer");
    fields.remove("edited_at");
    fields.remove("url");
    answered["kind"] = json!("answer");
    answered["via"] = json!("account");
    let mut routed = review_result_sample();
    routed["findings"][0]["route"] = json!("analysis");
    vec![
        (
            ArtefactKind::Steer,
            "a steer with multi-line text and an edit time",
            steer_sample(),
        ),
        (ArtefactKind::Steer, "a steer never edited", unedited),
        (
            ArtefactKind::Steer,
            "an answer given in mintswarm, without a url",
            answered,
        ),
        (
            ArtefactKind::ReviewResult,
            "a changes_required result with two findings",
            review_result_sample(),
        ),
        (
            ArtefactKind::ReviewResult,
            "a result whose finding has a route",
            routed,
        ),
        (
            ArtefactKind::ReviewResult,
            "a pass result with no findings",
            json!({ "verdict": "pass", "findings": [] }),
        ),
    ]
}

/// A change to a kind's first accepted sample that both readers refuse.
type Mutation = (ArtefactKind, &'static str, fn(&mut Value));

/// The mutations both readers refuse, beside a line break in each finding string.
const MUTATIONS: [Mutation; 17] = [
    (ArtefactKind::Steer, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (ArtefactKind::Steer, "an empty text", |value| {
        value["text"] = json!("");
    }),
    (ArtefactKind::Steer, "an unknown kind", |value| {
        value["kind"] = json!("discussion");
    }),
    (ArtefactKind::Steer, "a hyphenated kind", |value| {
        value["kind"] = json!("issue-comment");
    }),
    (ArtefactKind::Steer, "an unknown via", |value| {
        value["via"] = json!("trust");
    }),
    (ArtefactKind::Steer, "a multi-line author", |value| {
        value["author"] = json!("a-\nperson");
    }),
    (ArtefactKind::Steer, "a multi-line url", |value| {
        value["url"] = json!("https://github.com/\nmintswarm");
    }),
    (ArtefactKind::Steer, "a multi-line time", |value| {
        value["time"] = json!("2026-12-05\n07:55:41Z");
    }),
    (ArtefactKind::ReviewResult, "an unknown key", |value| {
        value["unknown"] = json!(true);
    }),
    (
        ArtefactKind::ReviewResult,
        "an unknown key in a finding",
        |value| {
            value["findings"][0]["unknown"] = json!(true);
        },
    ),
    (ArtefactKind::ReviewResult, "an unknown verdict", |value| {
        value["verdict"] = json!("clean");
    }),
    (
        ArtefactKind::ReviewResult,
        "an unspecified verdict",
        |value| {
            value["verdict"] = json!("unspecified");
        },
    ),
    (ArtefactKind::ReviewResult, "a missing verdict", |value| {
        value
            .as_object_mut()
            .expect("a review_result")
            .remove("verdict");
    }),
    (ArtefactKind::ReviewResult, "absent findings", |value| {
        value
            .as_object_mut()
            .expect("a review_result")
            .remove("findings");
    }),
    (ArtefactKind::ReviewResult, "null findings", |value| {
        value["findings"] = Value::Null;
    }),
    (ArtefactKind::ReviewResult, "an unknown severity", |value| {
        value["findings"][0]["severity"] = json!("critical");
    }),
    (ArtefactKind::ReviewResult, "an unknown route", |value| {
        value["findings"][0]["route"] = json!("implement");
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
fn the_steer_text_reads_across_lines() {
    match read_data(ArtefactKind::Steer, steer_sample()).expect("the steer reads") {
        DataFrontmatter::Steer(steer) => assert_eq!(steer.text.lines().count(), 4),
        other => panic!("read as {other:?}"),
    }
}

/// Checks that both readers refuse `mutated`, a `kind` sample changed as `name` says.
fn both_refuse(kind: ArtefactKind, name: &str, mutated: Value) {
    assert!(
        !problems(&mutated, &schema_of(kind)).is_empty(),
        "{kind:?}: {name}: the schema accepts it"
    );
    assert!(
        read_data(kind, mutated).is_err(),
        "{kind:?}: {name}: the domain accepts it"
    );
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
        both_refuse(kind, name, mutated);
    }
}

#[test]
fn both_readers_refuse_a_line_break_in_each_finding_string() {
    for field in FINDING_STRINGS {
        for line_break in ["\n", "\r"] {
            let mut mutated = review_result_sample();
            mutated["findings"][1][field] = json!(format!("one{line_break}two"));
            both_refuse(
                ArtefactKind::ReviewResult,
                &format!("{field} with {line_break:?}"),
                mutated,
            );
        }
    }
}

#[test]
fn only_the_reader_refuses_a_blank_or_repeated_finding_id() {
    for (name, findings) in [
        ("a blank id", json!([finding("F1"), finding(" ")])),
        ("an id given twice", json!([finding("F1"), finding("F1")])),
    ] {
        let sample = json!({ "verdict": "changes_required", "findings": findings });
        assert_eq!(
            problems(&sample, &schema_of(ArtefactKind::ReviewResult)),
            Vec::<String>::new(),
            "{name}: the schema refuses it"
        );
        assert!(
            read_data(ArtefactKind::ReviewResult, sample).is_err(),
            "{name}: the domain accepts it"
        );
    }
}

#[test]
fn the_review_kind_is_untouched() {
    let failed = json!({
        "status": "failed",
        "artefact": "review",
        "reason": "An input is missing.",
        "findings": null,
    });
    let review = kind_schema(ArtefactKind::Review, "review.schema.json");
    assert_eq!(problems(&failed, &review), Vec::<String>::new());
    let read = read_kind(ArtefactKind::Review, failed).expect("a failed review reads");
    assert_eq!(read.findings(), Some(&[][..]));
    assert!(
        !review["required"]
            .as_array()
            .expect("a required list")
            .contains(&json!("findings")),
        "the review requires findings"
    );
    assert_eq!(
        review["properties"]["findings"]["items"],
        schema_of(ArtefactKind::ReviewResult)["properties"]["findings"]["items"]
    );
}
