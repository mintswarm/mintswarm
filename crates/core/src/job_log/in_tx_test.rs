//! [`PgJobLog::append_in`] and [`PgJobLog::mark_handled_in`] in the caller's [`LimitedTx`]: a
//! waiting append gets a later `item_seq`, a rolled-back append leaves the head, the READ
//! COMMITTED check, the watermark that never covers a rolled-back event, values refused before
//! any statement runs, and `NOTIFY msw_job_log` on commit only.

use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_domain::ids::{AttemptId, IssueNumber, LeaseEpoch, ProjectId, RunnerId};
use tokio::sync::mpsc;
use tokio_postgres::{AsyncMessage, Client, NoTls};
use uuid::Uuid;

use super::{Appended, NewEvent, Notification, PgJobLog, PgJobLogError, Source};
use crate::limited::LimitedTx;
use crate::migrations;
use crate::queue::LockBounds;
use crate::testing::pg::silent::pool;
use crate::testing::pg::{self, TestDatabase};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

/// How long a listener waits for a notification that must not come.
const QUIET: Duration = Duration::from_millis(500);

/// The isolation level the log refuses.
const REPEATABLE_READ: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ";

async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A migrated database and an admin connection.
async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    (db, admin)
}

/// A log on a pool of its own, so each is a separate instance's.
fn log_on(db: &TestDatabase) -> PgJobLog {
    PgJobLog::new(pool(db.config()))
}

/// A READ COMMITTED transaction on a connection of `pool`, with the default limits.
async fn begin(pool: &Pool) -> LimitedTx {
    let object = pool.get().await.expect("the database accepts connections");
    LimitedTx::begin(object, &LockBounds::default().tx_limits(false))
        .await
        .expect("a transaction")
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(admin: &Client, sql: &str) -> T {
    admin
        .query_one(sql, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn rows(admin: &Client) -> i64 {
    scalar(admin, "SELECT count(*) FROM mintswarm.job_log").await
}

async fn head(admin: &Client) -> Option<Uuid> {
    scalar(admin, "SELECT item_seq FROM mintswarm.job_log_head").await
}

/// A runner's event for job `job_id`, attempt `attempt`, at outbox position `seq` of `epoch`.
fn runner_event(job_id: i64, attempt: &str, runner: &str, epoch: &str, seq: u64) -> NewEvent {
    NewEvent {
        job_id: Some(job_id),
        project_id: Some(ProjectId("p".into())),
        issue: Some(IssueNumber(7)),
        attempt: Some(AttemptId(attempt.into())),
        lease_epoch: Some(LeaseEpoch(1)),
        source: Source::Runner {
            runner_id: RunnerId(runner.into()),
            outbox_epoch: epoch.into(),
            runner_seq: seq,
        },
        at: Some(SystemTime::now()),
        kind: "progress".into(),
        body: b"{}".to_vec(),
        runner_job: None,
    }
}

/// A plane event of `kind` for job `job_id`, attempt `attempt`.
fn plane_event(job_id: i64, attempt: Option<&str>, kind: &str) -> NewEvent {
    NewEvent {
        job_id: Some(job_id),
        project_id: None,
        issue: None,
        attempt: attempt.map(|a| AttemptId(a.into())),
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: kind.into(),
        body: Vec::new(),
        runner_job: None,
    }
}

/// A connection listening on `msw_job_log`, with its notifications on the receiver.
async fn listener(db: &TestDatabase) -> (Client, mpsc::UnboundedReceiver<Notification>) {
    let (client, mut connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    let (send, receive) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(message) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            if let Ok(AsyncMessage::Notification(note)) = message
                && note.channel() == "msw_job_log"
            {
                let parsed = Notification::parse(note.payload()).expect("a valid payload");
                if send.send(parsed).is_err() {
                    return;
                }
            }
        }
    });
    client
        .batch_execute("LISTEN msw_job_log")
        .await
        .expect("the listener listens");
    (client, receive)
}

/// The next notification, within [`DEADLINE`].
async fn next(receive: &mut mpsc::UnboundedReceiver<Notification>) -> Notification {
    tokio::time::timeout(DEADLINE, receive.recv())
        .await
        .expect("a notification within the deadline")
        .expect("the listener runs")
}

/// Asserts no notification arrives within [`QUIET`].
async fn quiet(receive: &mut mpsc::UnboundedReceiver<Notification>) {
    if let Ok(Some(note)) = tokio::time::timeout(QUIET, receive.recv()).await {
        panic!("an unexpected notification {note:?}");
    }
}

/// Appends `event` in a READ COMMITTED transaction on a connection of `pool` and commits or
/// rolls back.
async fn append_on(pool: &Pool, event: NewEvent, commit: bool) -> Appended {
    let tx = begin(pool).await;
    let appended = PgJobLog::append_in(&tx, event).await.expect("appended");
    if commit {
        tx.commit().await.expect("committed");
    } else {
        tx.rollback().await.expect("rolled back");
    }
    appended
}

async fn acked(log: &PgJobLog, runner: &str, epoch: &str) -> Option<u64> {
    log.acked_seq(&RunnerId(runner.into()), epoch)
        .await
        .expect("the log answers")
}

fn stored(appended: Appended) -> Uuid {
    match appended {
        Appended::Stored { item_seq } => item_seq,
        Appended::Duplicate { .. } => panic!("expected a stored event, got {appended:?}"),
    }
}

#[tokio::test]
async fn a_waiting_append_gets_a_later_seq() {
    let (db, _admin) = setup().await;
    let own = pool(db.config());
    let tx = begin(&own).await;
    let first = stored(
        PgJobLog::append_in(&tx, plane_event(1, None, "k"))
            .await
            .unwrap(),
    );
    let log = log_on(&db);
    let waiting = tokio::spawn(async move { log.append(plane_event(2, None, "k")).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !waiting.is_finished(),
        "the second append waits on the head"
    );
    tx.commit().await.unwrap();
    let second = stored(
        tokio::time::timeout(DEADLINE, waiting)
            .await
            .expect("the second append ends")
            .unwrap()
            .unwrap(),
    );
    assert!(second > first);
}

#[tokio::test]
async fn a_rolled_back_append_leaves_the_head() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let kept = stored(log.append(plane_event(1, None, "k")).await.unwrap());
    append_on(&pool(db.config()), plane_event(1, None, "k"), false).await;
    assert_eq!(head(&admin).await, Some(kept));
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
    let refused = PgJobLog::append_in(&tx, runner_event(1, "a", "r", "e", 1)).await;
    assert!(
        matches!(&refused, Err(PgJobLogError::Isolation { found }) if found == "repeatable read"),
        "{refused:?}"
    );
    let refused = PgJobLog::mark_handled_in(&tx, &RunnerId("r".into()), "e", 1).await;
    assert!(
        matches!(refused, Err(PgJobLogError::Isolation { .. })),
        "{refused:?}"
    );
    tx.commit().await.unwrap();
    assert_eq!(rows(&admin).await, 0);
    assert_eq!(head(&admin).await, None);
    let acks: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log_acks").await;
    assert_eq!(acks, 0);
}

#[tokio::test]
async fn the_watermark_skips_a_rolled_back_seq_until_resent() {
    let (db, _admin) = setup().await;
    let log = log_on(&db);
    let own = pool(db.config());
    append_on(&own, runner_event(1, "a", "r", "e", 1), true).await;
    append_on(&own, runner_event(1, "a", "r", "e", 2), false).await;
    append_on(&own, runner_event(1, "a", "r", "e", 3), true).await;
    assert_eq!(acked(&log, "r", "e").await, Some(1));
    append_on(&own, runner_event(1, "a", "r", "e", 2), true).await;
    assert_eq!(acked(&log, "r", "e").await, Some(2));
    let resent = append_on(&own, runner_event(1, "a", "r", "e", 3), true).await;
    assert!(matches!(resent, Appended::Duplicate { .. }));
    assert_eq!(acked(&log, "r", "e").await, Some(3));
}

#[tokio::test]
async fn concurrent_append_and_mark_handled_of_adjacent_seqs() {
    let (db, _admin) = setup().await;
    let log = log_on(&db);
    let own = pool(db.config());
    for round in 0..20 {
        let epoch = format!("e{round}");
        let commit_n = round % 2 == 0;
        log.append(runner_event(1, "a", "r", &epoch, 1))
            .await
            .unwrap();
        let append_n = append_on(&own, runner_event(1, "a", "r", &epoch, 2), commit_n);
        let mark_next = async {
            let tx = begin(&own).await;
            PgJobLog::mark_handled_in(&tx, &RunnerId("r".into()), &epoch, 3)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        };
        tokio::join!(append_n, mark_next);
        let watermark = acked(&log, "r", &epoch).await;
        if commit_n {
            // 3 when 2 committed first, 2 otherwise; resending 3 closes the gap.
            assert!(
                matches!(watermark, Some(2 | 3)),
                "round {round}: {watermark:?}"
            );
            let tx = begin(&own).await;
            PgJobLog::mark_handled_in(&tx, &RunnerId("r".into()), &epoch, 3)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert_eq!(acked(&log, "r", &epoch).await, Some(3));
        } else {
            // 2 rolled back: the contiguous committed prefix is 1.
            assert_eq!(watermark, Some(1), "round {round}");
        }
    }
}

#[tokio::test]
async fn a_seq_above_i64_max_is_refused() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let too_big = i64::MAX as u64 + 1;
    let refused = log.append(runner_event(1, "a", "r", "e", too_big)).await;
    assert!(
        matches!(refused, Err(PgJobLogError::OutOfRange(_))),
        "{refused:?}"
    );
    let own = pool(db.config());
    let tx = begin(&own).await;
    let refused = PgJobLog::mark_handled_in(&tx, &RunnerId("r".into()), "e", too_big).await;
    assert!(
        matches!(refused, Err(PgJobLogError::OutOfRange(_))),
        "{refused:?}"
    );
    let empty = PgJobLog::append_in(&tx, plane_event(1, Some(""), "k")).await;
    assert!(
        matches!(empty, Err(PgJobLogError::OutOfRange(_))),
        "{empty:?}"
    );
    tx.commit().await.unwrap();
    assert_eq!(rows(&admin).await, 0);
    assert_eq!(head(&admin).await, None);
    assert_eq!(acked(&log, "r", "e").await, None);
}

#[tokio::test]
async fn notify_after_commit_only() {
    let (db, _admin) = setup().await;
    let (_listen, mut notes) = listener(&db).await;
    let own = pool(db.config());
    let tx = begin(&own).await;
    let item_seq = stored(
        PgJobLog::append_in(&tx, runner_event(42, "a", "r", "e", 1))
            .await
            .unwrap(),
    );
    quiet(&mut notes).await;
    tx.commit().await.unwrap();
    assert_eq!(
        next(&mut notes).await,
        Notification {
            job_id: Some(42),
            item_seq
        }
    );

    append_on(&own, runner_event(43, "a", "r", "e", 2), false).await;
    quiet(&mut notes).await;
}
