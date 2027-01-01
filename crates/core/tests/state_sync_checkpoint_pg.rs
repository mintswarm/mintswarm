//! The sweep's checkpoint in Postgres: the migration creating `state_sync_checkpoint`, and the
//! checkpoint round-tripping per repository, only ever moving forward, across instances.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::state_sync::store::{CheckpointStore, PgCheckpoints};
use mintswarm_core::testing::merge_reads::unscripted_floors;
use mintswarm_core::testing::pg::{self, TestDatabase};
use tokio_postgres::{Client, NoTls};

/// A pool on `db`. A checkout waits at most 5 seconds, so a lost permit fails instead of
/// hanging.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A plain connection to `db`, for checks.
async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

#[tokio::test]
async fn the_embedded_tree_creates_the_checkpoint_table() {
    let (db, outcome) = pg::migrated_database(migrations::embedded()).await.unwrap();
    assert!(
        outcome
            .applied
            .iter()
            .any(|applied| applied.name == "plane"),
        "{:?}",
        outcome.applied
    );
    let admin = admin(&db).await;
    let columns: Vec<(String, String, String)> = admin
        .query(
            "SELECT column_name::text, data_type::text, is_nullable::text \
             FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = 'state_sync_checkpoint' \
             ORDER BY ordinal_position",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let column = |name: &str, kind: &str, nullable: &str| {
        (name.to_owned(), kind.to_owned(), nullable.to_owned())
    };
    assert_eq!(
        columns,
        vec![
            column("repository", "text", "NO"),
            column("since", "timestamp with time zone", "NO"),
        ]
    );
    let keys: Vec<String> = admin
        .query(
            "SELECT k.column_name::text \
             FROM information_schema.table_constraints c \
             JOIN information_schema.key_column_usage k \
               ON k.constraint_schema = c.constraint_schema \
              AND k.constraint_name = c.constraint_name \
             WHERE c.table_schema = 'mintswarm' AND c.table_name = 'state_sync_checkpoint' \
               AND c.constraint_type = 'PRIMARY KEY'",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(keys, vec!["repository".to_owned()]);

    let again = migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .unwrap();
    assert!(again.applied.is_empty(), "{:?}", again.applied);
}

#[tokio::test]
async fn the_checkpoint_round_trips_per_repository() {
    const A: &str = "mintswarm/mintswarm";
    const B: &str = "someone/else";
    const T0: &str = "2026-11-28T09:00:00Z";
    const T1: &str = "2026-11-29T10:00:00Z";
    const T2: &str = "2026-11-29T11:30:15Z";
    const T3: &str = "2026-11-30T00:00:01Z";

    let (db, _) = pg::migrated_database(migrations::embedded()).await.unwrap();
    let store = PgCheckpoints::new(pool_on(&db));
    assert_eq!(store.load(A).await.unwrap(), None);

    store.advance(A, T1).await.unwrap();
    assert_eq!(store.load(A).await.unwrap().as_deref(), Some(T1));
    assert_eq!(store.load(B).await.unwrap(), None);

    store.advance(B, T2).await.unwrap();
    assert_eq!(store.load(B).await.unwrap().as_deref(), Some(T2));
    assert_eq!(store.load(A).await.unwrap().as_deref(), Some(T1));

    // A checkpoint never moves back.
    store.advance(A, T0).await.unwrap();
    assert_eq!(store.load(A).await.unwrap().as_deref(), Some(T1));
    store.advance(A, T3).await.unwrap();
    assert_eq!(store.load(A).await.unwrap().as_deref(), Some(T3));

    // A second instance reads the same, whatever the repository's spelling.
    let other = PgCheckpoints::new(pool_on(&db));
    assert_eq!(
        other.load("MintSwarm/MintSwarm").await.unwrap().as_deref(),
        Some(T3)
    );
    assert_eq!(other.load(B).await.unwrap().as_deref(), Some(T2));
    other.advance(B, T1).await.unwrap();
    assert_eq!(store.load(B).await.unwrap().as_deref(), Some(T2));
}
