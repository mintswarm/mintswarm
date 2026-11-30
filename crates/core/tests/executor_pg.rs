//! The plane executor against a real database: lease expiry, mutual exclusion between
//! instances, cancellation on a revoked lease, `not_before`, attempt-log pruning and the one
//! `prune_attempts` job, and the job queue's opening once the leader has migrated.
//!
//! Every wait polls with a bounded deadline; the timings are short, with margins for a loaded
//! machine. Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::executor::prune::{ATTEMPT_LOG_RETENTION, PRUNE_INTERVAL, PruneAttempts};
use mintswarm_core::executor::{
    Done, ExecutorReport, HandlerFuture, Handlers, PRUNE_ATTEMPTS_KEY, PlaneExecutor,
    PlaneJobHandler, Timings,
};
use mintswarm_core::migrations;
use mintswarm_core::plane;
use mintswarm_core::queue::{PgJobQueue, PgJobQueueError};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_domain::job::{Executor, JobKind, WorkItemKind};
use mintswarm_domain::queue::{
    Holder, Job, JobQueue, Kind, NewJob, NewJobScope, NewWorkItem, RetrySettings, TakeFilter,
};
use serde_json::json;
use tokio::time::Instant;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";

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

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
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

/// A migrated database with project [`PROJECT`] and an admin connection.
async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = admin(&db).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, repo, host, installation_id, weight, row_version) \
             VALUES ($1, 'o/r', 'github.com', 1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    (db, admin)
}

fn queue_on(db: &TestDatabase) -> PgJobQueue {
    PgJobQueue::new(pool_on(db))
}

/// Starts an executor on `db` with `handlers`, the default retries and `timings`.
fn executor(db: &TestDatabase, handlers: Handlers, timings: Timings) -> PlaneExecutor {
    PlaneExecutor::start(
        queue_on(db),
        db.config().clone(),
        handlers,
        RetrySettings::default(),
        timings,
        |_: &ExecutorReport<'_>| {},
    )
}

/// A plane `effect` job on the work item of issue `issue`.
fn effect(issue: u64) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Effect),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

fn effect_handlers(handler: impl PlaneJobHandler + 'static) -> Handlers {
    let mut handlers = Handlers::new();
    handlers.insert(Kind::Job(JobKind::Effect), Arc::new(handler));
    handlers
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(
    admin: &Client,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> T {
    admin
        .query_one(sql, params)
        .await
        .expect("the test database answers")
        .get(0)
}

/// Polls `check` every 20 ms until it holds, failing the test after [`DEADLINE`].
async fn until<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn jobs_left(admin: &Client) -> i64 {
    scalar(
        admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'effect'",
        &[],
    )
    .await
}

#[tokio::test]
async fn an_abandoned_lease_reopens_within_lease_plus_one_tick() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let id = queue
        .insert(vec![effect(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    let _executor = executor(&db, Handlers::new(), TIMINGS);
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(JobKind::Effect)]),
        limit: 1,
        retries: RetrySettings::default(),
    };
    let taken_at = Instant::now();
    let taken = queue
        .take(filter, Holder::Plane("a".into()), TIMINGS.lease)
        .await
        .unwrap();
    assert_eq!(taken.len(), 1);

    until("the expiry", async || {
        scalar::<String>(
            &admin,
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
            == "open"
    })
    .await;
    let margin = Duration::from_millis(800);
    assert!(
        taken_at.elapsed() <= TIMINGS.lease + TIMINGS.expiry_tick + margin,
        "{:?}",
        taken_at.elapsed()
    );
    let last: String = scalar(
        &admin,
        "SELECT last_executor FROM mintswarm.jobs WHERE id = $1",
        &[&key(&id)],
    )
    .await;
    assert_eq!(last, "plane:a");
    let outcomes: Vec<String> = admin
        .query(
            "SELECT outcome FROM mintswarm.job_attempts WHERE job_id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(outcomes, ["lost"]);
}

/// Records which jobs run, failing on any job entered while it already runs.
#[derive(Clone, Default)]
struct Exclusive {
    active: Arc<Mutex<HashSet<JobId>>>,
    runs: Arc<Mutex<HashMap<JobId, u32>>>,
    overlap: Arc<AtomicBool>,
}

impl PlaneJobHandler for Exclusive {
    fn run(&self, job: Job) -> HandlerFuture {
        let this = self.clone();
        Box::pin(async move {
            if !this
                .active
                .lock()
                .expect("unpoisoned")
                .insert(job.id.clone())
            {
                this.overlap.store(true, Ordering::SeqCst);
            }
            *this
                .runs
                .lock()
                .expect("unpoisoned")
                .entry(job.id.clone())
                .or_default() += 1;
            tokio::time::sleep(Duration::from_millis(30)).await;
            this.active.lock().expect("unpoisoned").remove(&job.id);
            Ok(Done::default())
        })
    }
}

#[tokio::test]
async fn two_instances_never_run_one_job_at_once() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let handler = Exclusive::default();
    let _a = executor(&db, effect_handlers(handler.clone()), TIMINGS);
    let _b = executor(&db, effect_handlers(handler.clone()), TIMINGS);
    let ids = queue
        .insert((1..=20).map(effect).collect(), vec![])
        .await
        .unwrap();
    until("every job to complete", async || {
        jobs_left(&admin).await == 0
    })
    .await;
    assert!(!handler.overlap.load(Ordering::SeqCst));
    let runs = handler.runs.lock().expect("unpoisoned").clone();
    assert_eq!(runs.len(), ids.len());
    assert!(runs.values().all(|runs| *runs == 1), "{runs:?}");
}

/// Sets its flag's time when dropped.
struct DropGuard(Arc<Mutex<Option<std::time::Instant>>>);

impl Drop for DropGuard {
    fn drop(&mut self) {
        *self.0.lock().expect("unpoisoned") = Some(std::time::Instant::now());
    }
}

/// Blocks on its first run until dropped, and completes every later run at once.
#[derive(Clone, Default)]
struct FirstBlocks {
    starts: Arc<Mutex<Vec<std::time::Instant>>>,
    dropped: Arc<Mutex<Option<std::time::Instant>>>,
}

impl PlaneJobHandler for FirstBlocks {
    fn run(&self, _job: Job) -> HandlerFuture {
        let this = self.clone();
        Box::pin(async move {
            let first = {
                let mut starts = this.starts.lock().expect("unpoisoned");
                starts.push(std::time::Instant::now());
                starts.len() == 1
            };
            if first {
                let _guard = DropGuard(Arc::clone(&this.dropped));
                std::future::pending::<()>().await;
            }
            Ok(Done::default())
        })
    }
}

#[tokio::test]
async fn a_revoked_lease_cancels_its_handler() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    // Expiry is left to the test, so the job is taken back only once the revocation is seen.
    let timings = Timings {
        expiry_tick: Duration::from_secs(3600),
        ..TIMINGS
    };
    let handler = FirstBlocks::default();
    let _a = executor(&db, effect_handlers(handler.clone()), timings);
    let id = queue
        .insert(vec![effect(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    until("the first run", async || {
        !handler.starts.lock().expect("unpoisoned").is_empty()
    })
    .await;
    let _b = executor(&db, effect_handlers(handler.clone()), timings);

    admin
        .execute(
            "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
             WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    until("the first run to be dropped", async || {
        handler.dropped.lock().expect("unpoisoned").is_some()
    })
    .await;
    let expired = queue.expire(RetrySettings::default()).await.unwrap();
    assert_eq!(expired.len(), 1);
    until("the job to complete", async || jobs_left(&admin).await == 0).await;

    let starts = handler.starts.lock().expect("unpoisoned").clone();
    let dropped = handler
        .dropped
        .lock()
        .unwrap()
        .expect("the first run was dropped");
    assert_eq!(starts.len(), 2);
    assert!(dropped <= starts[1]);
}

/// Records the plane's clock when it runs.
#[derive(Clone)]
struct ClockAtEntry {
    queue: PgJobQueue,
    entered: Arc<Mutex<Option<SystemTime>>>,
}

impl PlaneJobHandler for ClockAtEntry {
    fn run(&self, _job: Job) -> HandlerFuture {
        let this = self.clone();
        Box::pin(async move {
            let now = this.queue.plane_time().await.expect("the queue answers");
            *this.entered.lock().expect("unpoisoned") = Some(now);
            Ok(Done::default())
        })
    }
}

#[tokio::test]
async fn a_delayed_job_waits_for_not_before() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let handler = ClockAtEntry {
        queue: queue.clone(),
        entered: Arc::default(),
    };
    let _executor = executor(&db, effect_handlers(handler.clone()), TIMINGS);
    let id = queue
        .insert(
            vec![NewJob {
                delay: Duration::from_millis(600),
                ..effect(1)
            }],
            vec![],
        )
        .await
        .unwrap()
        .remove(0);
    let not_before: SystemTime = scalar(
        &admin,
        "SELECT not_before FROM mintswarm.jobs WHERE id = $1",
        &[&key(&id)],
    )
    .await;
    until("the run", async || {
        handler.entered.lock().expect("unpoisoned").is_some()
    })
    .await;
    let entered = handler
        .entered
        .lock()
        .expect("unpoisoned")
        .expect("the handler ran");
    assert!(entered >= not_before, "{entered:?} < {not_before:?}");
}

#[tokio::test]
async fn prune_attempts_deletes_old_rows_and_requeues_itself() {
    let (db, admin) = setup().await;
    let day = 24 * 60 * 60;
    let ages = [
        ("old-31d", 31 * day),
        ("old-30d1m", 30 * day + 60),
        ("new-29d", 29 * day),
        ("new-0", 0),
    ];
    for (attempt, age) in ages {
        admin
            .execute(
                "INSERT INTO mintswarm.job_attempts \
                 (job_id, project_id, kind, attempt, lease_epoch, executor, started_at, \
                  ended_at, outcome) \
                 VALUES (0, $1, 'effect', $2, 1, 'plane:x', \
                  now() - make_interval(secs => $3::bigint), \
                  now() - make_interval(secs => $3::bigint), 'succeeded')",
                &[&PROJECT, &attempt, &(age as i64)],
            )
            .await
            .unwrap();
    }
    assert_eq!(ATTEMPT_LOG_RETENTION, Duration::from_secs(30 * day));
    let queue = queue_on(&db);
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::PruneAttempts),
        Arc::new(PruneAttempts::new(queue.clone())),
    );
    let _executor = executor(&db, handlers, TIMINGS);

    until("the prune to run", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'prune_attempts' AND outcome = 'succeeded'",
            &[],
        )
        .await
            == 1
    })
    .await;
    let kept: Vec<String> = admin
        .query(
            "SELECT attempt FROM mintswarm.job_attempts WHERE job_id = 0 ORDER BY attempt",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(kept, ["new-0", "new-29d"]);

    let jobs = admin
        .query(
            "SELECT id, status, not_before, coalesce_key FROM mintswarm.jobs \
             WHERE kind = 'prune_attempts'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    let ran: i64 = scalar(
        &admin,
        "SELECT job_id FROM mintswarm.job_attempts WHERE kind = 'prune_attempts'",
        &[],
    )
    .await;
    assert_eq!(job.get::<_, i64>(0), ran, "the same job re-opened");
    assert_eq!(job.get::<_, String>(1), "open");
    assert_eq!(
        job.get::<_, Option<String>>(3).as_deref(),
        Some(PRUNE_ATTEMPTS_KEY)
    );
    let not_before: SystemTime = job.get(2);
    let now = queue.plane_time().await.unwrap();
    let due = now + PRUNE_INTERVAL;
    let gap = if due > not_before {
        due.duration_since(not_before).unwrap()
    } else {
        not_before.duration_since(due).unwrap()
    };
    assert!(gap < Duration::from_secs(60), "{gap:?}");
}

async fn prune_jobs(admin: &Client) -> i64 {
    scalar(
        admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'prune_attempts'",
        &[],
    )
    .await
}

/// Watches the count of `prune_attempts` jobs for `window`, asserting it never exceeds one, and
/// gives the last count.
async fn watch_prune_jobs(admin: &Client, window: Duration) -> i64 {
    let start = Instant::now();
    let mut last = prune_jobs(admin).await;
    while start.elapsed() < window {
        assert!(last <= 1, "{last} prune_attempts jobs");
        tokio::time::sleep(Duration::from_millis(20)).await;
        last = prune_jobs(admin).await;
    }
    last
}

#[tokio::test]
async fn several_instances_plan_one_prune_job() {
    let (db, admin) = setup().await;
    let executors: Vec<PlaneExecutor> = (0..3)
        .map(|_| executor(&db, Handlers::new(), TIMINGS))
        .collect();
    until("the prune job to be planned", async || {
        prune_jobs(&admin).await >= 1
    })
    .await;
    assert_eq!(watch_prune_jobs(&admin, Duration::from_secs(1)).await, 1);
    let _fourth = executor(&db, Handlers::new(), TIMINGS);
    assert_eq!(watch_prune_jobs(&admin, Duration::from_secs(1)).await, 1);
    drop(executors);
}

#[tokio::test]
async fn the_job_queue_opens_once_the_leader_has_migrated() {
    let db = pg::database().await.expect("a test database");
    let reports = Arc::new(Mutex::new(Vec::new()));
    let open = plane::open_job_queue(db.config(), Duration::from_millis(50), {
        let reports = Arc::clone(&reports);
        move |error: &PgJobQueueError| {
            reports
                .lock()
                .unwrap()
                .push(matches!(error, PgJobQueueError::NotMigrated));
        }
    })
    .expect("the pool settings are valid");
    let opening = tokio::spawn(open);
    until("the first report", async || {
        !reports.lock().expect("unpoisoned").is_empty()
    })
    .await;
    assert!(!opening.is_finished());
    migrations::apply(db.config(), migrations::embedded())
        .await
        .expect("the migrations apply");
    let queue = tokio::time::timeout(DEADLINE, opening)
        .await
        .expect("the queue opens")
        .expect("the task ends");
    queue.schema_ready().await.expect("the schema is ready");
    let reports = reports.lock().expect("unpoisoned").clone();
    assert_eq!(reports, [true], "one report per kind of error");
}
