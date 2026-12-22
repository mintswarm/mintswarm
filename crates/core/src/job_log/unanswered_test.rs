//! The job log's calls under the answer limit: each ends with [`PgJobLogError::Unanswered`] at
//! its limit against a server that never answers, only the prune takes the longer limit, an
//! unanswered commit of an append may have happened, and an append dropped while it waits for
//! the head row closes its connection.
//!
//! Against the server that never answers, the log has a lock wait of 100 ms and a margin of
//! 200 ms, so a statement limit of 300 ms, and a longer limit of 1 s, on the real timer. Through
//! a relay the log has its default limits, and the relay's signal ends the one wait that can
//! have no answer.

use std::time::{Duration, Instant, SystemTime};

use tokio_postgres::{Client, NoTls};

use super::{LOCK_HEAD, NewEvent, PgJobLog, PgJobLogError, Source};
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds};
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};

/// The lock wait against the server that never answers.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// The statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// The longer limit, for the prune.
const LONG_LIMIT: Duration = Duration::from_secs(1);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// One call of the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Append,
    AckedSeq,
    Events,
    Prune,
}

impl Call {
    const ALL: [Self; 4] = [Self::Append, Self::AckedSeq, Self::Events, Self::Prune];

    /// Its limit against the server that never answers.
    fn limit(self) -> Duration {
        if self == Self::Prune {
            LONG_LIMIT
        } else {
            STATEMENT_LIMIT
        }
    }
}

/// A plane event of job 1.
fn event() -> NewEvent {
    NewEvent {
        job_id: Some(1),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: "k".into(),
        body: Vec::new(),
        runner_job: None,
    }
}

/// Makes `call` on `log`.
async fn call(log: &PgJobLog, call: Call) -> Result<(), PgJobLogError> {
    match call {
        Call::Append => log.append(event()).await.map(drop),
        Call::AckedSeq => log
            .acked_seq(&mintswarm_domain::ids::RunnerId("r".into()), "e")
            .await
            .map(drop),
        Call::Events => log.events(1, "k").await.map(drop),
        Call::Prune => log
            .prune(SystemTime::now(), Duration::from_secs(1))
            .await
            .map(drop),
    }
}

/// A log against `config` with the short limits.
fn short_log(config: &tokio_postgres::Config) -> PgJobLog {
    let bounds = LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT)
        .with_long_answer_limit(LONG_LIMIT);
    PgJobLog::new(pool(config)).with_bounds(bounds)
}

#[tokio::test]
async fn every_call_ends_unanswered_at_its_limit() {
    for which in Call::ALL {
        let server = silent_server(GREETING).await;
        let log = short_log(server.config());
        let sent = Instant::now();
        let ended = bounded(call(&log, which)).await;
        let took = sent.elapsed();
        let error = match ended {
            Err(error @ PgJobLogError::Unanswered(_)) => error,
            ended => panic!("{which:?}: {ended:?}"),
        };
        // Only the prune, a write outside a transaction, may have happened.
        assert_eq!(
            error.may_have_committed(),
            which == Call::Prune,
            "{which:?}"
        );
        assert!(took >= which.limit(), "{which:?}: {took:?}");
        assert!(took <= which.limit() + SLACK, "{which:?}: {took:?}");
        if which != Call::Prune {
            assert!(took < LONG_LIMIT, "{which:?}: {took:?}");
        }
        assert_eq!(log.pool.status().size, 0, "{which:?}");
    }
}

/// A migrated database and a connection to it that no relay stands before.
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
    (db, admin)
}

#[tokio::test]
async fn an_unanswered_commit_of_an_append_may_have_happened() {
    let (db, admin) = setup().await;
    let relay = Relay::start(db.config(), LOCK_HEAD, "COMMIT", Last::Passed).await;
    let log = PgJobLog::new(pool(relay.config())).with_bounds(
        LockBounds::new(super::DEFAULT_LOCK_WAIT, LOCK_IDLE_DEFAULT).with_silence(relay.silence()),
    );
    let ended = bounded(log.append(event())).await;
    let Err(error) = ended else {
        panic!("{ended:?}");
    };
    assert!(matches!(error, PgJobLogError::Unanswered(_)), "{error:?}");
    assert!(error.may_have_committed(), "{error:?}");
    assert_eq!(log.pool.status().size, 0);
    // The relay passed the commit on, so the event is stored.
    let stored: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.job_log", &[])
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(stored, 1);
}

#[tokio::test]
async fn an_append_dropped_while_it_waits_for_the_head_closes_its_connection() {
    let (db, mut admin) = setup().await;
    let log = PgJobLog::new(pool(db.config()));
    let held = admin.transaction().await.expect("a transaction begins");
    held.execute("SELECT 1 FROM mintswarm.job_log_head FOR UPDATE", &[])
        .await
        .expect("the head is locked");
    let dropped = tokio::time::timeout(Duration::from_millis(300), log.append(event())).await;
    assert!(dropped.is_err(), "the append waits on the head");
    assert_eq!(log.pool.status().size, 0);
    held.rollback().await.expect("the head is unlocked");
}
