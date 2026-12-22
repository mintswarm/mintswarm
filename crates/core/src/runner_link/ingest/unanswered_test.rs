//! Ingest's transaction under the answer limit: it ends with a missing answer at its limit
//! against a server that never answers, an unanswered commit may have stored the event, which a
//! resend stores once and the watermark then counts, a long wait for the runner's row is the
//! server's lock error, and a revoked runner stores nothing and returns its connection.
//!
//! Against the server that never answers, the queue has a lock wait of 100 ms and a margin of
//! 200 ms, so a limit of 300 ms, on the real timer. Through a relay it has the default limits,
//! and the relay's signal ends the one wait that can have no answer.

use std::time::{Duration, Instant};

use mintswarm_domain::ids::{ProjectId, RunnerId};
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::runner::v1::{Hello, RunnerMode};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

use super::{EventError, ObservedEvent};
use crate::job_log::PgJobLogError;
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, PgJobQueue};
use crate::registry::RunnerRegistration;
use crate::runner_link::{HelloOutcome, LinkSettings, RunnerLink};
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};
use crate::testing::registry::register_runner;

/// The lock wait against the server that never answers, and of the held-row test.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// The limit: the lock wait and a margin of 200 ms.
const LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The project of the observer.
const PROJECT: &str = "p";

/// The observer.
const RUNNER: &str = "observer";

/// Its outbox epoch.
const EPOCH: &str = "epoch-1";

/// The head row's lock, which an append takes after the runner's row.
const LOCK_HEAD: &str = "job_log_head";

fn runner() -> RunnerId {
    RunnerId(RUNNER.into())
}

fn registration() -> RunnerRegistration {
    RunnerRegistration {
        project: ProjectId(PROJECT.into()),
        revoked: false,
    }
}

/// A runner-level event at seq 1.
fn event() -> ObservedEvent {
    ObservedEvent {
        seq: 1,
        at: None,
        job: None,
        attempt: None,
        lease_epoch: None,
        kind: "runner_state".into(),
        body: b"{}".to_vec(),
        blobs: Vec::new(),
        record: None,
    }
}

/// A link on `queue`, listening on the database of `listen`.
fn link(queue: PgJobQueue, listen: &tokio_postgres::Config) -> RunnerLink {
    RunnerLink::start(
        queue,
        listen.clone(),
        "instance",
        LinkSettings {
            lease: Duration::from_secs(60),
            claim_wait: Duration::from_secs(1),
            poll: Duration::from_millis(100),
        },
        RetrySettings::default(),
        |_| {},
    )
}

#[tokio::test]
async fn the_events_transaction_ends_unanswered_at_its_limit() {
    let server = silent_server(GREETING).await;
    let queue = PgJobQueue::new(pool(server.config()))
        .with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(LIMIT - LOCK_WAIT);
    let link = link(queue, server.config());
    let sent = Instant::now();
    let stored = bounded(link.store(&runner(), EPOCH, &registration(), event())).await;
    let took = sent.elapsed();
    assert!(
        matches!(stored, Err(EventError::Log(PgJobLogError::Unanswered(_)))),
        "{stored:?}"
    );
    assert!(took >= LIMIT, "{took:?}");
    assert!(took <= LIMIT + SLACK, "{took:?}");
    assert_eq!(link.queue.pool().status().size, 0);
}

/// A migrated database with project [`PROJECT`] and the observer registered, having said
/// hello in observe mode, and a connection to it that no relay stands before.
async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    let direct = pool(db.config());
    register_runner(&direct, &ProjectId(PROJECT.into()), &runner())
        .await
        .expect("the observer registers");
    let hello = Hello {
        mode: RunnerMode::Observer.into(),
        ..Hello::default()
    };
    let said = link(PgJobQueue::new(direct), db.config())
        .hello(&runner(), &hello, &[], EPOCH)
        .await
        .expect("the hello is answered");
    assert!(matches!(said, HelloOutcome::Accepted { .. }), "{said:?}");
    (db, admin)
}

/// The `job_log` rows at the observer's outbox position `seq`.
async fn rows_at(admin: &Client, seq: i64) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.job_log \
             WHERE runner_id = $1 AND outbox_epoch = $2 AND runner_seq = $3",
            &[&RUNNER, &EPOCH, &seq],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn an_event_whose_commit_got_no_answer_is_stored_once_when_resent() {
    let (db, admin) = setup().await;
    let relay = Relay::start(db.config(), LOCK_HEAD, "COMMIT", Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let relayed = link(queue, db.config());
    let ingested = bounded(relayed.ingest(&runner(), EPOCH, vec![event()]))
        .await
        .expect("the ingest is answered");
    let failed = ingested.failed.expect("the event is reported as failed");
    assert_eq!(failed.seq, 1);
    assert!(failed.error.may_have_committed(), "{:?}", failed.error);
    // The relay passed the commit on, so the event is stored.
    assert_eq!(rows_at(&admin, 1).await, 1);
    let direct = link(PgJobQueue::new(pool(db.config())), db.config());
    let resent = bounded(direct.ingest(&runner(), EPOCH, vec![event()]))
        .await
        .expect("the ingest is answered");
    assert!(resent.failed.is_none(), "{:?}", resent.failed);
    assert_eq!(resent.acked_seq, 1);
    assert_eq!(rows_at(&admin, 1).await, 1);
}

#[tokio::test]
async fn a_long_wait_for_the_runners_row_is_the_lock_error() {
    let (db, mut admin) = setup().await;
    let queue = PgJobQueue::new(pool(db.config())).with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT);
    let link = link(queue, db.config());
    let held = admin.transaction().await.expect("a transaction begins");
    held.execute(
        "SELECT 1 FROM mintswarm.runners WHERE runner_id = $1 FOR UPDATE",
        &[&RUNNER],
    )
    .await
    .expect("the row is locked");
    let sent = Instant::now();
    let ingested = bounded(link.ingest(&runner(), EPOCH, vec![event()]))
        .await
        .expect("the ingest is answered");
    assert!(sent.elapsed() < Duration::from_secs(5));
    let failed = ingested.failed.expect("the event is reported as failed");
    let EventError::Log(PgJobLogError::Query(error)) = &failed.error else {
        panic!("{:?}", failed.error);
    };
    assert_eq!(error.code(), Some(&SqlState::LOCK_NOT_AVAILABLE));
    held.rollback().await.expect("the row is unlocked");
    assert_eq!(rows_at(&admin, 1).await, 0);
}

#[tokio::test]
async fn a_runner_revoked_during_the_call_stores_nothing_and_returns_its_connection() {
    let (db, admin) = setup().await;
    let link = link(PgJobQueue::new(pool(db.config())), db.config());
    admin
        .execute(
            "UPDATE mintswarm.runners SET revoked_at = now() WHERE runner_id = $1",
            &[&RUNNER],
        )
        .await
        .expect("the runner is revoked");
    // Admitted before the revocation, as a call in flight was.
    let stored = bounded(link.store(&runner(), EPOCH, &registration(), event())).await;
    assert!(matches!(stored, Err(EventError::Revoked)), "{stored:?}");
    assert_eq!(rows_at(&admin, 1).await, 0);
    let status = link.queue.pool().status();
    assert_eq!(status.size, status.available, "{status:?}");
    assert!(status.size > 0, "{status:?}");
}
