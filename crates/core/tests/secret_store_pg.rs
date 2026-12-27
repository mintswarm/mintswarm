//! The Postgres SecretStore in its caller's `PgTx`: the migration creating `secret_versions`, a
//! write that rolls back, is dropped or commits with its transaction, a read inside the writing
//! transaction, each write adding a version and a read giving the newest, a delete that removes
//! every version only when its transaction commits, no plaintext in the table, and a row copied
//! under another name that does not decrypt.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{KeySource, Secret, SecretStoreSettings};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore, SecretStoreError};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::SecretRef;
use mintswarm_github::{KeyStoreError, Tools};
use tokio_postgres::{Client, NoTls};

/// A 40-byte value that the raw columns must not hold.
const MARKER: &[u8; 40] = b"plaintext-marker-0123456789-abcdefghijkl";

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

/// A store under a key given as the base64 of 32 bytes.
async fn store() -> PgSecretStore {
    let settings = SecretStoreSettings {
        key: KeySource::Given(Secret::new(STANDARD.encode([42u8; 32]))),
    };
    PgSecretStore::open(&settings, &Tools::default(), Err(KeyStoreError::NoHome))
        .await
        .expect("a given key of 32 bytes opens the store")
}

fn name(text: &str) -> SecretRef {
    SecretRef(text.to_owned())
}

/// The number of versions of `name` in the table.
async fn versions(admin: &Client, name: &str) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.secret_versions WHERE name = $1",
            &[&name],
        )
        .await
        .expect("the secret_versions table counts its rows")
        .get(0)
}

/// The newest version of `name` as a new transaction sees it, which then rolls back.
async fn read_fresh(
    pool: &Pool,
    store: &PgSecretStore,
    name: &SecretRef,
) -> Result<Option<mintswarm_core::ext::SecretEntry>, SecretStoreError> {
    let tx = PgTx::begin(pool).await.expect("a transaction begins");
    let entry = store.read(&tx, name).await;
    tx.rollback().await.expect("the transaction rolls back");
    entry
}

#[tokio::test]
async fn the_embedded_tree_creates_the_secret_versions_table() {
    let (db, outcome) = pg::migrated_database(migrations::embedded()).await.unwrap();
    assert!(
        outcome
            .applied
            .iter()
            .any(|applied| applied.name == "secret_store"),
        "{:?}",
        outcome.applied
    );
    let admin = admin(&db).await;
    let columns: Vec<(String, String, String)> = admin
        .query(
            "SELECT column_name::text, data_type::text, is_nullable::text \
             FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = 'secret_versions' \
             ORDER BY ordinal_position",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let column = |name: &str, kind: &str| (name.to_owned(), kind.to_owned(), "NO".to_owned());
    assert_eq!(
        columns,
        vec![
            column("name", "text"),
            column("version", "uuid"),
            column("nonce", "bytea"),
            column("ciphertext", "bytea"),
            column("created_at", "timestamp with time zone"),
        ]
    );
}

#[tokio::test]
async fn a_write_keeps_its_version_only_when_its_transaction_commits() {
    let db = database().await;
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let store = store().await;
    let link = name("github-link/42");

    let tx = PgTx::begin(&pool).await.unwrap();
    store.write(&tx, &link, b"rolled back").await.unwrap();
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(versions(&admin, &link.0).await, 0);
    assert!(read_fresh(&pool, &store, &link).await.unwrap().is_none());

    let tx = PgTx::begin(&pool).await.unwrap();
    let version = store.write(&tx, &link, b"committed").await.unwrap();
    let own = store
        .read(&tx, &link)
        .await
        .unwrap()
        .expect("the writing transaction sees its own write");
    assert_eq!(own.version, version);
    assert_eq!(own.value.expose(), b"committed");
    assert_eq!(versions(&admin, &link.0).await, 0, "not committed yet");
    tx.commit().await.unwrap();

    assert_eq!(versions(&admin, &link.0).await, 1);
    let entry = read_fresh(&pool, &store, &link)
        .await
        .unwrap()
        .expect("the committed version is read");
    assert_eq!(entry.version, version);
    assert_eq!(entry.value.expose(), b"committed");
}

#[tokio::test]
async fn a_write_in_a_dropped_transaction_leaves_no_version() {
    let db = database().await;
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let store = store().await;
    let link = name("github-link/7");

    let tx = PgTx::begin(&pool).await.unwrap();
    store.write(&tx, &link, b"dropped").await.unwrap();
    drop(tx);

    assert_eq!(versions(&admin, &link.0).await, 0);
    assert!(read_fresh(&pool, &store, &link).await.unwrap().is_none());
}

#[tokio::test]
async fn each_write_adds_a_version_and_a_read_gives_the_newest() {
    let db = database().await;
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let store = store().await;
    let link = name("github-link/9");

    let tx = PgTx::begin(&pool).await.unwrap();
    let mut written = Vec::new();
    for value in [&b"first"[..], b"second", b"third"] {
        written.push(store.write(&tx, &link, value).await.unwrap());
    }
    tx.commit().await.unwrap();

    assert_eq!(versions(&admin, &link.0).await, 3);
    assert!(
        written.windows(2).all(|pair| pair[0] < pair[1]),
        "{written:?}"
    );
    let entry = read_fresh(&pool, &store, &link)
        .await
        .unwrap()
        .expect("the entry has versions");
    assert_eq!(entry.version, written[2]);
    assert_eq!(entry.value.expose(), b"third");
}

#[tokio::test]
async fn the_raw_columns_do_not_hold_the_value() {
    let db = database().await;
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let store = store().await;
    let link = name("github-link/1");

    let tx = PgTx::begin(&pool).await.unwrap();
    store.write(&tx, &link, MARKER).await.unwrap();
    tx.commit().await.unwrap();

    let row = admin
        .query_one(
            "SELECT nonce, ciphertext FROM mintswarm.secret_versions WHERE name = $1",
            &[&link.0],
        )
        .await
        .unwrap();
    let nonce: Vec<u8> = row.get(0);
    let ciphertext: Vec<u8> = row.get(1);
    assert_eq!(nonce.len(), 24);
    for raw in [&nonce, &ciphertext] {
        assert!(
            !raw.windows(MARKER.len()).any(|window| window == MARKER),
            "a raw column holds the value"
        );
        assert!(
            !raw.windows(8)
                .any(|window| MARKER.windows(8).any(|part| part == window)),
            "a raw column holds part of the value"
        );
    }
    let entry = read_fresh(&pool, &store, &link).await.unwrap().unwrap();
    assert_eq!(entry.value.expose(), MARKER);
}

#[tokio::test]
async fn a_row_copied_under_another_name_does_not_decrypt() {
    let db = database().await;
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let store = store().await;
    let link = name("github-link/3");
    let other = name("github-link/4");

    let tx = PgTx::begin(&pool).await.unwrap();
    store.write(&tx, &link, b"theirs").await.unwrap();
    tx.commit().await.unwrap();
    admin
        .execute(
            "INSERT INTO mintswarm.secret_versions (name, version, nonce, ciphertext) \
             SELECT $2, version, nonce, ciphertext FROM mintswarm.secret_versions \
             WHERE name = $1",
            &[&link.0, &other.0],
        )
        .await
        .unwrap();

    let error = read_fresh(&pool, &store, &other)
        .await
        .expect_err("a copied row does not decrypt");
    assert!(
        matches!(&error, SecretStoreError::Decrypt { name } if *name == other),
        "{error:?}"
    );
    assert!(
        !format!("{error} {error:?}").contains("theirs"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_delete_removes_every_version_only_when_its_transaction_commits() {
    let db = database().await;
    let pool = pool_on(&db);
    let admin = admin(&db).await;
    let store = store().await;
    let link = name("github-link/11");
    let other = name("github-link/12");

    let tx = PgTx::begin(&pool).await.unwrap();
    for value in [&b"first"[..], b"second"] {
        store.write(&tx, &link, value).await.unwrap();
    }
    store.write(&tx, &other, b"kept").await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(versions(&admin, &link.0).await, 2);

    let tx = PgTx::begin(&pool).await.unwrap();
    assert!(store.delete(&tx, &link).await.unwrap());
    assert!(
        store.read(&tx, &link).await.unwrap().is_none(),
        "the deleting transaction sees its own delete"
    );
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(versions(&admin, &link.0).await, 2, "a rollback keeps them");
    let entry = read_fresh(&pool, &store, &link).await.unwrap().unwrap();
    assert_eq!(entry.value.expose(), b"second");

    let tx = PgTx::begin(&pool).await.unwrap();
    assert!(store.delete(&tx, &link).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(versions(&admin, &link.0).await, 0);
    assert!(read_fresh(&pool, &store, &link).await.unwrap().is_none());

    assert_eq!(versions(&admin, &other.0).await, 1, "other names stay");
    let kept = read_fresh(&pool, &store, &other).await.unwrap().unwrap();
    assert_eq!(kept.value.expose(), b"kept");

    let tx = PgTx::begin(&pool).await.unwrap();
    assert!(
        !store.delete(&tx, &link).await.unwrap(),
        "an absent name deletes nothing"
    );
    tx.commit().await.unwrap();
}
