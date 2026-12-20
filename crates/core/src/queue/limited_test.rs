//! The answer limit of [`LockedTx`] and [`Snapshot`] against a server that never answers and a
//! [`Relay`] that stops answering half-way: which error each missing answer gives, that the
//! connection leaves the pool, that nothing is sent afterwards, and what became of a commit.
//!
//! Through a relay every ordinary statement has the default limit of 30 s; the relay's signal ends
//! the one wait that can have no answer. Only the server that never answers is met with a short
//! limit on the real timer, since its first statement is already the one without an answer.

use std::time::{Duration, Instant};

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::item_dag::ItemKey;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

use super::{
    JOB_QUEUE_LOCK_KEY, LOCK_IDLE_DEFAULT, LockBounds, LockedTx, PgJobQueue, PgJobQueueError,
    Snapshot, TxError, Unanswered, sql,
};
use crate::item_dag::{ItemDag, LockedItems, TrackedItems, TrackedItemsError};
use crate::migrations;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};

/// The write of a test's locked transaction, which also arms the relay.
const WRITE: &str = "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
     VALUES ('written', 'written', 1, 1)";

/// A statement the relay goes silent on.
const READ: &str = "SELECT count(*) FROM mintswarm.projects";

/// A migrated database and a connection to it that no relay stands before.
async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    (db, admin)
}

/// The queue behind `relay`, with the default limits, whose waits in flight end once the relay
/// has gone silent.
fn queue_behind(relay: &Relay) -> PgJobQueue {
    PgJobQueue::new(pool(relay.config())).with_silence(relay.silence())
}

/// How many connections the pool of `queue` holds.
fn pooled(queue: &PgJobQueue) -> usize {
    queue.pool().status().size
}

/// Whether [`WRITE`] was committed, read under the queue's lock, so after the transaction that
/// wrote it has ended.
async fn written(admin: &Client) -> bool {
    admin
        .batch_execute("BEGIN")
        .await
        .expect("a transaction begins");
    admin
        .execute(sql::LOCK, &[&JOB_QUEUE_LOCK_KEY])
        .await
        .expect("the lock is free once the other transaction has ended");
    let written = admin
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM mintswarm.projects WHERE project_id = 'written')",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0);
    admin.batch_execute("ROLLBACK").await.expect("it ends");
    written
}

/// A locked transaction behind `relay` that has written [`WRITE`].
async fn begun(queue: &PgJobQueue) -> LockedTx {
    let tx = queue.begin_locked().await.expect("the relay still answers");
    tx.execute(WRITE, &[])
        .await
        .expect("the relay still answers");
    tx
}

#[tokio::test]
async fn a_server_that_never_answers_ends_both_transactions_at_the_limit() {
    let margin = Duration::from_secs(1);
    let wait = Duration::from_millis(100);
    let bounds = LockBounds::new(wait, LOCK_IDLE_DEFAULT).with_answer_margin(margin);
    for locked in [true, false] {
        let server = silent_server(GREETING).await;
        let pool = pool(server.config());
        let sent = Instant::now();
        let begun = bounded(async {
            if locked {
                LockedTx::begin(&pool, &bounds).await.err()
            } else {
                Snapshot::begin(&pool, &bounds).await.err()
            }
        })
        .await;
        assert!(
            matches!(
                begun,
                Some(TxError::Unanswered(Unanswered::Statement(limit))) if limit == wait + margin
            ),
            "{begun:?}"
        );
        assert!(sent.elapsed() >= wait + margin, "{:?}", sent.elapsed());
        assert_eq!(pool.status().size, 0);
        let heard = bounded(server.heard()).await;
        assert_eq!(heard.messages.len(), 1, "{heard:?}");
        assert!(heard.messages[0].contains("BEGIN"), "{heard:?}");
    }
}

#[tokio::test]
async fn an_unanswered_commit_may_have_happened() {
    for (last, quiet) in [
        (Last::Passed, false),
        (Last::Passed, true),
        (Last::Held, false),
        (Last::Closed, false),
    ] {
        let (db, admin) = setup().await;
        let relay = Relay::start(db.config(), WRITE, sql::COMMIT, last).await;
        let queue = queue_behind(&relay);
        bounded(async {
            let tx = begun(&queue).await;
            let ended = if quiet {
                tx.commit_quiet().await
            } else {
                tx.commit().await
            };
            let Err(TxError::Unanswered(error)) = ended else {
                panic!("{last:?}: {ended:?}");
            };
            assert!(error.may_have_committed(), "{last:?}: {error:?}");
            assert!(error.to_string().contains("may have happened"), "{error}");
            assert_eq!(pooled(&queue), 0, "{last:?}");
            assert_eq!(written(&admin).await, last != Last::Held, "{last:?}");
            if last != Last::Closed {
                assert_eq!(relay.heard().await.messages, Vec::<String>::new());
            }
            // The pool opens a new connection, which answers.
            let tx = queue.begin_locked().await.expect("the relay answers again");
            tx.rollback().await.expect("the relay answers again");
            assert_eq!(pooled(&queue), 1, "{last:?}");
        })
        .await;
    }
}

#[tokio::test]
async fn an_unanswered_statement_or_rollback_committed_nothing() {
    for trigger in [READ, sql::ROLLBACK] {
        let (db, admin) = setup().await;
        let relay = Relay::start(db.config(), WRITE, trigger, Last::Passed).await;
        let queue = queue_behind(&relay);
        bounded(async {
            let tx = begun(&queue).await;
            let ended = if trigger == READ {
                let read = tx.query(READ, &[]).await.map(|_| ());
                tx.finish(read).await
            } else {
                tx.rollback().await
            };
            assert!(
                matches!(ended, Err(TxError::Unanswered(Unanswered::Statement(_)))),
                "{trigger}: {ended:?}"
            );
            assert_eq!(pooled(&queue), 0, "{trigger}");
            assert_eq!(relay.heard().await.messages, Vec::<String>::new());
            assert!(!written(&admin).await, "{trigger}");
        })
        .await;
    }
}

#[tokio::test]
async fn an_unanswered_snapshot_read_or_rollback_ends_it() {
    for trigger in [READ, sql::ROLLBACK] {
        let (db, _) = setup().await;
        let relay = Relay::start(db.config(), sql::SNAPSHOT_BEGIN, trigger, Last::Held).await;
        let queue = queue_behind(&relay);
        bounded(async {
            let snapshot = queue
                .begin_snapshot()
                .await
                .expect("the relay still answers");
            let read = snapshot.client().query(READ, &[]).await;
            assert_eq!(read.is_ok(), trigger != READ, "{read:?}");
            let ended = snapshot.end(read.map(|_| ()).map_err(TxError::from)).await;
            assert!(
                matches!(ended, Err(TxError::Unanswered(Unanswered::Statement(_)))),
                "{trigger}: {ended:?}"
            );
            assert_eq!(pooled(&queue), 0, "{trigger}");
        })
        .await;
    }
}

#[tokio::test]
async fn a_commit_after_an_ignored_missing_answer_is_never_sent() {
    let (db, admin) = setup().await;
    let relay = Relay::start(db.config(), WRITE, READ, Last::Passed).await;
    let queue = queue_behind(&relay);
    bounded(async {
        let tx = begun(&queue).await;
        tx.query(READ, &[])
            .await
            .expect_err("the relay is silent now");
        // The caller goes on as if the statement had been answered.
        let ended = tx.commit().await;
        assert!(
            matches!(ended, Err(TxError::Unanswered(Unanswered::Statement(_)))),
            "{ended:?}"
        );
        assert_eq!(pooled(&queue), 0);
        assert_eq!(relay.heard().await.messages, Vec::<String>::new());
        assert!(!written(&admin).await);
    })
    .await;
}

#[tokio::test]
async fn the_items_transaction_is_aborted_by_a_missing_answer() {
    let (db, _) = setup().await;
    let relay = Relay::start(
        db.config(),
        sql::LOCK,
        "FROM mintswarm.item_dag_nodes",
        Last::Passed,
    )
    .await;
    let queue = queue_behind(&relay);
    bounded(async {
        let mut items = queue
            .item_dag()
            .begin()
            .await
            .expect("the relay still answers");
        let key = ItemKey::new(ProjectId("p".to_owned()), "o/a", IssueNumber(1));
        let read = items.item(&key).await;
        assert!(
            matches!(
                read,
                Err(TrackedItemsError::Unanswered(Unanswered::Statement(_)))
            ),
            "{read:?}"
        );
        let ended = items.commit().await;
        assert!(
            matches!(ended, Err(TrackedItemsError::Aborted)),
            "{ended:?}"
        );
        assert_eq!(pooled(&queue), 0);
        assert_eq!(relay.heard().await.messages, Vec::<String>::new());
    })
    .await;
}

#[tokio::test]
async fn a_transaction_dropped_while_it_waits_leaves_the_pool() {
    let (db, admin) = setup().await;
    let relay = Relay::start(db.config(), WRITE, sql::COMMIT, Last::Held).await;
    // The limit is the full one and no signal ends it, so only the drop can end the wait.
    let queue = PgJobQueue::new(pool(relay.config()));
    bounded(async {
        let silence = relay.silence();
        let silent = silence.notified();
        let tx = begun(&queue).await;
        tokio::select! {
            ended = tx.commit() => panic!("the commit was answered: {ended:?}"),
            () = silent => {}
        }
        assert_eq!(pooled(&queue), 0);
        assert!(!written(&admin).await);
    })
    .await;
}

#[tokio::test]
async fn a_lock_wait_that_runs_out_is_still_the_servers_error() {
    let (db, admin) = setup().await;
    let queue = PgJobQueue::new(pool(db.config()))
        .with_lock_bounds(Duration::from_millis(100), LOCK_IDLE_DEFAULT);
    bounded(async {
        admin
            .execute("SELECT pg_advisory_lock($1)", &[&JOB_QUEUE_LOCK_KEY])
            .await
            .expect("the lock is free");
        let refused = queue.begin_locked().await.err();
        assert!(
            matches!(refused, Some(PgJobQueueError::Lock(_))),
            "{refused:?}"
        );
        assert_eq!(pooled(&queue), 1, "the session is healthy");
    })
    .await;
}

#[tokio::test]
async fn a_commit_the_server_refuses_is_the_servers_error() {
    let (db, _) = setup().await;
    let queue = PgJobQueue::new(pool(db.config()));
    bounded(async {
        let tx = queue.begin_locked().await.expect("the queue answers");
        tx.batch(
            "CREATE TEMP TABLE once (n int UNIQUE DEFERRABLE INITIALLY DEFERRED) ON COMMIT DROP; \
             INSERT INTO once VALUES (1), (1)",
        )
        .await
        .expect("the constraint waits for the commit");
        let ended = tx.commit().await;
        assert!(
            matches!(
                &ended,
                Err(TxError::Postgres(error)) if error.code() == Some(&SqlState::UNIQUE_VIOLATION)
            ),
            "{ended:?}"
        );
    })
    .await;
}
