//! `mintswarm_proto::serde_naming`: the write and read rules on generated messages, and four
//! stored forms pinned as literal JSON. Each sample reads into its generated message, every key
//! of the sample comes back with its value, and the full write-back is pinned, so each key the
//! proto adds is visible.

use std::str::FromStr as _;

use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{
    ArtefactKind, Assignment, GatesParameters, Harness, Hello, InputRef, ProbeResult,
    QuestionOption, QuestionRecommendation, StageJob, StageResult, StepJob, StepKind, VerdictData,
    assignment, probe_result, step_job, usage,
};
use mintswarm_proto::serde_naming::{
    Error, Read, enum_from_value, enum_to_value, from_value, to_text, to_value,
};
use serde_json::{Value, json};

const STEP_KIND: &str = "mintswarm.runner.v1.StepKind";

/// Asserts that every key of `sample`, at any depth, is in `written` with the same value; lists
/// are compared item by item.
fn assert_subset(sample: &Value, written: &Value, path: &str) {
    match (sample, written) {
        (Value::Object(sample), Value::Object(written)) => {
            for (key, value) in sample {
                let at = format!("{path}.{key}");
                let Some(back) = written.get(key) else {
                    panic!("{at} is not written back");
                };
                assert_subset(value, back, &at);
            }
        }
        (Value::Array(sample), Value::Array(written)) => {
            assert_eq!(sample.len(), written.len(), "{path} changes length");
            for (index, (value, back)) in sample.iter().zip(written).enumerate() {
                assert_subset(value, back, &format!("{path}[{index}]"));
            }
        }
        _ => assert_eq!(sample, written, "{path} changes"),
    }
}

/// Reads `sample` strictly as `M`, checks that its keys come back, and returns the write-back.
fn round_trip<M>(sample: &Value) -> Value
where
    M: prost::Message + prost::Name + Default,
{
    let message: M = from_value(sample, Read::Strict).expect("the sample reads");
    let written = to_value(&message).expect("the message writes");
    assert_subset(sample, &written, "");
    written
}

fn timestamp(text: &str) -> Timestamp {
    Timestamp::from_str(text).expect("a timestamp")
}

#[test]
fn writes_every_field_under_its_proto_name() {
    let stage = StageJob {
        job_id: "j-1".into(),
        attempt_id: "a-1".into(),
        issue: 12,
        components: vec!["api".into()],
        stage: "plan".into(),
        harness: "claude".into(),
        model: "opus".into(),
        effort: None,
        base: "b".into(),
        instructions: "i".into(),
        artefact: ArtefactKind::Plan as i32,
        round: 1,
        inputs: vec![InputRef {
            path: "issue.md".into(),
            sha256: "ab".into(),
            size: 3,
        }],
        policy_sha256: "cd".into(),
        item_rules: vec![],
        tracker: None,
        sources: None,
    };
    assert_eq!(
        to_value(&stage).expect("writes"),
        json!({
            "job_id": "j-1",
            "attempt_id": "a-1",
            "issue": 12,
            "components": ["api"],
            "stage": "plan",
            "harness": "claude",
            "model": "opus",
            "effort": null,
            "base": "b",
            "instructions": "i",
            "artefact": "plan",
            "round": 1,
            "inputs": [{"path": "issue.md", "sha256": "ab", "size": 3}],
            "policy_sha256": "cd",
            "item_rules": [],
            "tracker": null,
            "sources": null,
        })
    );

    let assignment = Assignment {
        work: Some(assignment::Work::Step(StepJob {
            step: StepKind::Gates as i32,
            parameters: Some(step_job::Parameters::Gates(GatesParameters {
                gates: vec![],
            })),
            ..StepJob::default()
        })),
        lease: None,
        checkpoint: None,
        attempt_number: 1,
        api_key: Some(Secret {
            value: "sk-live".into(),
        }),
    };
    assert_eq!(
        to_value(&assignment).expect("writes"),
        json!({
            "stage": null,
            "step": {
                "job_id": "",
                "attempt_id": "",
                "step": "gates",
                "base": "",
                "head": null,
                "inputs": [],
                "push": null,
                "gates": {"gates": []},
                "commit": null,
                "keep_round": null,
                "landing_facts": null,
                "permission_change": null,
                "tracker": null,
                "sources": null,
            },
            "lease": null,
            "checkpoint": null,
            "attempt_number": 1,
            "api_key": {"value": "<redacted>"},
        })
    );

    let limit = usage::Limit {
        name: "five_hour".into(),
        used_percent: 42.0,
        resets_at: Some(timestamp("2999-01-01T00:00:00Z")),
        observed_at: None,
    };
    assert_eq!(
        to_value(&limit).expect("writes"),
        json!({
            "name": "five_hour",
            "used_percent": 42.0,
            "resets_at": "2999-01-01T00:00:00Z",
            "observed_at": null,
        })
    );

    let probe = ProbeResult {
        id: "git.version".into(),
        source: "git --version".into(),
        observed_at: Some(timestamp("2026-12-21T10:00:00.5+01:00")),
        result: Some(probe_result::Result::Known(probe_result::Known {
            version: Some("2.47.0".into()),
            facts: [
                (
                    "logged_in".to_owned(),
                    probe_result::Fact {
                        value: Some(probe_result::fact::Value::Flag(true)),
                    },
                ),
                (
                    "count".to_owned(),
                    probe_result::Fact {
                        value: Some(probe_result::fact::Value::Integer(-3)),
                    },
                ),
            ]
            .into_iter()
            .collect(),
        })),
    };
    assert_eq!(
        to_value(&probe).expect("writes"),
        json!({
            "id": "git.version",
            "source": "git --version",
            "observed_at": "2026-12-21T09:00:00.500Z",
            "unknown": null,
            "known": {
                "version": "2.47.0",
                "facts": {
                    "logged_in": {"flag": true, "integer": null, "text": null},
                    "count": {"flag": null, "integer": -3, "text": null},
                },
            },
        })
    );
}

#[test]
fn reads_absent_and_null_as_default() {
    let absent: StepJob = from_value(&json!({}), Read::Strict).expect("reads");
    assert_eq!(absent, StepJob::default());
    let nulls: StepJob = from_value(
        &json!({
            "job_id": null, "attempt_id": null, "step": null, "base": null, "head": null,
            "inputs": null, "push": null, "gates": null, "commit": null, "keep_round": null,
            "landing_facts": null, "permission_change": null,
        }),
        Read::Strict,
    )
    .expect("reads");
    assert_eq!(nulls, StepJob::default());
    let limit: usage::Limit = from_value(
        &json!({"name": "five_hour", "used_percent": null, "resets_at": null}),
        Read::Strict,
    )
    .expect("reads");
    assert_eq!(
        limit,
        usage::Limit {
            name: "five_hour".into(),
            ..usage::Limit::default()
        }
    );
}

#[test]
fn refuses_unspecified_and_unknown_enum_names() {
    assert!(matches!(
        from_value::<StepJob>(&json!({"step": "unspecified"}), Read::Strict),
        Err(Error::Unspecified { path }) if path == "step"
    ));
    assert!(matches!(
        from_value::<StepJob>(&json!({"step": "dance"}), Read::Lenient),
        Err(Error::Enum { path, .. }) if path == "step"
    ));
    assert!(matches!(
        from_value::<StepJob>(&json!({"step": "STEP_KIND_GATES"}), Read::Strict),
        Err(Error::Enum { .. })
    ));
    assert!(matches!(
        enum_from_value(STEP_KIND, &json!("unspecified")),
        Err(Error::Unspecified { .. })
    ));
    assert!(matches!(
        enum_from_value(STEP_KIND, &json!("dance")),
        Err(Error::Enum { .. })
    ));
    assert!(matches!(
        enum_to_value(STEP_KIND, 0),
        Err(Error::Unspecified { .. })
    ));
    assert!(matches!(
        enum_to_value(STEP_KIND, 999),
        Err(Error::EnumNumber { number: 999, .. })
    ));
}

#[test]
fn strict_refuses_an_unknown_key_and_lenient_ignores_it() {
    let top = json!({"step": "gates", "extra": 1});
    assert!(matches!(
        from_value::<StepJob>(&top, Read::Strict),
        Err(Error::UnknownKey { path }) if path == "extra"
    ));
    let lenient: StepJob = from_value(&top, Read::Lenient).expect("reads");
    assert_eq!(
        lenient,
        StepJob {
            step: StepKind::Gates as i32,
            ..StepJob::default()
        }
    );

    let nested = json!({"inputs": [{"path": "a", "sha256": "b", "extra": true}]});
    assert!(matches!(
        from_value::<StepJob>(&nested, Read::Strict),
        Err(Error::UnknownKey { path }) if path == "inputs[0].extra"
    ));
    let lenient: StepJob = from_value(&nested, Read::Lenient).expect("reads");
    assert_eq!(
        lenient.inputs,
        [InputRef {
            path: "a".into(),
            sha256: "b".into(),
            size: 0,
        }]
    );
}

#[test]
fn refuses_two_oneof_members() {
    assert!(matches!(
        from_value::<StepJob>(
            &json!({"gates": {"gates": []}, "commit": {"message": "m"}}),
            Read::Strict
        ),
        Err(Error::Oneof { oneof, .. }) if oneof == "parameters"
    ));
    let one: StepJob = from_value(
        &json!({"gates": null, "commit": {"message": "m"}}),
        Read::Strict,
    )
    .expect("one member reads");
    assert!(matches!(
        one.parameters,
        Some(step_job::Parameters::Commit(_))
    ));
}

#[test]
fn refuses_a_secret() {
    assert!(matches!(
        from_value::<Assignment>(&json!({"api_key": {"value": "sk-live"}}), Read::Strict),
        Err(Error::Secret { .. })
    ));
    let without: Assignment =
        from_value(&json!({"api_key": null, "attempt_number": 2}), Read::Strict).expect("reads");
    assert_eq!(without.api_key, None);
}

#[test]
fn refuses_an_unreadable_timestamp() {
    assert!(matches!(
        from_value::<usage::Limit>(&json!({"resets_at": "tomorrow"}), Read::Lenient),
        Err(Error::Timestamp { path }) if path == "resets_at"
    ));
    assert!(matches!(
        from_value::<usage::Limit>(&json!({"resets_at": 5}), Read::Strict),
        Err(Error::Type { .. })
    ));
}

#[test]
fn refuses_a_wrong_type_and_an_out_of_range_integer() {
    assert!(matches!(
        from_value::<StageJob>(&json!({"issue": "12"}), Read::Strict),
        Err(Error::Type { path, .. }) if path == "issue"
    ));
    assert!(matches!(
        from_value::<StageJob>(&json!({"round": 4_294_967_296_u64}), Read::Strict),
        Err(Error::Range { path }) if path == "round"
    ));
    assert!(matches!(
        from_value::<StageJob>(&json!({"issue": -1}), Read::Strict),
        Err(Error::Range { .. })
    ));
}

/// A rating or a confidence of -1 is out of range and one of 2.5 has the wrong type.
#[test]
fn refuses_a_negative_or_fractional_rating() {
    let option =
        |value: Value| json!({"id": "a", "label": "A", "consequence": "c", "recommended": value});
    assert!(matches!(
        from_value::<QuestionOption>(&option(json!(-1)), Read::Strict),
        Err(Error::Range { path }) if path == "recommended"
    ));
    assert!(matches!(
        from_value::<QuestionOption>(&option(json!(2.5)), Read::Strict),
        Err(Error::Type { path, .. }) if path == "recommended"
    ));
    let recommendation = |value: Value| json!({"reason": "r", "confidence": value});
    assert!(matches!(
        from_value::<QuestionRecommendation>(&recommendation(json!(-1)), Read::Strict),
        Err(Error::Range { path }) if path == "confidence"
    ));
    assert!(matches!(
        from_value::<QuestionRecommendation>(&recommendation(json!(2.5)), Read::Strict),
        Err(Error::Type { path, .. }) if path == "confidence"
    ));
}

/// An absent or null `selected` reads as not selected, and an unselected option writes
/// `"selected": null`.
#[test]
fn an_unselected_option_reads_and_writes_selected_as_null() {
    let option = json!({"id": "a", "label": "A", "consequence": "c"});
    let read: QuestionOption = from_value(&option, Read::Strict).expect("reads");
    assert_eq!(read.selected, None);
    let mut with_null = option.clone();
    with_null["selected"] = Value::Null;
    let read: QuestionOption = from_value(&with_null, Read::Strict).expect("reads");
    assert_eq!(read.selected, None);
    assert_eq!(
        to_value(&read).expect("writes"),
        json!({"id": "a", "label": "A", "consequence": "c", "trade_off": null, "recommended": null, "selected": null})
    );
    let mut selected = option;
    selected["selected"] = json!(true);
    let read: QuestionOption = from_value(&selected, Read::Strict).expect("reads");
    assert_eq!(read.selected, Some(true));
}

#[test]
fn writes_nan_as_null() {
    let limit = usage::Limit {
        name: "five_hour".into(),
        used_percent: f64::NAN,
        ..usage::Limit::default()
    };
    let written = to_value(&limit).expect("writes");
    assert_eq!(written["used_percent"], Value::Null);
    let back: usage::Limit = from_value(&written, Read::Strict).expect("reads");
    assert!(back.used_percent.abs() < f64::EPSILON);
}

#[test]
fn writes_a_singular_unspecified_enum_as_null() {
    let written = to_value(&StepJob::default()).expect("writes");
    assert_eq!(written["step"], Value::Null);
    let back: StepJob = from_value(&written, Read::Strict).expect("reads");
    assert_eq!(back, StepJob::default());
}

#[test]
fn writes_an_unset_present_message_as_null() {
    assert_eq!(
        to_value(&VerdictData::default()).expect("writes"),
        json!({"envelope": null, "revision": "", "safety_verdicts": []})
    );
}

#[test]
fn refuses_unspecified_in_a_list() {
    let hello = Hello {
        step_kinds: vec![StepKind::Gates as i32, StepKind::Unspecified as i32],
        ..Hello::default()
    };
    assert!(matches!(
        to_value(&hello),
        Err(Error::Unspecified { path }) if path == "step_kinds[1]"
    ));
}

/// A `.result.json` as the base saver writes it, with one question that has an option, a
/// recommendation and a reference.
#[test]
fn a_result_record_round_trips() {
    let sample = json!({
        "status": "needs_input",
        "artefact": "review",
        "round": 2,
        "outputs": [{
            "kind": "review",
            "path": "out/review.md",
            "sha256": "0f3c6a7d5e1b2a4c8d9e0f1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e",
        }],
        "questions": [{
            "id": "q1",
            "kind": "must_decide",
            "question": "Which reader?",
            "why": "It decides the layout.",
            "shape": "one",
            "options": [
                {
                    "id": "a",
                    "label": "Domain",
                    "consequence": "One place.",
                    "trade_off": null,
                    "recommended": 80,
                    "selected": true,
                },
                {
                    "id": "b",
                    "label": "Proto",
                    "consequence": "Generated.",
                    "trade_off": "More code.",
                    "recommended": 20,
                    "selected": null,
                },
            ],
            "recommendation": {
                "answer": null,
                "reason": "Fewest sources.",
                "confidence": null,
            },
            "references": [{"kind": "file", "target": "crates/proto/src/lib.rs", "lines": "40-72"}],
        }],
        "reason": "",
        "commit": null,
        "pr_title": null,
    });
    let written = round_trip::<StageResult>(&sample);
    assert_eq!(written, sample);
}

/// `to_text` writes `to_value`'s value with every object's keys in the declaration order of its
/// message's fields, at every depth.
#[test]
fn to_text_keeps_the_declaration_order() {
    let sample = json!({
        "status": "needs_input",
        "artefact": "review",
        "outputs": [{"kind": "review", "path": "out/review.md", "sha256": "ab".repeat(32)}],
        "questions": [{
            "id": "q1",
            "kind": "must_decide",
            "question": "Which reader?",
            "why": "It decides the layout.",
            "shape": "one",
            "options": [{
                "id": "a",
                "label": "Domain",
                "consequence": "One place.",
                "trade_off": "Más.",
                "recommended": 80,
                "selected": true,
            }],
            "recommendation": {
                "answer": null,
                "reason": "Fewest sources.",
                "confidence": null,
            },
            "references": [{"kind": "file", "target": "crates/proto/src/lib.rs", "lines": null}],
        }],
        "reason": "",
        "commit": "feat: x",
        "pr_title": null,
        "round": 2,
    });
    let message: StageResult = from_value(&sample, Read::Strict).expect("the sample reads");
    let text = to_text(&message).expect("the result writes");
    let parsed: Value = serde_json::from_str(&text).expect("the text is JSON");
    assert_eq!(parsed, to_value(&message).expect("the result writes"));
    let sha = "ab".repeat(32);
    let expected = format!(
        "{{\"status\":\"needs_input\",\"artefact\":\"review\",\"outputs\":[{{\"kind\":\"review\",\
         \"path\":\"out/review.md\",\"sha256\":\"{sha}\"}}],\"questions\":[{{\"id\":\"q1\",\
         \"kind\":\"must_decide\",\"question\":\"Which reader?\",\"why\":\"It decides the layout.\",\
         \"shape\":\"one\",\"options\":[{{\"id\":\"a\",\"label\":\"Domain\",\"consequence\":\
         \"One place.\",\"trade_off\":\"Más.\",\"recommended\":80,\"selected\":true}}],\
         \"recommendation\":{{\"answer\":null,\"reason\":\"Fewest sources.\",\"confidence\":null}},\
         \"references\":[{{\"kind\":\"file\",\
         \"target\":\"crates/proto/src/lib.rs\",\"lines\":null}}]}}],\"reason\":\"\",\"commit\":\
         \"feat: x\",\"pr_title\":null,\"round\":2}}"
    );
    assert_eq!(text, expected);
}

/// The `work.job` of a stored step job payload, as `crates/core/tests/assignment_pg.rs` writes
/// it; the job id and attempt are filled in at the claim, never stored.
#[test]
fn a_stored_step_job_round_trips() {
    let sample = json!({"step": "gates", "base": "a".repeat(40), "head": null, "inputs": []});
    let written = round_trip::<StepJob>(&sample);
    assert_eq!(
        written,
        json!({
            "job_id": "",
            "attempt_id": "",
            "step": "gates",
            "base": "a".repeat(40),
            "head": null,
            "inputs": [],
            "push": null,
            "gates": null,
            "commit": null,
            "keep_round": null,
            "landing_facts": null,
            "permission_change": null,
            "tracker": null,
            "sources": null,
        })
    );
}

/// The `work.job` of a stored stage job payload, as the domain `StageJob` writes it without the
/// job id and attempt, which are filled in at the claim.
#[test]
fn a_stored_stage_job_round_trips() {
    let sample = json!({
        "issue": 2146,
        "components": ["api", "docs"],
        "stage": "implement",
        "harness": "claude",
        "model": "opus",
        "effort": "high",
        "base": "b".repeat(40),
        "instructions": "c".repeat(40),
        "artefact": "handoff",
        "round": 1,
        "inputs": [{"path": "issue.md", "sha256": "d".repeat(64)}],
    });
    let written = round_trip::<StageJob>(&sample);
    assert_eq!(
        written,
        json!({
            "job_id": "",
            "attempt_id": "",
            "issue": 2146,
            "components": ["api", "docs"],
            "stage": "implement",
            "harness": "claude",
            "model": "opus",
            "effort": "high",
            "base": "b".repeat(40),
            "instructions": "c".repeat(40),
            "artefact": "handoff",
            "round": 1,
            "inputs": [{"path": "issue.md", "sha256": "d".repeat(64), "size": 0}],
            "policy_sha256": "",
            "item_rules": [],
            "tracker": null,
            "sources": null,
        })
    );
}

/// A stored tracker binding, as the plane writes it, with `size` in field mode and `priority`
/// in labels mode.
fn stored_tracker_binding() -> Value {
    json!({
        "tracker_key": "mintswarm",
        "mapping_name": "default",
        "fields": {
            "priority": {"field": null, "labels": {}},
            "size": {"field": {"id": "IFSS_kwDO1"}, "labels": null},
        },
    })
}

/// A stage job and a step job, each with a tracker binding holding one field-mode and one
/// labels-mode entry, read, write back in full and pass the JSON round trip unchanged.
#[test]
fn stage_and_step_jobs_with_a_tracker_binding_round_trip_in_serde_naming() {
    let stage_sample = json!({
        "job_id": "j-1",
        "attempt_id": "a-1",
        "issue": 1179,
        "components": ["api"],
        "stage": "implement",
        "harness": "claude",
        "model": "opus",
        "effort": null,
        "base": "b".repeat(40),
        "instructions": "c".repeat(40),
        "artefact": "handoff",
        "round": 1,
        "inputs": [],
        "policy_sha256": "",
        "item_rules": [],
        "tracker": stored_tracker_binding(),
        "sources": null,
    });
    let written = round_trip::<StageJob>(&stage_sample);
    assert_eq!(written, stage_sample);
    let stage: StageJob = from_value(&stage_sample, Read::Strict).expect("the sample reads");
    let again: StageJob = from_value(&to_value(&stage).expect("the job writes"), Read::Strict)
        .expect("the write-back reads");
    assert_eq!(again, stage);

    let step_sample = json!({
        "job_id": "j-2",
        "attempt_id": "a-2",
        "step": "gates",
        "base": "a".repeat(40),
        "head": null,
        "inputs": [],
        "push": null,
        "gates": null,
        "commit": null,
        "keep_round": null,
        "landing_facts": null,
        "permission_change": null,
        "tracker": stored_tracker_binding(),
        "sources": null,
    });
    let written = round_trip::<StepJob>(&step_sample);
    assert_eq!(written, step_sample);
    let step: StepJob = from_value(&step_sample, Read::Strict).expect("the sample reads");
    let again: StepJob = from_value(&to_value(&step).expect("the job writes"), Read::Strict)
        .expect("the write-back reads");
    assert_eq!(again, step);
}

/// A stage job and a step job, each with stored source references, read, write back in full
/// and pass the JSON round trip unchanged; a job without the `sources` key reads it as `None`.
#[test]
fn stage_and_step_jobs_with_source_refs_round_trip_in_serde_naming() {
    let stored_sources = json!({
        "sources": [{"locator": "upstream/repo", "forks": ["mintswarm/repo"]}],
    });
    let stage_sample = json!({
        "job_id": "j-1",
        "attempt_id": "a-1",
        "issue": 1194,
        "components": ["api"],
        "stage": "implement",
        "harness": "claude",
        "model": "opus",
        "effort": null,
        "base": "b".repeat(40),
        "instructions": "c".repeat(40),
        "artefact": "handoff",
        "round": 1,
        "inputs": [],
        "policy_sha256": "",
        "item_rules": [],
        "tracker": null,
        "sources": stored_sources,
    });
    let written = round_trip::<StageJob>(&stage_sample);
    assert_eq!(written, stage_sample);

    let step_sample = json!({
        "job_id": "j-2",
        "attempt_id": "a-2",
        "step": "gates",
        "base": "a".repeat(40),
        "head": null,
        "inputs": [],
        "push": null,
        "gates": null,
        "commit": null,
        "keep_round": null,
        "landing_facts": null,
        "permission_change": null,
        "tracker": null,
        "sources": stored_sources,
    });
    let written = round_trip::<StepJob>(&step_sample);
    assert_eq!(written, step_sample);

    let stage: StageJob =
        from_value(&json!({"issue": 1194}), Read::Strict).expect("a job without sources reads");
    assert_eq!(stage.sources, None);
    let step: StepJob =
        from_value(&json!({"step": "gates"}), Read::Strict).expect("a job without sources reads");
    assert_eq!(step.sources, None);
}

/// A stored heartbeat budget: a list of limits with Z-form timestamps, as the runner writes
/// them, each read as `Usage.Limit`.
#[test]
fn a_stored_budget_round_trips() {
    let sample = json!([
        {
            "name": "five_hour",
            "used_percent": 41.5,
            "resets_at": "2999-01-01T00:00:00Z",
            "observed_at": "2026-12-21T09:30:00Z",
        },
        {"name": "seven_day", "used_percent": 100.0, "resets_at": null, "observed_at": null},
    ]);
    let written: Vec<Value> = sample
        .as_array()
        .expect("a list")
        .iter()
        .map(round_trip::<usage::Limit>)
        .collect();
    assert_eq!(Value::Array(written), sample);
}

/// A stored presence capabilities value, as `rows::capabilities_json` in `crates/core` writes
/// it. Its `harnesses` read as `Harness` and its `step_kinds` as `StepKind`.
///
/// `probes` is left out: no generated message holds the stored `{id, passed}` summary, which
/// `job::assignment::ProbeSummary` reads and writes with serde.
#[test]
fn a_stored_capabilities_value_round_trips() {
    let sample = json!({
        "harnesses": [{"id": "claude", "version": "2.1.0", "models": ["opus", "sonnet"]}],
        "probes": [{"id": "git", "passed": true}],
        "step_kinds": ["prepare", "gates", "keep_round", "file_children"],
    });
    let harnesses: Vec<Value> = sample["harnesses"]
        .as_array()
        .expect("a list")
        .iter()
        .map(round_trip::<Harness>)
        .collect();
    assert_eq!(
        harnesses,
        [json!({
            "id": "claude",
            "version": "2.1.0",
            "logged_in": false,
            "credential_mode": "",
            "models": ["opus", "sonnet"],
        })]
    );
    let step_kinds: Vec<Value> = sample["step_kinds"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|name| {
            let number = enum_from_value(STEP_KIND, name).expect("a step kind");
            enum_to_value(STEP_KIND, number).expect("writes")
        })
        .collect();
    assert_eq!(Value::Array(step_kinds), sample["step_kinds"]);
    assert_eq!(
        enum_from_value(STEP_KIND, &json!("keep_round")),
        Ok(StepKind::KeepRound as i32)
    );
}
