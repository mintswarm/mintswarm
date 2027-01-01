//! The blob store specification, `mintswarm_core::testing::blob`, run against `PgBlobs`, and
//! the Postgres store's own guarantees: the migration creating `blobs`, a second instance reading
//! the same bytes, no row left by a refused put, and one row however often, and by however many
//! instances, the same bytes are put.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::{BlobStore, PgBlobs, PutError, Refusal};
use mintswarm_core::migrations;
use mintswarm_core::testing::blob as spec;
use mintswarm_core::testing::merge_reads::unscripted_floors;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_rules::binding::digest;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

const BYTES: &[u8] = spec::BYTES;
const OTHER: &[u8] = spec::OTHER;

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

/// A fresh database with the embedded tree applied.
async fn database() -> TestDatabase {
    pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0
}

/// An empty store with size limit `limit` on a fresh database.
async fn store(limit: u64) -> PgBlobs {
    PgBlobs::with_limit(pool_on(&database().await), limit)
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

/// The number of rows in the `blobs` table.
async fn total(admin: &Client) -> i64 {
    admin
        .query_one("SELECT count(*) FROM mintswarm.blobs", &[])
        .await
        .expect("the blobs table counts its rows")
        .get(0)
}

/// The number of rows stored under `sha256`.
async fn rows(admin: &Client, sha256: &str) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.blobs WHERE sha256 = $1",
            &[&sha256],
        )
        .await
        .expect("the blobs table counts its rows")
        .get(0)
}

#[tokio::test]
async fn the_embedded_tree_creates_the_blob_table() {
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
             WHERE table_schema = 'mintswarm' AND table_name = 'blobs' \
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
            column("sha256", "text", "NO"),
            column("content", "bytea", "NO"),
            column("stored_at", "timestamp with time zone", "NO"),
        ]
    );
    let keys: Vec<String> = admin
        .query(
            "SELECT k.column_name::text \
             FROM information_schema.table_constraints c \
             JOIN information_schema.key_column_usage k \
               ON k.constraint_schema = c.constraint_schema \
              AND k.constraint_name = c.constraint_name \
             WHERE c.table_schema = 'mintswarm' AND c.table_name = 'blobs' \
               AND c.constraint_type = 'PRIMARY KEY'",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(keys, vec!["sha256".to_owned()]);

    // The table keeps digests in lowercase hex only.
    let upper = digest(BYTES).to_ascii_uppercase();
    let refused = admin
        .execute(
            "INSERT INTO mintswarm.blobs (sha256, content) VALUES ($1, $2)",
            &[&upper, &BYTES],
        )
        .await
        .expect_err("an upper-case digest is refused");
    assert_eq!(refused.code(), Some(&SqlState::CHECK_VIOLATION));

    let again = migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .unwrap();
    assert!(again.applied.is_empty(), "{:?}", again.applied);
}

#[tokio::test]
async fn a_put_round_trips_by_digest() {
    spec::a_put_round_trips_by_digest(store).await;
}

#[tokio::test]
async fn a_mismatched_put_is_refused_and_stores_nothing() {
    spec::a_mismatched_put_is_refused_and_stores_nothing(store).await;
}

#[tokio::test]
async fn a_refused_put_leaves_the_stored_bytes() {
    spec::a_refused_put_leaves_the_stored_bytes(store).await;
}

#[tokio::test]
async fn a_malformed_claim_is_refused() {
    spec::a_malformed_claim_is_refused(store).await;
}

#[tokio::test]
async fn a_second_put_of_the_same_bytes_stores_it_once() {
    spec::a_second_put_of_the_same_bytes_stores_it_once(store).await;
}

#[tokio::test]
async fn an_absent_digest_reads_as_none() {
    spec::an_absent_digest_reads_as_none(store).await;
}

#[tokio::test]
async fn a_put_over_the_limit_is_refused_naming_the_limit() {
    spec::a_put_over_the_limit_is_refused_naming_the_limit(store).await;
}

#[tokio::test]
async fn a_put_of_exactly_the_limit_is_accepted() {
    spec::a_put_of_exactly_the_limit_is_accepted(store).await;
}

#[tokio::test]
async fn a_second_instance_reads_the_same_bytes() {
    let db = database().await;
    let store = PgBlobs::new(pool_on(&db));
    let sha256 = digest(BYTES);
    store.put(&sha256, BYTES).await.unwrap();

    let other = PgBlobs::new(pool_on(&db));
    assert_eq!(other.get(&sha256).await.unwrap().as_deref(), Some(BYTES));
    assert!(other.contains(&sha256).await.unwrap());
}

#[tokio::test]
async fn a_refused_put_stores_no_row() {
    let db = database().await;
    let store = PgBlobs::with_limit(pool_on(&db), 16);
    let admin = admin(&db).await;

    let claimed = digest(OTHER);
    assert!(matches!(
        store.put(&claimed, BYTES).await,
        Err(PutError::Refused(Refusal::Mismatch { .. }))
    ));
    assert_eq!(total(&admin).await, 0);

    let oversized = b"an approved plan!";
    assert!(matches!(
        store.put(&digest(oversized), oversized).await,
        Err(PutError::Refused(Refusal::TooLarge { .. }))
    ));
    assert_eq!(total(&admin).await, 0);

    // A refused put over stored bytes leaves their one row.
    let sha256 = digest(BYTES);
    store.put(&sha256, BYTES).await.unwrap();
    assert!(matches!(
        store.put(&sha256, OTHER).await,
        Err(PutError::Refused(Refusal::Mismatch { .. }))
    ));
    assert_eq!(rows(&admin, &sha256).await, 1);
    assert_eq!(total(&admin).await, 1);
}

#[tokio::test]
async fn a_second_put_of_the_same_bytes_leaves_one_row() {
    let (db, _) = pg::migrated_database(migrations::embedded()).await.unwrap();
    let store = PgBlobs::new(pool_on(&db));
    let admin = admin(&db).await;
    let sha256 = digest(BYTES);

    store.put(&sha256, BYTES).await.unwrap();
    store.put(&sha256, BYTES).await.unwrap();
    assert_eq!(rows(&admin, &sha256).await, 1);

    // Two instances putting the same new bytes at once both succeed.
    let other_sha256 = digest(OTHER);
    let first = PgBlobs::new(pool_on(&db));
    let second = PgBlobs::new(pool_on(&db));
    let (a, b) = tokio::join!(
        first.put(&other_sha256, OTHER),
        second.put(&other_sha256, OTHER)
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(rows(&admin, &other_sha256).await, 1);
    assert_eq!(
        store.get(&other_sha256).await.unwrap().as_deref(),
        Some(OTHER)
    );
}
