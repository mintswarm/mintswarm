//! Which takes wake the listeners of `msw_jobs`, and when the next plane job is due, against a
//! real database: a take that grants nothing sends no notification, for the plane or for a
//! runner, one that grants a job sends it, and [`PgJobQueue::next_plane_due`] counts the jobs a
//! plane take would grant but for their `not_before`.
//!
//! Every test runs on a database of its own. Runs only with `--features pg-tests` and a local
//! Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::queue::Retries;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Edge, Holder, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_postgres::{AsyncMessage, Client, NoTls};

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const LEASE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

/// A migrated database holding [`PROJECT`], the queue on it and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, PgJobQueue::new(pool), admin)
}

/// A connection listening on `msw_jobs` and on `marker`, with the channel of each notification
/// on the receiver.
async fn listener(db: &TestDatabase) -> (Client, UnboundedReceiver<String>) {
    let (client, mut connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    let (heard, channels) = unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            if let AsyncMessage::Notification(notification) = message {
                let _ = heard.send(notification.channel().to_owned());
            }
        }
    });
    client
        .batch_execute("LISTEN msw_jobs; LISTEN marker")
        .await
        .expect("the test database answers");
    (client, channels)
}

/// The channels notified up to a marker sent now: notifications arrive in commit order.
async fn heard(admin: &Client, channels: &mut UnboundedReceiver<String>) -> Vec<String> {
    admin
        .batch_execute("NOTIFY marker")
        .await
        .expect("the test database answers");
    let mut heard = Vec::new();
    loop {
        let channel = tokio::time::timeout(Duration::from_secs(10), channels.recv())
            .await
            .expect("the marker arrives")
            .expect("the listener is open");
        if channel == "marker" {
            return heard;
        }
        heard.push(channel);
    }
}

/// A job of `kind` for `executor` on the work item of `issue`, due `delay` from now.
fn job(issue: u64, kind: JobKind, executor: Executor, delay: Duration) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay,
        coalesce_key: None,
    }
}

fn effect(issue: u64, delay: Duration) -> NewJob {
    job(issue, JobKind::Effect, Executor::Plane, delay)
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![job], vec![])
        .await
        .expect("the job is inserted")
        .remove(0)
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

/// Runs `sql`, whose one parameter is the id of `job`, and expects it to change one row.
async fn change(admin: &Client, sql: &str, job: &JobId) {
    let changed = admin
        .execute(sql, &[&key(job)])
        .await
        .expect("the test database answers");
    assert_eq!(changed, 1, "{sql}");
}

/// Takes up to ten plane jobs of any kind.
async fn take_plane(queue: &PgJobQueue) -> Vec<JobId> {
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: None,
        limit: 10,
        retries: RetrySettings::default(),
    };
    queue
        .take(filter, Holder::Plane("i".into()), LEASE)
        .await
        .expect("the queue answers")
        .into_iter()
        .map(|taken| taken.job.id)
        .collect()
}

/// Takes up to ten jobs for [`RUNNER`]; `None` when it is revoked.
async fn take_runner(queue: &PgJobQueue) -> Option<Vec<JobId>> {
    let runner = RunnerId(RUNNER.into());
    let filter = TakeFilter {
        executor: Executor::Runner,
        runner: Some(runner.clone()),
        kinds: None,
        limit: 10,
        retries: RetrySettings::default(),
    };
    let taken = queue
        .take_unless_revoked(filter, Holder::Runner(runner), LEASE)
        .await
        .expect("the queue answers")?;
    Some(taken.into_iter().map(|taken| taken.job.id).collect())
}

async fn register(queue: &PgJobQueue) {
    register_runner(
        queue.pool(),
        &ProjectId(PROJECT.into()),
        &RunnerId(RUNNER.into()),
    )
    .await
    .expect("the runner is registered");
}

#[tokio::test]
async fn an_empty_plane_take_wakes_no_one() {
    let (db, queue, admin) = setup().await;
    let (_listening, mut channels) = listener(&db).await;
    assert!(take_plane(&queue).await.is_empty());
    assert!(heard(&admin, &mut channels).await.is_empty());

    insert(&queue, effect(1, HOUR)).await;
    assert_eq!(heard(&admin, &mut channels).await, ["msw_jobs"]);
    assert!(take_plane(&queue).await.is_empty());
    assert!(heard(&admin, &mut channels).await.is_empty());
}

/// A runner that is not registered, one with nothing assigned and a revoked one: each take grants
/// nothing and wakes no one, and the second keeps the `phase2_ready_at` stamp it wrote.
#[tokio::test]
async fn an_empty_runner_take_wakes_no_one() {
    let (db, queue, admin) = setup().await;
    let entry = insert(
        &queue,
        job(1, JobKind::Implement, Executor::Runner, Duration::ZERO),
    )
    .await;
    let stamp = async || -> Option<SystemTime> {
        admin
            .query_one(
                "SELECT phase2_ready_at FROM mintswarm.jobs WHERE id = $1",
                &[&key(&entry)],
            )
            .await
            .expect("the test database answers")
            .get(0)
    };
    let (_listening, mut channels) = listener(&db).await;
    assert_eq!(take_runner(&queue).await, Some(Vec::new()));
    assert!(heard(&admin, &mut channels).await.is_empty());

    register(&queue).await;
    heard(&admin, &mut channels).await;
    assert_eq!(stamp().await, None);
    assert_eq!(take_runner(&queue).await, Some(Vec::new()));
    assert!(heard(&admin, &mut channels).await.is_empty());
    assert!(stamp().await.is_some(), "the empty take's stamp is kept");

    admin
        .execute(
            "UPDATE mintswarm.runners SET revoked_at = now() WHERE runner_id = $1",
            &[&RUNNER],
        )
        .await
        .expect("the test database answers");
    assert_eq!(take_runner(&queue).await, None);
    assert!(heard(&admin, &mut channels).await.is_empty());
}

#[tokio::test]
async fn a_take_that_grants_wakes_the_listeners() {
    let (db, queue, admin) = setup().await;
    register(&queue).await;
    let plane = insert(&queue, effect(1, Duration::ZERO)).await;
    let runner = insert(
        &queue,
        job(2, JobKind::Plan, Executor::Runner, Duration::ZERO),
    )
    .await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() WHERE id = $1",
            &[&key(&runner), &RUNNER],
        )
        .await
        .expect("the test database answers");
    let (_listening, mut channels) = listener(&db).await;
    assert_eq!(take_plane(&queue).await, [plane]);
    assert_eq!(heard(&admin, &mut channels).await, ["msw_jobs"]);
    assert_eq!(take_runner(&queue).await, Some(vec![runner]));
    assert_eq!(heard(&admin, &mut channels).await, ["msw_jobs"]);
}

/// The due time covers exactly the jobs a plane take would grant but for `not_before`.
#[tokio::test]
async fn the_next_due_time_follows_the_take() {
    let (_db, queue, admin) = setup().await;
    let retries = RetrySettings {
        default: Retries {
            max_attempts: 3,
            backoff_seconds: 0,
        },
        by_kind: BTreeMap::new(),
    };
    let due = async || {
        queue
            .next_plane_due(&[Kind::Job(JobKind::Effect)], &retries)
            .await
            .expect("the queue answers")
    };
    assert_eq!(due().await, None, "an empty queue");

    // Past due, and none of them one a take of `effect` jobs may grant. The blocker is a runner
    // job, which no plane take grants.
    let blocker = insert(
        &queue,
        job(1, JobKind::Plan, Executor::Runner, Duration::ZERO),
    )
    .await;
    let blocked = insert(&queue, effect(1, HOUR)).await;
    queue
        .link(Edge {
            blocked: blocked.clone(),
            blocker,
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the edge is stored");
    change(
        &admin,
        "UPDATE mintswarm.jobs SET not_before = now() WHERE id = $1",
        &blocked,
    )
    .await;
    let paused = insert(&queue, effect(2, Duration::ZERO)).await;
    change(
        &admin,
        "UPDATE mintswarm.work_items SET paused = true \
         WHERE id = (SELECT work_item_id FROM mintswarm.jobs WHERE id = $1)",
        &paused,
    )
    .await;
    let exhausted = insert(&queue, effect(3, Duration::ZERO)).await;
    change(
        &admin,
        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 3 WHERE id = $1",
        &exhausted,
    )
    .await;
    let refused = insert(&queue, effect(4, Duration::ZERO)).await;
    change(
        &admin,
        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1, \
         refused_at = now() WHERE id = $1",
        &refused,
    )
    .await;
    let other = insert(
        &queue,
        job(5, JobKind::Pin, Executor::Plane, Duration::ZERO),
    )
    .await;
    assert_eq!(due().await, None, "no job a take may grant");

    // The nearer of two delayed jobs counts, whichever was inserted first.
    insert(&queue, effect(6, HOUR * 2)).await;
    insert(&queue, effect(7, HOUR)).await;
    let wait = due().await.expect("a job is due later");
    assert!(
        wait <= HOUR && wait > HOUR - Duration::from_secs(60),
        "{wait:?}"
    );
    assert_eq!(take_plane(&queue).await, [other], "the due time is right");

    let ready = insert(&queue, effect(8, Duration::ZERO)).await;
    assert_eq!(due().await, Some(Duration::ZERO));
    assert_eq!(take_plane(&queue).await, [ready]);
}
