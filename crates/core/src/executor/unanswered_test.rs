//! An unanswered commit of the executor's own: a repeating job that a `fail` or an `expire` may
//! have exhausted is re-opened all the same, also when the `fail` is aborted half-way. Each test
//! runs an executor whose queue is behind a [`Relay`] that passes the commit on and loses its
//! answer, so the job is exhausted and the executor cannot know it.
//!
//! The executor's single statements without an answer: an expiry pass whose probe got none fails
//! and a later pass takes the lease back, and a renewal the executor gives up closes its
//! connection and never counts as one that held the lease.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_domain::ids::Fence;
use mintswarm_domain::queue::Retries;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Holder, Job, JobQueue, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use tokio::time::Instant;
use tokio_postgres::{Client, NoTls};

use super::{
    ExecutorReport, HandlerFuture, Handlers, PlaneExecutor, PlaneJobHandler, RepeatingJob, Running,
    Shared, Step, Timings, lock, renew_pass,
};
use crate::migrations;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::testing::pg::silent::{Last, Relay, bounded, pool};
use crate::testing::pg::{self, TestDatabase};

/// What the statement that exhausts a failed job begins with, and no other statement holds.
const FAILS: &str = "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED'";

/// What only the statement that takes expired leases back holds.
const EXPIRES: &str = "'ATTEMPT_OUTCOME_KIND_LOST'";

/// What the startup message of every connection holds, which arms a relay at once.
pub(super) const STARTUP: &str = "user";

/// What only the expiry pass's lock-free probe holds.
const EXPIRY_PROBE: &str = "lease_expires_at <= statement_timestamp())";

/// What only the renewal's statement holds.
const RENEWAL: &str = "make_interval(secs => $3) FROM unnest($1::text[]";

/// A lease no test outlives, renewed so seldom that no renewal is sent.
const QUIET: Timings = Timings {
    lease: Duration::from_secs(600),
    renew: Duration::from_secs(120),
    expiry_tick: Duration::from_secs(120),
    grace: Duration::ZERO,
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// Fails every run.
struct AlwaysFails;

impl PlaneJobHandler for AlwaysFails {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Err(AttemptFailure::failed().into()) })
    }
}

/// What an executor reported, in the words the tests ask for.
#[derive(Clone, Default)]
pub(super) struct Reports(pub(super) Arc<Mutex<Vec<String>>>);

impl Reports {
    pub(super) fn add(&self, report: &ExecutorReport<'_>) {
        let text = match report {
            ExecutorReport::QueueFailed {
                step,
                error: PgJobQueueError::Unanswered(error),
            } if error.may_have_committed() => unanswered(*step),
            ExecutorReport::QueueFailed {
                step,
                error: PgJobQueueError::Unanswered(_),
            } => format!("unanswered statement of {}", step.as_str()),
            ExecutorReport::Exhausted(_) => "exhausted".to_owned(),
            ExecutorReport::Graced(_) => "graced".to_owned(),
            ExecutorReport::Aborted { revoked: true, .. } => "revoked".to_owned(),
            other => format!("{other:?}"),
        };
        self.0.lock().expect("unpoisoned").push(text);
    }

    /// Where `text` first is among the reports.
    pub(super) fn first(&self, text: &str) -> Option<usize> {
        self.0
            .lock()
            .expect("unpoisoned")
            .iter()
            .position(|report| report == text)
    }

    pub(super) fn hold(&self, text: &str) -> bool {
        self.0
            .lock()
            .expect("unpoisoned")
            .iter()
            .any(|report| report == text)
    }
}

/// The report of an unanswered commit of `step`.
fn unanswered(step: Step) -> String {
    format!("unanswered commit of {}", step.as_str())
}

/// Retries that one lost or failed attempt exhausts.
pub(super) fn one_attempt() -> RetrySettings {
    let mut retries = RetrySettings::default();
    retries.by_kind.insert(
        JobKind::PruneAttempts,
        Retries {
            max_attempts: 1,
            backoff_seconds: 0,
        },
    );
    retries
}

pub(super) async fn setup() -> (TestDatabase, Client) {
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

/// Starts an executor on `queue` that plans the one `prune_attempts` job.
fn start(
    db: &TestDatabase,
    queue: PgJobQueue,
    handlers: Handlers,
    timings: Timings,
) -> (PlaneExecutor, Reports) {
    let reports = Reports::default();
    let sink = reports.clone();
    let executor = PlaneExecutor::start(
        queue,
        db.config().clone(),
        handlers,
        vec![RepeatingJob::prune_attempts()],
        one_attempt(),
        timings,
        move |report: &ExecutorReport<'_>| sink.add(report),
    );
    (executor, reports)
}

fn failing() -> Handlers {
    let mut handlers = Handlers::new();
    handlers.insert(Kind::Job(JobKind::PruneAttempts), Arc::new(AlwaysFails));
    handlers
}

/// Waits until the job was exhausted by its one attempt, which ended with `outcome`, and is
/// re-opened for its next run, a day away.
async fn until_reopened(admin: &Client, outcome: &str) {
    loop {
        let reopened: bool = admin
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs j \
                 JOIN mintswarm.job_attempts a ON a.job_id = j.id \
                 WHERE j.kind = 'JOB_KIND_PRUNE_ATTEMPTS' AND j.status = 'JOB_STATUS_OPEN' \
                 AND j.attempts = 0 AND j.not_before > now() + interval '1 hour' \
                 AND a.outcome = $1)",
                &[&outcome],
            )
            .await
            .expect("the test database answers")
            .get(0);
        if reopened {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_job_whose_failure_got_no_answer_is_reopened() {
    let (db, admin) = setup().await;
    let relay = Relay::start(db.config(), FAILS, "COMMIT", Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let (_executor, reports) = start(&db, queue, failing(), QUIET);
    bounded(until_reopened(&admin, "ATTEMPT_OUTCOME_KIND_FAILED")).await;
    assert!(reports.hold(&unanswered(Step::Fail)), "{:?}", reports.0);
}

#[tokio::test]
async fn a_job_whose_failure_was_aborted_half_way_is_reopened() {
    let (db, admin) = setup().await;
    let relay = Relay::start(db.config(), FAILS, "COMMIT", Last::Passed).await;
    // No signal ends the wait: the next renewal finds the fence gone and aborts the job's task.
    let queue = PgJobQueue::new(pool(relay.config()));
    let timings = Timings {
        renew: Duration::from_millis(200),
        ..QUIET
    };
    let (_executor, reports) = start(&db, queue, failing(), timings);
    bounded(until_reopened(&admin, "ATTEMPT_OUTCOME_KIND_FAILED")).await;
    assert!(reports.hold("revoked"), "{:?}", reports.0);
    assert!(!reports.hold(&unanswered(Step::Fail)), "{:?}", reports.0);
}

#[tokio::test]
async fn a_job_whose_expiry_got_no_answer_is_reopened() {
    let (db, admin) = setup().await;
    let direct = PgJobQueue::new(pool(db.config()));
    direct
        .insert(vec![RepeatingJob::prune_attempts().new_job()], Vec::new())
        .await
        .expect("the job is planned");
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: None,
        limit: 1,
        retries: one_attempt(),
    };
    let taken = direct
        .take(
            filter,
            Holder::Plane("gone".to_owned()),
            Duration::from_millis(1),
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1);
    let relay = Relay::start(db.config(), EXPIRES, "COMMIT", Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let timings = Timings {
        expiry_tick: Duration::from_millis(200),
        ..QUIET
    };
    let (_executor, reports) = start(&db, queue, Handlers::new(), timings);
    bounded(until_reopened(&admin, "ATTEMPT_OUTCOME_KIND_LOST")).await;
    assert!(reports.hold(&unanswered(Step::Expire)), "{:?}", reports.0);
}

/// Plans the job of `entry` and takes it on a queue no relay stands before, as `holder`, with a
/// lease of `lease`, and gives its fence.
pub(super) async fn taken(
    db: &TestDatabase,
    holder: Holder,
    lease: Duration,
    entry: RepeatingJob,
) -> Fence {
    let direct = PgJobQueue::new(pool(db.config()));
    direct
        .insert(vec![entry.new_job()], Vec::new())
        .await
        .expect("the job is planned");
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(entry.kind)]),
        limit: 1,
        retries: one_attempt(),
    };
    let mut taken = direct
        .take(filter, holder, lease)
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1);
    taken.remove(0).fence
}

#[tokio::test]
async fn an_expiry_pass_whose_probe_got_no_answer_fails_and_a_later_one_expires() {
    let (db, admin) = setup().await;
    taken(
        &db,
        Holder::Plane("gone".to_owned()),
        Duration::from_millis(1),
        RepeatingJob::prune_attempts(),
    )
    .await;
    let relay = Relay::start(db.config(), STARTUP, EXPIRY_PROBE, Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let timings = Timings {
        expiry_tick: Duration::from_millis(200),
        ..QUIET
    };
    let (_executor, reports) = start(&db, queue, Handlers::new(), timings);
    bounded(until_reopened(&admin, "ATTEMPT_OUTCOME_KIND_LOST")).await;
    let failed = reports.first("unanswered statement of expire");
    let expired = reports.first("exhausted");
    assert!(
        matches!((failed, expired), (Some(failed), Some(expired)) if failed < expired),
        "{:?}",
        reports.0
    );
    assert!(!reports.hold(&unanswered(Step::Expire)), "{:?}", reports.0);
}

/// The shared state of an executor on `queue` that runs the job of `fence` since `held_since`,
/// renewing every 300 ms, and reports to `reports`, with no task of its own.
fn renewing(queue: PgJobQueue, fence: Fence, held_since: Instant, reports: &Reports) -> Shared {
    let sink = reports.clone();
    let task = tokio::spawn(std::future::pending::<()>()).abort_handle();
    let running = HashMap::from([(
        fence.attempt.0.clone(),
        Running {
            job: mintswarm_domain::ids::JobId("job".to_owned()),
            fence,
            task,
            held_since,
        },
    )]);
    Shared {
        queue,
        handlers: Handlers::new(),
        retries: one_attempt(),
        timings: Timings {
            renew: Duration::from_millis(300),
            ..QUIET
        },
        holder: Holder::Plane("renewing".to_owned()),
        report: Arc::new(move |report: &ExecutorReport<'_>| sink.add(report)),
        running: Arc::new(Mutex::new(running)),
        repeating: Vec::new(),
        reopened: Vec::new(),
        reopen_repeating: tokio::sync::Notify::new(),
        facts: None,
    }
}

/// When the executor last counted the job of `fence` as held.
fn held_since(shared: &Shared, fence: &Fence) -> Instant {
    lock(&shared.running)
        .get(&fence.attempt.0)
        .expect("the job runs")
        .held_since
}

/// A renewal the relay holds, behind the default 30 s limit, which the executor gives up after
/// its 300 ms, and the state it is given up on.
async fn given_up() -> (TestDatabase, Relay, Shared, Fence, Instant, Reports) {
    let (db, _) = setup().await;
    let fence = taken(
        &db,
        Holder::Plane("renewing".to_owned()),
        Duration::from_secs(600),
        RepeatingJob::prune_attempts(),
    )
    .await;
    let relay = Relay::start(db.config(), STARTUP, RENEWAL, Last::Held).await;
    // No signal ends the wait: only the executor's own timeout can.
    let queue = PgJobQueue::new(pool(relay.config()));
    queue.plane_time().await.expect("the relay answers");
    assert_eq!(queue.pool().status().size, 1);
    let reports = Reports::default();
    let since = Instant::now();
    let shared = renewing(queue, fence.clone(), since, &reports);
    bounded(renew_pass(&shared)).await;
    (db, relay, shared, fence, since, reports)
}

#[tokio::test]
async fn a_renewal_given_up_closes_its_connection() {
    let (_db, relay, shared, _fence, _since, reports) = given_up().await;
    assert!(
        reports.hold(&format!("{:?}", ExecutorReport::TimedOut(Step::Renew))),
        "{:?}",
        reports.0
    );
    assert_eq!(shared.queue.pool().status().size, 0);
    let heard = bounded(relay.heard()).await;
    assert_eq!(heard.closed, 1, "{heard:?}");
    bounded(renew_pass(&shared)).await;
    assert_eq!(
        reports.0.lock().expect("unpoisoned").len(),
        1,
        "{:?}",
        reports.0
    );
    let status = shared.queue.pool().status();
    assert_eq!((status.size, status.available), (1, 1), "{status:?}");
}

#[tokio::test]
async fn a_renewal_given_up_never_counts_as_held() {
    let (_db, _relay, shared, fence, since, _reports) = given_up().await;
    assert_eq!(held_since(&shared, &fence), since);
    bounded(renew_pass(&shared)).await;
    assert!(held_since(&shared, &fence) > since);
}
