//! [`read_app_keys`] on a migrated database: both entries read in one call, each role its own;
//! an entry with no version, one written under another store key, and a role absent from
//! `apps`; a closed port waited on and reported once; and an unmigrated database refused, not
//! waited on.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{AppSettings, KeySource, Secret, SecretStoreSettings};
use mintswarm_core::app_keys::{AppKeyError, read_app_keys};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore, SecretStoreError};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_github::{KeyStoreError, Tools};
use tokio_postgres::{Config, NoTls};

const KEEPER_ENTRY: &str = "keeper-private-key";
const BEE_ENTRY: &str = "bee-private-key";
const KEEPER_VALUE: &[u8] = b"the keeper's value, not a key";
const BEE_VALUE: &[u8] = b"the bee's value, not a key";
const INTERVAL: Duration = Duration::from_millis(50);
const BOTH: [AppRole; 2] = [AppRole::Keeper, AppRole::Bee];

fn pool_on(config: &Config) -> Pool {
    Pool::builder(Manager::new(config.clone(), NoTls))
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .create_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn database() -> TestDatabase {
    pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0
}

/// A store under the key of the 32 bytes `byte`.
async fn store(byte: u8) -> PgSecretStore {
    let settings = SecretStoreSettings {
        key: KeySource::Given(Secret::new(STANDARD.encode([byte; 32]))),
    };
    PgSecretStore::open(&settings, &Tools::default(), Err(KeyStoreError::NoHome))
        .await
        .expect("a given key of 32 bytes opens the store")
}

fn app(slug: &str, id: u64, entry: &str) -> AppSettings {
    AppSettings {
        slug: slug.to_owned(),
        id,
        private_key: Some(SecretRef(entry.to_owned())),
        client_secret: None,
        client_id: None,
        webhook_secret: None,
    }
}

fn apps() -> BTreeMap<AppRole, AppSettings> {
    BTreeMap::from([
        (AppRole::Keeper, app("acme-keeper", 2, KEEPER_ENTRY)),
        (AppRole::Bee, app("acme-bee", 1, BEE_ENTRY)),
    ])
}

/// Writes `value` under `name` with `store`, and commits.
async fn write(pool: &Pool, store: &PgSecretStore, name: &str, value: &[u8]) {
    let tx = PgTx::begin(pool).await.expect("a transaction begins");
    store
        .write(&tx, &SecretRef(name.to_owned()), value)
        .await
        .expect("the entry is written");
    tx.commit().await.expect("the write commits");
}

/// A config for a loopback port nothing listens on.
fn closed_port() -> Config {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
    let port = listener.local_addr().expect("bound").port();
    drop(listener);
    let mut config = Config::new();
    config
        .host("127.0.0.1")
        .port(port)
        .user("mintswarm")
        .dbname("mintswarm")
        .connect_timeout(Duration::from_secs(1));
    config
}

#[tokio::test]
async fn both_entries_are_read_in_one_call_each_for_its_own_role() {
    let db = database().await;
    let pool = pool_on(db.config());
    let store = store(42).await;
    write(&pool, &store, KEEPER_ENTRY, KEEPER_VALUE).await;
    write(&pool, &store, BEE_ENTRY, BEE_VALUE).await;
    let read = read_app_keys(&pool, &store, &apps(), &BOTH, INTERVAL, |error| {
        panic!("no wait: {error}")
    })
    .await;
    assert_eq!(read.len(), 2);
    let keeper = read[&AppRole::Keeper].as_ref().expect("the keeper's entry");
    assert_eq!(keeper.value.expose(), KEEPER_VALUE);
    let bee = read[&AppRole::Bee].as_ref().expect("the bee's entry");
    assert_eq!(bee.value.expose(), BEE_VALUE);
}

#[tokio::test]
async fn an_entry_with_no_version_gives_no_version() {
    let db = database().await;
    let pool = pool_on(db.config());
    let store = store(42).await;
    write(&pool, &store, BEE_ENTRY, BEE_VALUE).await;
    let read = read_app_keys(&pool, &store, &apps(), &BOTH, INTERVAL, |_| {}).await;
    assert!(
        matches!(
            &read[&AppRole::Keeper],
            Err(AppKeyError::NoVersion { role: AppRole::Keeper, entry }) if entry.0 == KEEPER_ENTRY
        ),
        "{:?}",
        read[&AppRole::Keeper]
    );
    assert!(read[&AppRole::Bee].is_ok());
}

#[tokio::test]
async fn an_entry_under_another_store_key_does_not_decrypt_and_the_other_still_reads() {
    let db = database().await;
    let pool = pool_on(db.config());
    let other = store(7).await;
    let store = store(42).await;
    write(&pool, &other, KEEPER_ENTRY, KEEPER_VALUE).await;
    write(&pool, &store, BEE_ENTRY, BEE_VALUE).await;
    let read = read_app_keys(&pool, &store, &apps(), &BOTH, INTERVAL, |_| {}).await;
    let keeper = &read[&AppRole::Keeper];
    assert!(
        matches!(
            keeper,
            Err(AppKeyError::Read {
                role: AppRole::Keeper,
                source: SecretStoreError::Decrypt { .. },
                ..
            })
        ),
        "{keeper:?}"
    );
    let shown = format!("{keeper:?}");
    assert!(shown.contains(KEEPER_ENTRY), "{shown}");
    assert_eq!(
        read[&AppRole::Bee]
            .as_ref()
            .expect("the bee's entry")
            .value
            .expose(),
        BEE_VALUE
    );
}

#[tokio::test]
async fn a_role_absent_from_apps_is_absent_without_a_read() {
    // A pool on a closed port: any read would wait, so a result shows none was tried.
    let pool = pool_on(&closed_port());
    let store = store(42).await;
    let apps = BTreeMap::from([(AppRole::Bee, app("acme-bee", 1, BEE_ENTRY))]);
    let read = tokio::time::timeout(
        Duration::from_secs(5),
        read_app_keys(
            &pool,
            &store,
            &apps,
            &[AppRole::Keeper],
            INTERVAL,
            |error| panic!("no read: {error}"),
        ),
    )
    .await
    .expect("no read is tried");
    assert!(
        matches!(
            &read[&AppRole::Keeper],
            Err(AppKeyError::Absent {
                role: AppRole::Keeper
            })
        ),
        "{:?}",
        read[&AppRole::Keeper]
    );
}

#[tokio::test]
async fn a_closed_port_is_waited_on_and_reported_once() {
    let pool = pool_on(&closed_port());
    let store = store(42).await;
    let reports = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reports);
    let waited = tokio::time::timeout(
        Duration::from_secs(3),
        read_app_keys(&pool, &store, &apps(), &BOTH, INTERVAL, move |error| {
            seen.lock().unwrap().push(error.to_string());
        }),
    )
    .await;
    assert!(waited.is_err(), "the read kept waiting");
    let reports = reports.lock().unwrap();
    assert_eq!(reports.len(), 1, "{reports:?}");
}

#[tokio::test]
async fn an_unmigrated_database_is_refused_not_waited_on() {
    let db = pg::database().await.expect("a fresh database");
    let pool = pool_on(db.config());
    let store = store(42).await;
    let read = tokio::time::timeout(
        Duration::from_secs(10),
        read_app_keys(&pool, &store, &apps(), &BOTH, INTERVAL, |error| {
            panic!("no wait: {error}")
        }),
    )
    .await
    .expect("the read ends");
    for role in BOTH {
        assert!(
            matches!(
                &read[&role],
                Err(AppKeyError::Read {
                    source: SecretStoreError::Tx(_),
                    ..
                })
            ),
            "{role}: {:?}",
            read[&role]
        );
    }
}
