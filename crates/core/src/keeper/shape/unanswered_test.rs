//! [`PgHeadShapes`] against a server that never answers: a record and a chain read each end with
//! [`HeadShapesError::Unanswered`] at the queue's statement limit and close their connection, and
//! only the unanswered record may have happened.
//!
//! The queue has a lock wait of 100 ms and a margin of 200 ms, so a statement limit of 300 ms,
//! on the real timer.

use std::time::{Duration, Instant};

use mintswarm_domain::ids::{ProjectId, RevId};

use super::{HeadShape, HeadShapes, HeadShapesError, PgHeadShapes};
use crate::queue::{LOCK_IDLE_DEFAULT, PgJobQueue};
use crate::testing::pg::silent::{GREETING, bounded, pool, silent_server};

/// The queue's lock wait.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// A store against a server that never answers, through a queue with the short limits, the
/// queue and the server.
async fn silent_store() -> (
    PgHeadShapes,
    PgJobQueue,
    crate::testing::pg::silent::SilentServer,
) {
    let server = silent_server(GREETING).await;
    let queue = PgJobQueue::new(pool(server.config()))
        .with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT);
    let store = PgHeadShapes::new(queue.clone(), ProjectId("p".to_owned()));
    (store, queue, server)
}

#[tokio::test]
async fn an_unanswered_record_ends_at_the_limit_and_may_have_happened() {
    let (store, queue, _server) = silent_store().await;
    let sent = Instant::now();
    let ended = bounded(store.record(HeadShape {
        repository: "mintswarm/mintswarm".to_owned(),
        branch: "mintswarm/1-shape".to_owned(),
        head: "b".repeat(40),
        previous_head: "a".repeat(40),
        shape_kept: true,
    }))
    .await;
    let took = sent.elapsed();
    let Err(error @ HeadShapesError::Unanswered(_)) = ended else {
        panic!("{ended:?}");
    };
    assert!(error.may_have_committed(), "{error:?}");
    assert!(error.to_string().contains("may have happened"), "{error}");
    assert!(took >= STATEMENT_LIMIT, "{took:?}");
    assert!(took <= STATEMENT_LIMIT + SLACK, "{took:?}");
    assert_eq!(queue.pool().status().size, 0);
}

#[tokio::test]
async fn an_unanswered_chain_read_ends_at_the_limit() {
    let (store, queue, _server) = silent_store().await;
    let head = RevId("b".repeat(40));
    let sent = Instant::now();
    let ended = bounded(store.kept_chain("mintswarm/mintswarm", "mintswarm/1-shape", &head)).await;
    let took = sent.elapsed();
    let Err(error @ HeadShapesError::Unanswered(_)) = ended else {
        panic!("{ended:?}");
    };
    assert!(!error.may_have_committed(), "{error:?}");
    assert!(took >= STATEMENT_LIMIT, "{took:?}");
    assert!(took <= STATEMENT_LIMIT + SLACK, "{took:?}");
    assert_eq!(queue.pool().status().size, 0);
}
