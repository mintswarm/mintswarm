//! The opens of the job queue and of the watch log try again after a schema check or an epoch
//! read that got no answer, and the leader lock keeps trying past a server that does not answer,
//! closes each connection that got no answer, and keeps a lead whose check answers late but in
//! time.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use super::{Attempt, Leader, Readiness, try_lock, wait_for_schema, wait_for_watch_log};
use crate::migrations;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::watch::{PgWatchLog, PgWatchLogError, WatchLog};

/// What the startup message of every connection holds, which arms the relay at once.
const STARTUP: &str = "user";

/// What only the watch log's epoch read holds.
const EPOCH_READ: &str = "watch_log_meta";

/// What only the schema check holds.
const SCHEMA_CHECK: &str = "conname = 'jobs_scope'";

#[tokio::test]
async fn the_open_tries_again_after_an_unanswered_schema_check() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let relay = Relay::start(db.config(), STARTUP, SCHEMA_CHECK, Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let opened = bounded(wait_for_schema(
        queue,
        Duration::from_millis(50),
        move |error: &PgJobQueueError| {
            let unanswered = matches!(
                error,
                PgJobQueueError::Unanswered(missing) if !missing.may_have_committed()
            );
            sink.lock().expect("unpoisoned").push(unanswered);
        },
    ))
    .await;
    assert_eq!(*reports.lock().expect("unpoisoned"), vec![true]);
    bounded(opened.schema_ready())
        .await
        .expect("the queue answers");
    assert_eq!(opened.pool().status().size, 1);
}

#[tokio::test]
async fn the_watch_log_open_tries_again_after_an_unanswered_epoch_read() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let relay = Relay::start(db.config(), STARTUP, EPOCH_READ, Last::Passed).await;
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let opened = bounded(wait_for_watch_log(
        pool(relay.config()),
        PgWatchLog::default_bounds().with_silence(relay.silence()),
        Duration::from_millis(50),
        move |error: &PgWatchLogError| {
            let unanswered =
                matches!(error, PgWatchLogError::Unanswered(_)) && !error.may_have_committed();
            sink.lock().expect("unpoisoned").push(unanswered);
        },
    ))
    .await;
    assert_eq!(*reports.lock().expect("unpoisoned"), vec![true]);
    bounded(opened.head()).await.expect("the store answers");
}

/// What only the leader's read of its session's process id holds.
const PID_READ: &str = "pg_backend_pid";

/// What only the leader's session check holds.
const CHECK: &str = "SELECT 1";

/// Readiness that says the database answers, so a publish that it does not shows.
fn answering() -> (watch::Sender<Readiness>, watch::Receiver<Readiness>) {
    watch::channel(Readiness {
        database: true,
        ..Readiness::default()
    })
}

#[tokio::test]
async fn the_leader_lock_keeps_trying_past_a_server_that_never_greets() {
    let db = pg::database().await.expect("the test database is created");
    let relay = Relay::held(db.config()).await;
    let (readiness, mut seen) = answering();
    let interval = Duration::from_millis(100);
    let config = relay.config().clone();
    let acquiring = tokio::spawn({
        let readiness = readiness.clone();
        async move { Leader::acquire(&config, interval, &readiness).await }
    });
    let heard = bounded(relay.heard_closed(2)).await;
    assert!(heard.closed >= 2, "{heard:?}");
    bounded(seen.wait_for(|state| !state.database && !state.leader))
        .await
        .expect("the readiness sender is kept");
    relay.open();
    let leader = bounded(acquiring).await.expect("acquire returns");
    assert!(leader.backend_pid() > 0);
    let state = *readiness.borrow();
    assert!(state.leader && state.database, "{state:?}");
}

#[tokio::test]
async fn a_lock_try_that_gets_no_answer_closes_its_connection() {
    let server = silent_server(GREETING).await;
    bounded(async {
        let attempt = try_lock(server.config(), Duration::from_millis(100)).await;
        assert!(matches!(attempt, Attempt::Unreachable));
        let heard = server.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn a_session_check_with_no_answer_loses_the_lead_and_closes_the_connection() {
    let db = pg::database().await.expect("the test database is created");
    let relay = Relay::start(db.config(), PID_READ, CHECK, Last::Passed).await;
    let (readiness, _seen) = answering();
    let mut leader = bounded(Leader::acquire(
        relay.config(),
        Duration::from_millis(100),
        &readiness,
    ))
    .await;
    bounded(leader.lost()).await;
    assert!(!readiness.borrow().leader);
    let heard = bounded(relay.heard()).await;
    assert_eq!(heard.closed, 1, "{heard:?}");
}

#[tokio::test]
async fn a_session_check_that_answers_late_but_in_time_keeps_the_lead() {
    let db = pg::database().await.expect("the test database is created");
    let interval = Duration::from_millis(200);
    let relay = Relay::delaying(db.config(), PID_READ, CHECK, interval * 2).await;
    let (readiness, _seen) = answering();
    let mut leader = bounded(Leader::acquire(relay.config(), interval, &readiness)).await;
    let lost = tokio::time::timeout(interval * 5, leader.lost()).await;
    assert!(lost.is_err(), "the lead is kept");
    assert!(readiness.borrow().leader);
}
