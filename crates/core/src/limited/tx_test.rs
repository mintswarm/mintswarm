//! The contract of [`LimitedTx`] against a migrated database: the caller's lock wait, the drop
//! of an open transaction, an explicit rollback and an unanswered commit.

use std::time::Duration;

use tokio_postgres::{Client, NoTls};

use super::{LimitedTx, StatementError};
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds};
use crate::testing::pg::silent::{Last, Relay, bounded, pool};
use crate::testing::pg::{self, TestDatabase};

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

/// Bounds with a lock wait of 100 ms.
fn bounds() -> LockBounds {
    LockBounds::new(Duration::from_millis(100), LOCK_IDLE_DEFAULT)
}

#[tokio::test]
async fn the_transaction_waits_for_locks_as_long_as_its_caller_says() {
    let (db, _) = setup().await;
    let pool = pool(db.config());
    bounded(async {
        for long in [false, true] {
            let object = pool.get().await.expect("the database accepts connections");
            let tx = LimitedTx::begin(object, &bounds().tx_limits(long))
                .await
                .expect("the database answers");
            let rows = tx
                .query("SELECT current_setting('lock_timeout')", &[])
                .await
                .expect("the database answers");
            assert_eq!(rows[0].get::<_, String>(0), "100ms", "long {long}");
            tx.rollback().await.expect("the database answers");
        }
        let status = pool.status();
        assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    })
    .await;
}

#[tokio::test]
async fn a_transaction_dropped_open_and_idle_closes_its_connection() {
    let (db, admin) = setup().await;
    let pool = pool(db.config());
    bounded(async {
        let object = pool.get().await.expect("the database accepts connections");
        let tx = LimitedTx::begin(object, &bounds().tx_limits(false))
            .await
            .expect("the database answers");
        let rows = tx
            .query("SELECT pg_backend_pid()", &[])
            .await
            .expect("the database answers");
        let pid: i32 = rows[0].get(0);
        drop(tx);
        assert_eq!(pool.status().size, 0);
        // The server ends the session once it sees the connection closed.
        loop {
            let open: i64 = admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity WHERE pid = $1",
                    &[&pid],
                )
                .await
                .expect("the test database answers")
                .get(0);
            if open == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_transaction_rolled_back_returns_its_connection() {
    let (db, _) = setup().await;
    let pool = pool(db.config());
    bounded(async {
        let object = pool.get().await.expect("the database accepts connections");
        let tx = LimitedTx::begin(object, &bounds().tx_limits(false))
            .await
            .expect("the database answers");
        tx.query_opt("SELECT 1", &[])
            .await
            .expect("the database answers");
        tx.rollback().await.expect("the database answers");
        let status = pool.status();
        assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    })
    .await;
}

#[tokio::test]
async fn an_unanswered_commit_may_have_happened() {
    let (db, _) = setup().await;
    let relay = Relay::start(db.config(), "lock_timeout", "COMMIT", Last::Passed).await;
    let pool = pool(relay.config());
    bounded(async {
        let object = pool.get().await.expect("the relay accepts connections");
        let limits = LockBounds::default()
            .with_silence(relay.silence())
            .tx_limits(false);
        let tx = LimitedTx::begin(object, &limits)
            .await
            .expect("the relay still answers");
        let ended = tx.commit().await;
        let Err(StatementError::Unanswered(error)) = ended else {
            panic!("{ended:?}");
        };
        assert!(error.may_have_committed(), "{error:?}");
        assert_eq!(pool.status().size, 0);
    })
    .await;
}
