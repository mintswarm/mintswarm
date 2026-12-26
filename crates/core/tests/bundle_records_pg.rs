//! `PgBundleRecords` against the `records` table the embedded migration tree creates: a push's
//! bundle is found only as a `bundle` record of the same project, sha256 and attempt.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::{BlobStore, PgBlobs};
use mintswarm_core::migrations;
use mintswarm_core::runner_service::{BundleRecords, PgBundleRecords};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::ids::ProjectId;
use mintswarm_rules::binding::digest;
use tokio_postgres::NoTls;

const PROJECT: &str = "acme";
const ATTEMPT: &str = "attempt-1";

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

/// A runner's record of `kind` for `project`, put by `attempt` at outbox position `seq`, its
/// bytes under `sha256`.
async fn insert_record(
    pool: &Pool,
    sha256: &str,
    project: &str,
    kind: &str,
    attempt: &str,
    seq: i64,
) {
    let client = pool.get().await.expect("a connection");
    client
        .execute(
            "INSERT INTO mintswarm.records \
             (sha256, runner_job, project_id, kind, version, source, runner_id, outbox_epoch, \
              runner_seq, attempt, lease_epoch) \
             VALUES ($1, 'job-1', $2, $3, 1, 'runner', 'runner-1', 'epoch-1', $4, $5, 7)",
            &[&sha256, &project, &kind, &seq, &attempt],
        )
        .await
        .expect("the record is inserted");
}

#[tokio::test]
async fn put_by_matches_only_the_projects_bundle_of_the_attempt() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies");
    let pool = pool_on(&db);
    let blobs = PgBlobs::new(pool.clone());
    let bundle = digest(b"a changes bundle");
    let other = digest(b"another blob");
    blobs
        .put(&bundle, b"a changes bundle")
        .await
        .expect("the bundle's bytes are stored");
    blobs
        .put(&other, b"another blob")
        .await
        .expect("the other bytes are stored");
    insert_record(&pool, &bundle, PROJECT, "bundle", ATTEMPT, 1).await;
    insert_record(&pool, &other, PROJECT, "handoff", ATTEMPT, 2).await;

    let records = PgBundleRecords::new(pool);
    let project = ProjectId(PROJECT.to_owned());
    let put_by = |project: ProjectId, sha256: String, attempt: &'static str| {
        let records = &records;
        async move {
            records
                .put_by(&project, &sha256, attempt)
                .await
                .expect("the lookup answers")
        }
    };
    assert!(put_by(project.clone(), bundle.clone(), ATTEMPT).await);
    // Another project, another attempt, another sha256, and a record that is not a bundle.
    assert!(!put_by(ProjectId("other".to_owned()), bundle.clone(), ATTEMPT).await);
    assert!(!put_by(project.clone(), bundle.clone(), "attempt-2").await);
    assert!(!put_by(project.clone(), digest(b"never put"), ATTEMPT).await);
    assert!(!put_by(project, other, ATTEMPT).await);
}
