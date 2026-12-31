//! [`PgGithubStatus`] when Postgres stops answering: each call ends with
//! [`PgGithubStatusError::Unanswered`] at the statement limit and closes its connection, a
//! `record` dropped while it waits closes its connection too, a commit with no answer may have
//! recorded the reading and recording it again leaves one open outage, and a long wait for
//! another poll's rows is the lock error, after which the connection goes back to the pool.
//!
//! Against the server that never answers, the store has a lock wait of 100 ms and a margin of
//! 200 ms, so a statement limit of 300 ms, on the real timer. Through the relay it has the
//! default limits, and the relay's signal ends the one wait that can have no answer.

use std::time::{Duration, Instant};

use mintswarm_github::status_page::{ComponentReading, WatchedComponent};
use tokio_postgres::NoTls;
use tokio_postgres::error::SqlState;

use super::{PgGithubStatus, PgGithubStatusError};
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds};
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};

/// The store's lock wait against the server that never answers, and against a held row.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// One of the store's calls.
#[derive(Clone, Copy, Debug)]
enum Call {
    Record,
    MarkUnreachable,
    Components,
    Outages,
}

/// A good reading with Actions in a major outage.
fn readings() -> Vec<ComponentReading> {
    WatchedComponent::ALL
        .iter()
        .map(|&component| ComponentReading {
            component,
            status: Some(
                if component == WatchedComponent::Actions {
                    "major_outage"
                } else {
                    "operational"
                }
                .to_owned(),
            ),
        })
        .collect()
}

/// Makes `call` on `store`.
async fn call(store: &PgGithubStatus, call: Call) -> Result<(), PgGithubStatusError> {
    match call {
        Call::Record => store.record(&readings()).await.map(drop),
        Call::MarkUnreachable => store.mark_unreachable().await,
        Call::Components => store.components().await.map(drop),
        Call::Outages => store.outages().await.map(drop),
    }
}

/// A store against a server that never answers, with the short limits.
fn short_store(config: &tokio_postgres::Config) -> PgGithubStatus {
    PgGithubStatus::new(pool(config)).with_bounds(
        LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT)
            .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT),
    )
}

#[tokio::test]
async fn every_call_ends_unanswered_at_the_limit() {
    for which in [
        Call::Record,
        Call::MarkUnreachable,
        Call::Components,
        Call::Outages,
    ] {
        let server = silent_server(GREETING).await;
        let store = short_store(server.config());
        let sent = Instant::now();
        let ended = bounded(call(&store, which)).await;
        let took = sent.elapsed();
        let Err(PgGithubStatusError::Unanswered(_)) = ended else {
            panic!("{which:?}: {ended:?}");
        };
        assert!(took >= STATEMENT_LIMIT, "{which:?}: {took:?}");
        assert!(took <= STATEMENT_LIMIT + SLACK, "{which:?}: {took:?}");
        assert_eq!(store.pool.status().size, 0, "{which:?}");
    }
}

#[tokio::test]
async fn a_record_dropped_while_it_waits_closes_its_connection() {
    let server = silent_server(GREETING).await;
    let store = short_store(server.config());
    let dropped = tokio::time::timeout(Duration::from_millis(50), store.record(&readings())).await;
    assert!(dropped.is_err(), "{dropped:?}");
    assert_eq!(store.pool.status().size, 0);
}

/// A migrated database and a connection to it that no relay stands before.
async fn setup() -> (pg::TestDatabase, tokio_postgres::Client) {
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

/// How many outages of Actions there are, and how many of them are open.
async fn actions_outages(admin: &tokio_postgres::Client) -> (i64, i64) {
    let row = admin
        .query_one(
            "SELECT count(*), count(*) FILTER (WHERE ended_at IS NULL) \
             FROM mintswarm.github_outages WHERE component = 'Actions'",
            &[],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn a_reading_recorded_again_after_an_unanswered_commit_leaves_one_open_outage() {
    let (db, admin) = setup().await;
    let relay = Relay::start(
        db.config(),
        "github_status_components",
        "COMMIT",
        Last::Passed,
    )
    .await;
    let store = PgGithubStatus::new(pool(relay.config()))
        .with_bounds(LockBounds::default().with_silence(relay.silence()));
    let ended = bounded(store.record(&readings())).await;
    let Err(error) = ended else {
        panic!("{ended:?}");
    };
    assert!(error.may_have_committed(), "{error:?}");
    assert!(error.to_string().contains("may have happened"), "{error}");
    assert_eq!(store.pool.status().size, 0);
    bounded(store.record(&readings()))
        .await
        .expect("the reading is recorded again");
    assert_eq!(actions_outages(&admin).await, (1, 1));
}

#[tokio::test]
async fn a_long_wait_for_a_row_is_the_lock_error_and_rolls_back() {
    let (db, mut admin) = setup().await;
    let store = PgGithubStatus::new(pool(db.config()))
        .with_bounds(LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT));
    bounded(store.mark_unreachable())
        .await
        .expect("the rows are seeded");
    let held = admin.transaction().await.expect("a transaction begins");
    held.execute(
        "SELECT 1 FROM mintswarm.github_status_components WHERE component = 'Actions' \
         FOR UPDATE",
        &[],
    )
    .await
    .expect("the row is locked");
    let ended = bounded(store.record(&readings())).await;
    let Err(PgGithubStatusError::Query(error)) = ended else {
        panic!("{ended:?}");
    };
    assert_eq!(
        error.code(),
        Some(&SqlState::LOCK_NOT_AVAILABLE),
        "{error:?}"
    );
    let status = store.pool.status();
    assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    held.rollback().await.expect("the row is unlocked");
}
