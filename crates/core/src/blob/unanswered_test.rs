//! [`PgBlobs`] against a server that never answers: each call ends with
//! [`PgBlobError::Unanswered`] at its limit and closes its connection, the put and the read at the
//! longer limit and the presence check at the statement limit, and an unanswered put may have
//! stored its bytes.
//!
//! The store has a lock wait of 100 ms and a margin of 200 ms, so a statement limit of 300 ms,
//! and a longer limit of 1 s, on the real timer.

use std::time::{Duration, Instant};

use mintswarm_rules::binding::digest;

use super::{BlobStore, PgBlobError, PgBlobs, PutError};
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds, Unanswered};
use crate::testing::pg::silent::{GREETING, bounded, pool, silent_server};

/// The store's lock wait.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// Its longer limit, for a put and a read.
const LONG_LIMIT: Duration = Duration::from_secs(1);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The bytes put.
const BYTES: &[u8] = b"a stored document";

/// The short bounds of the store.
fn short_bounds() -> LockBounds {
    LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT)
        .with_long_answer_limit(LONG_LIMIT)
}

/// A store against a server that never answers, with the short bounds, and the server.
async fn silent_store() -> (PgBlobs, crate::testing::pg::silent::SilentServer) {
    let server = silent_server(GREETING).await;
    let store = PgBlobs::new(pool(server.config())).with_bounds(short_bounds());
    (store, server)
}

#[tokio::test]
async fn an_unanswered_presence_check_ends_at_the_statement_limit() {
    let (store, _server) = silent_store().await;
    let sent = Instant::now();
    let ended = bounded(store.contains(&digest(BYTES))).await;
    let took = sent.elapsed();
    let Err(PgBlobError::Unanswered(Unanswered::Statement(_))) = ended else {
        panic!("{ended:?}");
    };
    assert!(took >= STATEMENT_LIMIT, "{took:?}");
    assert!(took < LONG_LIMIT, "{took:?}");
    assert!(took <= STATEMENT_LIMIT + SLACK, "{took:?}");
    assert_eq!(store.pool.status().size, 0);
}

#[tokio::test]
async fn an_unanswered_read_ends_at_the_longer_limit() {
    let (store, _server) = silent_store().await;
    let sent = Instant::now();
    let ended = bounded(store.get(&digest(BYTES))).await;
    let took = sent.elapsed();
    let Err(error @ PgBlobError::Unanswered(_)) = ended else {
        panic!("{ended:?}");
    };
    assert!(!error.may_have_committed(), "{error:?}");
    assert!(took >= LONG_LIMIT, "{took:?}");
    assert!(took <= LONG_LIMIT + SLACK, "{took:?}");
    assert_eq!(store.pool.status().size, 0);
}

#[tokio::test]
async fn an_unanswered_put_ends_at_the_longer_limit_and_may_have_happened() {
    let (store, _server) = silent_store().await;
    let sent = Instant::now();
    let ended = bounded(store.put(&digest(BYTES), BYTES)).await;
    let took = sent.elapsed();
    let Err(PutError::Store(error @ PgBlobError::Unanswered(_))) = ended else {
        panic!("{ended:?}");
    };
    assert!(error.may_have_committed(), "{error:?}");
    assert!(error.to_string().contains("may have happened"), "{error}");
    assert!(took >= LONG_LIMIT, "{took:?}");
    assert!(took <= LONG_LIMIT + SLACK, "{took:?}");
    assert_eq!(store.pool.status().size, 0);
}
