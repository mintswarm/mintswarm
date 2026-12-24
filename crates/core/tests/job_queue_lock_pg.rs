//! The job queue's one lock: every locking primitive, the assigner pass included, waits for
//! `JOB_QUEUE_LOCK_KEY` before it touches a queue table, `renew` does not, concurrent takers never
//! share a job, and the lock wait under contention, with a burst of `reconcile` commits, is
//! measured. Each locked transaction reports its lock wait once, granted or not.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::{
    JOB_QUEUE_LOCK_KEY, LockReport, LockWait, PgJobQueue, PgJobQueueError,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{AttemptId, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId};
use mintswarm_domain::interaction::{Answerer, EndingRule, Extent};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_proto::job::interaction::Answer;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, AttemptRecord, Edge, Holder, JobQueue, LoggedOutcome, NewJob,
    NewJobScope, NewWorkItem, RetrySettings, ServiceScope, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, JobStatus, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const SHORT_LEASE: Duration = Duration::from_millis(50);
const LAPSE: Duration = Duration::from_millis(200);
const DEADLINE: Duration = Duration::from_secs(10);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

/// The statement every locking transaction waits in.
const LOCK_STATEMENT: &str = "SELECT pg_advisory_xact_lock($1)";

/// The ending a test's deletions give.
fn withdrawn() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Run,
    }
}

fn pool_on(db: &TestDatabase, size: usize) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(size)
        .wait_timeout(Some(Duration::from_secs(30)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

async fn setup(pool_size: usize) -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = admin(&db).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let queue = PgJobQueue::new(pool_on(&db, pool_size));
    (db, queue, admin)
}

fn plane_job(issue: u64, kind: JobKind) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

fn reconcile(issue: u64) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: Some(IssueNumber(issue)),
        }),
        ..plane_job(issue, JobKind::Reconcile)
    }
}

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

fn plane_filter(limit: u32) -> TakeFilter {
    TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: None,
        limit,
        retries: settings(),
    }
}

fn holder() -> Holder {
    Holder::Plane("i-1".into())
}

async fn take(queue: &PgJobQueue, limit: u32, lease: Duration) -> Vec<Taken> {
    queue
        .take(plane_filter(limit), holder(), lease)
        .await
        .expect("the queue answers")
}

fn ids(taken: &[Taken]) -> Vec<JobId> {
    taken.iter().map(|taken| taken.job.id.clone()).collect()
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

type Call = Pin<Box<dyn Future<Output = Result<(), PgJobQueueError>> + Send>>;

/// One call of each locking primitive, on fixtures made before the key is held: the name and
/// the call.
async fn calls(queue: &PgJobQueue) -> Vec<(&'static str, Call)> {
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(2, JobKind::Implement),
                plane_job(3, JobKind::Implement),
                plane_job(4, JobKind::Implement),
            ],
            vec![],
        )
        .await
        .expect("the test database answers");
    // An unassigned runner job, so the assigner's probe finds work and the pass takes the lock.
    queue
        .insert(
            vec![NewJob {
                executor: Executor::Runner,
                ..plane_job(5, JobKind::Implement)
            }],
            vec![],
        )
        .await
        .expect("the test database answers");
    let completed = take(queue, 1, LEASE).await.remove(0);
    let failed = take(queue, 1, LEASE).await.remove(0);
    let lapsed = take(queue, 1, SHORT_LEASE).await.remove(0);
    tokio::time::sleep(LAPSE).await;
    let record = AttemptRecord {
        job: jobs[3].clone(),
        project: Some(ProjectId(PROJECT.into())),
        issue: Some(IssueNumber(4)),
        kind: Kind::Job(JobKind::Implement),
        attempt: AttemptId("a".into()),
        lease_epoch: LeaseEpoch(1),
        executor: holder(),
        started_at: SystemTime::now(),
        ended_at: SystemTime::now(),
        outcome: LoggedOutcome::Dropped,
        usage: Value::Null,
    };
    let edge = Edge {
        blocked: jobs[3].clone(),
        blocker: lapsed.job.id.clone(),
        reason: BlockReason::Pipeline,
    };
    let q = || queue.clone();
    let (a, b, c, d, e, f, g, h, i, j) = (q(), q(), q(), q(), q(), q(), q(), q(), q(), q());
    let (k, l) = (q(), q());
    let stale = Fence {
        attempt: AttemptId("none".into()),
        lease_epoch: LeaseEpoch(1),
    };
    let answer = Answer {
        outcome: None,
        answer: Value::Null,
        answerer: Answerer::Login {
            login: "ann".into(),
            client: PersonClient::Ui,
        },
        source_url: None,
    };
    let (blocked, blocker) = (edge.blocked.clone(), edge.blocker.clone());
    let deleted: Vec<JobId> = vec![jobs[3].clone()];
    vec![
        (
            "insert",
            Box::pin(async move {
                a.insert(vec![plane_job(9, JobKind::Gates)], vec![])
                    .await
                    .map(drop)
            }) as Call,
        ),
        ("link", Box::pin(async move { b.link(edge).await })),
        (
            "unlink",
            Box::pin(async move { c.unlink(blocked, blocker).await }),
        ),
        (
            "take",
            Box::pin(async move { d.take(plane_filter(1), holder(), LEASE).await.map(drop) }),
        ),
        (
            "complete",
            Box::pin(async move {
                e.complete(
                    completed.fence,
                    LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                    Value::Null,
                    Successors::default(),
                    None,
                )
                .await
                .map(drop)
            }),
        ),
        (
            "fail",
            Box::pin(async move {
                f.fail(
                    failed.fence,
                    AttemptOutcomeKind::Failed,
                    Value::Null,
                    RETRIES,
                )
                .await
                .map(drop)
            }),
        ),
        (
            "suspend",
            Box::pin(async move { k.suspend(stale, Value::Null, None).await.map(drop) }),
        ),
        (
            "answer",
            Box::pin(async move {
                let unknown = InteractionId(uuid::Uuid::nil().to_string());
                l.answer(unknown, answer).await.map(drop)
            }),
        ),
        (
            "expire",
            Box::pin(async move { g.expire(settings()).await.map(drop) }),
        ),
        (
            "delete",
            Box::pin(async move { h.delete(deleted, withdrawn()).await.map(drop) }),
        ),
        (
            "log_attempt",
            Box::pin(async move { i.log_attempt(record).await }),
        ),
        (
            "assign",
            Box::pin(async move {
                j.assign(AssignSettings {
                    assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
                    liveness: LEASE,
                    retries: settings(),
                    affinity_grace: AffinityGraces::default(),
                })
                .await
                .map(drop)
            }),
        ),
    ]
}

/// Holds the key on `admin` in an open transaction.
async fn hold(admin: &Client) {
    admin
        .batch_execute(&format!(
            "BEGIN; SELECT pg_advisory_xact_lock({JOB_QUEUE_LOCK_KEY})"
        ))
        .await
        .expect("the test database answers");
}

async fn release(admin: &Client) {
    admin
        .batch_execute("ROLLBACK")
        .await
        .expect("the test database answers");
}

/// The session waiting on the advisory lock in the lock statement, once there is one, seen from
/// `observer`, a connection outside the holder's transaction, whose activity snapshot would not
/// change.
async fn waiter(observer: &Client) -> i32 {
    let begun = Instant::now();
    loop {
        let row = observer
            .query_opt(
                "SELECT pid FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND wait_event = 'advisory' AND query = $1",
                &[&LOCK_STATEMENT],
            )
            .await
            .expect("the test database answers");
        if let Some(row) = row {
            return row.get(0);
        }
        assert!(begun.elapsed() < DEADLINE, "no session waits on the key");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn holding_the_key_blocks_every_locking_primitive() {
    let (db, queue, admin) = setup(4).await;
    let observer = self::admin(&db).await;
    for (name, call) in calls(&queue).await {
        hold(&admin).await;
        let handle = tokio::spawn(call);
        let pid = waiter(&observer).await;
        let touched: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_locks l JOIN pg_class c ON c.oid = l.relation \
                 WHERE l.pid = $1 AND c.relname IN ('work_items', 'jobs', 'job_blocks')",
                &[&pid],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(touched, 0, "{name} touched a queue table before the lock");
        assert!(!handle.is_finished(), "{name} did not wait");
        release(&admin).await;
        tokio::time::timeout(DEADLINE, handle)
            .await
            .unwrap_or_else(|_| panic!("{name} did not finish"))
            .unwrap()
            .unwrap_or_else(|error| panic!("{name} failed: {error:?}"));
    }
}

#[tokio::test]
async fn a_bounded_wait_fails_with_the_lock_error() {
    let (_db, queue, admin) = setup(4).await;
    let bounded = queue.with_lock_bounds(Duration::from_millis(100), Duration::from_secs(5));
    let calls = calls(&bounded).await;
    hold(&admin).await;
    for (name, call) in calls {
        let result = tokio::time::timeout(DEADLINE, call)
            .await
            .unwrap_or_else(|_| panic!("{name} did not give up"));
        assert!(
            matches!(&result, Err(error) if error.is_retryable()),
            "{name}: {result:?}"
        );
    }
    release(&admin).await;
}

/// A report that keeps every wait, and the waits it kept.
fn capture() -> (LockReport, Arc<Mutex<Vec<LockWait>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let report = LockReport::new(move |wait| sink.lock().expect("no report panicked").push(wait));
    (report, seen)
}

fn waits(seen: &Mutex<Vec<LockWait>>) -> Vec<LockWait> {
    seen.lock().expect("no report panicked").clone()
}

#[tokio::test]
async fn a_held_back_transaction_reports_at_least_its_hold_back() {
    let (db, queue, admin) = setup(4).await;
    let observer = self::admin(&db).await;
    let (report, seen) = capture();
    let queue = queue.with_lock_report(report);
    hold(&admin).await;
    let writer = queue.clone();
    let handle = tokio::spawn(async move {
        writer
            .insert(vec![plane_job(1, JobKind::Implement)], vec![])
            .await
    });
    waiter(&observer).await;
    let held_from = Instant::now();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let held_back = held_from.elapsed();
    release(&admin).await;
    tokio::time::timeout(DEADLINE, handle)
        .await
        .expect("the insert finishes")
        .unwrap()
        .unwrap();
    let [wait] = waits(&seen)[..] else {
        panic!("one report: {:?}", waits(&seen));
    };
    assert!(wait.granted);
    assert!(
        wait.waited >= held_back,
        "{:?} is shorter than the hold-back {held_back:?}",
        wait.waited
    );
}

#[tokio::test]
async fn each_locked_transaction_reports_once() {
    let (_db, queue, _admin) = setup(4).await;
    let (report, seen) = capture();
    let queue = queue.with_lock_report(report);
    for issue in 1..=3 {
        queue
            .insert(vec![plane_job(issue, JobKind::Implement)], vec![])
            .await
            .unwrap();
    }
    let waits = waits(&seen);
    assert_eq!(waits.len(), 3, "{waits:?}");
    assert!(waits.iter().all(|wait| wait.granted), "{waits:?}");
}

#[tokio::test]
async fn a_wait_that_runs_out_reports_not_granted_and_stays_retryable() {
    let (_db, queue, admin) = setup(4).await;
    let bound = Duration::from_millis(100);
    let (before, seen_before) = capture();
    let (after, seen_after) = capture();
    let queues = [
        queue
            .clone()
            .with_lock_report(before)
            .with_lock_bounds(bound, Duration::from_secs(5)),
        queue
            .with_lock_bounds(bound, Duration::from_secs(5))
            .with_lock_report(after),
    ];
    hold(&admin).await;
    for (queue, seen) in queues.iter().zip([&seen_before, &seen_after]) {
        let result = tokio::time::timeout(
            DEADLINE,
            queue.insert(vec![plane_job(1, JobKind::Implement)], vec![]),
        )
        .await
        .expect("the insert gives up");
        assert!(
            matches!(&result, Err(error @ PgJobQueueError::Lock(_)) if error.is_retryable()),
            "{result:?}"
        );
        let [wait] = waits(seen)[..] else {
            panic!("one report: {:?}", waits(seen));
        };
        assert!(!wait.granted);
        assert!(wait.waited >= bound, "{:?}", wait.waited);
    }
    release(&admin).await;
}

#[tokio::test]
async fn renew_does_not_wait_for_the_key() {
    let (_db, queue, admin) = setup(4).await;
    queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    hold(&admin).await;
    let revoked = tokio::time::timeout(DEADLINE, queue.renew(vec![taken.fence], LEASE))
        .await
        .expect("renew does not wait")
        .unwrap();
    assert!(revoked.is_empty());
    release(&admin).await;
}

/// Postgres' clock as it reads at the call.
async fn clock(client: &Client) -> SystemTime {
    client
        .query_one("SELECT clock_timestamp()", &[])
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn a_take_that_waited_for_the_key_grants_the_whole_lease() {
    let (db, queue, admin) = setup(4).await;
    let observer = self::admin(&db).await;
    let job = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let lease = Duration::from_secs(1);
    hold(&admin).await;
    let taker = queue.clone();
    let handle = tokio::spawn(async move { taker.take(plane_filter(1), holder(), lease).await });
    waiter(&observer).await;
    // The take waits for longer than the lease it asks for.
    tokio::time::sleep(lease + Duration::from_millis(500)).await;
    let released = clock(&observer).await;
    release(&admin).await;
    let taken = tokio::time::timeout(DEADLINE, handle)
        .await
        .expect("the take finishes")
        .unwrap()
        .unwrap();
    assert_eq!(ids(&taken), std::slice::from_ref(&job));
    let row = observer
        .query_one(
            "SELECT lease_granted_at, lease_expires_at, lease_expires_at > clock_timestamp() \
             FROM mintswarm.jobs WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    let (granted, expires, live): (SystemTime, SystemTime, bool) =
        (row.get(0), row.get(1), row.get(2));
    assert!(live, "the lease had expired when the take returned");
    assert!(granted >= released, "the grant is stamped before the lock");
    assert_eq!(expires.duration_since(granted).unwrap(), lease);
}

/// Session settings that change how a `timestamptz` reads as text: a zone whose abbreviation
/// another zone shares, and a date style other than ISO.
const SESSION_OPTIONS: &str = "-c TimeZone=Asia/Kolkata -c DateStyle=Postgres,DMY";

#[tokio::test]
async fn the_kept_clock_reads_back_whatever_the_session_settings() {
    let (db, _, _) = setup(1).await;
    let observer = admin(&db).await;
    let mut config = db.config().clone();
    config.options(SESSION_OPTIONS);
    let pool = Pool::builder(Manager::new(config, NoTls))
        .max_size(1)
        .wait_timeout(Some(Duration::from_secs(30)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let session = pool
        .get()
        .await
        .expect("the test database accepts connections")
        .query_one(
            "SELECT current_setting('TimeZone'), current_setting('DateStyle')",
            &[],
        )
        .await
        .expect("the test database answers");
    assert_eq!(session.get::<_, String>(0), "Asia/Kolkata");
    assert_eq!(session.get::<_, String>(1), "Postgres, DMY");
    let queue = PgJobQueue::new(pool);
    let job = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let lease = Duration::from_micros(61_234_567);
    let before = clock(&observer).await;
    take(&queue, 1, lease).await;
    let after = clock(&observer).await;
    let row = observer
        .query_one(
            "SELECT lease_granted_at, lease_expires_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    let (granted, expires): (SystemTime, SystemTime) = (row.get(0), row.get(1));
    assert_eq!(expires.duration_since(granted).unwrap(), lease);
    assert!(
        before <= granted && granted <= after,
        "the grant is not the instant the take read: {granted:?} outside {before:?}..{after:?}"
    );
}

#[tokio::test]
async fn expire_keeps_a_lease_renewed_while_it_waits_for_the_row() {
    let (db, queue, admin) = setup(4).await;
    let observer = self::admin(&db).await;
    let job = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let taken = take(&queue, 1, SHORT_LEASE).await.remove(0);
    tokio::time::sleep(LAPSE).await;
    // A renewal in flight: the row is renewed but not yet committed when `expire` selects it as
    // lapsed, and is committed while `expire`'s update waits for the row.
    admin
        .batch_execute("BEGIN")
        .await
        .expect("the test database answers");
    admin
        .execute(
            "UPDATE mintswarm.jobs \
             SET lease_expires_at = statement_timestamp() + interval '1 hour' WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    let expirer = queue.clone();
    let handle = tokio::spawn(async move { expirer.expire(settings()).await });
    let begun = Instant::now();
    loop {
        let waiting = observer
            .query_opt(
                "SELECT pid FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND wait_event = 'transactionid' AND query LIKE '%lapsed AS%'",
                &[],
            )
            .await
            .unwrap();
        if waiting.is_some() {
            break;
        }
        assert!(
            begun.elapsed() < DEADLINE,
            "expire does not wait for the row"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    admin
        .batch_execute("COMMIT")
        .await
        .expect("the test database answers");
    let expired = tokio::time::timeout(DEADLINE, handle)
        .await
        .expect("expire finishes")
        .unwrap()
        .unwrap();
    assert!(expired.is_empty(), "{expired:?}");
    let row = observer
        .query_one(
            "SELECT j.status, j.lease_attempt, \
             (SELECT count(*) FROM mintswarm.job_attempts a WHERE a.job_id = j.id) \
             FROM mintswarm.jobs j WHERE j.id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), JobStatus::Leased.as_str_name());
    assert_eq!(
        row.get::<_, Option<String>>(1),
        Some(taken.fence.attempt.0.clone())
    );
    assert_eq!(row.get::<_, i64>(2), 0, "a kept lease is logged as lost");
    assert!(
        queue
            .renew(vec![taken.fence], LEASE)
            .await
            .unwrap()
            .is_empty(),
        "the renewed lease was taken back"
    );
}

#[tokio::test]
async fn concurrent_takers_never_share_a_job() {
    let (_db, queue, _admin) = setup(8).await;
    let jobs: Vec<NewJob> = (1..=200)
        .map(|n| plane_job(n, JobKind::Implement))
        .collect();
    let inserted: HashSet<JobId> = queue
        .insert(jobs, vec![])
        .await
        .unwrap()
        .into_iter()
        .collect();
    let tasks: Vec<_> = (0..8)
        .map(|_| {
            let queue = queue.clone();
            tokio::spawn(async move {
                let mut taken = Vec::new();
                loop {
                    let batch = queue.take(plane_filter(3), holder(), LEASE).await.unwrap();
                    if batch.is_empty() {
                        return taken;
                    }
                    taken.extend(batch);
                }
            })
        })
        .collect();
    let mut seen = HashSet::new();
    for task in tasks {
        for taken in task.await.unwrap() {
            assert_eq!(taken.fence.lease_epoch, LeaseEpoch(1));
            assert!(
                seen.insert(taken.job.id.clone()),
                "{:?} taken twice",
                taken.job.id
            );
        }
    }
    assert_eq!(seen, inserted);
}

/// The `q`-quantile of sorted `samples`.
fn quantile(samples: &[Duration], q: f64) -> Duration {
    let index = ((samples.len() - 1) as f64 * q).round() as usize;
    samples[index]
}

/// A timed call: its duration, or its error.
type Timing = Result<Duration, String>;

/// Times `call`.
async fn timed<T>(call: impl Future<Output = Result<T, PgJobQueueError>>) -> (Timing, Option<T>) {
    let started = Instant::now();
    match call.await {
        Ok(value) => (Ok(started.elapsed()), Some(value)),
        Err(error) => (Err(format!("{error:?}")), None),
    }
}

/// Completes `taken` and times it.
async fn complete_timed(queue: &PgJobQueue, taken: Taken) -> Timing {
    timed(queue.complete(
        taken.fence,
        LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
        Value::Null,
        Successors::default(),
        None,
    ))
    .await
    .0
}

/// Concurrent takers and completers, with two bursts of `reconcile` insert-and-complete
/// commits, time every call. Each time bounds the call's lock wait from above; the figures are
/// printed, and no limit is asserted beyond no call failing.
#[tokio::test]
async fn lock_wait_under_contention() {
    let (_db, queue, _admin) = setup(8).await;
    let jobs: Vec<NewJob> = (1..=120)
        .map(|n| plane_job(n, JobKind::Implement))
        .collect();
    queue.insert(jobs, vec![]).await.unwrap();

    let mut tasks: Vec<tokio::task::JoinHandle<Vec<Timing>>> = (0..4)
        .map(|_| {
            let queue = queue.clone();
            tokio::spawn(async move {
                let mut timings = Vec::new();
                loop {
                    let (timing, batch) = timed(queue.take(plane_filter(1), holder(), LEASE)).await;
                    timings.push(timing);
                    let Some(taken) = batch.and_then(|batch| batch.into_iter().next()) else {
                        return timings;
                    };
                    timings.push(complete_timed(&queue, taken).await);
                }
            })
        })
        .collect();
    for burst in 0..2u64 {
        let queue = queue.clone();
        tasks.push(tokio::spawn(async move {
            let mut timings = Vec::new();
            for n in 0..25 {
                let issue = 1000 + burst * 100 + n;
                let (timing, _) = timed(queue.insert(vec![reconcile(issue)], vec![])).await;
                timings.push(timing);
                let (timing, batch) = timed(queue.take(
                    plane_filter(1),
                    Holder::Plane(format!("burst-{burst}")),
                    LEASE,
                ))
                .await;
                timings.push(timing);
                for taken in batch.unwrap_or_default() {
                    timings.push(complete_timed(&queue, taken).await);
                }
            }
            timings
        }));
    }

    let mut samples = Vec::new();
    for task in tasks {
        for timing in task.await.unwrap() {
            samples.push(timing.unwrap_or_else(|error| panic!("a call failed: {error}")));
        }
    }
    samples.sort();
    println!(
        "job queue calls under contention: {} calls, p50 {:?}, p99 {:?}, max {:?}",
        samples.len(),
        quantile(&samples, 0.5),
        quantile(&samples, 0.99),
        samples.last().copied().unwrap_or_default()
    );
    assert!(!samples.is_empty());
}
