//! An unanswered commit of the executor's own: a repeating job that a `fail` or an `expire` may
//! have exhausted is re-opened all the same, also when the `fail` is aborted half-way. Each test
//! runs an executor whose queue is behind a [`Relay`] that passes the commit on and loses its
//! answer, so the job is exhausted and the executor cannot know it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_domain::queue::Retries;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Holder, Job, JobQueue, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use tokio_postgres::{Client, NoTls};

use super::{
    ExecutorReport, HandlerFuture, Handlers, PlaneExecutor, PlaneJobHandler, RepeatingJob, Step,
    Timings,
};
use crate::migrations;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::testing::pg::silent::{Last, Relay, bounded, pool};
use crate::testing::pg::{self, TestDatabase};

/// What the statement that exhausts a failed job begins with, and no other statement holds.
const FAILS: &str = "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED'";

/// What only the statement that takes expired leases back holds.
const EXPIRES: &str = "'ATTEMPT_OUTCOME_KIND_LOST'";

/// A lease no test outlives, renewed so seldom that no renewal is sent.
const QUIET: Timings = Timings {
    lease: Duration::from_secs(600),
    renew: Duration::from_secs(120),
    expiry_tick: Duration::from_secs(120),
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// Fails every run.
struct AlwaysFails;

impl PlaneJobHandler for AlwaysFails {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Err(AttemptFailure::failed()) })
    }
}

/// What an executor reported, in the words the tests ask for.
#[derive(Clone, Default)]
struct Reports(Arc<Mutex<Vec<String>>>);

impl Reports {
    fn add(&self, report: &ExecutorReport<'_>) {
        let text = match report {
            ExecutorReport::QueueFailed {
                step,
                error: PgJobQueueError::Unanswered(error),
            } if error.may_have_committed() => unanswered(*step),
            ExecutorReport::Aborted { revoked: true, .. } => "revoked".to_owned(),
            other => format!("{other:?}"),
        };
        self.0.lock().expect("unpoisoned").push(text);
    }

    fn hold(&self, text: &str) -> bool {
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
fn one_attempt() -> RetrySettings {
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
