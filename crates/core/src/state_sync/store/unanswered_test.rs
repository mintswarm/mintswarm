//! [`PgCheckpoints`] against a server that never answers: a load and an advance each end with
//! [`PgCheckpointError::Unanswered`] at the statement limit and close their connection, and an
//! unanswered advance may have stored the checkpoint.
//!
//! The store has a lock wait of 100 ms and a margin of 200 ms, so a statement limit of 300 ms,
//! on the real timer.

use std::time::{Duration, Instant};

use super::{CheckpointStore, PgCheckpointError, PgCheckpoints};
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds, Unanswered};
use crate::testing::pg::silent::{GREETING, bounded, pool, silent_server};

/// The store's lock wait.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The repository whose checkpoint is read and advanced.
const REPOSITORY: &str = "mintswarm/mintswarm";

/// A store against a server that never answers, with the short limits, and the server.
async fn silent_store() -> (PgCheckpoints, crate::testing::pg::silent::SilentServer) {
    let server = silent_server(GREETING).await;
    let store = PgCheckpoints::new(pool(server.config())).with_bounds(
        LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT)
            .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT),
    );
    (store, server)
}

#[tokio::test]
async fn an_unanswered_load_ends_at_the_limit() {
    let (store, _server) = silent_store().await;
    let sent = Instant::now();
    let ended = bounded(store.load(REPOSITORY)).await;
    let took = sent.elapsed();
    let Err(PgCheckpointError::Unanswered(Unanswered::Statement(_))) = ended else {
        panic!("{ended:?}");
    };
    assert!(took >= STATEMENT_LIMIT, "{took:?}");
    assert!(took <= STATEMENT_LIMIT + SLACK, "{took:?}");
    assert_eq!(store.pool.status().size, 0);
}

#[tokio::test]
async fn an_unanswered_advance_ends_at_the_limit_and_may_have_happened() {
    let (store, _server) = silent_store().await;
    let sent = Instant::now();
    let ended = bounded(store.advance(REPOSITORY, "2026-12-22T00:00:00Z")).await;
    let took = sent.elapsed();
    let Err(error) = ended else {
        panic!("{ended:?}");
    };
    assert!(error.may_have_committed(), "{error:?}");
    assert!(
        <PgCheckpoints as CheckpointStore>::may_have_committed(&error),
        "{error:?}"
    );
    assert!(error.to_string().contains("may have happened"), "{error}");
    assert!(took >= STATEMENT_LIMIT, "{took:?}");
    assert!(took <= STATEMENT_LIMIT + SLACK, "{took:?}");
    assert_eq!(store.pool.status().size, 0);
}
