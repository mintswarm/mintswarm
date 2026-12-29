//! [`PgFacts::append_in`] in the caller's transaction: a waiting append gets later feed ids, a
//! rolled-back append leaves the head and the table, the READ COMMITTED check, and the lock
//! order, under which transactions that lock a row, take the queue's lock or append facts alone
//! run together without deadlock.

use std::collections::BTreeSet;
use std::time::Duration;

use deadpool_postgres::Pool;
use mintswarm_proto::otlp::{self, Export, Origin};
use mintswarm_proto::test_fixtures::JOURNAL_LINES;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::{PgFacts, PgFactsError};
use crate::job_log::{JobEvents, NewEvent, PgJobLog, Source};
use crate::limited::LimitedTx;
use crate::migrations;
use crate::queue::{LockBounds, PgJobQueue, TxError};
use crate::testing::pg::silent::pool;
use crate::testing::pg::{self, TestDatabase};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

/// The lock wait of every transaction of the deadlock test.
const LOCK_WAIT: Duration = Duration::from_secs(5);

/// The isolation level the store refuses.
const REPEATABLE_READ: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ";

/// The rounds each shape of the deadlock test runs.
const ROUNDS: usize = 20;

/// A migrated database and an admin connection.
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

/// A READ COMMITTED transaction on a connection of `pool` that waits at most `lock_wait` for a
/// lock.
async fn begin(pool: &Pool, lock_wait: Duration) -> LimitedTx {
    let object = pool.get().await.expect("the database accepts connections");
    let bounds = LockBounds::new(lock_wait, Duration::from_secs(30));
    LimitedTx::begin(object, &bounds.tx_limits(false))
        .await
        .expect("a transaction")
}

/// A record no other call of the test appends: the first golden log line's fact, written by an
/// origin with a fresh `service.instance.id`. Every such record decodes to the same fact, while
/// its bytes and hash differ.
fn record() -> Export {
    let line = JOURNAL_LINES
        .lines()
        .find(|line| line.starts_with(r#"{"resourceLogs""#))
        .expect("the golden lines hold a log record");
    let fact = otlp::decode_line(line).expect("a golden line decodes");
    let origin = Origin {
        service_name: "mintswarm-test".into(),
        service_version: "0.1.0".into(),
        instance_id: Uuid::now_v7().to_string(),
        host_name: "host.example".into(),
    };
    otlp::encode(&fact, &origin).expect("a golden fact encodes")
}

fn records(count: usize) -> Vec<Export> {
    (0..count).map(|_| record()).collect()
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(admin: &Client, sql: &str) -> T {
    admin
        .query_one(sql, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn rows(admin: &Client) -> i64 {
    scalar(admin, "SELECT count(*) FROM mintswarm.facts").await
}

async fn head(admin: &Client) -> Option<Uuid> {
    scalar(admin, "SELECT feed_id FROM mintswarm.facts_head").await
}

/// The feed id each stored row of `exports` got.
async fn ids_of(admin: &Client, exports: &[Export]) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for export in exports {
        let hash = otlp::sha256(&otlp::to_bytes(export)).to_vec();
        let row = admin
            .query_one(
                "SELECT feed_id FROM mintswarm.facts WHERE sha256 = $1",
                &[&hash],
            )
            .await
            .expect("the record is stored");
        ids.push(row.get(0));
    }
    ids
}

/// Waits until a session of the test database waits on a lock.
async fn until_waiting(admin: &Client) {
    tokio::time::timeout(DEADLINE, async {
        loop {
            let waiting: i64 = scalar(
                admin,
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await;
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the second append waits on a lock");
}

#[tokio::test]
async fn a_waiting_append_gets_later_feed_ids() {
    let (db, admin) = setup().await;
    let own = pool(db.config());
    let first = records(2);
    let tx = begin(&own, LOCK_WAIT).await;
    let appended = PgFacts::append_in(tx.client(), &first).await.unwrap();
    assert_eq!(appended.stored, 2);
    let facts = PgFacts::new(pool(db.config()));
    let second = records(2);
    let sent = second.clone();
    let waiting = tokio::spawn(async move { facts.append(&sent).await });
    until_waiting(&admin).await;
    assert!(
        !waiting.is_finished(),
        "the second append waits on the head"
    );
    tx.commit().await.unwrap();
    let appended = tokio::time::timeout(DEADLINE, waiting)
        .await
        .expect("the second append ends")
        .unwrap()
        .unwrap();
    assert_eq!(appended.stored, 2);
    let first = ids_of(&admin, &first).await;
    let second = ids_of(&admin, &second).await;
    let last_first = first.iter().max().unwrap();
    assert!(
        second.iter().all(|id| id > last_first),
        "{first:?} {second:?}"
    );
    assert_eq!(head(&admin).await, second.iter().max().copied());
}

#[tokio::test]
async fn a_rolled_back_append_leaves_the_head_and_the_table() {
    let (db, admin) = setup().await;
    let facts = PgFacts::new(pool(db.config()));
    let kept = records(1);
    facts.append(&kept).await.unwrap();
    let kept_head = head(&admin).await;
    assert_eq!(kept_head, ids_of(&admin, &kept).await.first().copied());
    let own = pool(db.config());
    let tx = begin(&own, LOCK_WAIT).await;
    let appended = PgFacts::append_in(tx.client(), &records(3)).await.unwrap();
    assert_eq!(appended.stored, 3);
    tx.rollback().await.unwrap();
    assert_eq!(head(&admin).await, kept_head);
    assert_eq!(rows(&admin).await, 1);
}

#[tokio::test]
async fn append_in_refuses_repeatable_read() {
    let (db, admin) = setup().await;
    let own = pool(db.config());
    let object = own.get().await.expect("the database accepts connections");
    let tx = LimitedTx::begin_with(
        object,
        &LockBounds::default().tx_limits(false),
        REPEATABLE_READ,
    )
    .await
    .unwrap();
    let refused = PgFacts::append_in(tx.client(), &records(1)).await;
    assert!(
        matches!(&refused, Err(PgFactsError::Isolation { found }) if found == "repeatable read"),
        "{refused:?}"
    );
    tx.commit().await.unwrap();
    assert_eq!(rows(&admin).await, 0);
    assert_eq!(head(&admin).await, None);
}

/// A plane event of job `job_id`.
fn plane_event(job_id: i64) -> NewEvent {
    NewEvent {
        job_id: Some(job_id),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: "k".into(),
        body: Vec::new(),
        runner_job: None,
    }
}

/// Holds the locks it has a little, so the shapes overlap.
async fn pause(client: &crate::queue::LimitedClient) {
    client
        .batch_execute("SELECT pg_sleep(0.01)")
        .await
        .expect("the database sleeps");
}

const LOCK_ROW: &str = "SELECT id FROM public.contended WHERE id = 1 FOR UPDATE";

/// Shape A: a row lock, then facts, then a job-log row, in a [`LimitedTx`].
async fn row_then_facts_then_log(pool: &Pool) {
    let tx = begin(pool, LOCK_WAIT).await;
    tx.query_one(LOCK_ROW, &[])
        .await
        .expect("the row is locked");
    pause(tx.client()).await;
    let appended = PgFacts::append_in(tx.client(), &records(1))
        .await
        .expect("the facts append");
    assert_eq!(appended.stored, 1);
    pause(tx.client()).await;
    PgJobLog::append_in(&tx, plane_event(1))
        .await
        .expect("the job log appends");
    tx.commit().await.expect("shape A commits");
}

/// Shape B: the queue's lock, the same row, then facts, then a job-log row, in a locked
/// transaction of the job queue.
async fn queue_then_row_then_facts_then_log(queue: &PgJobQueue) {
    let tx = queue.begin_locked().await.expect("the queue lock is taken");
    let result = async {
        let client = tx.client();
        client.query_one(LOCK_ROW, &[]).await?;
        pause(client).await;
        let appended = PgFacts::append_in(client, &records(1))
            .await
            .map_err(|error| TxError::LogId(error.to_string()))?;
        assert_eq!(appended.stored, 1);
        pause(client).await;
        let events = JobEvents {
            job_id: 2,
            project_id: None,
            issue: None,
            attempt: None,
            lease_epoch: None,
            events: vec![("k".into(), Vec::new())],
        };
        PgJobLog::append_plane_in(client, &events).await?;
        Ok::<_, TxError>(())
    }
    .await;
    tx.finish(result).await.expect("shape B commits");
}

/// Shape C: facts alone, in the store's own transaction.
async fn facts_alone(facts: &PgFacts) {
    let appended = facts.append(&records(1)).await.expect("shape C commits");
    assert_eq!(appended.stored, 1);
}

#[tokio::test]
async fn row_locks_queue_lock_and_facts_alone_run_without_deadlock() {
    let (db, admin) = setup().await;
    admin
        .batch_execute(
            "CREATE TABLE public.contended (id int PRIMARY KEY); \
             INSERT INTO public.contended (id) VALUES (1)",
        )
        .await
        .expect("the contended row is stored");
    let shape_a = pool(db.config());
    let queue =
        PgJobQueue::new(pool(db.config())).with_lock_bounds(LOCK_WAIT, Duration::from_secs(30));
    let facts = PgFacts::new(pool(db.config())).with_lock_wait(LOCK_WAIT);
    let a = async {
        for _ in 0..ROUNDS {
            row_then_facts_then_log(&shape_a).await;
        }
    };
    let b = async {
        for _ in 0..ROUNDS {
            queue_then_row_then_facts_then_log(&queue).await;
        }
    };
    let c = async {
        for _ in 0..ROUNDS {
            facts_alone(&facts).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), async { tokio::join!(a, b, c) })
        .await
        .expect("every shape ends");
    let shapes = i64::try_from(ROUNDS).unwrap();
    assert_eq!(rows(&admin).await, 3 * shapes);
    let logged: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log").await;
    assert_eq!(logged, 2 * shapes);
    let ids: BTreeSet<Uuid> = admin
        .query("SELECT feed_id FROM mintswarm.facts", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(head(&admin).await, ids.last().copied());
}
