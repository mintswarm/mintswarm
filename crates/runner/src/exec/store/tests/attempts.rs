//! Tests of the attempts: a row from its start through its group to its end, the outcome's
//! snake-case name, the input manifest, the usage rows and the unfinished attempts.

use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use super::super::{
    AttemptEnd, AttemptGroup, BlobId, Clock, InputRow, NewAttempt, OutboxMode, Store, StoreError,
    outcome_name,
};
use super::{ManualClock, fresh_runner_dir};

fn store() -> (tempfile::TempDir, std::sync::Arc<ManualClock>, Store) {
    let (tmp, runner_dir) = fresh_runner_dir();
    let clock = ManualClock::at(1_000);
    let store = Store::open(&runner_dir, clock.clone(), OutboxMode::Suppressed).unwrap();
    (tmp, clock, store)
}

fn new_attempt(id: &str) -> NewAttempt {
    NewAttempt {
        attempt_id: id.to_owned(),
        job_id: "job-1".to_owned(),
        step: "plan".to_owned(),
        n: 2,
        harness: "claude".to_owned(),
        model: Some("opus".to_owned()),
        effort: None,
        lease_epoch: 7,
    }
}

#[test]
fn outcome_names_are_snake_case() {
    assert_eq!(outcome_name(AttemptOutcomeKind::TimedOut), "timed_out");
    assert_eq!(
        outcome_name(AttemptOutcomeKind::InvalidOutput),
        "invalid_output"
    );
    assert_eq!(outcome_name(AttemptOutcomeKind::Lost), "lost");
}

#[test]
fn an_attempt_row_goes_from_its_start_through_its_group_to_its_end() {
    let (_tmp, clock, mut store) = store();
    store.start_attempt(&new_attempt("a-1")).unwrap();
    let row = store.attempt("a-1").unwrap().unwrap();
    assert_eq!(row.job_id.as_deref(), Some("job-1"));
    assert_eq!(row.step.as_deref(), Some("plan"));
    assert_eq!(row.n, Some(2));
    assert_eq!(row.harness.as_deref(), Some("claude"));
    assert_eq!(row.model.as_deref(), Some("opus"));
    assert_eq!(row.effort, None);
    assert_eq!(row.started_at, Some(1_000));
    assert_eq!(row.lease_epoch, Some(7));
    assert_eq!((row.pgid, row.ended_at, row.outcome), (None, None, None));

    let group = AttemptGroup {
        pgid: 4242,
        boot_id: Some("boot".to_owned()),
        leader_started: Some("12.5".to_owned()),
    };
    store.set_attempt_group("a-1", &group).unwrap();
    let row = store.attempt("a-1").unwrap().unwrap();
    assert_eq!(row.pgid, Some(4242));
    assert_eq!(row.boot_id.as_deref(), Some("boot"));
    assert_eq!(row.leader_started.as_deref(), Some("12.5"));

    clock.set(2_500);
    let blob = BlobId::of(b"transcript");
    store
        .end_attempt(
            "a-1",
            &AttemptEnd {
                outcome: AttemptOutcomeKind::Succeeded,
                session_id: Some("s-1".to_owned()),
                output_sha256: Some("ab".repeat(32)),
                transcript_blob: Some(blob.clone()),
            },
        )
        .unwrap();
    let row = store.attempt("a-1").unwrap().unwrap();
    assert_eq!(row.ended_at, Some(2_500));
    assert_eq!(row.outcome.as_deref(), Some("succeeded"));
    assert_eq!(row.session_id.as_deref(), Some("s-1"));
    assert_eq!(row.output_sha256, Some("ab".repeat(32)));
    assert_eq!(row.transcript_blob.as_deref(), Some(blob.as_str()));
    assert!(store.attempt("a-2").unwrap().is_none());
}

#[test]
fn the_input_manifest_and_usage_are_recorded() {
    let (_tmp, _clock, mut store) = store();
    let rows = [
        InputRow {
            path: "issue.md".to_owned(),
            sha256: "11".repeat(32),
            source: "tracker".to_owned(),
        },
        InputRow {
            path: "artefacts/plan.md".to_owned(),
            sha256: "22".repeat(32),
            source: "plane".to_owned(),
        },
    ];
    store.record_inputs("job-1", "a-1", &rows).unwrap();
    assert_eq!(
        store.inputs("job-1", "a-1").unwrap(),
        [rows[1].clone(), rows[0].clone()]
    );
    assert!(store.inputs("job-1", "a-2").unwrap().is_empty());

    let tokens = Tokens {
        input: 10,
        output: 20,
        cache_read: 3,
        cache_creation: 4,
    };
    store.record_usage("a-1", 1, &tokens, 0.25).unwrap();
    let (json, cost, observed): (String, f64, i64) = store
        .conn
        .query_row(
            "SELECT tokens, cost, observed_at FROM usage WHERE attempt_id = 'a-1' AND seq = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let json: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"input": 10, "output": 20, "cache_read": 3, "cache_creation": 4})
    );
    assert!((cost - 0.25).abs() < f64::EPSILON);
    assert_eq!(observed, 1_000);
}

#[test]
fn only_rows_without_an_end_are_unfinished() {
    let (_tmp, clock, mut store) = store();
    for id in ["a-1", "a-2", "a-3"] {
        clock.set(clock.now_ms() + 10);
        store.start_attempt(&new_attempt(id)).unwrap();
    }
    store
        .end_attempt(
            "a-2",
            &AttemptEnd {
                outcome: AttemptOutcomeKind::Failed,
                session_id: None,
                output_sha256: None,
                transcript_blob: None,
            },
        )
        .unwrap();
    let ids: Vec<String> = store
        .unfinished_attempts()
        .unwrap()
        .into_iter()
        .map(|row| row.attempt_id)
        .collect();
    assert_eq!(ids, ["a-1", "a-3"]);
}

#[test]
fn a_lease_epoch_beyond_sqlite_integers_is_refused() {
    let (_tmp, _clock, mut store) = store();
    let attempt = NewAttempt {
        lease_epoch: u64::MAX,
        ..new_attempt("a-1")
    };
    assert!(matches!(
        store.start_attempt(&attempt),
        Err(StoreError::Value {
            column: "attempts.lease_epoch",
            ..
        })
    ));
    assert!(store.attempt("a-1").unwrap().is_none());
}
