//! The plane executor against a real database: lease expiry, mutual exclusion between
//! instances, cancellation on a revoked lease and on renewals that hang, `not_before`,
//! attempt-log pruning, the one `prune_attempts` job and its re-opening once exhausted by a
//! failure or a lost lease, the re-opening of exhausted jobs of a handler kind that asks for it
//! and never of a refused one, how often an idle executor takes and how soon it takes a job that
//! becomes due or is added, the job queue's opening once the leader has migrated, and the facts a
//! handler hands to its job's completion or failure.
//!
//! Every wait polls with a bounded deadline; the timings are short, with margins for a loaded
//! machine. Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::executor::prune::{ATTEMPT_LOG_RETENTION, PRUNE_INTERVAL, PruneAttempts};
use mintswarm_core::executor::{
    Done, ExecutorReport, HandlerFailure, HandlerFuture, Handlers, PRUNE_ATTEMPTS_KEY,
    PlaneExecutor, PlaneJobHandler, RepeatingJob, Timings,
};
use mintswarm_core::facts;
use mintswarm_core::migrations;
use mintswarm_core::plane;
use mintswarm_core::queue::{LockReport, PgJobQueue, PgJobQueueError};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, JobId, MappingName, ProjectId, TrackerKey};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::queue::{Retries, RetryClass};
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Edge, Holder, Job, JobQueue, JobScope, NewJob, NewJobScope, NewWorkItem,
    RetrySettings, ServiceScope, TakeFilter,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, JobStatus, WorkItemKind};
use mintswarm_proto::otlp::Export;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::json;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";

/// Short timings: a 1 s lease renewed every 200 ms, a 200 ms expiry tick and a 100 ms poll.
const TIMINGS: Timings = Timings {
    lease: Duration::from_secs(1),
    renew: Duration::from_millis(200),
    expiry_tick: Duration::from_millis(200),
    grace: Duration::ZERO,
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
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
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
    executor_with(db, handlers, RetrySettings::default(), timings)
}

/// Starts an executor on `db` with `handlers`, `retries` and `timings`.
fn executor_with(
    db: &TestDatabase,
    handlers: Handlers,
    retries: RetrySettings,
    timings: Timings,
) -> PlaneExecutor {
    PlaneExecutor::start(
        queue_on(db),
        db.config().clone(),
        handlers,
        vec![RepeatingJob::prune_attempts()],
        retries,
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
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EFFECT'",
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
            == JobStatus::Open.as_str_name()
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
    assert_eq!(outcomes, ["ATTEMPT_OUTCOME_KIND_LOST"]);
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

/// Signals when its run starts, then blocks until dropped and signals the drop.
#[derive(Clone)]
struct SignalsDrop {
    started: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    dropped: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

/// Sends on its channel when dropped.
struct SendOnDrop(Option<oneshot::Sender<()>>);

impl Drop for SendOnDrop {
    fn drop(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

impl PlaneJobHandler for SignalsDrop {
    fn run(&self, _job: Job) -> HandlerFuture {
        let this = self.clone();
        Box::pin(async move {
            let _guard = SendOnDrop(this.dropped.lock().expect("unpoisoned").take());
            if let Some(started) = this.started.lock().expect("unpoisoned").take() {
                let _ = started.send(());
            }
            std::future::pending::<()>().await;
            Ok(Done::default())
        })
    }
}

#[tokio::test]
async fn a_lease_whose_renewals_hang_is_abandoned_before_it_lapses() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    // A lease of 2 s, so the handler is due to be dropped 500 ms before the lease lapses; expiry
    // is left out, so nothing but the overdue watch can end the run.
    let timings = Timings {
        lease: Duration::from_secs(2),
        renew: Duration::from_millis(500),
        expiry_tick: Duration::from_secs(3600),
        ..TIMINGS
    };
    let (started, on_start) = oneshot::channel();
    let (dropped, on_drop) = oneshot::channel();
    let handler = SignalsDrop {
        started: Arc::new(Mutex::new(Some(started))),
        dropped: Arc::new(Mutex::new(Some(dropped))),
    };
    let reports = Arc::new(Mutex::new(Vec::new()));
    let _executor = PlaneExecutor::start(
        queue_on(&db),
        db.config().clone(),
        effect_handlers(handler),
        vec![RepeatingJob::prune_attempts()],
        RetrySettings::default(),
        timings,
        {
            let reports = Arc::clone(&reports);
            move |report: &ExecutorReport<'_>| {
                let line = match report {
                    ExecutorReport::Aborted { revoked, .. } => format!("aborted revoked={revoked}"),
                    ExecutorReport::TimedOut(step) => format!("timed_out {}", step.as_str()),
                    _ => return,
                };
                reports.lock().expect("unpoisoned").push(line);
            }
        },
    );
    let id = queue
        .insert(vec![effect(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    tokio::time::timeout(DEADLINE, on_start)
        .await
        .expect("the run starts")
        .expect("the handler signals");

    // Holding the job's row makes every renewal hang until the transaction ends.
    admin.batch_execute("BEGIN").await.unwrap();
    let lapses: SystemTime = scalar(
        &admin,
        "SELECT lease_expires_at FROM mintswarm.jobs WHERE id = $1 FOR UPDATE",
        &[&key(&id)],
    )
    .await;
    tokio::time::timeout(DEADLINE, on_drop)
        .await
        .expect("the run is dropped while the renewals hang")
        .expect("the handler signals");
    let now: SystemTime = scalar(&admin, "SELECT clock_timestamp()", &[]).await;
    assert!(
        now < lapses,
        "dropped at {now:?}, the lease lapsed at {lapses:?}"
    );
    let status: String = scalar(
        &admin,
        "SELECT status FROM mintswarm.jobs WHERE id = $1",
        &[&key(&id)],
    )
    .await;
    assert_eq!(status, JobStatus::Leased.as_str_name());
    admin.batch_execute("ROLLBACK").await.unwrap();

    let reports = reports.lock().expect("unpoisoned").clone();
    assert!(
        reports.contains(&"aborted revoked=false".to_owned()),
        "{reports:?}"
    );
    assert!(
        reports.contains(&"timed_out renew".to_owned()),
        "{reports:?}"
    );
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

/// Starts an executor on `queue` with `handlers`, no repeating job and a poll of `poll`, and
/// waits until its `LISTEN` is in place, so that no notification sent from now on is missed.
async fn listening_executor(
    db: &TestDatabase,
    admin: &Client,
    queue: &PgJobQueue,
    handlers: Handlers,
    poll: Duration,
) -> PlaneExecutor {
    let executor = PlaneExecutor::start(
        queue.clone(),
        db.config().clone(),
        handlers,
        Vec::new(),
        RetrySettings::default(),
        Timings { poll, ..TIMINGS },
        |_: &ExecutorReport<'_>| {},
    );
    until("the LISTEN", async || {
        scalar(
            admin,
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
             WHERE datname = current_database() AND query = 'LISTEN msw_jobs' \
             AND state = 'idle')",
            &[],
        )
        .await
    })
    .await;
    executor
}

/// When `id` is due, by the database's clock.
async fn not_before_of(admin: &Client, id: &JobId) -> SystemTime {
    scalar(
        admin,
        "SELECT not_before FROM mintswarm.jobs WHERE id = $1",
        &[&key(id)],
    )
    .await
}

/// With no job it can run, an executor takes at most once per poll. Each locked transaction is a
/// take: an idle expiry pass stops at its lock-free probe, and no repeating job is planned.
#[tokio::test]
async fn an_idle_executor_takes_at_most_once_per_poll() {
    const POLL: Duration = Duration::from_millis(200);
    let (db, admin) = setup().await;
    let setup_queue = queue_on(&db);
    let ids = setup_queue
        .insert(
            vec![
                NewJob {
                    delay: Duration::from_secs(3600),
                    ..effect(1)
                },
                effect(1),
                effect(2),
                effect(3),
            ],
            vec![],
        )
        .await
        .unwrap();
    setup_queue
        .link(Edge {
            blocked: ids[1].clone(),
            blocker: ids[0].clone(),
            reason: BlockReason::Pipeline,
        })
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.work_items SET paused = true \
             WHERE id = (SELECT work_item_id FROM mintswarm.jobs WHERE id = $1)",
            &[&key(&ids[2])],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = $2 WHERE id = $1",
            &[
                &key(&ids[3]),
                &i32::try_from(Retries::default().max_attempts).unwrap(),
            ],
        )
        .await
        .unwrap();

    let takes = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&takes);
    let queue = queue_on(&db).with_lock_report(LockReport::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    let handler = ClockAtEntry {
        queue: setup_queue,
        entered: Arc::default(),
    };
    let _executor =
        listening_executor(&db, &admin, &queue, effect_handlers(handler.clone()), POLL).await;
    tokio::time::sleep(POLL * 2).await;

    let started = Instant::now();
    let before = takes.load(Ordering::SeqCst);
    tokio::time::sleep(POLL * 10).await;
    let taken = takes.load(Ordering::SeqCst) - before;
    let polls = started.elapsed().as_millis() / POLL.as_millis();
    // One more for the take at the window's edge, and one for the wake `listen` sends after its
    // `LISTEN`, should a stalled machine deliver it this late.
    assert!(taken >= 2, "{taken} takes in {polls} polls");
    assert!(
        u128::from(taken) <= polls + 2,
        "{taken} takes in {polls} polls"
    );
    assert!(handler.entered.lock().expect("unpoisoned").is_none());
}

/// Nothing announces a `not_before` that passes: the executor wakes for it by itself.
#[tokio::test]
async fn a_job_that_becomes_due_is_taken_before_the_poll() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let handler = ClockAtEntry {
        queue: queue.clone(),
        entered: Arc::default(),
    };
    let _executor = listening_executor(
        &db,
        &admin,
        &queue,
        effect_handlers(handler.clone()),
        Duration::from_secs(60),
    )
    .await;
    let id = queue
        .insert(
            vec![NewJob {
                delay: Duration::from_secs(1),
                ..effect(1)
            }],
            vec![],
        )
        .await
        .unwrap()
        .remove(0);
    let not_before = not_before_of(&admin, &id).await;
    until("the run", async || {
        handler.entered.lock().expect("unpoisoned").is_some()
    })
    .await;
    let entered = handler
        .entered
        .lock()
        .expect("unpoisoned")
        .expect("the handler ran");
    let late = entered
        .duration_since(not_before)
        .expect("not before it is due");
    assert!(late <= Duration::from_secs(5), "{late:?} late");
}

#[tokio::test]
async fn a_job_added_while_the_executor_waits_is_taken_at_once() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let handler = ClockAtEntry {
        queue: queue.clone(),
        entered: Arc::default(),
    };
    let _executor = listening_executor(
        &db,
        &admin,
        &queue,
        effect_handlers(handler.clone()),
        Duration::from_secs(60),
    )
    .await;
    let inserted = Instant::now();
    queue.insert(vec![effect(1)], vec![]).await.unwrap();
    until("the run", async || {
        handler.entered.lock().expect("unpoisoned").is_some()
    })
    .await;
    let waited = inserted.elapsed();
    assert!(waited <= Duration::from_secs(5), "{waited:?}");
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
                 VALUES (0, $1, 'JOB_KIND_EFFECT', $2, 1, 'plane:x', \
                  now() - make_interval(secs => $3::bigint), \
                  now() - make_interval(secs => $3::bigint), 'ATTEMPT_OUTCOME_KIND_SUCCEEDED')",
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
             WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS' AND outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'",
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
             WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    let ran: i64 = scalar(
        &admin,
        "SELECT job_id FROM mintswarm.job_attempts WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
        &[],
    )
    .await;
    assert_eq!(job.get::<_, i64>(0), ran, "the same job re-opened");
    assert_eq!(job.get::<_, String>(1), JobStatus::Open.as_str_name());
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

/// Fails every run.
struct AlwaysFails;

impl PlaneJobHandler for AlwaysFails {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Err(AttemptFailure::failed().into()) })
    }
}

/// Fails every job as throttled, with the host asking for an hour's wait.
struct ThrottledForAnHour;

impl PlaneJobHandler for ThrottledForAnHour {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async {
            Err(AttemptFailure {
                outcome: AttemptOutcomeKind::Throttled,
                retry_after: Some(Duration::from_secs(3600)),
                class: RetryClass::Retryable,
            }
            .into())
        })
    }
}

#[tokio::test]
async fn a_handler_wait_longer_than_the_backoff_sets_not_before() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let id = queue
        .insert(vec![effect(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    let _executor = executor(&db, effect_handlers(ThrottledForAnHour), TIMINGS);
    until("the throttled run", async || {
        scalar::<String>(
            &admin,
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
            == JobStatus::Failed.as_str_name()
    })
    .await;
    let attempts: i32 = scalar(
        &admin,
        "SELECT attempts FROM mintswarm.jobs WHERE id = $1",
        &[&key(&id)],
    )
    .await;
    assert_eq!(attempts, 1);
    // The default backoff is 30 s; the host's hour wins, from the clock the failure ended at.
    let waits_the_hour: bool = scalar(
        &admin,
        "SELECT j.not_before >= a.ended_at + interval '3600 seconds' \
         FROM mintswarm.jobs j JOIN mintswarm.job_attempts a ON a.job_id = j.id \
         WHERE j.id = $1",
        &[&key(&id)],
    )
    .await;
    assert!(waits_the_hour);
    let outcome: String = scalar(
        &admin,
        "SELECT outcome FROM mintswarm.job_attempts WHERE job_id = $1",
        &[&key(&id)],
    )
    .await;
    assert_eq!(outcome, "ATTEMPT_OUTCOME_KIND_THROTTLED");
}

/// The status, counted failures and `not_before` of the one `prune_attempts` job.
async fn prune_job(admin: &Client) -> (String, i32, SystemTime) {
    let row = admin
        .query_one(
            "SELECT status, attempts, not_before FROM mintswarm.jobs \
             WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
            &[],
        )
        .await
        .expect("one prune_attempts job");
    (row.get(0), row.get(1), row.get(2))
}

#[tokio::test]
async fn an_exhausted_prune_job_is_reopened_for_its_next_run() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let mut handlers = Handlers::new();
    handlers.insert(Kind::Job(JobKind::PruneAttempts), Arc::new(AlwaysFails));
    let mut retries = RetrySettings::default();
    retries.by_kind.insert(
        JobKind::PruneAttempts,
        Retries {
            max_attempts: 1,
            backoff_seconds: 30,
        },
    );
    let executor = executor_with(&db, handlers, retries.clone(), TIMINGS);
    until("the failed run", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS' AND outcome = 'ATTEMPT_OUTCOME_KIND_FAILED'",
            &[],
        )
        .await
            == 1
    })
    .await;
    until("the re-opening", async || {
        prune_job(&admin).await.0 == JobStatus::Open.as_str_name()
    })
    .await;
    let (_, attempts, not_before) = prune_job(&admin).await;
    assert_eq!(attempts, 0);
    let due = queue.plane_time().await.unwrap() + PRUNE_INTERVAL;
    let gap = if due > not_before {
        due.duration_since(not_before).unwrap()
    } else {
        not_before.duration_since(due).unwrap()
    };
    assert!(gap < Duration::from_secs(60), "{gap:?}");
    drop(executor);

    // An exhausted job left from before, here by an instance that stopped before re-opening
    // it, is re-opened at once at start.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1 \
             WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
            &[],
        )
        .await
        .unwrap();
    let restarted = executor_with(&db, Handlers::new(), retries.clone(), TIMINGS);
    until("the re-opening at start", async || {
        prune_job(&admin).await.0 == JobStatus::Open.as_str_name()
    })
    .await;
    let (_, attempts, not_before) = prune_job(&admin).await;
    assert_eq!(attempts, 0);
    assert!(not_before <= queue.plane_time().await.unwrap());
    drop(restarted);

    // So is one an expiry exhausted, `open` with its retries spent, which no take picks up.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', attempts = 1, \
             not_before = now() + interval '1 day' WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
            &[],
        )
        .await
        .unwrap();
    let _restarted = executor_with(&db, Handlers::new(), retries, TIMINGS);
    until("the re-opening of an expired job at start", async || {
        prune_job(&admin).await.1 == 0
    })
    .await;
    let (status, _, not_before) = prune_job(&admin).await;
    assert_eq!(status, JobStatus::Open.as_str_name());
    assert!(not_before <= queue.plane_time().await.unwrap());
}

#[tokio::test]
async fn a_prune_job_exhausted_by_a_lost_lease_is_reopened_for_its_next_run() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let mut retries = RetrySettings::default();
    retries.by_kind.insert(
        JobKind::PruneAttempts,
        Retries {
            max_attempts: 1,
            backoff_seconds: 30,
        },
    );
    // No handlers: the executor plans the job and runs the expiry tick, and the test holds the
    // lease, never renewing it.
    let _executor = executor_with(&db, Handlers::new(), retries.clone(), TIMINGS);
    until("the prune job to be planned", async || {
        prune_jobs(&admin).await == 1
    })
    .await;
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(JobKind::PruneAttempts)]),
        limit: 1,
        retries,
    };
    let taken = queue
        .take(filter, Holder::Plane("a".into()), TIMINGS.lease)
        .await
        .unwrap();
    assert_eq!(taken.len(), 1);

    until("the lost attempt and the re-opening", async || {
        let lost = scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS' AND outcome = 'ATTEMPT_OUTCOME_KIND_LOST'",
            &[],
        )
        .await;
        let (status, attempts, _) = prune_job(&admin).await;
        lost == 1 && status == JobStatus::Open.as_str_name() && attempts == 0
    })
    .await;
    let (_, _, not_before) = prune_job(&admin).await;
    let due = queue.plane_time().await.unwrap() + PRUNE_INTERVAL;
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
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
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

/// Fails every run, and asks for its exhausted jobs to be re-opened `after` later.
struct FailsAndReopens {
    after: Duration,
}

impl PlaneJobHandler for FailsAndReopens {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Err(AttemptFailure::failed().into()) })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(self.after)
    }
}

/// Succeeds every run, and asks for its exhausted jobs to be re-opened `after` later.
struct SucceedsAndReopens {
    after: Duration,
}

impl PlaneJobHandler for SucceedsAndReopens {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Ok(Done::default()) })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(self.after)
    }
}

/// An `evaluate` service job of number `issue` under its own key.
fn evaluate(issue: u64) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: Some(IssueNumber(issue)),
        }),
        kind: Kind::Job(JobKind::Evaluate),
        coalesce_key: Some(format!("evaluate:{PROJECT}:{issue}")),
        ..effect(issue)
    }
}

async fn row_of(admin: &Client, id: &JobId) -> (String, i32, SystemTime) {
    let row = admin
        .query_one(
            "SELECT status, attempts, not_before FROM mintswarm.jobs WHERE id = $1",
            &[&key(id)],
        )
        .await
        .expect("the job is there");
    (row.get(0), row.get(1), row.get(2))
}

#[tokio::test]
async fn an_exhausted_job_of_a_reopened_kind_is_reopened_after_its_delay() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let after = Duration::from_secs(3600);
    let evaluate_id = queue
        .insert(vec![evaluate(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    let effect_id = queue
        .insert(vec![effect(2)], vec![])
        .await
        .unwrap()
        .remove(0);
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::Evaluate),
        Arc::new(FailsAndReopens { after }),
    );
    handlers.insert(Kind::Job(JobKind::Effect), Arc::new(AlwaysFails));
    let once = Retries {
        max_attempts: 1,
        backoff_seconds: 30,
    };
    let retries = RetrySettings {
        default: once,
        ..RetrySettings::default()
    };
    let executor = executor_with(&db, handlers, retries.clone(), TIMINGS);
    until("the failed run", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts WHERE job_id = $1",
            &[&key(&evaluate_id)],
        )
        .await
            == 1
    })
    .await;
    until("the re-opening", async || {
        let (status, attempts, _) = row_of(&admin, &evaluate_id).await;
        status == JobStatus::Open.as_str_name() && attempts == 0
    })
    .await;
    let (_, _, not_before) = row_of(&admin, &evaluate_id).await;
    let due = queue.plane_time().await.unwrap() + after;
    let gap = if due > not_before {
        due.duration_since(not_before).unwrap()
    } else {
        not_before.duration_since(due).unwrap()
    };
    assert!(gap < Duration::from_secs(60), "{gap:?}");
    until("the effect's failure", async || {
        row_of(&admin, &effect_id).await.0 == JobStatus::Failed.as_str_name()
    })
    .await;
    let (status, attempts, _) = row_of(&admin, &effect_id).await;
    assert_eq!(
        (status.as_str(), attempts),
        (JobStatus::Failed.as_str_name(), 1),
        "left exhausted"
    );
    drop(executor);

    // An exhausted job left from before is re-opened at once at start: the
    // run that succeeds is due only because that re-opening has no delay.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1 WHERE id = $1",
            &[&key(&evaluate_id)],
        )
        .await
        .unwrap();
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::Evaluate),
        Arc::new(SucceedsAndReopens { after }),
    );
    let restarted = executor_with(&db, handlers, retries, TIMINGS);
    until("the run after the re-opening at start", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE job_id = $1 AND outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'",
            &[&key(&evaluate_id)],
        )
        .await
            == 1
    })
    .await;
    drop(restarted);
    let (status, attempts, _) = row_of(&admin, &effect_id).await;
    assert_eq!(
        (status.as_str(), attempts),
        (JobStatus::Failed.as_str_name(), 1),
        "never re-opened"
    );
}

/// Refuses the job of issue 1 with the never-retry class and fails every other job plainly, and
/// asks for its exhausted jobs to be re-opened `after` later: one handler, since a kind has one.
struct RefusesOrFails {
    after: Duration,
}

impl PlaneJobHandler for RefusesOrFails {
    fn run(&self, job: Job) -> HandlerFuture {
        let refuse = matches!(
            job.scope,
            JobScope::Service(ServiceScope {
                issue: Some(IssueNumber(1)),
                ..
            })
        );
        Box::pin(async move {
            Err(if refuse {
                AttemptFailure::refused(AttemptOutcomeKind::Failed)
            } else {
                AttemptFailure::failed()
            }
            .into())
        })
    }

    fn reopen_exhausted(&self) -> Option<Duration> {
        Some(self.after)
    }
}

/// Whether job `id` is refused.
async fn refused(admin: &Client, id: &JobId) -> bool {
    scalar::<bool>(
        admin,
        "SELECT refused_at IS NOT NULL FROM mintswarm.jobs WHERE id = $1",
        &[&key(id)],
    )
    .await
}

/// Job `id`'s attempt rows, with outcome `outcome` when one is given.
async fn attempts_logged(admin: &Client, id: &JobId, outcome: Option<&str>) -> i64 {
    scalar::<i64>(
        admin,
        "SELECT count(*) FROM mintswarm.job_attempts \
         WHERE job_id = $1 AND ($2::text IS NULL OR outcome = $2::text)",
        &[&key(id), &outcome],
    )
    .await
}

#[tokio::test]
async fn a_refused_job_of_a_reopened_kind_is_never_reopened() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let after = Duration::from_secs(3600);
    let once = Retries {
        max_attempts: 1,
        backoff_seconds: 30,
    };
    let retries = RetrySettings {
        default: once,
        ..RetrySettings::default()
    };
    let refused_id = queue
        .insert(vec![evaluate(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::Evaluate),
        Arc::new(RefusesOrFails { after }),
    );
    let executor = executor_with(&db, handlers, retries.clone(), TIMINGS);
    until("the refusal", async || {
        attempts_logged(&admin, &refused_id, None).await == 1 && refused(&admin, &refused_id).await
    })
    .await;
    // The control's escalation wakes a re-open pass, which begins after the refusal committed.
    let control_id = queue
        .insert(vec![evaluate(2)], vec![])
        .await
        .unwrap()
        .remove(0);
    until("the control's re-opening", async || {
        attempts_logged(&admin, &control_id, None).await == 1 && {
            let (status, attempts, _) = row_of(&admin, &control_id).await;
            status == JobStatus::Open.as_str_name() && attempts == 0
        }
    })
    .await;
    let (status, attempts, _) = row_of(&admin, &refused_id).await;
    assert_eq!(
        (status.as_str(), attempts),
        (JobStatus::Failed.as_str_name(), 1),
        "never re-opened"
    );
    assert!(refused(&admin, &refused_id).await);
    assert_eq!(attempts_logged(&admin, &refused_id, None).await, 1);
    drop(executor);

    // Both are left exhausted from before; the re-opening at start takes only the control,
    // whose run is due only because that re-opening has no delay.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1 WHERE id = ANY($1)",
            &[&vec![key(&control_id), key(&refused_id)]],
        )
        .await
        .unwrap();
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::Evaluate),
        Arc::new(SucceedsAndReopens { after }),
    );
    let restarted = executor_with(&db, handlers, retries, TIMINGS);
    until(
        "the control's run after the re-opening at start",
        async || {
            attempts_logged(&admin, &control_id, Some("ATTEMPT_OUTCOME_KIND_SUCCEEDED")).await == 1
        },
    )
    .await;
    drop(restarted);
    let (status, attempts, _) = row_of(&admin, &refused_id).await;
    assert_eq!(
        (status.as_str(), attempts),
        (JobStatus::Failed.as_str_name(), 1),
        "still refused"
    );
    assert!(refused(&admin, &refused_id).await);
    assert_eq!(
        attempts_logged(&admin, &refused_id, Some("ATTEMPT_OUTCOME_KIND_SUCCEEDED")).await,
        0
    );
}

/// The key of the work item of issue 1 on the tracker `o/r`.
const ITEM_KEY: &str = "github.com/o/r#1";

/// A plane `state_changed` fact about the work item of issue 1, entering `to`.
fn plane_fact(to: &str) -> Export {
    let tracker = Tracker {
        tracker_key: TrackerKey::new("main").expect("a tracker key"),
        kind: Host::Github,
        locator: "o/r".to_owned(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Tracking,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: None,
    };
    let item = facts::plane::plane_item(
        &tracker,
        IssueNumber(1),
        IssueType::Implementation,
        Vec::new(),
    )
    .expect("an item");
    let origin = facts::plane::plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host");
    facts::plane::plane_fact(&origin, item, |item, provenance| {
        Fact::StateChanged(LogFact {
            item,
            time: 1_767_000_000_000_000_000,
            concerns: None,
            attributes: kinds::StateChanged {
                provenance,
                from: "ready".to_owned(),
                to: to.to_owned(),
                cause: None,
                delivery: None,
            },
        })
    })
    .expect("a plane fact")
}

/// A record whose fact does not decode: a plane fact with an event no kind has.
fn undecodable() -> Export {
    let mut export = plane_fact("broken");
    let Export::Logs(request) = &mut export else {
        panic!("a state_changed fact is a log");
    };
    request.resource_logs[0].scope_logs[0].log_records[0].event_name =
        "mintswarm.no.such.event".to_owned();
    export
}

/// The facts rows stored under [`ITEM_KEY`].
async fn item_facts(admin: &Client) -> i64 {
    scalar(
        admin,
        "SELECT count(*) FROM mintswarm.facts WHERE item = $1",
        &[&ITEM_KEY],
    )
    .await
}

/// Completes every run with `facts`.
struct DoneWith(Vec<Export>);

impl PlaneJobHandler for DoneWith {
    fn run(&self, _job: Job) -> HandlerFuture {
        let facts = self.0.clone();
        Box::pin(async move {
            Ok(Done {
                facts,
                ..Done::default()
            })
        })
    }
}

/// Fails every run with `facts`.
struct FailsWith(Vec<Export>);

impl PlaneJobHandler for FailsWith {
    fn run(&self, _job: Job) -> HandlerFuture {
        let facts = self.0.clone();
        Box::pin(async move { Err(HandlerFailure::with_facts(AttemptFailure::failed(), facts)) })
    }
}

#[tokio::test]
async fn a_done_with_two_facts_stores_both_after_the_commit() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    queue.insert(vec![effect(1)], vec![]).await.unwrap();
    let handler = DoneWith(vec![plane_fact("implementing"), plane_fact("reviewing")]);
    let _executor = executor(&db, effect_handlers(handler), TIMINGS);
    until("the completion", async || jobs_left(&admin).await == 0).await;
    assert_eq!(item_facts(&admin).await, 2);
}

#[tokio::test]
async fn a_failure_with_facts_stores_them() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let id = queue
        .insert(vec![effect(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    let handler = FailsWith(vec![plane_fact("blocked")]);
    let _executor = executor(&db, effect_handlers(handler), TIMINGS);
    until("the failed attempt", async || {
        attempts_logged(&admin, &id, Some("ATTEMPT_OUTCOME_KIND_FAILED")).await >= 1
    })
    .await;
    assert_eq!(item_facts(&admin).await, 1);
}

#[tokio::test]
async fn a_refused_fact_is_reported_and_the_job_completes() {
    let (db, admin) = setup().await;
    let queue = queue_on(&db);
    let id = queue
        .insert(vec![effect(1)], vec![])
        .await
        .unwrap()
        .remove(0);
    let reported = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reported);
    let _executor = PlaneExecutor::start(
        queue_on(&db),
        db.config().clone(),
        effect_handlers(DoneWith(vec![undecodable()])),
        vec![RepeatingJob::prune_attempts()],
        RetrySettings::default(),
        TIMINGS,
        move |report: &ExecutorReport<'_>| {
            if let ExecutorReport::FactsRefused { job, refused } = report {
                seen.lock().unwrap().push(((*job).clone(), refused.len()));
            }
        },
    );
    until("the completion", async || jobs_left(&admin).await == 0).await;
    until("the report", async || !reported.lock().unwrap().is_empty()).await;
    assert_eq!(
        attempts_logged(&admin, &id, Some("ATTEMPT_OUTCOME_KIND_SUCCEEDED")).await,
        1
    );
    assert_eq!(*reported.lock().unwrap(), [(id, 1)]);
    assert_eq!(item_facts(&admin).await, 0);
}
