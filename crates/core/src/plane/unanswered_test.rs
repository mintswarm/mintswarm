//! The open of the job queue tries again after a schema check that got no answer.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::wait_for_schema;
use crate::migrations;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::testing::pg;
use crate::testing::pg::silent::{Last, Relay, bounded, pool};

/// What the startup message of every connection holds, which arms the relay at once.
const STARTUP: &str = "user";

/// What only the schema check holds.
const SCHEMA_CHECK: &str = "conname = 'jobs_scope'";

#[tokio::test]
async fn the_open_tries_again_after_an_unanswered_schema_check() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let relay = Relay::start(db.config(), STARTUP, SCHEMA_CHECK, Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let opened = bounded(wait_for_schema(
        queue,
        Duration::from_millis(50),
        move |error: &PgJobQueueError| {
            let unanswered = matches!(
                error,
                PgJobQueueError::Unanswered(missing) if !missing.may_have_committed()
            );
            sink.lock().expect("unpoisoned").push(unanswered);
        },
    ))
    .await;
    assert_eq!(*reports.lock().expect("unpoisoned"), vec![true]);
    bounded(opened.schema_ready())
        .await
        .expect("the queue answers");
    assert_eq!(opened.pool().status().size, 1);
}
