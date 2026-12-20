//! The job log against a real database: dedupe on the runner's outbox position, the whole-log
//! UUIDv7 `item_seq` in commit order under the head lock, the READ COMMITTED check, the
//! acknowledgement watermark that never covers a rolled-back event, `NOTIFY msw_job_log` on
//! commit only, the fold of old attempts into summaries, runner-level events that are never
//! folded, an observed event's runner job id, the plane-wide `prune_job_log` job, and a
//! `priority_changed` event read back by job and kind.
//!
//! Every wait is bounded. Runs only with `--features pg-tests` and a local Postgres or container
//! image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::executor::prune::{JOB_LOG_RETENTION, PruneJobLog};
use mintswarm_core::executor::{
    ExecutorReport, Handlers, PRUNE_JOB_LOG_KEY, PlaneExecutor, RepeatingJob, Timings,
};
use mintswarm_core::job_log::{
    Appended, JobEvents, NewEvent, Notification, PgJobLog, PgJobLogError, Source,
};
use mintswarm_core::migrations;
use mintswarm_core::priority::{PRIORITY_CHANGED, PriorityChanged};
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::ids::{AttemptId, IssueNumber, LeaseEpoch, ProjectId, RunnerId};
use mintswarm_domain::priority::{Priority, PrioritySource};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, RetrySettings};
use mintswarm_proto::job::v1::JobKind;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_postgres::{AsyncMessage, Client, IsolationLevel, NoTls};
use uuid::Uuid;

/// Short timings: a 1 s lease renewed every 200 ms, a 200 ms expiry tick and a 100 ms poll.
const TIMINGS: Timings = Timings {
    lease: Duration::from_secs(1),
    renew: Duration::from_millis(200),
    expiry_tick: Duration::from_millis(200),
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

/// How long a listener waits for a notification that must not come.
const QUIET: Duration = Duration::from_millis(500);

/// One day.
const DAY: Duration = Duration::from_secs(86_400);

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(16)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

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
    PgJobLog::new(pool_on(db))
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

/// Polls `check` every 20 ms until it holds, failing the test after [`DEADLINE`].
async fn until<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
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

/// Appends `event` in a READ COMMITTED transaction on `client` and commits or rolls back.
async fn append_on(client: &mut Client, event: NewEvent, commit: bool) -> Appended {
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .await
        .expect("a transaction");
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

async fn plane_time(db: &TestDatabase) -> SystemTime {
    PgJobQueue::new(pool_on(db))
        .plane_time()
        .await
        .expect("the clock answers")
}

fn stored(appended: Appended) -> Uuid {
    match appended {
        Appended::Stored { item_seq } => item_seq,
        Appended::Duplicate { .. } => panic!("expected a stored event, got {appended:?}"),
    }
}

#[tokio::test]
async fn duplicate_runner_position_keeps_one_row() {
    let (db, admin) = setup().await;
    let (_listen, mut notes) = listener(&db).await;
    let log = log_on(&db);

    // Sequential.
    let first = stored(
        log.append(runner_event(1, "a", "r", "e1", 1))
            .await
            .unwrap(),
    );
    assert_eq!(next(&mut notes).await.item_seq, first);
    let again = log
        .append(runner_event(1, "a", "r", "e1", 1))
        .await
        .unwrap();
    assert_eq!(again, Appended::Duplicate { item_seq: first });
    assert_eq!(rows(&admin).await, 1);
    quiet(&mut notes).await;

    // Two tasks at once, on separate instances.
    let (a, b) = (log_on(&db), log_on(&db));
    let (left, right) = tokio::join!(
        a.append(runner_event(1, "a", "r", "e1", 2)),
        b.append(runner_event(1, "a", "r", "e1", 2)),
    );
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_eq!(left.item_seq(), right.item_seq());
    let stored_count = [left, right]
        .iter()
        .filter(|a| matches!(a, Appended::Stored { .. }))
        .count();
    assert_eq!(stored_count, 1, "{left:?} {right:?}");
    assert_eq!(rows(&admin).await, 2);
    assert_eq!(next(&mut notes).await.item_seq, left.item_seq());
    quiet(&mut notes).await;

    // A different outbox epoch is a different position.
    let other = log
        .append(runner_event(1, "a", "r", "e2", 1))
        .await
        .unwrap();
    assert!(matches!(other, Appended::Stored { .. }));
    assert_ne!(other.item_seq(), first);
    assert_eq!(rows(&admin).await, 3);
}

#[tokio::test]
async fn commit_order_seen_by_listen() {
    let (db, admin) = setup().await;
    let (_listen, mut notes) = listener(&db).await;
    const TASKS: i64 = 8;
    const EACH: u64 = 25;
    let mut tasks = Vec::new();
    for task in 0..TASKS {
        let log = log_on(&db);
        tasks.push(tokio::spawn(async move {
            for seq in 1..=EACH {
                log.append(runner_event(task % 3, "a", &format!("r{task}"), "e", seq))
                    .await
                    .expect("appended");
            }
        }));
    }
    for task in tasks {
        task.await.expect("the appender finishes");
    }
    let total = usize::try_from(TASKS).unwrap() * usize::try_from(EACH).unwrap();
    let mut seen = Vec::new();
    for _ in 0..total {
        seen.push(next(&mut notes).await);
    }
    for note in &seen {
        assert_eq!(note.item_seq.get_version_num(), 7, "{note:?}");
    }
    for pair in seen.windows(2) {
        assert!(pair[0].item_seq < pair[1].item_seq, "{pair:?}");
    }
    assert_eq!(rows(&admin).await, i64::try_from(total).unwrap());
    assert_eq!(head(&admin).await, Some(seen[total - 1].item_seq));
}

#[tokio::test]
async fn a_waiting_append_gets_a_later_seq() {
    let (db, _admin) = setup().await;
    let mut client = connect(&db).await;
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .await
        .unwrap();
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
    let mut client = connect(&db).await;
    append_on(&mut client, plane_event(1, None, "k"), false).await;
    assert_eq!(head(&admin).await, Some(kept));
    assert_eq!(rows(&admin).await, 1);
}

#[tokio::test]
async fn the_head_survives_retention() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let last = stored(log.append(plane_event(1, None, "k")).await.unwrap());
    let pruned = log
        .prune(plane_time(&db).await + 91 * DAY, JOB_LOG_RETENTION)
        .await
        .unwrap();
    assert_eq!(pruned.deleted, 1);
    assert_eq!(rows(&admin).await, 0);
    assert_eq!(head(&admin).await, Some(last));
    let after = stored(log.append(plane_event(1, None, "k")).await.unwrap());
    assert!(after > last);
}

#[tokio::test]
async fn append_in_refuses_repeatable_read() {
    let (db, admin) = setup().await;
    let mut client = connect(&db).await;
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()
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
    let mut client = connect(&db).await;
    append_on(&mut client, runner_event(1, "a", "r", "e", 1), true).await;
    append_on(&mut client, runner_event(1, "a", "r", "e", 2), false).await;
    append_on(&mut client, runner_event(1, "a", "r", "e", 3), true).await;
    assert_eq!(acked(&log, "r", "e").await, Some(1));
    append_on(&mut client, runner_event(1, "a", "r", "e", 2), true).await;
    assert_eq!(acked(&log, "r", "e").await, Some(2));
    let resent = append_on(&mut client, runner_event(1, "a", "r", "e", 3), true).await;
    assert!(matches!(resent, Appended::Duplicate { .. }));
    assert_eq!(acked(&log, "r", "e").await, Some(3));
}

#[tokio::test]
async fn a_first_seq_above_one_acknowledges_nothing() {
    let (db, _admin) = setup().await;
    let log = log_on(&db);
    log.append(runner_event(1, "a", "r", "e", 5)).await.unwrap();
    assert_eq!(acked(&log, "r", "e").await, None);
}

#[tokio::test]
async fn concurrent_append_and_mark_handled_of_adjacent_seqs() {
    let (db, _admin) = setup().await;
    let log = log_on(&db);
    for round in 0..20 {
        let epoch = format!("e{round}");
        let commit_n = round % 2 == 0;
        log.append(runner_event(1, "a", "r", &epoch, 1))
            .await
            .unwrap();
        let mut left = connect(&db).await;
        let mut right = connect(&db).await;
        let n_epoch = epoch.clone();
        let append_n = async move {
            append_on(&mut left, runner_event(1, "a", "r", &n_epoch, 2), commit_n).await;
        };
        let m_epoch = epoch.clone();
        let mark_next = async move {
            let tx = right
                .build_transaction()
                .isolation_level(IsolationLevel::ReadCommitted)
                .start()
                .await
                .unwrap();
            PgJobLog::mark_handled_in(&tx, &RunnerId("r".into()), &m_epoch, 3)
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
            let mut client = connect(&db).await;
            let tx = client
                .build_transaction()
                .isolation_level(IsolationLevel::ReadCommitted)
                .start()
                .await
                .unwrap();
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
    let mut client = connect(&db).await;
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .await
        .unwrap();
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
    let mut client = connect(&db).await;
    let tx = client
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()
        .await
        .unwrap();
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

    append_on(&mut client, runner_event(43, "a", "r", "e", 2), false).await;
    quiet(&mut notes).await;
}

/// The summary rows, by job and attempt: (job_id, attempt, events, kinds, first, last).
async fn summaries(admin: &Client) -> Vec<(i64, Option<String>, i64, Value, Uuid, Uuid)> {
    admin
        .query(
            "SELECT job_id, attempt, events, kinds::text, first_item_seq, last_item_seq \
             FROM mintswarm.job_log_summaries ORDER BY job_id, attempt NULLS LAST",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                serde_json::from_str(row.get::<_, &str>(3)).expect("kinds is JSON"),
                row.get(4),
                row.get(5),
            )
        })
        .collect()
}

#[tokio::test]
async fn retention_91_days_ahead_folds_each_attempt() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let queue = PgJobQueue::new(pool_on(&db));
    queue
        .insert(vec![RepeatingJob::prune_job_log().new_job()], vec![])
        .await
        .unwrap();
    let mut a1 = Vec::new();
    for kind in ["x", "x", "y"] {
        a1.push(stored(
            log.append(plane_event(1, Some("a1"), kind)).await.unwrap(),
        ));
    }
    let a2 = stored(
        log.append(runner_event(1, "a2", "r", "e", 1))
            .await
            .unwrap(),
    );
    let mut none = Vec::new();
    for _ in 0..2 {
        none.push(stored(log.append(plane_event(2, None, "z")).await.unwrap()));
    }
    let head_before = head(&admin).await;
    let acks_before: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log_acks").await;
    let jobs_before: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.jobs").await;
    let attempts_before: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_attempts").await;

    let pruned = log
        .prune(plane_time(&db).await + 91 * DAY, JOB_LOG_RETENTION)
        .await
        .unwrap();
    assert_eq!((pruned.deleted, pruned.summaries), (6, 3));
    assert_eq!(rows(&admin).await, 0);
    assert_eq!(
        summaries(&admin).await,
        [
            (
                1,
                Some("a1".to_owned()),
                3,
                serde_json::json!({"x": 2, "y": 1}),
                a1[0],
                a1[2]
            ),
            (
                1,
                Some("a2".to_owned()),
                1,
                serde_json::json!({"progress": 1}),
                a2,
                a2
            ),
            (2, None, 2, serde_json::json!({"z": 2}), none[0], none[1]),
        ]
    );
    assert_eq!(head(&admin).await, head_before);
    let acks: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log_acks").await;
    assert_eq!(acks, acks_before);
    let jobs: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.jobs").await;
    assert_eq!(jobs, jobs_before);
    let attempts: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_attempts").await;
    assert_eq!(attempts, attempts_before);
}

#[tokio::test]
async fn retention_now_keeps_recent_rows() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    log.append(plane_event(1, Some("a"), "k")).await.unwrap();
    let pruned = log
        .prune(plane_time(&db).await, JOB_LOG_RETENTION)
        .await
        .unwrap();
    assert_eq!((pruned.deleted, pruned.summaries), (0, 0));
    assert_eq!(rows(&admin).await, 1);
    assert!(summaries(&admin).await.is_empty());
}

#[tokio::test]
async fn a_later_fold_merges_into_the_summary() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let first = stored(log.append(plane_event(1, Some("a"), "x")).await.unwrap());
    log.append(plane_event(1, Some("a"), "y")).await.unwrap();
    log.prune(plane_time(&db).await + 91 * DAY, JOB_LOG_RETENTION)
        .await
        .unwrap();
    log.append(plane_event(1, Some("a"), "x")).await.unwrap();
    let last = stored(log.append(plane_event(1, Some("a"), "z")).await.unwrap());
    let pruned = log
        .prune(plane_time(&db).await + 182 * DAY, JOB_LOG_RETENTION)
        .await
        .unwrap();
    assert_eq!((pruned.deleted, pruned.summaries), (2, 1));
    assert_eq!(
        summaries(&admin).await,
        [(
            1,
            Some("a".to_owned()),
            4,
            serde_json::json!({"x": 2, "y": 1, "z": 1}),
            first,
            last
        )]
    );
}

#[tokio::test]
async fn prune_racing_appends_counts_every_deleted_row() {
    let (db, admin) = setup().await;
    const TASKS: i64 = 4;
    const EACH: i64 = 50;
    let mut appenders = Vec::new();
    for task in 0..TASKS {
        let log = log_on(&db);
        appenders.push(tokio::spawn(async move {
            for n in 0..EACH {
                let attempt = format!("a{}", n % 3);
                log.append(plane_event(task, Some(&attempt), "k"))
                    .await
                    .expect("appended");
            }
        }));
    }
    let pruner = log_on(&db);
    let cut = plane_time(&db).await + 91 * DAY;
    let mut deleted = 0;
    while !appenders.iter().all(|task| task.is_finished()) {
        deleted += pruner.prune(cut, JOB_LOG_RETENTION).await.unwrap().deleted;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for task in appenders {
        task.await.expect("the appender finishes");
    }
    let summed: i64 = scalar(
        &admin,
        "SELECT coalesce(sum(events), 0)::bigint FROM mintswarm.job_log_summaries",
    )
    .await;
    assert_eq!(u64::try_from(summed).unwrap(), deleted);
    assert_eq!(summed + rows(&admin).await, TASKS * EACH);
}

fn executor_on(db: &TestDatabase) -> PlaneExecutor {
    let queue = PgJobQueue::new(pool_on(db));
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::PruneJobLog),
        Arc::new(PruneJobLog::new(queue.clone(), log_on(db))),
    );
    PlaneExecutor::start(
        queue,
        db.config().clone(),
        handlers,
        vec![RepeatingJob::prune_job_log()],
        RetrySettings::default(),
        TIMINGS,
        |_: &ExecutorReport<'_>| {},
    )
}

async fn prune_jobs(admin: &Client) -> i64 {
    scalar(
        admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRUNE_JOB_LOG'",
    )
    .await
}

async fn succeeded_folds(admin: &Client) -> i64 {
    scalar(
        admin,
        "SELECT count(*) FROM mintswarm.job_attempts \
         WHERE kind = 'JOB_KIND_PRUNE_JOB_LOG' AND outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'",
    )
    .await
}

#[tokio::test]
async fn several_instances_leave_one_prune_job_log_job() {
    let (db, admin) = setup().await;
    let executors: Vec<PlaneExecutor> = (0..3).map(|_| executor_on(&db)).collect();
    until("the fold to run", async || {
        succeeded_folds(&admin).await >= 1
    })
    .await;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        assert_eq!(prune_jobs(&admin).await, 1);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let key: String = scalar(
        &admin,
        "SELECT coalesce_key FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRUNE_JOB_LOG'",
    )
    .await;
    assert_eq!(key, PRUNE_JOB_LOG_KEY);
    let usage: String = scalar(
        &admin,
        "SELECT usage::text FROM mintswarm.job_attempts WHERE kind = 'JOB_KIND_PRUNE_JOB_LOG' LIMIT 1",
    )
    .await;
    let usage: Value = serde_json::from_str(&usage).expect("usage is JSON");
    assert_eq!(usage, serde_json::json!({"deleted": 0, "summaries": 0}));
    drop(executors);
}

/// A runner-level event from `runner`'s outbox, at position `seq` of `epoch`, with no job.
fn runner_level_event(runner: &str, epoch: &str, seq: u64) -> NewEvent {
    NewEvent {
        job_id: None,
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Runner {
            runner_id: RunnerId(runner.into()),
            outbox_epoch: epoch.into(),
            runner_seq: seq,
        },
        at: Some(SystemTime::now()),
        kind: "runner_state".into(),
        body: b"{}".to_vec(),
        runner_job: None,
    }
}

/// A plane event of `kind` about `runner`, with no job.
fn plane_runner_event(runner: &str, kind: &str) -> NewEvent {
    NewEvent {
        job_id: None,
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane {
            runner: Some(RunnerId(runner.into())),
        },
        at: None,
        kind: kind.into(),
        body: Vec::new(),
        runner_job: None,
    }
}

/// The log's rows as (job_id, runner_id, outbox_epoch, runner_seq, kind), in `item_seq` order.
async fn log_rows(
    admin: &Client,
) -> Vec<(
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
)> {
    admin
        .query(
            "SELECT job_id, runner_id, outbox_epoch, runner_seq, kind FROM mintswarm.job_log \
             ORDER BY item_seq",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
        .collect()
}

#[tokio::test]
async fn a_runner_level_outbox_event_gets_a_row() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    stored(log.append(runner_level_event("r", "e", 1)).await.unwrap());
    assert_eq!(
        log_rows(&admin).await,
        [(
            None,
            Some("r".to_owned()),
            Some("e".to_owned()),
            Some(1),
            "runner_state".to_owned()
        )]
    );
    assert_eq!(acked(&log, "r", "e").await, Some(1));
    let again = log.append(runner_level_event("r", "e", 1)).await.unwrap();
    assert!(matches!(again, Appended::Duplicate { .. }), "{again:?}");
    assert_eq!(rows(&admin).await, 1);
}

#[tokio::test]
async fn a_plane_event_about_a_runner_gets_a_row() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let first = stored(
        log.append(plane_runner_event("r", "capabilities_changed"))
            .await
            .unwrap(),
    );
    let second = stored(
        log.append(plane_runner_event("r", "capabilities_changed"))
            .await
            .unwrap(),
    );
    assert!(second > first, "a plane event is never deduplicated");
    assert_eq!(
        log_rows(&admin).await,
        vec![
            (
                None,
                Some("r".to_owned()),
                None,
                None,
                "capabilities_changed".to_owned()
            );
            2
        ]
    );
    assert_eq!(head(&admin).await, Some(second));
}

#[tokio::test]
async fn an_event_with_neither_job_nor_runner_is_refused() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let mut event = plane_event(1, None, "k");
    event.job_id = None;
    let refused = log.append(event).await;
    assert!(
        matches!(refused, Err(PgJobLogError::NoSubject)),
        "{refused:?}"
    );
    assert_eq!(rows(&admin).await, 0);
    assert_eq!(head(&admin).await, None);
    let backstop = admin
        .execute(
            "INSERT INTO mintswarm.job_log (item_seq, kind) VALUES (gen_random_uuid(), 'k')",
            &[],
        )
        .await;
    assert!(backstop.is_err(), "the subject CHECK refuses the row");
}

#[tokio::test]
async fn runner_events_are_never_folded() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    log.append(runner_level_event("r", "e", 1)).await.unwrap();
    log.append(plane_runner_event("r", "runner_registered"))
        .await
        .unwrap();
    log.append(plane_event(1, Some("a"), "k")).await.unwrap();
    admin
        .execute(
            "UPDATE mintswarm.job_log SET recorded_at = recorded_at - interval '100 days'",
            &[],
        )
        .await
        .expect("the rows are back-dated");
    let pruned = log
        .prune(plane_time(&db).await, JOB_LOG_RETENTION)
        .await
        .unwrap();
    assert_eq!((pruned.deleted, pruned.summaries), (1, 1));
    let left: Vec<_> = log_rows(&admin)
        .await
        .into_iter()
        .map(|(job, runner, _, _, kind)| (job, runner, kind))
        .collect();
    assert_eq!(
        left,
        [
            (None, Some("r".to_owned()), "runner_state".to_owned()),
            (None, Some("r".to_owned()), "runner_registered".to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_runner_event_notifies_an_empty_job_id() {
    let (db, _admin) = setup().await;
    let (_listen, mut notes) = listener(&db).await;
    let log = log_on(&db);
    let item_seq = stored(
        log.append(plane_runner_event("r", "runner_removed"))
            .await
            .unwrap(),
    );
    assert_eq!(
        next(&mut notes).await,
        Notification {
            job_id: None,
            item_seq
        }
    );
    let item_seq = stored(log.append(runner_level_event("r", "e", 1)).await.unwrap());
    assert_eq!(
        next(&mut notes).await,
        Notification {
            job_id: None,
            item_seq
        }
    );
}

#[tokio::test]
async fn an_observed_events_runner_job_is_stored_and_an_empty_one_is_refused() {
    let (db, admin) = setup().await;
    let log = log_on(&db);
    let mut event = runner_level_event("r", "e", 1);
    event.runner_job = Some("job-7".to_owned());
    stored(log.append(event).await.unwrap());
    let runner_job: Option<String> =
        scalar(&admin, "SELECT runner_job FROM mintswarm.job_log").await;
    assert_eq!(runner_job.as_deref(), Some("job-7"));

    let mut empty = runner_level_event("r", "e", 2);
    empty.runner_job = Some(String::new());
    let head_before = head(&admin).await;
    let refused = log.append(empty).await;
    assert!(
        matches!(refused, Err(PgJobLogError::OutOfRange(_))),
        "{refused:?}"
    );
    assert_eq!(rows(&admin).await, 1);
    assert_eq!(head(&admin).await, head_before);
    assert_eq!(acked(&log, "r", "e").await, Some(1));
}

#[tokio::test]
async fn priority_changed_is_appended_and_read_back() {
    let (db, _admin) = setup().await;
    let log = log_on(&db);
    // The log keeps a job's id without a reference to the job, so no job row is needed.
    let job = 42;
    let changed = PriorityChanged {
        job,
        from: Some(Priority::Medium),
        to: Priority::High,
        source: PrioritySource::Tracker,
    };
    let appended = log
        .append(changed.event(ProjectId("p".into()), IssueNumber(7), SystemTime::now()))
        .await
        .expect("the priority_changed event is appended");
    log.append(plane_event(job, None, "field_map_drift"))
        .await
        .expect("another kind is appended for the same job");
    log.append(plane_event(job + 1, None, PRIORITY_CHANGED))
        .await
        .expect("the same kind is appended for another job");

    let events = log
        .events(job, PRIORITY_CHANGED)
        .await
        .expect("the job's events are read");
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.item_seq, appended.item_seq());
    assert_eq!(event.job_id, job);
    assert_eq!(event.kind, PRIORITY_CHANGED);
    assert_eq!(event.project_id, Some(ProjectId("p".into())));
    assert_eq!(event.issue, Some(IssueNumber(7)));
    assert_eq!(
        PriorityChanged::parse(&event.body).expect("the body reads back"),
        changed
    );
}

/// `count` events of one job, of the kinds `k0`, `k1`, … with their numbers as bodies.
fn job_events(count: usize) -> JobEvents {
    JobEvents {
        job_id: 9,
        project_id: Some(ProjectId("p".into())),
        issue: Some(IssueNumber(7)),
        attempt: Some(AttemptId("a".into())),
        lease_epoch: Some(LeaseEpoch(3)),
        events: (0..count)
            .map(|n| (format!("k{n}"), n.to_string().into_bytes()))
            .collect(),
    }
}

/// Runs `append_plane_in` of `events` between `begin` and `end`.
async fn append_plane(
    pool: &Pool,
    events: &JobEvents,
    begin: &str,
    end: &str,
) -> Result<(), PgJobLogError> {
    let object = pool.get().await.expect("a connection");
    object.batch_execute(begin).await.expect("begun");
    let result = PgJobLog::append_plane_in(&object, events).await;
    object.batch_execute(end).await.expect("ended");
    result
}

#[tokio::test]
async fn several_plane_events_of_a_job_keep_their_order_in_one_append() {
    let (db, admin) = setup().await;
    let pool = pool_on(&db);
    let before = stored(
        log_on(&db)
            .append(plane_event(1, None, "k"))
            .await
            .expect("appended"),
    );
    let (_listen, mut notes) = listener(&db).await;
    let events = job_events(12);
    append_plane(&pool, &events, "BEGIN", "COMMIT")
        .await
        .expect("appended");
    let found = admin
        .query(
            "SELECT item_seq, kind, body, project_id, issue, attempt, lease_epoch, runner_id \
             FROM mintswarm.job_log WHERE job_id = 9 ORDER BY item_seq",
            &[],
        )
        .await
        .expect("the log reads");
    let written: Vec<(String, Vec<u8>)> = found.iter().map(|r| (r.get(1), r.get(2))).collect();
    assert_eq!(written, events.events);
    for row in &found {
        assert_eq!(row.get::<_, &str>(3), "p");
        assert_eq!(row.get::<_, i64>(4), 7);
        assert_eq!(row.get::<_, &str>(5), "a");
        assert_eq!(row.get::<_, i64>(6), 3);
        assert_eq!(row.get::<_, Option<&str>>(7), None);
        let note = next(&mut notes).await;
        assert_eq!((note.job_id, note.item_seq), (Some(9), row.get(0)));
    }
    quiet(&mut notes).await;
    assert!(found[0].get::<_, Uuid>(0) > before);
    assert_eq!(head(&admin).await, Some(found[11].get(0)));
}

#[tokio::test]
async fn plane_events_are_rolled_back_with_their_transaction_and_refused_outside_read_committed() {
    let (db, admin) = setup().await;
    let pool = pool_on(&db);
    let (_listen, mut notes) = listener(&db).await;
    append_plane(&pool, &job_events(2), "BEGIN", "ROLLBACK")
        .await
        .expect("appended");
    let repeatable = "BEGIN ISOLATION LEVEL REPEATABLE READ";
    let refused = append_plane(&pool, &job_events(2), repeatable, "COMMIT").await;
    assert!(
        matches!(refused, Err(PgJobLogError::Isolation { .. })),
        "{refused:?}"
    );
    let mut wide = job_events(1);
    wide.issue = Some(IssueNumber(u64::MAX));
    let mut empty = job_events(1);
    empty.attempt = Some(AttemptId(String::new()));
    for events in [wide, empty] {
        let refused = append_plane(&pool, &events, "BEGIN", "COMMIT").await;
        assert!(
            matches!(refused, Err(PgJobLogError::OutOfRange(_))),
            "{refused:?}"
        );
    }
    assert_eq!((rows(&admin).await, head(&admin).await), (0, None));
    quiet(&mut notes).await;

    // With no events the head is not locked: another transaction holds it meanwhile.
    let holder = connect(&db).await;
    holder
        .batch_execute("BEGIN; SELECT item_seq FROM mintswarm.job_log_head FOR UPDATE")
        .await
        .expect("the head is locked");
    let no_events = job_events(0);
    let none = append_plane(&pool, &no_events, "BEGIN", "COMMIT");
    tokio::time::timeout(DEADLINE, none)
        .await
        .expect("no wait for the head")
        .expect("nothing to append");
}
