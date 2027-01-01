//! The start ends with [`StartError::LeaderLost`] when the leader lock is lost while the
//! migrations or the reconciliation run. Every `pg_locks` query is scoped to the test's own
//! database, so the leaders of other tests on the shared instance are never matched.

use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio_postgres::{Client, Config, NoTls};

use super::{Intervals, LEADER_LOCK_KEY, Readiness, StartError, start};
use crate::migrations::{self, MIGRATION_LOCK_KEY};
use crate::queue::LOCK_WAIT_DEFAULT;
use crate::testing::merge_reads::unscripted_floors;
use crate::testing::pg::silent::bounded;
use crate::testing::{pg, project};

/// The process id of this database's leader: the session that holds `LEADER_LOCK_KEY` here.
const LEADER: &str = "SELECT pid FROM pg_locks \
     WHERE locktype = 'advisory' AND granted AND objsubid = 1 \
       AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
       AND ((classid::bigint << 32) | objid::bigint) = $1";

/// Whether a session waits for a lock on this database's `mintswarm.projects`.
const WAITING_ON_PROJECTS: &str = "SELECT EXISTS (SELECT 1 FROM pg_locks \
     WHERE NOT granted \
       AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
       AND relation = 'mintswarm.projects'::regclass)";

/// How long the tests wait between their reads of `pg_locks`.
const POLL: Duration = Duration::from_millis(50);

async fn connect(config: &Config) -> Client {
    let (client, connection) = config
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// Waits until this database has a leader, then ends its session.
async fn terminate_leader(admin: &Client) {
    let pid: i32 = loop {
        let row = admin
            .query_opt(LEADER, &[&LEADER_LOCK_KEY])
            .await
            .expect("pg_locks is readable");
        if let Some(row) = row {
            break row.get(0);
        }
        tokio::time::sleep(POLL).await;
    };
    let ended: bool = admin
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .expect("the leader's session can be ended")
        .get(0);
    assert!(ended);
}

#[tokio::test]
async fn losing_the_lock_during_the_migrations_ends_the_start() {
    let db = pg::database().await.expect("the test database is created");
    let admin = connect(db.config()).await;
    let holder = connect(db.config()).await;
    holder
        .execute("SELECT pg_advisory_lock($1)", &[&MIGRATION_LOCK_KEY])
        .await
        .expect("the migration lock is free");
    let (readiness, _seen) = watch::channel(Readiness::default());
    let config = db.config().clone();
    let starting = tokio::spawn(async move {
        start(
            &config,
            &[],
            &readiness,
            Intervals::default(),
            &unscripted_floors(),
        )
        .await
    });
    bounded(terminate_leader(&admin)).await;
    let started = bounded(starting).await.expect("the start returns");
    assert!(
        matches!(started, Err(StartError::LeaderLost)),
        "{:?}",
        started.err()
    );
}

#[tokio::test]
async fn losing_the_lock_during_the_reconciliation_ends_the_start() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(db.config()).await;
    let holder = connect(db.config()).await;
    holder
        .batch_execute("BEGIN; LOCK TABLE mintswarm.projects IN ACCESS EXCLUSIVE MODE")
        .await
        .expect("the table can be locked");
    let (readiness, _seen) = watch::channel(Readiness::default());
    let config = db.config().clone();
    let records = vec![project::record(
        "acme",
        &[("acme/widgets", "main")],
        "acme/tracker",
    )];
    let began = Instant::now();
    let starting = tokio::spawn(async move {
        start(
            &config,
            &records,
            &readiness,
            Intervals::default(),
            &unscripted_floors(),
        )
        .await
    });
    bounded(async {
        loop {
            let waiting: bool = admin
                .query_one(WAITING_ON_PROJECTS, &[])
                .await
                .expect("pg_locks is readable")
                .get(0);
            if waiting {
                break;
            }
            tokio::time::sleep(POLL).await;
        }
    })
    .await;
    bounded(terminate_leader(&admin)).await;
    let started = bounded(starting).await.expect("the start returns");
    assert!(
        matches!(started, Err(StartError::LeaderLost)),
        "{:?}",
        started.err()
    );
    assert!(began.elapsed() < LOCK_WAIT_DEFAULT, "{:?}", began.elapsed());
}
