//! The converters both ways: ids, a call job's payload, closing values, results' ends, the
//! cause in an escalation's subject and the run a `pin`'s payload names.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::engine::{Bound, Cause, Closing, ResultEnd, RunEnding, TimeoutClock};
use mintswarm_domain::ids::{FrameId, RevId, RunId};
use mintswarm_domain::pipeline::builtins::Executor;
use mintswarm_domain::pipeline::load::{CallPlace, Sha256};
use mintswarm_domain::pipeline::{Duration, Name, Outcome, StatusKey};
use serde_json::{Value, json};
use uuid::Uuid;

use super::convert::{
    CallPayload, PrepareFrom, closing_of, closing_value, end_columns, engine_cause,
    escalation_subject, pin_payload, prepare_payload, rematched_of, run_id, stored_run,
};

fn name(text: &str) -> Name {
    Name::parse(text).expect("a name")
}

/// A payload with every field set.
fn payload() -> CallPayload {
    CallPayload {
        run: RunId(Uuid::now_v7().hyphenated().to_string()),
        frame: FrameId(Uuid::now_v7().hyphenated().to_string()),
        place: CallPlace {
            pass: 2,
            site: name("review"),
            steps: Vec::new(),
        },
        bindings: Bound {
            inputs: BTreeMap::new(),
            required: BTreeSet::from([name("findings")]),
        },
        executor: Executor::Runner,
        worktree: true,
        assessment: false,
        timeouts: vec![TimeoutClock {
            after: serde_json::from_value::<Duration>(json!("1h")).expect("a duration"),
            fired: true,
        }],
        timeout: Some(serde_json::from_value(json!("30m")).expect("a duration")),
        late: true,
        timed_out: false,
        verdict: Some(Sha256("ab".repeat(32))),
        head: Some(RevId("c".repeat(40))),
    }
}

#[test]
fn a_call_payload_reads_back_as_written() {
    let payload = payload();
    let value = payload.to_value();
    assert_eq!(CallPayload::from_value(&value), Ok(payload));
}

#[test]
fn a_call_payload_with_an_unknown_or_a_missing_key_is_refused() {
    let value = payload().to_value();
    let mut unknown = value.clone();
    unknown["answer"] = json!("approve");
    assert!(
        CallPayload::from_value(&unknown).is_err(),
        "an answer is never in the payload"
    );
    let Value::Object(mut missing) = value else {
        panic!("a payload is a mapping");
    };
    missing.remove("head");
    assert!(CallPayload::from_value(&Value::Object(missing)).is_err());
}

#[test]
fn ids_are_hyphenated_uuids() {
    let id = Uuid::now_v7();
    assert_eq!(
        stored_run(&RunId(id.hyphenated().to_string())).map(|run| run.0),
        Ok(id)
    );
    assert!(stored_run(&RunId(id.simple().to_string())).is_err());
    assert!(stored_run(&RunId("run-1".to_owned())).is_err());
}

#[test]
fn a_closing_value_reads_back_and_defaults_to_a_kept_worktree() {
    let closing = Closing {
        ending: RunEnding::Exit(Outcome::parse("failed").expect("an outcome")),
        heir: None,
        worktree_lost: true,
    };
    assert_eq!(closing_of(&closing_value(&closing)), Ok(closing));
    let kept = closing_of(&json!({ "ending": "stopped", "heir": null })).expect("it reads");
    assert!(!kept.worktree_lost);
}

#[test]
fn every_result_end_has_its_status() {
    let failed = ResultEnd::Status {
        status: StatusKey::Failed,
        cause: Some(Cause::Uncaught {
            status: StatusKey::Failed,
        }),
    };
    let (status, outcome, cause) = end_columns(&failed);
    assert_eq!((status.as_str(), outcome), ("failed", None));
    assert!(cause.is_some());
    let done = ResultEnd::Outcome(Outcome::parse("done").expect("an outcome"));
    assert_eq!(end_columns(&done).0, "ok");
    assert_eq!(end_columns(&ResultEnd::LostAttempt).0, "lost_attempt");
    assert_eq!(end_columns(&ResultEnd::Suspended).0, "suspended");
}

#[test]
fn an_escalation_subject_holds_the_engines_cause_only() {
    let cause = Cause::HomeLost;
    assert_eq!(
        engine_cause(&escalation_subject(Some(&cause))),
        Ok(Some(cause))
    );
    assert_eq!(engine_cause(&escalation_subject(None)), Ok(None));
    assert_eq!(
        engine_cause(&json!({ "cause": "ESCALATION_CAUSE_LIMIT" })),
        Ok(None),
        "the table pipeline's subject has no engine cause"
    );
}

#[test]
fn a_prepare_payload_names_where_it_prepares_from() {
    let head = RevId("c".repeat(40));
    assert_eq!(
        prepare_payload(&PrepareFrom::Head(head.clone())),
        json!({ "from": { "head": head.0 } })
    );
    assert_eq!(prepare_payload(&PrepareFrom::Pins), json!({}));
}

#[test]
fn a_pins_payload_reads_back_the_run_it_names() {
    let run = crate::runs::RunId(Uuid::now_v7());
    let payload = pin_payload(Some(&run_id(run)));
    assert_eq!(
        rematched_of(&payload).expect("the payload reads"),
        Some(run)
    );
    assert_eq!(
        rematched_of(&pin_payload(None)).expect("the payload reads"),
        None
    );
    for malformed in [
        json!({ "rematched": "not-a-run" }),
        json!({ "rematched": run.0.simple().to_string() }),
        json!({ "rematched": 7 }),
    ] {
        assert!(rematched_of(&malformed).is_err(), "{malformed}");
    }
}
