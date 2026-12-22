//! The Control API's read of a stored document against a server that never answers: the blob
//! read ends at the queue's longer limit with [`PgRunsError::Unanswered`], which the Control API
//! reads as unavailable, and closes its connection.
//!
//! The queue has a lock wait of 100 ms, a margin of 200 ms and a longer limit of 1 s, on the real
//! timer.

use std::time::{Duration, Instant};

use mintswarm_rules::binding::digest;

use super::ReviewLogReads;
use crate::queue::{LOCK_IDLE_DEFAULT, PgJobQueue};
use crate::runs::PgRunsError;
use crate::testing::pg::silent::{GREETING, bounded, pool, silent_server};

/// The queue's lock wait.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its margin.
const MARGIN: Duration = Duration::from_millis(200);

/// Its longer limit, which the blob read takes.
const LONG_LIMIT: Duration = Duration::from_secs(1);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

#[tokio::test]
async fn an_unanswered_document_read_is_a_missing_answer() {
    let server = silent_server(GREETING).await;
    let queue = PgJobQueue::new(pool(server.config()))
        .with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(MARGIN)
        .with_long_answer_limit(LONG_LIMIT);
    let sent = Instant::now();
    let read = bounded(queue.stored_document(&digest(b"a review round"))).await;
    let took = sent.elapsed();
    let Err(PgRunsError::Unanswered(_)) = read else {
        panic!("{read:?}");
    };
    assert!(took <= LONG_LIMIT + SLACK, "{took:?}");
    assert_eq!(queue.pool().status().size, 0);
}
