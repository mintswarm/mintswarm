//! Tests of the link outbox: the outbox epoch kept across reopening, the runner-wide seq, the
//! stored payload, cumulative acknowledgement and the purge after the retention window.

use std::path::Path;
use std::time::Duration;

use mintswarm_domain::ids::JobId;
use mintswarm_proto::runner::v1::{RunnerEvent, Warning, runner_event};
use prost::Message;
use rusqlite::Connection;
use uuid::Uuid;

use super::super::schema::MIGRATIONS;
use super::super::{LINK_EVENT_RETENTION, OutboxMode, Store, StoreError};
use super::{ManualClock, fresh_runner_dir, open};

/// A warning event of `job_id`, empty for a runner-level one.
fn warning(job_id: &str, message: &str) -> RunnerEvent {
    RunnerEvent {
        job_id: job_id.to_owned(),
        body: Some(runner_event::Body::Warning(Warning {
            message: message.to_owned(),
        })),
        ..RunnerEvent::default()
    }
}

/// The seqs of the unacknowledged events of `store` from `from_seq`, at most `limit`.
fn unacked_seqs(store: &Store, from_seq: u64, limit: u32) -> Vec<u64> {
    store
        .unacked_link_events(from_seq, limit)
        .unwrap()
        .into_iter()
        .map(|event| event.seq)
        .collect()
}

/// The outbox epoch of the store at `runner_dir`, opened and closed again.
fn epoch_of(runner_dir: &Path) -> String {
    open(runner_dir, OutboxMode::Live)
        .unwrap()
        .link_position()
        .unwrap()
        .outbox_epoch
}

#[test]
fn a_new_store_keeps_its_outbox_epoch_across_reopening() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let first = epoch_of(&runner_dir);
    let parsed = Uuid::parse_str(&first).unwrap();
    assert_eq!(parsed.get_version_num(), 7);
    assert_eq!(parsed.hyphenated().to_string(), first);
    assert_eq!(epoch_of(&runner_dir), first);
}

#[test]
fn a_store_at_version_3_gains_an_epoch_on_open() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    drop(open(&runner_dir, OutboxMode::Live).unwrap());
    let database = runner_dir.join("runner.sqlite");
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", database.display()));
    }
    let conn = Connection::open(&database).unwrap();
    for script in &MIGRATIONS[..3] {
        conn.execute_batch(script).unwrap();
    }
    conn.pragma_update(None, "user_version", 3).unwrap();
    drop(conn);

    let store = open(&runner_dir, OutboxMode::Live).unwrap();
    let position = store.link_position().unwrap();
    assert_eq!(
        Uuid::parse_str(&position.outbox_epoch)
            .unwrap()
            .get_version_num(),
        7
    );
    assert_eq!(position.first_unacked_seq, 1);
    assert_eq!(position.last_seq, 0);
    drop(store);
    assert_eq!(epoch_of(&runner_dir), position.outbox_epoch);
}

#[test]
fn link_events_are_numbered_from_one_without_gaps_across_reopening() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let clock = ManualClock::at(1_000);
    let mut store = Store::open(&runner_dir, clock.clone(), OutboxMode::Live).unwrap();
    for expected in 1..=3 {
        let seq = store.append_link_event(&warning("j1", "w")).unwrap();
        assert_eq!(seq, expected);
    }
    drop(store);

    let mut store = Store::open(&runner_dir, clock.clone(), OutboxMode::Live).unwrap();
    assert_eq!(store.append_link_event(&warning("j1", "w")).unwrap(), 4);
    assert_eq!(unacked_seqs(&store, 1, u32::MAX), [1, 2, 3, 4]);

    // Emptying the table must not let a seq repeat.
    store.ack_link_events(4).unwrap();
    clock.set(1_000 + i64::try_from(LINK_EVENT_RETENTION.as_millis()).unwrap());
    assert_eq!(store.purge_link_events(LINK_EVENT_RETENTION).unwrap(), 4);
    drop(store);

    let mut store = Store::open(&runner_dir, clock, OutboxMode::Live).unwrap();
    assert_eq!(store.append_link_event(&warning("j1", "w")).unwrap(), 5);
    let position = store.link_position().unwrap();
    assert_eq!(position.first_unacked_seq, 5);
    assert_eq!(position.last_seq, 5);
}

#[test]
fn a_runner_level_event_with_no_job_id_is_appended() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let mut store = open(&runner_dir, OutboxMode::Live).unwrap();
    store.append_link_event(&warning("", "runner")).unwrap();
    store.append_link_event(&warning("j1", "job")).unwrap();
    let events = store.unacked_link_events(1, u32::MAX).unwrap();
    let job_ids: Vec<_> = events.into_iter().map(|event| event.job_id).collect();
    assert_eq!(job_ids, [None, Some(JobId("j1".to_owned()))]);
}

#[test]
fn the_payload_is_the_event_encoded_without_its_seq() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let mut store = Store::open(&runner_dir, ManualClock::at(7_000), OutboxMode::Live).unwrap();
    let event = RunnerEvent {
        seq: 42,
        ..warning("j1", "disk nearly full")
    };
    let seq = store.append_link_event(&event).unwrap();
    assert_eq!(seq, 1);

    let unset = RunnerEvent { seq: 0, ..event };
    let stored = store.unacked_link_events(1, 1).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].seq, 1);
    assert_eq!(stored[0].appended_at, 7_000);
    assert_eq!(stored[0].payload, unset.encode_to_vec());
    assert_eq!(
        RunnerEvent::decode(stored[0].payload.as_slice()).unwrap(),
        unset
    );
}

#[test]
fn acknowledging_n_reports_n_plus_one_and_lists_only_later_rows() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let mut store = open(&runner_dir, OutboxMode::Live).unwrap();
    let position = store.link_position().unwrap();
    assert_eq!(position.first_unacked_seq, 1);
    assert_eq!(position.last_seq, 0);

    for _ in 0..4 {
        store.append_link_event(&warning("j1", "w")).unwrap();
    }
    store.ack_link_events(2).unwrap();
    let position = store.link_position().unwrap();
    assert_eq!(position.first_unacked_seq, 3);
    assert_eq!(position.last_seq, 4);
    assert_eq!(unacked_seqs(&store, 1, u32::MAX), [3, 4]);
    assert_eq!(unacked_seqs(&store, 4, u32::MAX), [4]);
    assert_eq!(unacked_seqs(&store, 1, 1), [3]);

    store.ack_link_events(1).unwrap();
    assert_eq!(store.link_position().unwrap().first_unacked_seq, 3);
    assert_eq!(unacked_seqs(&store, 1, u32::MAX), [3, 4]);

    let err = store.ack_link_events(5).unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::LinkAckBeyondLast {
                seq: 5,
                last_seq: 4
            }
        ),
        "{err:?}"
    );
    assert_eq!(store.link_position().unwrap().first_unacked_seq, 3);

    store.ack_link_events(4).unwrap();
    let position = store.link_position().unwrap();
    assert_eq!(position.first_unacked_seq, 5);
    assert_eq!(position.last_seq, 4);
    assert!(unacked_seqs(&store, 1, u32::MAX).is_empty());
}

#[test]
fn an_acknowledged_row_is_purged_only_after_the_retention_window() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let acked_at = 1_000_000;
    let clock = ManualClock::at(acked_at);
    let mut store = Store::open(&runner_dir, clock.clone(), OutboxMode::Live).unwrap();
    store.append_link_event(&warning("j1", "acked")).unwrap();
    store.append_link_event(&warning("j1", "unacked")).unwrap();
    store.ack_link_events(1).unwrap();

    let window = i64::try_from(LINK_EVENT_RETENTION.as_millis()).unwrap();
    assert_eq!(window, 7 * 24 * 60 * 60 * 1_000);
    clock.set(acked_at + window - 1);
    assert_eq!(store.purge_link_events(LINK_EVENT_RETENTION).unwrap(), 0);
    let count = |store: &Store| -> i64 {
        store
            .conn
            .query_row("SELECT COUNT(*) FROM link_outbox", [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(count(&store), 2);

    clock.set(acked_at + window);
    assert_eq!(store.purge_link_events(LINK_EVENT_RETENTION).unwrap(), 1);
    assert_eq!(count(&store), 1);

    clock.set(acked_at + 10 * window);
    assert_eq!(
        store.purge_link_events(Duration::from_millis(1)).unwrap(),
        0
    );
    assert_eq!(unacked_seqs(&store, 1, u32::MAX), [2]);
}

#[test]
fn link_events_ignore_the_outbox_mode() {
    let (_tmp, runner_dir) = fresh_runner_dir();
    let mut store = open(&runner_dir, OutboxMode::Suppressed).unwrap();
    assert_eq!(store.append_link_event(&warning("j1", "w")).unwrap(), 1);
    assert_eq!(unacked_seqs(&store, 1, u32::MAX), [1]);
}
