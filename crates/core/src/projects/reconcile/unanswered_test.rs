//! The reconciliation against a database that stops answering: it ends with a typed error, its
//! connection is not returned to the pool, and a commit with no answer may have happened.

use std::time::Duration;

use super::{ReconcileError, reconcile_within};
use crate::limited::{AnswerLimit, TxLimits};
use crate::migrations;
use crate::queue::LOCK_WAIT_DEFAULT;
use crate::testing::pg::silent::{Last, Relay, bounded, pool};
use crate::testing::{pg, project};

/// What the startup message of every connection holds, which arms the relay at once.
const STARTUP: &str = "user";

/// What the reads of `project_repositories` hold, the first of them before any write.
const REPOSITORIES: &str = "mintswarm.project_repositories";

/// Reconciles one valid record behind a relay that goes silent on `trigger` once `arming` was
/// sent, and gives the error and the pool's size after it.
async fn reconciled_behind(arming: &'static str, trigger: &'static str) -> (ReconcileError, usize) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let relay = Relay::start(db.config(), arming, trigger, Last::Passed).await;
    let pool = pool(relay.config());
    let limits = TxLimits::new(
        LOCK_WAIT_DEFAULT,
        AnswerLimit::new(Duration::from_secs(30)).with_silence(relay.silence()),
    );
    let records = [project::record(
        "acme",
        &[("acme/widgets", "main")],
        "acme/tracker",
    )];
    let reconciled = bounded(reconcile_within(&pool, &records, &limits)).await;
    let Err(error) = reconciled else {
        panic!("{trigger}: the relay goes silent");
    };
    (error, pool.status().size)
}

#[tokio::test]
async fn an_unanswered_read_fails_and_closes_the_connection() {
    let (error, size) = reconciled_behind(STARTUP, REPOSITORIES).await;
    assert!(matches!(error, ReconcileError::Unanswered(_)), "{error:?}");
    assert!(!error.may_have_committed(), "{error:?}");
    assert_eq!(size, 0);
}

#[tokio::test]
async fn an_unanswered_commit_may_have_happened_and_closes_the_connection() {
    let (error, size) = reconciled_behind(REPOSITORIES, "COMMIT").await;
    assert!(matches!(error, ReconcileError::Unanswered(_)), "{error:?}");
    assert!(error.may_have_committed(), "{error:?}");
    assert_eq!(size, 0);
}
