//! [`PgStore`] when Postgres stops answering: a begin against a server that never answers ends
//! with [`StoreError::Unanswered`] at the statement limit; a call whose statement gets no answer
//! ends the same way, poisons the transaction, and its connection is closed once the transaction
//! is dropped; an unanswered rollback ends the same way; an unanswered commit may have happened,
//! and has; and a transaction dropped open closes its connection.
//!
//! The store has a lock wait of 100 ms and a margin of 200 ms, so a statement limit of 300 ms, on
//! the real timer; through a relay the relay's signal ends the wait too.

use std::time::{Duration, Instant};

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::priority::ShareState;
use tokio_postgres::NoTls;

use super::{PgStore, PgTransaction};
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds};
use crate::store::{RowVersion, Store, StoreError, Transaction};
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};
use crate::testing::store::{FIXTURE_TREE, Fixture};

/// The store's lock wait.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The short bounds of the store.
fn short_bounds() -> LockBounds {
    LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT).with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT)
}

#[tokio::test]
async fn an_unanswered_begin_ends_at_the_limit() {
    let server = silent_server(GREETING).await;
    let store = PgStore::new(pool(server.config())).with_bounds(short_bounds());
    let sent = Instant::now();
    let ended = bounded(store.begin()).await;
    let took = sent.elapsed();
    let Err(StoreError::Unanswered(_)) = ended else {
        panic!("{ended:?}");
    };
    assert!(took >= STATEMENT_LIMIT, "{took:?}");
    assert!(took <= STATEMENT_LIMIT + SLACK, "{took:?}");
    assert_eq!(store.pool.status().size, 0);
}

/// A database holding the fixture table.
async fn fixture_database() -> TestDatabase {
    let (db, _) = pg::migrated_database(FIXTURE_TREE)
        .await
        .expect("the fixture tree applies");
    db
}

/// A store through a relay to `db` that holds the first message with `trigger` after `BEGIN`.
async fn relayed(db: &TestDatabase, trigger: &'static str, last: Last) -> (PgStore, Relay) {
    let relay = Relay::start(db.config(), "BEGIN", trigger, last).await;
    let store = PgStore::new(pool(relay.config()))
        .with_bounds(short_bounds().with_silence(relay.silence()));
    (store, relay)
}

/// One of the calls of a transaction.
#[derive(Clone, Copy, Debug)]
enum Call {
    Get,
    Insert,
    Update,
    LoadShare,
    SaveShare,
}

impl Call {
    /// A part of the statement text the call sends, and of no other.
    fn trigger(self) -> &'static str {
        match self {
            Self::Get => "SELECT \"id\"",
            Self::Insert => "INSERT INTO mintswarm.\"store_fixture\"",
            Self::Update => "UPDATE mintswarm.\"store_fixture\"",
            Self::LoadShare => "FROM mintswarm.priority_share",
            Self::SaveShare => "INSERT INTO mintswarm.priority_share",
        }
    }

    /// Makes the call in `tx`.
    async fn make(self, tx: &mut PgTransaction) -> Result<(), StoreError> {
        let project = ProjectId("p".to_owned());
        match self {
            Self::Get => tx.get::<Fixture>(&1).await.map(drop),
            Self::Insert => tx.insert(&Fixture::new(1, "one")).await.map(drop),
            Self::Update => tx
                .update(&Fixture::new(1, "one"), RowVersion::FIRST)
                .await
                .map(drop),
            Self::LoadShare => tx
                .load_share(&project, &ShareState::default())
                .await
                .map(drop),
            Self::SaveShare => tx
                .save_share(&project, &ShareState::default(), &[None; 4])
                .await
                .map(drop),
        }
    }
}

#[tokio::test]
async fn an_unanswered_call_poisons_the_transaction_and_its_drop_closes_the_connection() {
    let db = fixture_database().await;
    for call in [
        Call::Get,
        Call::Insert,
        Call::Update,
        Call::LoadShare,
        Call::SaveShare,
    ] {
        let (store, _relay) = relayed(&db, call.trigger(), Last::Held).await;
        bounded(async {
            let mut tx = store.begin().await.expect("the relay answers the begin");
            let ended = call.make(&mut tx).await;
            let Err(error @ StoreError::Unanswered(_)) = ended else {
                panic!("{call:?}: {ended:?}");
            };
            assert!(!error.may_have_committed(), "{call:?}");
            let next = tx.get::<Fixture>(&1).await;
            assert!(
                matches!(next, Err(StoreError::Aborted)),
                "{call:?}: {next:?}"
            );
            drop(tx);
        })
        .await;
        assert_eq!(store.pool.status().size, 0, "{call:?}");
    }
}

#[tokio::test]
async fn an_unanswered_rollback_is_a_missing_answer() {
    let db = fixture_database().await;
    let (store, _relay) = relayed(&db, "ROLLBACK", Last::Held).await;
    bounded(async {
        let mut tx = store.begin().await.expect("the relay answers the begin");
        tx.insert(&Fixture::new(1, "one"))
            .await
            .expect("the relay answers the insert");
        let ended = tx.rollback().await;
        assert!(matches!(ended, Err(StoreError::Unanswered(_))), "{ended:?}");
    })
    .await;
    assert_eq!(store.pool.status().size, 0);
}

#[tokio::test]
async fn an_unanswered_commit_may_have_happened() {
    let db = fixture_database().await;
    let (store, _relay) = relayed(&db, "COMMIT", Last::Passed).await;
    bounded(async {
        let mut tx = store.begin().await.expect("the relay answers the begin");
        tx.insert(&Fixture::new(1, "one"))
            .await
            .expect("the relay answers the insert");
        let ended = tx.commit().await;
        let Err(error) = ended else {
            panic!("{ended:?}");
        };
        assert!(error.may_have_committed(), "{error:?}");
        assert!(error.to_string().contains("may have happened"), "{error}");
    })
    .await;
    assert_eq!(store.pool.status().size, 0);
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let body: String = admin
        .query_one("SELECT body FROM mintswarm.store_fixture WHERE id = 1", &[])
        .await
        .expect("the inserted row is committed")
        .get(0);
    assert_eq!(body, "one");
}

#[tokio::test]
async fn a_transaction_dropped_open_closes_its_connection() {
    let db = fixture_database().await;
    let store = PgStore::new(pool(db.config())).with_bounds(short_bounds());
    bounded(async {
        let mut tx = store.begin().await.expect("the database answers the begin");
        tx.insert(&Fixture::new(1, "one"))
            .await
            .expect("the database answers the insert");
        drop(tx);
    })
    .await;
    assert_eq!(store.pool.status().size, 0);
}
