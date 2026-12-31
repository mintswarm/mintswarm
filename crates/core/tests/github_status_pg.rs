//! The GitHub status poll against a real database and a fake status page: the plane-wide
//! `github_status_poll` job and its one open row however many instances start, its repeat and
//! its re-opening once exhausted, the stored component states, the outages opened and closed on
//! a status's edges, also by two instances at once, the unreachable flag, which never moves
//! a status or an outage, and the count of each poll by its result.
//!
//! Every wait polls with a bounded deadline. Runs only with `--features pg-tests` and a local
//! Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::executor::github_status::GithubStatusPoll;
use mintswarm_core::executor::{
    Done, ExecutorReport, GITHUB_STATUS_POLL_KEY, HandlerFuture, Handlers, PlaneExecutor,
    PlaneJobHandler, RepeatingJob, Timings,
};
use mintswarm_core::github_status::{ComponentState, Outage, PgGithubStatus};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::totals::{POLLS, PollResult, PollSource, Polls, SeriesValue, Totals};
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::queue::Retries;
use mintswarm_github::status_page::{ComponentReading, StatusPageClient, WatchedComponent};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Holder, Job, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
    TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus, WorkItemKind};
use serde_json::json;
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

/// The interval of the poll job in the tests that run it through an executor.
const INTERVAL: Duration = Duration::from_secs(1);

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

/// A store on a pool of its own, so each is a separate instance's.
fn store_on(db: &TestDatabase) -> PgGithubStatus {
    PgGithubStatus::new(pool_on(db))
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(admin: &Client, sql: &str) -> T {
    admin
        .query_one(sql, &[])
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

/// A components document with the four watched components' statuses, in
/// [`WatchedComponent::ALL`] order, and a component the plane does not watch.
fn body(statuses: [&str; 4]) -> String {
    let mut components = vec![json!({"name": "Git Operations", "status": "operational"})];
    for (component, status) in WatchedComponent::ALL.iter().zip(statuses) {
        components.push(json!({"name": component.name(), "status": status}));
    }
    json!({ "components": components }).to_string()
}

/// Every watched component operational.
fn all_operational() -> String {
    body(["operational"; 4])
}

/// Readings with Actions at `actions` and the other three operational.
fn readings(actions: &str) -> Vec<ComponentReading> {
    WatchedComponent::ALL
        .iter()
        .map(|&component| ComponentReading {
            component,
            status: Some(
                if component == WatchedComponent::Actions {
                    actions
                } else {
                    "operational"
                }
                .to_owned(),
            ),
        })
        .collect()
}

fn client_on(responder: &Responder) -> StatusPageClient {
    StatusPageClient::new(format!("{}/api/v2/components.json", responder.base))
        .expect("the client is built")
}

/// A client of a port nothing listens on.
fn closed_port_client() -> StatusPageClient {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    StatusPageClient::new(format!("http://{address}/api/v2/components.json"))
        .expect("the client is built")
}

/// The one `github_status_poll` job, planned and taken, to hand to a handler.
async fn poll_job(db: &TestDatabase) -> Job {
    let queue = PgJobQueue::new(pool_on(db));
    queue
        .insert(
            vec![RepeatingJob::github_status_poll(INTERVAL).new_job()],
            vec![],
        )
        .await
        .expect("the poll job is planned");
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(JobKind::GithubStatusPoll)]),
        limit: 1,
        retries: RetrySettings::default(),
    };
    queue
        .take(
            filter,
            Holder::Plane("test".into()),
            Duration::from_secs(600),
        )
        .await
        .expect("the take answers")
        .remove(0)
        .job
}

/// A poll recorder over totals of its own, which no test reads.
fn uncounted() -> Polls {
    Polls::new(Arc::new(Totals::new()))
}

/// Runs one poll through the handler.
async fn poll(client: &StatusPageClient, db: &TestDatabase, job: &Job) -> Done {
    poll_counted(client, db, job, &uncounted()).await
}

/// Runs one poll through the handler, counted on `polls`.
async fn poll_counted(
    client: &StatusPageClient,
    db: &TestDatabase,
    job: &Job,
    polls: &Polls,
) -> Done {
    GithubStatusPoll::new(client.clone(), store_on(db), INTERVAL, polls.clone())
        .run(job.clone())
        .await
        .expect("the poll completes")
}

/// The status poll's count of `result` in `totals`; zero when it has none.
fn polled(totals: &Totals, result: PollResult) -> u64 {
    totals
        .points()
        .into_iter()
        .filter(|point| point.name == POLLS.name)
        .filter(|point| {
            point.labels.iter().eq([
                ("result", result.as_str()),
                ("source", PollSource::GithubStatusPoll.as_str()),
            ])
        })
        .map(|point| match point.value {
            SeriesValue::Counter(value) => value,
            other => panic!("not a counter: {other:?}"),
        })
        .sum()
}

/// The status poll's counts in `totals`, as changed, unchanged and failed.
fn polls_of(totals: &Totals) -> (u64, u64, u64) {
    (
        polled(totals, PollResult::Changed),
        polled(totals, PollResult::Unchanged),
        polled(totals, PollResult::Failed),
    )
}

async fn components(db: &TestDatabase) -> Vec<ComponentState> {
    store_on(db).components().await.expect("the store answers")
}

async fn outages(db: &TestDatabase) -> Vec<Outage> {
    store_on(db).outages().await.expect("the store answers")
}

fn component<'a>(states: &'a [ComponentState], name: &str) -> &'a ComponentState {
    states
        .iter()
        .find(|state| state.component == name)
        .unwrap_or_else(|| panic!("no row for {name}"))
}

fn executor_on(db: &TestDatabase, handlers: Handlers, retries: RetrySettings) -> PlaneExecutor {
    PlaneExecutor::start(
        PgJobQueue::new(pool_on(db)),
        db.config().clone(),
        handlers,
        vec![
            RepeatingJob::prune_attempts(),
            RepeatingJob::github_status_poll(INTERVAL),
        ],
        retries,
        TIMINGS,
        |_: &ExecutorReport<'_>| {},
    )
}

fn poll_handlers(client: StatusPageClient, db: &TestDatabase) -> Handlers {
    let mut handlers = Handlers::new();
    handlers.insert(
        Kind::Job(JobKind::GithubStatusPoll),
        Arc::new(GithubStatusPoll::new(
            client,
            store_on(db),
            INTERVAL,
            uncounted(),
        )),
    );
    handlers
}

async fn poll_jobs(admin: &Client) -> i64 {
    scalar(
        admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL'",
    )
    .await
}

/// Watches the count of `github_status_poll` jobs for `window`, asserting it never exceeds one,
/// and gives the last count.
async fn watch_poll_jobs(admin: &Client, window: Duration) -> i64 {
    let start = Instant::now();
    let mut last = poll_jobs(admin).await;
    while start.elapsed() < window {
        assert!(last <= 1, "{last} github_status_poll jobs");
        tokio::time::sleep(Duration::from_millis(20)).await;
        last = poll_jobs(admin).await;
    }
    last
}

fn gap(a: SystemTime, b: SystemTime) -> Duration {
    a.duration_since(b).unwrap_or_else(|error| error.duration())
}

#[tokio::test]
async fn the_jobs_table_takes_a_plane_wide_poll_row_and_refuses_one_with_a_work_item() {
    let (db, admin) = setup().await;
    let queue = PgJobQueue::new(pool_on(&db));
    queue
        .insert(
            vec![RepeatingJob::github_status_poll(INTERVAL).new_job()],
            vec![],
        )
        .await
        .expect("a plane-wide poll job is accepted");
    let plane_wide: i64 = scalar(
        &admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL' \
         AND work_item_id IS NULL AND project_id IS NULL",
    )
    .await;
    assert_eq!(plane_wide, 1);

    let item = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(1),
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
    };
    queue.insert(vec![item], vec![]).await.expect("inserted");
    let refused = admin
        .execute(
            "UPDATE mintswarm.jobs SET kind = 'JOB_KIND_GITHUB_STATUS_POLL' WHERE kind = 'JOB_KIND_EFFECT'",
            &[],
        )
        .await
        .expect_err("a poll job with a work item is refused");
    assert_eq!(
        refused.code(),
        Some(&tokio_postgres::error::SqlState::CHECK_VIOLATION)
    );
}

#[tokio::test]
async fn several_instances_leave_one_poll_job_which_runs_again_after_its_interval() {
    let (db, admin) = setup().await;
    let responder = Responder::start().await;
    for _ in 0..64 {
        responder.reply(200, all_operational());
    }
    let executors: Vec<PlaneExecutor> = (0..3)
        .map(|_| {
            executor_on(
                &db,
                poll_handlers(client_on(&responder), &db),
                RetrySettings::default(),
            )
        })
        .collect();
    until("the poll job to be planned", async || {
        poll_jobs(&admin).await >= 1
    })
    .await;
    assert_eq!(watch_poll_jobs(&admin, Duration::from_secs(1)).await, 1);
    until("three runs of the poll", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL' AND outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'",
        )
        .await
            >= 3
    })
    .await;
    let runs: Vec<SystemTime> = admin
        .query(
            "SELECT started_at FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL' ORDER BY started_at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    for pair in runs.windows(2) {
        let apart = pair[1].duration_since(pair[0]).expect("ordered");
        assert!(apart >= Duration::from_millis(900), "{apart:?}");
    }
    let jobs: i64 = scalar(
        &admin,
        "SELECT count(DISTINCT job_id) FROM mintswarm.job_attempts \
         WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL'",
    )
    .await;
    assert_eq!(jobs, 1, "the same job ran each time");
    let key: String = scalar(
        &admin,
        "SELECT coalesce_key FROM mintswarm.jobs WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL'",
    )
    .await;
    assert_eq!(key, GITHUB_STATUS_POLL_KEY);
    let _fourth = executor_on(&db, Handlers::new(), RetrySettings::default());
    assert_eq!(watch_poll_jobs(&admin, Duration::from_secs(1)).await, 1);
    drop(executors);
}

#[tokio::test]
async fn an_instance_on_a_database_holding_the_prune_job_plans_one_poll_job() {
    let (db, admin) = setup().await;
    PgJobQueue::new(pool_on(&db))
        .insert(vec![RepeatingJob::prune_attempts().new_job()], vec![])
        .await
        .expect("the prune job is planned");
    let _executor = executor_on(&db, Handlers::new(), RetrySettings::default());
    until("the poll job to be planned", async || {
        poll_jobs(&admin).await >= 1
    })
    .await;
    assert_eq!(watch_poll_jobs(&admin, Duration::from_secs(1)).await, 1);
    let prune: i64 = scalar(
        &admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
    )
    .await;
    assert_eq!(prune, 1);
}

/// Fails every run.
struct AlwaysFails;

impl PlaneJobHandler for AlwaysFails {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Err(AttemptFailure::failed().into()) })
    }
}

#[tokio::test]
async fn an_exhausted_poll_job_is_reopened_for_its_next_run() {
    let (db, admin) = setup().await;
    let mut handlers = Handlers::new();
    handlers.insert(Kind::Job(JobKind::GithubStatusPoll), Arc::new(AlwaysFails));
    let mut retries = RetrySettings::default();
    retries.by_kind.insert(
        JobKind::GithubStatusPoll,
        Retries {
            max_attempts: 1,
            backoff_seconds: 30,
        },
    );
    let _executor = executor_on(&db, handlers, retries);
    until("the failed run", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL' AND outcome = 'ATTEMPT_OUTCOME_KIND_FAILED'",
        )
        .await
            >= 1
    })
    .await;
    until("the re-opening", async || {
        let row = admin
            .query_one(
                "SELECT status, attempts FROM mintswarm.jobs WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL'",
                &[],
            )
            .await
            .unwrap();
        row.get::<_, String>(0) == JobStatus::Open.as_str_name() && row.get::<_, i32>(1) == 0
    })
    .await;
    // Re-opened INTERVAL from the plane's clock, so it fails again: the job keeps repeating.
    until("a run after the re-opening", async || {
        scalar::<i64>(
            &admin,
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_GITHUB_STATUS_POLL' AND outcome = 'ATTEMPT_OUTCOME_KIND_FAILED'",
        )
        .await
            >= 2
    })
    .await;
    assert_eq!(poll_jobs(&admin).await, 1);
}

#[tokio::test]
async fn a_poll_stores_the_four_components_and_since_moves_only_on_a_change() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let client = client_on(&responder);
    let job = poll_job(&db).await;

    responder.reply(200, all_operational());
    let done = poll(&client, &db, &job).await;
    assert_eq!(done.usage, json!({ "reachable": true }));
    assert_eq!(done.successors.repeat_after, Some(INTERVAL));
    let first = components(&db).await;
    assert_eq!(
        first
            .iter()
            .map(|state| state.component.as_str())
            .collect::<Vec<_>>(),
        ["API Requests", "Actions", "Pull Requests", "Webhooks"]
    );
    for state in &first {
        assert_eq!(state.status.as_deref(), Some("operational"));
        assert_eq!(state.since, Some(state.last_polled_at));
        assert!(state.last_poll_ok);
        assert_eq!(state.unreachable_since, None);
    }

    responder.reply(200, all_operational());
    poll(&client, &db, &job).await;
    let second = components(&db).await;
    for (before, after) in first.iter().zip(&second) {
        assert_eq!(after.since, before.since, "{}", after.component);
        assert!(after.last_polled_at > before.last_polled_at);
    }

    responder.reply(
        200,
        body([
            "partial_outage",
            "operational",
            "operational",
            "operational",
        ]),
    );
    poll(&client, &db, &job).await;
    let third = components(&db).await;
    for (before, after) in second.iter().zip(&third) {
        if after.component == "Actions" {
            assert_eq!(after.status.as_deref(), Some("partial_outage"));
            assert_eq!(after.since, Some(after.last_polled_at));
            assert!(after.since > before.since);
        } else {
            assert_eq!(after.since, before.since, "{}", after.component);
        }
    }
    assert_eq!(outages(&db).await.len(), 1);
}

#[tokio::test]
async fn a_component_missing_from_a_good_body_alone_is_flagged() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let client = client_on(&responder);
    let job = poll_job(&db).await;
    responder.reply(200, all_operational());
    poll(&client, &db, &job).await;
    let before = components(&db).await;
    responder.reply(
        200,
        json!({"components": [
            {"name": "Actions", "status": "operational"},
            {"name": "API Requests", "status": "operational"},
            {"name": "Pull Requests", "status": "operational"},
        ]})
        .to_string(),
    );
    poll(&client, &db, &job).await;
    let after = components(&db).await;
    let webhooks = component(&after, "Webhooks");
    assert!(!webhooks.last_poll_ok);
    assert_eq!(webhooks.unreachable_since, Some(webhooks.last_polled_at));
    assert_eq!(webhooks.status.as_deref(), Some("operational"));
    assert_eq!(webhooks.since, component(&before, "Webhooks").since);
    for name in ["Actions", "API Requests", "Pull Requests"] {
        let state = component(&after, name);
        assert!(state.last_poll_ok, "{name}");
        assert_eq!(state.unreachable_since, None, "{name}");
    }
}

#[tokio::test]
async fn leaving_and_returning_to_operational_opens_and_closes_one_outage() {
    let (db, _admin) = setup().await;
    let store = store_on(&db);
    store.record(&readings("operational")).await.unwrap();
    assert!(outages(&db).await.is_empty());
    store.record(&readings("partial_outage")).await.unwrap();
    let began = component(&components(&db).await, "Actions").since;
    // A change between two statuses that are not operational keeps the one outage open.
    store.record(&readings("major_outage")).await.unwrap();
    let open = outages(&db).await;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].component, "Actions");
    assert_eq!(Some(open[0].began_at), began);
    assert_eq!(open[0].ended_at, None);
    store.record(&readings("operational")).await.unwrap();
    let ended = component(&components(&db).await, "Actions").since;
    let closed = outages(&db).await;
    assert_eq!(closed.len(), 1);
    assert_eq!(Some(closed[0].began_at), began);
    assert_eq!(closed[0].ended_at, ended);
}

#[tokio::test]
async fn two_instances_recording_one_change_record_one_edge() {
    let (db, _admin) = setup().await;
    let (one, two) = (store_on(&db), store_on(&db));
    one.record(&readings("operational")).await.unwrap();
    const ROUNDS: usize = 8;
    for round in 1..=ROUNDS {
        let out = readings("major_outage");
        let (a, b) = tokio::join!(one.record(&out), two.record(&out));
        a.unwrap();
        b.unwrap();
        let open: Vec<_> = outages(&db)
            .await
            .into_iter()
            .filter(|outage| outage.ended_at.is_none())
            .collect();
        assert_eq!(open.len(), 1, "round {round}");
        let back = readings("operational");
        let (a, b) = tokio::join!(one.record(&back), two.record(&back));
        a.unwrap();
        b.unwrap();
        let all = outages(&db).await;
        assert_eq!(all.len(), round, "round {round}");
        assert!(all.iter().all(|outage| outage.ended_at.is_some()));
    }
}

#[tokio::test]
async fn two_first_polls_on_an_unseeded_table_record_one_edge() {
    let (db, _admin) = setup().await;
    let (one, two) = (store_on(&db), store_on(&db));
    let out = readings("major_outage");
    let (a, b) = tokio::join!(one.record(&out), two.record(&out));
    a.unwrap();
    b.unwrap();
    let all = outages(&db).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].component, "Actions");
    let states = components(&db).await;
    assert_eq!(states.len(), 4);
    assert_eq!(Some(all[0].began_at), component(&states, "Actions").since);
    assert!(states.iter().all(|state| state.last_poll_ok));
}

#[tokio::test]
async fn two_pollers_of_a_flapping_status_never_end_an_outage_before_it_began() {
    let (db, _admin) = setup().await;
    let (one, two) = (store_on(&db), store_on(&db));
    let flap = async |store: &PgGithubStatus, offset: usize| {
        for step in 0..20 {
            let status = if (step + offset).is_multiple_of(2) {
                "operational"
            } else {
                "major_outage"
            };
            store.record(&readings(status)).await.expect("recorded");
        }
    };
    tokio::join!(flap(&one, 0), flap(&two, 1));
    let all = outages(&db).await;
    assert!(!all.is_empty());
    assert!(
        all.iter()
            .filter(|outage| outage.ended_at.is_none())
            .count()
            <= 1
    );
    for outage in &all {
        if let Some(ended) = outage.ended_at {
            assert!(ended >= outage.began_at, "{outage:?}");
        }
    }
    for pair in all.windows(2) {
        let ended = pair[0].ended_at.expect("only the last may be open");
        assert!(pair[1].began_at >= ended, "{pair:?}");
    }
}

#[tokio::test]
async fn an_unreachable_or_unreadable_page_flags_and_keeps_status_since_and_outages() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let job = poll_job(&db).await;
    responder.reply(
        200,
        body(["major_outage", "operational", "operational", "operational"]),
    );
    poll(&client_on(&responder), &db, &job).await;
    let stored = components(&db).await;
    let stored_outages = outages(&db).await;
    assert_eq!(stored_outages.len(), 1);

    let done = poll(&closed_port_client(), &db, &job).await;
    assert_eq!(done.usage, json!({ "reachable": false }));
    assert_eq!(done.successors.repeat_after, Some(INTERVAL));
    let unreachable = components(&db).await;
    for (before, after) in stored.iter().zip(&unreachable) {
        assert!(!after.last_poll_ok, "{}", after.component);
        assert_eq!(after.unreachable_since, Some(after.last_polled_at));
        assert_eq!(after.status, before.status);
        assert_eq!(after.since, before.since);
    }
    assert_eq!(outages(&db).await, stored_outages);

    responder.reply(200, "<html>maintenance</html>");
    poll(&client_on(&responder), &db, &job).await;
    let unreadable = components(&db).await;
    for ((before, flagged), after) in stored.iter().zip(&unreachable).zip(&unreadable) {
        assert!(!after.last_poll_ok, "{}", after.component);
        assert!(after.last_polled_at > flagged.last_polled_at);
        assert_eq!(after.unreachable_since, flagged.unreachable_since);
        assert_eq!(after.status, before.status);
        assert_eq!(after.since, before.since);
    }
    assert_eq!(outages(&db).await, stored_outages);
}

#[tokio::test]
async fn an_unreachable_write_that_waits_on_a_lock_stamps_after_it() {
    let (db, mut admin) = setup().await;
    let store = store_on(&db);
    store.record(&readings("operational")).await.unwrap();
    let tx = admin.transaction().await.unwrap();
    tx.execute(
        "SELECT 1 FROM mintswarm.github_status_components ORDER BY component COLLATE \"C\" \
         FOR UPDATE",
        &[],
    )
    .await
    .unwrap();
    let waiting = tokio::spawn({
        let store = store.clone();
        async move { store.mark_unreachable().await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished(), "the flag waits on the row locks");
    let held: SystemTime = tx
        .query(
            "UPDATE mintswarm.github_status_components \
             SET last_polled_at = statement_timestamp() \
             RETURNING last_polled_at",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .max()
        .expect("four rows");
    tx.commit().await.unwrap();
    waiting.await.unwrap().unwrap();
    for state in components(&db).await {
        assert!(state.last_polled_at > held, "{}", state.component);
        assert_eq!(state.unreachable_since, Some(state.last_polled_at));
        assert!(!state.last_poll_ok);
    }
}

#[tokio::test]
async fn concurrent_good_and_unreachable_writes_never_move_last_polled_at_back() {
    let (db, _admin) = setup().await;
    let (one, two, reader) = (store_on(&db), store_on(&db), store_on(&db));
    one.record(&readings("operational")).await.unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watch = tokio::spawn({
        let done = Arc::clone(&done);
        async move {
            let mut last: Vec<SystemTime> = Vec::new();
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                let stamps: Vec<SystemTime> = reader
                    .components()
                    .await
                    .expect("the store answers")
                    .iter()
                    .map(|state| state.last_polled_at)
                    .collect();
                for (before, after) in last.iter().zip(&stamps) {
                    assert!(after >= before, "last_polled_at went back");
                }
                last = stamps;
            }
        }
    });
    let good = async {
        for _ in 0..30 {
            one.record(&readings("operational"))
                .await
                .expect("recorded");
        }
    };
    let flagged = async {
        for _ in 0..30 {
            two.mark_unreachable().await.expect("flagged");
        }
    };
    tokio::join!(good, flagged);
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    watch.await.expect("last_polled_at never went back");
    assert!(outages(&db).await.is_empty());
}

#[tokio::test]
async fn an_unreadable_first_poll_seeds_flagged_rows_and_no_outage() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let job = poll_job(&db).await;
    responder.reply(200, json!({"page": {}}).to_string());
    poll(&client_on(&responder), &db, &job).await;
    let states = components(&db).await;
    assert_eq!(states.len(), 4);
    for state in &states {
        assert!(!state.last_poll_ok);
        assert_eq!(state.status, None);
        assert_eq!(state.since, None);
        assert!(state.unreachable_since.is_some());
    }
    assert!(outages(&db).await.is_empty());
}

#[tokio::test]
async fn actions_through_an_unreachable_span_closes_its_outage_on_the_first_good_poll() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let job = poll_job(&db).await;
    responder.reply(
        200,
        body(["major_outage", "operational", "operational", "operational"]),
    );
    poll(&client_on(&responder), &db, &job).await;
    poll(&closed_port_client(), &db, &job).await;
    responder.reply(503, "");
    poll(&client_on(&responder), &db, &job).await;
    let flagged = component(&components(&db).await, "Actions").clone();
    assert!(!flagged.last_poll_ok);
    assert_eq!(flagged.status.as_deref(), Some("major_outage"));
    assert_eq!(outages(&db).await[0].ended_at, None);

    responder.reply(200, all_operational());
    poll(&client_on(&responder), &db, &job).await;
    let actions = component(&components(&db).await, "Actions").clone();
    assert!(actions.last_poll_ok);
    assert_eq!(actions.unreachable_since, None);
    assert_eq!(actions.status.as_deref(), Some("operational"));
    assert_eq!(actions.since, Some(actions.last_polled_at));
    let all = outages(&db).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].ended_at, Some(actions.last_polled_at));
    assert!(gap(actions.last_polled_at, all[0].began_at) < DEADLINE);
}

#[tokio::test]
async fn each_poll_counts_once_and_a_moved_status_counts_changed() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let client = client_on(&responder);
    let job = poll_job(&db).await;
    let totals = Arc::new(Totals::new());
    let polls = Polls::new(Arc::clone(&totals));

    responder.reply(200, all_operational());
    poll_counted(&client, &db, &job, &polls).await;
    assert_eq!(polls_of(&totals), (1, 0, 0), "the first poll is a change");

    responder.reply(200, all_operational());
    poll_counted(&client, &db, &job, &polls).await;
    assert_eq!(polls_of(&totals), (1, 1, 0), "the same reading again");

    responder.reply(
        200,
        body(["major_outage", "operational", "operational", "operational"]),
    );
    poll_counted(&client, &db, &job, &polls).await;
    assert_eq!(polls_of(&totals), (2, 1, 0), "a moved status");
}

#[tokio::test]
async fn an_unreachable_or_unreadable_page_counts_failed() {
    let (db, _admin) = setup().await;
    let responder = Responder::start().await;
    let job = poll_job(&db).await;
    let totals = Arc::new(Totals::new());
    let polls = Polls::new(Arc::clone(&totals));

    poll_counted(&closed_port_client(), &db, &job, &polls).await;
    assert_eq!(polls_of(&totals), (0, 0, 1));

    responder.reply(200, "<html>maintenance</html>");
    poll_counted(&client_on(&responder), &db, &job, &polls).await;
    assert_eq!(polls_of(&totals), (0, 0, 2));
}

#[tokio::test]
async fn of_two_stores_recording_one_change_exactly_one_sees_it_move() {
    let (db, _admin) = setup().await;
    let (one, two) = (store_on(&db), store_on(&db));
    assert!(one.record(&readings("operational")).await.unwrap());
    assert!(!two.record(&readings("operational")).await.unwrap());
    for round in 1..=8 {
        for status in ["major_outage", "operational"] {
            let reading = readings(status);
            let (a, b) = tokio::join!(one.record(&reading), two.record(&reading));
            let moved = [a.unwrap(), b.unwrap()];
            assert_eq!(
                moved.iter().filter(|moved| **moved).count(),
                1,
                "round {round}, {status}: {moved:?}"
            );
        }
    }
}
