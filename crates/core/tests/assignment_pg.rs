//! Runner assignment on the Postgres harness: presence, the assigner pass, stale reassignment,
//! `capacity` jobs, and the runner link's claims, with the sources they fill, and heartbeats.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::registry::RegistryError;
use mintswarm_core::runner_link::{
    ClaimAnswer, ClaimRefusal, LeaseState, LinkReport, LinkSettings, RunnerLink,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::{ResolvedProjectSources, ResolvedSources};
use mintswarm_domain::ids::{
    AttemptId, Fence, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId,
};
use mintswarm_domain::interaction::Answerer;
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_domain::source_ref::{self as domain, RepoLocator, SourceRepo};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_proto::job::assignment::capacity_key;
use mintswarm_proto::job::interaction::{Answer, Answered, NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, EdgeEnd, Fenced, JobQueue, MoveReason, NewEdge, NewJob,
    NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    Assignment, AttemptOutcomeKind, Harness, Heartbeat, HeldAttempt, Hello, ProbeResult,
    RunnerMode, RunnerState, SourceRefs, StepKind, probe_result, usage,
};
use serde_json::{Value, json};
use tokio_postgres::{AsyncMessage, Client, NoTls};

const PROJECT: &str = "p";
const OTHER_PROJECT: &str = "q";
const LEASE: Duration = Duration::from_secs(60);

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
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

async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    for project in [PROJECT, OTHER_PROJECT] {
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&project],
            )
            .await
            .expect("the test database answers");
    }
    let queue = PgJobQueue::new(pool_on(&db));
    (db, queue, admin)
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

fn project() -> ProjectId {
    ProjectId(PROJECT.into())
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

/// The `Hello` of a worker runner with harness `claude` running `opus`, probe `git` passed and
/// step `gates`.
fn hello(workers: u32) -> Hello {
    Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![Harness {
            id: "claude".into(),
            version: "2.0".into(),
            models: vec!["opus".into()],
            ..Harness::default()
        }],
        capabilities: vec![ProbeResult {
            id: "git".into(),
            result: Some(probe_result::Result::Known(probe_result::Known::default())),
            ..ProbeResult::default()
        }],
        workers_total: workers,
        mode: RunnerMode::Worker.into(),
        step_kinds: vec![StepKind::Gates.into()],
        ..Hello::default()
    }
}

/// An online runner's heartbeat with `free` free workers.
fn heartbeat(free: u32) -> Heartbeat {
    Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: free,
        workers_total: free.max(1),
        ..Heartbeat::default()
    }
}

/// Registers `runner` to `project` unless it is registered already, says `hello`, then sends
/// `hb`.
async fn join_as(queue: &PgJobQueue, project: &str, runner: &str, hello: Hello, hb: Heartbeat) {
    match register_runner(queue.pool(), &ProjectId(project.into()), &rid(runner)).await {
        Ok(_) | Err(RegistryError::RunnerExists(_)) => {}
        Err(error) => panic!("the runner registers: {error:?}"),
    }
    let written = queue
        .hello_presence(&rid(runner), &hello, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner is registered");
    let written = queue
        .heartbeat_presence(&rid(runner), &hb, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner said hello");
}

/// Joins a fitting runner of the project with `free` free workers.
async fn join(queue: &PgJobQueue, runner: &str, free: u32) {
    join_as(queue, PROJECT, runner, hello(free.max(1)), heartbeat(free)).await;
}

fn assign_settings() -> AssignSettings {
    AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: LEASE,
        retries: RetrySettings::default(),
        affinity_grace: AffinityGraces::default(),
    }
}

/// A runner `gates` job of issue `issue`, with the work a claim gives in its payload.
fn runner_job(issue: u64) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Gates),
        executor: Executor::Runner,
        requirements: json!({"work": {"kind": "step", "step": "gates"}, "harness": "claude"}),
        payload: json!({"work": {"kind": "step", "job": {
            "step": "gates", "base": "a".repeat(40), "head": null, "inputs": []}}}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

async fn insert(queue: &PgJobQueue, issue: u64) -> JobId {
    queue
        .insert(vec![runner_job(issue)], vec![])
        .await
        .expect("the queue answers")
        .remove(0)
}

async fn assign(queue: &PgJobQueue) -> mintswarm_proto::job::queue::Assigned {
    queue
        .assign(assign_settings())
        .await
        .expect("the queue answers")
}

async fn assigned_to(admin: &Client, job: &JobId) -> Option<String> {
    admin
        .query_one(
            "SELECT assigned_runner FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

async fn set_assigned(admin: &Client, job: &JobId, runner: &str) {
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() WHERE id = $1",
            &[&key(job), &runner],
        )
        .await
        .expect("the test database answers");
}

/// Moves the job's `assigned_at`, `open_since` and `not_before` `seconds` into the past.
async fn age_assignment(admin: &Client, job: &JobId, seconds: f64) {
    admin
        .execute(
            "UPDATE mintswarm.jobs SET \
             assigned_at = now() - make_interval(secs => $2::double precision), \
             open_since = now() - make_interval(secs => $2::double precision), \
             not_before = now() - make_interval(secs => $2::double precision) \
             WHERE id = $1",
            &[&key(job), &seconds],
        )
        .await
        .expect("the test database answers");
}

/// Moves the runner's `last_seen` past the liveness window.
async fn unsee(admin: &Client, runner: &str) {
    admin
        .execute(
            "UPDATE mintswarm.runners SET last_seen = now() - interval '61 seconds' \
             WHERE runner_id = $1",
            &[&runner],
        )
        .await
        .expect("the test database answers");
}

/// The `reassigned` rows of the job: executor, project, issue and usage.
async fn reassigned(
    admin: &Client,
    job: &JobId,
) -> Vec<(String, Option<String>, Option<i64>, Value)> {
    admin
        .query(
            "SELECT executor, project_id, issue, usage::text FROM mintswarm.job_attempts \
             WHERE job_id = $1 AND outcome = 'reassigned' ORDER BY id",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            let usage: String = row.get(3);
            (
                row.get(0),
                row.get(1),
                row.get(2),
                serde_json::from_str(&usage).expect("usage is JSON"),
            )
        })
        .collect()
}

/// The `capacity` jobs and edges blocking the job: the jobs' ids and coalesce keys.
async fn capacity_of(admin: &Client, job: &JobId) -> Vec<(i64, Option<String>)> {
    admin
        .query(
            "SELECT c.id, c.coalesce_key FROM mintswarm.job_blocks b \
             JOIN mintswarm.jobs c ON c.id = b.blocker_id \
             WHERE b.blocked_id = $1 AND b.reason = 'BLOCK_REASON_CAPACITY' AND c.kind = 'INTERACTION_KIND_CAPACITY'",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

async fn capacity_jobs(admin: &Client) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'INTERACTION_KIND_CAPACITY'",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// Both test projects with no sources, resolved.
fn no_sources() -> ResolvedProjectSources {
    [PROJECT, OTHER_PROJECT]
        .into_iter()
        .map(|project| (ProjectId(project.into()), Ok(ResolvedSources::default())))
        .collect()
}

fn link_on(
    db: &TestDatabase,
    queue: &PgJobQueue,
    claim_wait: Duration,
    poll: Duration,
) -> RunnerLink {
    link_with(db, queue, claim_wait, poll, no_sources(), Arc::default())
}

/// An unresolved project a link reported: the runner, the project and the error.
type Unresolved = Vec<(String, String, Option<String>)>;

/// A link given `sources`, recording every unresolved project it reports in `unresolved`.
fn link_with(
    db: &TestDatabase,
    queue: &PgJobQueue,
    claim_wait: Duration,
    poll: Duration,
    sources: ResolvedProjectSources,
    unresolved: Arc<Mutex<Unresolved>>,
) -> RunnerLink {
    RunnerLink::start(
        queue.clone(),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait,
            poll,
        },
        RetrySettings::default(),
        move |report| {
            if let LinkReport::SourcesUnresolved {
                runner,
                project,
                error,
            } = report
            {
                unresolved.lock().expect("the reports lock").push((
                    runner.0.clone(),
                    project.0.clone(),
                    error.map(str::to_owned),
                ));
            }
        },
    )
    .with_sources(sources)
}

/// The fixture source `up/stream` with its fork `Owner/Fork`.
fn upstream() -> domain::SourceRefs {
    let locator = |text: &str| RepoLocator::parse(text).expect("the locator is owner/name");
    domain::SourceRefs::new(vec![SourceRepo {
        locator: locator("up/stream"),
        forks: vec![locator("Owner/Fork")],
    }])
}

/// The step job of the one assignment a claim of `runner` answers.
async fn claimed_step(link: &RunnerLink, runner: &str) -> mintswarm_proto::runner::v1::StepJob {
    let ClaimAnswer::Assignments(mut assignments) = claim(link, runner, 1).await else {
        panic!("the runner has an assignment");
    };
    assert_eq!(assignments.len(), 1);
    match assignments.remove(0).work {
        Some(Work::Step(step)) => step,
        other => panic!("the assignment is a step job: {other:?}"),
    }
}

async fn claim(link: &RunnerLink, runner: &str, slots: u32) -> ClaimAnswer {
    link.claim(&rid(runner), slots)
        .await
        .expect("the claim is answered")
}

/// Counts the `msw_jobs` notifications on a connection of its own; the client keeps it open.
async fn listener(db: &TestDatabase) -> (Client, Arc<AtomicUsize>) {
    let (client, mut connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    tokio::spawn(async move {
        while let Some(Ok(message)) = std::future::poll_fn(|cx| connection.poll_message(cx)).await {
            if let AsyncMessage::Notification(_) = message {
                counted.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    client
        .batch_execute("LISTEN msw_jobs")
        .await
        .expect("the test database answers");
    (client, count)
}

/// Lets notifications sent so far arrive.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

fn held(attempt: &str, epoch: u64) -> HeldAttempt {
    HeldAttempt {
        attempt_id: attempt.into(),
        lease_epoch: epoch,
        phase: "started".into(),
    }
}

fn step_attempt(work: Option<&Work>) -> AttemptId {
    match work {
        Some(Work::Step(step)) => AttemptId(step.attempt_id.clone()),
        Some(Work::Stage(stage)) => AttemptId(stage.attempt_id.clone()),
        None => panic!("the assignment has its work"),
    }
}

fn step_job(work: Option<&Work>) -> JobId {
    match work {
        Some(Work::Step(step)) => JobId(step.job_id.clone()),
        Some(Work::Stage(stage)) => JobId(stage.job_id.clone()),
        None => panic!("the assignment has its work"),
    }
}

/// The lease epoch an assignment carries.
fn lease_epoch(assignment: &Assignment) -> LeaseEpoch {
    LeaseEpoch(assignment.lease.as_ref().expect("a lease").epoch)
}

/// Lets the job's lease lapse and expires it.
async fn lapse(queue: &PgJobQueue, admin: &Client, job: &JobId) {
    admin
        .execute(
            "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
             WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers");
    let expired = queue
        .expire(RetrySettings::default())
        .await
        .expect("the queue answers");
    assert_eq!(expired.len(), 1);
}

/// Reset times that do not read as RFC 3339, which only a stored budget can hold.
const UNREADABLE: &[&str] = &[
    "now",
    "yesterday",
    "2026-12-03T10:00:00",
    "12/03/2026 10:00:00+00",
    "2026-13-01T00:00:00Z",
];

/// 10000-01-01T00:00:00Z, a time RFC 3339 cannot write.
const UNWRITABLE: Timestamp = Timestamp {
    seconds: 253_402_300_800,
    nanos: 0,
};

/// One second before 0001-01-01T00:00:00Z, a time RFC 3339 cannot write.
const BEFORE_YEAR_ONE: Timestamp = Timestamp {
    seconds: -62_135_596_801,
    nanos: 0,
};

/// The throttles a heartbeat can carry that RFC 3339 cannot write.
const UNWRITABLE_THROTTLES: [Timestamp; 2] = [UNWRITABLE, BEFORE_YEAR_ONE];

/// 2999-01-01T00:00:00Z.
const FAR_FUTURE: Timestamp = Timestamp {
    seconds: 32_472_144_000,
    nanos: 0,
};

/// 2020-01-01T00:00:00Z.
const PAST: Timestamp = Timestamp {
    seconds: 1_577_836_800,
    nanos: 0,
};

fn limit(used: f64, resets_at: Option<Timestamp>) -> usage::Limit {
    usage::Limit {
        name: "five_hour".into(),
        used_percent: used,
        resets_at,
        observed_at: None,
    }
}

/// Writes `budget` straight into `runner`'s row, as a budget stored before heartbeats carried
/// timestamps could hold it.
async fn store_budget(admin: &Client, runner: &str, budget: &Value) {
    admin
        .execute(
            "UPDATE mintswarm.runners SET budget = $2::text::jsonb WHERE runner_id = $1",
            &[&runner, &budget.to_string()],
        )
        .await
        .expect("the test database answers");
}

#[tokio::test]
async fn the_schema_is_ready_after_the_migration() {
    let (_db, queue, _admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
}

#[tokio::test]
async fn assigns_only_a_fitting_runner() {
    let (_db, queue, admin) = setup().await;
    // Every misfit sorts before the fitting runner and has more free workers, so it would win
    // were it taken as fitting.
    let mut misfits: Vec<(String, Hello, Heartbeat, &str)> = Vec::new();
    let mut add = |name: String, hello: Hello, hb: Heartbeat, project: &'static str| {
        misfits.push((name, hello, hb, project));
    };
    add(
        "a-observer".into(),
        Hello {
            mode: RunnerMode::Observer.into(),
            ..hello(4)
        },
        heartbeat(4),
        PROJECT,
    );
    add(
        "a-draining".into(),
        hello(4),
        Heartbeat {
            state: RunnerState::Draining.into(),
            ..heartbeat(4)
        },
        PROJECT,
    );
    add(
        "a-paused".into(),
        hello(4),
        Heartbeat {
            state: RunnerState::Paused.into(),
            ..heartbeat(4)
        },
        PROJECT,
    );
    add("a-other".into(), hello(4), heartbeat(4), OTHER_PROJECT);
    add(
        "a-codex".into(),
        Hello {
            harnesses: vec![Harness {
                id: "codex".into(),
                version: "1".into(),
                ..Harness::default()
            }],
            ..hello(4)
        },
        heartbeat(4),
        PROJECT,
    );
    add(
        "a-no-gates".into(),
        Hello {
            step_kinds: vec![],
            ..hello(4)
        },
        heartbeat(4),
        PROJECT,
    );
    add(
        "a-throttled".into(),
        hello(4),
        Heartbeat {
            throttled_until: Some(Timestamp {
                seconds: 32_472_144_000,
                nanos: 123_456_000,
            }),
            ..heartbeat(4)
        },
        PROJECT,
    );
    for (index, value) in UNWRITABLE_THROTTLES.into_iter().enumerate() {
        let name = format!("a-throttle-{index}");
        add(
            name.clone(),
            hello(4),
            Heartbeat {
                throttled_until: Some(value),
                ..heartbeat(4)
            },
            PROJECT,
        );
    }
    for (index, resets_at) in [Some(FAR_FUTURE), None].into_iter().enumerate() {
        let name = format!("a-budget-{index}");
        add(
            name.clone(),
            hello(4),
            Heartbeat {
                budget: vec![limit(40.0, None), limit(100.0, resets_at)],
                ..heartbeat(4)
            },
            PROJECT,
        );
    }
    // A stored reset time that does not read leaves its limit used up.
    let mut stored_budgets = Vec::new();
    for (index, value) in UNREADABLE.iter().enumerate() {
        let name = format!("a-budget-unreadable-{index}");
        add(name.clone(), hello(4), heartbeat(4), PROJECT);
        stored_budgets.push((
            name,
            json!([
                {"name": "five_hour", "used_percent": 40.0, "resets_at": null, "observed_at": null},
                {"name": "five_hour", "used_percent": 100.0, "resets_at": value, "observed_at": null},
            ]),
        ));
    }
    add("a-unseen".into(), hello(4), heartbeat(4), PROJECT);
    for (name, hello, hb, project) in misfits {
        join_as(&queue, project, &name, hello, hb).await;
    }
    for (name, budget) in &stored_budgets {
        store_budget(&admin, name, budget).await;
    }
    unsee(&admin, "a-unseen").await;
    join(&queue, "z-fit", 1).await;
    let job = insert(&queue, 1).await;
    let assigned = assign(&queue).await;
    assert_eq!(assigned.assigned.len(), 1);
    assert_eq!(assigned.assigned[0].runner, rid("z-fit"));
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("z-fit"));
}

#[tokio::test]
async fn budget_resets_by_plane_time() {
    let (_db, queue, admin) = setup().await;
    join_as(
        &queue,
        PROJECT,
        "a",
        hello(2),
        Heartbeat {
            budget: vec![limit(100.0, Some(PAST))],
            ..heartbeat(2)
        },
    )
    .await;
    let job = insert(&queue, 1).await;
    assign(&queue).await;
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
}

#[tokio::test]
async fn live_runner_that_no_longer_fits_moves_at_once() {
    let (_db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    join(&queue, "b", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    queue
        .heartbeat_presence(
            &rid("a"),
            &Heartbeat {
                state: RunnerState::Draining.into(),
                ..heartbeat(2)
            },
            "i-1",
            LEASE,
        )
        .await
        .unwrap();
    let assigned = assign(&queue).await;
    assert_eq!(assigned.assigned.len(), 1);
    assert_eq!(
        assigned.assigned[0].moved,
        Some((rid("a"), MoveReason::Misfit))
    );
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("b"));
    let rows = reassigned(&admin, &job).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].3, json!({"to": "b", "reason": "misfit"}));
}

#[tokio::test]
async fn claim_takes_only_own_assignments_up_to_slots() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 4).await;
    join(&queue, "b", 4).await;
    let mut mine = Vec::new();
    for issue in 1..=3 {
        let job = insert(&queue, issue).await;
        set_assigned(&admin, &job, "a").await;
        mine.push(job);
    }
    let theirs = insert(&queue, 4).await;
    set_assigned(&admin, &theirs, "b").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(100),
        Duration::from_millis(50),
    );
    let ClaimAnswer::Assignments(assignments) = claim(&link, "a", 2).await else {
        panic!("a has assignments");
    };
    assert_eq!(assignments.len(), 2);
    for assignment in &assignments {
        let job = step_job(assignment.work.as_ref());
        assert!(mine.contains(&job));
        let row = admin
            .query_one(
                "SELECT status, lease_holder, lease_epoch, lease_expires_at, lease_attempt \
                 FROM mintswarm.jobs WHERE id = $1",
                &[&key(&job)],
            )
            .await
            .unwrap();
        assert_eq!(row.get::<_, String>(0), JobStatus::Leased.as_str_name());
        assert_eq!(row.get::<_, String>(1), "a");
        assert_eq!(
            lease_epoch(assignment),
            LeaseEpoch(row.get::<_, i64>(2) as u64)
        );
        let expires: SystemTime = row.get(3);
        let secs = expires
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(
            assignment.lease.as_ref().and_then(|lease| lease.expires_at),
            Some(Timestamp {
                seconds: i64::try_from(secs).unwrap(),
                nanos: 0,
            })
        );
        assert_eq!(
            step_attempt(assignment.work.as_ref()).0,
            row.get::<_, String>(4)
        );
        assert!(assignment.checkpoint.is_none());
    }
    let status: String = admin
        .query_one(
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&key(&theirs)],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(status, JobStatus::Open.as_str_name());
}

#[tokio::test]
async fn claim_is_refused_for_observers_draining_paused_throttled_and_spent_runners() {
    let (db, queue, _admin) = setup().await;
    join_as(
        &queue,
        PROJECT,
        "o",
        Hello {
            mode: RunnerMode::Observer.into(),
            ..hello(2)
        },
        heartbeat(2),
    )
    .await;
    for (name, state) in [("d", RunnerState::Draining), ("p", RunnerState::Paused)] {
        join_as(
            &queue,
            PROJECT,
            name,
            hello(2),
            Heartbeat {
                state: state.into(),
                ..heartbeat(2)
            },
        )
        .await;
    }
    join_as(
        &queue,
        PROJECT,
        "t",
        hello(2),
        Heartbeat {
            throttled_until: Some(FAR_FUTURE),
            ..heartbeat(2)
        },
    )
    .await;
    join_as(
        &queue,
        PROJECT,
        "b",
        hello(2),
        Heartbeat {
            budget: vec![limit(100.0, Some(FAR_FUTURE))],
            ..heartbeat(2)
        },
    )
    .await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    for (name, refusal) in [
        ("o", ClaimRefusal::Observer),
        ("d", ClaimRefusal::Draining),
        ("p", ClaimRefusal::Paused),
        ("t", ClaimRefusal::Throttled),
        ("b", ClaimRefusal::BudgetExhausted),
    ] {
        assert_eq!(claim(&link, name, 1).await, ClaimAnswer::Refused(refusal));
    }
    assert!(link.claim(&rid("o"), 0).await.is_err());
    assert!(link.claim(&rid("nobody"), 1).await.is_err());
}

#[tokio::test]
async fn an_unclaimable_assignment_leaves_free_capacity_unchanged() {
    let (_db, queue, admin) = setup().await;
    join(&queue, "a", 1).await;
    join(&queue, "b", 1).await;
    // a's assignment has used up its attempts, so a cannot claim it: a still has one free worker.
    let exhausted = insert(&queue, 1).await;
    set_assigned(&admin, &exhausted, "a").await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET attempts = 1000 WHERE id = $1",
            &[&key(&exhausted)],
        )
        .await
        .expect("the test database answers");
    let job = insert(&queue, 2).await;
    assign(&queue).await;
    // A tie on one free worker each goes to the lower runner id; counted, a would have none.
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    assert_eq!(assigned_to(&admin, &exhausted).await.as_deref(), Some("a"));
}

#[tokio::test]
async fn a_refused_assignment_is_not_claimable() {
    let (_db, queue, admin) = setup().await;
    let refuse = async |job: &JobId| {
        admin
            .execute(
                "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 1, refused_at = now() \
                 WHERE id = $1",
                &[&key(job)],
            )
            .await
            .expect("the test database answers");
    };
    // An unassigned refused job is no candidate: with no runner, it raises no `capacity` job.
    let unassigned = insert(&queue, 3).await;
    refuse(&unassigned).await;
    assert!(assign(&queue).await.is_empty());
    assert_eq!(capacity_jobs(&admin).await, 0);

    join(&queue, "a", 1).await;
    join(&queue, "b", 1).await;
    // a's assignment is refused, so a cannot claim it: a still has one free worker.
    let refused = insert(&queue, 1).await;
    set_assigned(&admin, &refused, "a").await;
    refuse(&refused).await;
    let job = insert(&queue, 2).await;
    assign(&queue).await;
    // A tie on one free worker each goes to the lower runner id; counted, a would have none.
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    assert_eq!(assigned_to(&admin, &refused).await.as_deref(), Some("a"));
    assert_eq!(assigned_to(&admin, &unassigned).await, None);
    assert!(capacity_of(&admin, &unassigned).await.is_empty());
    assert_eq!(capacity_jobs(&admin).await, 0);
}

#[tokio::test]
async fn claim_waits_then_answers_no_work() {
    let (db, queue, _admin) = setup().await;
    join(&queue, "a", 2).await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(300),
        Duration::from_millis(50),
    );
    let begun = Instant::now();
    assert_eq!(claim(&link, "a", 1).await, ClaimAnswer::NoWork);
    assert!(begun.elapsed() >= Duration::from_millis(300));
}

#[tokio::test]
async fn a_claimed_step_job_carries_its_projects_source_and_forks() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 1).await;
    let mut job = runner_job(1);
    job.payload["work"]["job"]["sources"] =
        json!({"sources": [{"locator": "other/stale", "forks": []}]});
    let job = queue
        .insert(vec![job], vec![])
        .await
        .expect("the queue answers")
        .remove(0);
    set_assigned(&admin, &job, "a").await;
    let expected = upstream();
    let mut sources = no_sources();
    sources.insert(project(), Ok(ResolvedSources::fixture(expected.clone())));
    let link = link_with(
        &db,
        &queue,
        Duration::from_millis(100),
        Duration::from_millis(50),
        sources,
        Arc::default(),
    );
    let step = claimed_step(&link, "a").await;
    assert_eq!(step.sources, Some(SourceRefs::from(&expected)));
    let refs = step
        .source_refs()
        .expect("the sources pass the receive check");
    assert_eq!(refs, expected);
    assert!(
        !format!("{:?}", step.sources).contains("other/stale"),
        "the stored sources are replaced"
    );
}

#[tokio::test]
async fn a_project_without_sources_gets_empty_source_refs() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 1).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(100),
        Duration::from_millis(50),
    );
    let step = claimed_step(&link, "a").await;
    assert_eq!(step.sources, Some(SourceRefs::default()));
    assert!(
        step.source_refs()
            .expect("the sources pass the receive check")
            .sources()
            .is_empty()
    );
}

#[tokio::test]
async fn an_unresolved_project_takes_nothing() {
    let failed = || {
        let mut sources = no_sources();
        sources.insert(project(), Err("the parent read failed".to_owned()));
        sources
    };
    let missing = || {
        let mut sources = no_sources();
        sources.remove(&project());
        sources
    };
    for (sources, error) in [
        (failed(), Some("the parent read failed".to_owned())),
        (missing(), None),
    ] {
        let (db, queue, admin) = setup().await;
        join(&queue, "a", 1).await;
        let job = insert(&queue, 1).await;
        set_assigned(&admin, &job, "a").await;
        let unresolved = Arc::default();
        let link = link_with(
            &db,
            &queue,
            Duration::from_millis(200),
            Duration::from_millis(50),
            sources,
            Arc::clone(&unresolved),
        );
        let begun = Instant::now();
        assert_eq!(claim(&link, "a", 1).await, ClaimAnswer::NoWork);
        assert!(begun.elapsed() >= Duration::from_millis(200));
        assert_eq!(
            *unresolved.lock().expect("the reports lock"),
            vec![("a".to_owned(), PROJECT.to_owned(), error)]
        );
        let row = admin
            .query_one(
                "SELECT status, assigned_runner, lease_holder FROM mintswarm.jobs WHERE id = $1",
                &[&key(&job)],
            )
            .await
            .expect("the test database answers");
        assert_eq!(row.get::<_, String>(0), JobStatus::Open.as_str_name());
        assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("a"));
        assert_eq!(row.get::<_, Option<String>>(2), None);
        let attempts: i64 = admin
            .query_one(
                "SELECT count(*) FROM mintswarm.job_attempts WHERE job_id = $1",
                &[&key(&job)],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(attempts, 0);
    }
}

#[tokio::test]
async fn claim_wakes_on_assignment() {
    let (db, queue, _admin) = setup().await;
    join(&queue, "a", 2).await;
    let link = Arc::new(link_on(
        &db,
        &queue,
        Duration::from_secs(30),
        Duration::from_secs(30),
    ));
    let claimed = tokio::spawn({
        let link = Arc::clone(&link);
        async move { link.claim(&rid("a"), 1).await }
    });
    settle().await;
    insert(&queue, 1).await;
    let begun = Instant::now();
    assign(&queue).await;
    let answer = tokio::time::timeout(Duration::from_secs(10), claimed)
        .await
        .expect("the claim wakes")
        .unwrap()
        .unwrap();
    assert!(matches!(answer, ClaimAnswer::Assignments(ref a) if a.len() == 1));
    assert!(begun.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn unclaimed_assignment_moves_after_timeout() {
    let (_db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    join(&queue, "b", 2).await;
    let job = insert(&queue, 7).await;
    set_assigned(&admin, &job, "a").await;
    age_assignment(&admin, &job, 119.0).await;
    assert!(assign(&queue).await.is_empty());
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    age_assignment(&admin, &job, 121.0).await;
    let assigned = assign(&queue).await;
    assert_eq!(
        assigned.assigned[0].moved,
        Some((rid("a"), MoveReason::Timeout))
    );
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("b"));
    let rows = reassigned(&admin, &job).await;
    assert_eq!(
        rows,
        [(
            "a".to_owned(),
            Some(PROJECT.to_owned()),
            Some(7),
            json!({"to": "b", "reason": "timeout"})
        )]
    );
}

#[tokio::test]
async fn unseen_runner_loses_assignment_on_next_pass() {
    let (_db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    join(&queue, "b", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    unsee(&admin, "a").await;
    let assigned = assign(&queue).await;
    assert_eq!(
        assigned.assigned[0].moved,
        Some((rid("a"), MoveReason::Unseen))
    );
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("b"));
    assert_eq!(reassigned(&admin, &job).await.len(), 1);
}

#[tokio::test]
async fn empty_pool_raises_one_capacity_job_and_clears_it() {
    let (_db, queue, admin) = setup().await;
    let job = insert(&queue, 1).await;
    let first = assign(&queue).await;
    assert_eq!(first.capacity_raised, std::slice::from_ref(&job));
    assign(&queue).await;
    let capacity = capacity_of(&admin, &job).await;
    assert_eq!(capacity.len(), 1);
    assert_eq!(capacity[0].1, Some(capacity_key(&job)));
    assert_eq!(capacity_jobs(&admin).await, 1);
    join(&queue, "a", 2).await;
    let assigned = assign(&queue).await;
    assert_eq!(
        assigned.capacity_deleted,
        [JobId(capacity[0].0.to_string())]
    );
    assert_eq!(capacity_jobs(&admin).await, 0);
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
}

/// B claims the job and loses its lease; B goes unseen and the job moves to C; A joins with
/// more free workers, B comes back, listing the job as kept when `kept`, and C's assignment
/// goes stale. Gives the runner the next pass picks.
async fn resume_after_suspension(kept: bool) -> String {
    let (db, queue, admin) = setup().await;
    join(&queue, "b", 1).await;
    join(&queue, "c", 1).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "b").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    assert!(matches!(
        claim(&link, "b", 1).await,
        ClaimAnswer::Assignments(_)
    ));
    lapse(&queue, &admin, &job).await;
    unsee(&admin, "b").await;
    assign(&queue).await;
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("c"));
    join(&queue, "a", 4).await;
    let hb = Heartbeat {
        suspended_kept: if kept { vec![job.0.clone()] } else { vec![] },
        ..heartbeat(1)
    };
    queue
        .heartbeat_presence(&rid("b"), &hb, "i-1", LEASE)
        .await
        .expect("the queue answers");
    age_assignment(&admin, &job, 121.0).await;
    assign(&queue).await;
    assigned_to(&admin, &job).await.expect("assigned")
}

#[tokio::test]
async fn kept_last_executor_is_preferred() {
    assert_eq!(resume_after_suspension(true).await, "b");
    assert_eq!(resume_after_suspension(false).await, "a");
}

/// The question that blocks `job`, opened for it.
async fn ask(queue: &PgJobQueue, admin: &Client, job: &JobId) -> InteractionId {
    let question = RecordedJob {
        job: NewJob {
            kind: Kind::Interaction(InteractionKind::Answer),
            executor: Executor::Interactive,
            requirements: json!({}),
            payload: json!({}),
            ..runner_job(1)
        },
        record: Some(NewInteraction::default()),
    };
    let edge = NewEdge {
        blocked: EdgeEnd::Job(job.clone()),
        blocker: EdgeEnd::New(0),
        reason: BlockReason::Interaction,
    };
    let question = queue
        .insert(vec![question], vec![edge])
        .await
        .expect("the queue answers")
        .remove(0);
    let id: uuid::Uuid = admin
        .query_one(
            "SELECT interaction_id FROM mintswarm.interactions WHERE job_id = $1",
            &[&key(&question)],
        )
        .await
        .expect("it has a record")
        .get(0);
    InteractionId(id.to_string())
}

/// Lets `runner` claim its one job, and gives the fence of its lease.
async fn claimed(link: &RunnerLink, runner: &str) -> Fence {
    let ClaimAnswer::Assignments(assignments) = claim(link, runner, 1).await else {
        panic!("{runner} has an assignment");
    };
    Fence {
        attempt: step_attempt(assignments[0].work.as_ref()),
        lease_epoch: lease_epoch(&assignments[0]),
    }
}

async fn suspend(queue: &PgJobQueue, fence: Fence) {
    let suspended = queue
        .suspend(fence, Value::Null, None)
        .await
        .expect("the queue answers");
    assert!(matches!(suspended, Fenced::Accepted(_)), "{suspended:?}");
}

/// The assignment is older than the timeout when the answer comes, so it would be stale but for
/// the new `open_since` the answer gives the job.
#[tokio::test]
async fn a_suspended_job_returns_to_its_runner() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 1).await;
    let job = insert(&queue, 1).await;
    assign(&queue).await;
    let wait = Duration::from_millis(50);
    let link = link_on(&db, &queue, wait, wait);
    let fence = claimed(&link, "a").await;
    let question = ask(&queue, &admin, &job).await;
    suspend(&queue, fence).await;
    join(&queue, "b", 4).await;
    age_assignment(&admin, &job, 121.0).await;
    assert!(assign(&queue).await.is_empty(), "the question blocks it");

    let answer = Answer {
        outcome: None,
        answer: json!({ "choice": ["yes"] }),
        answerer: Answerer::Login {
            login: "ann".to_owned(),
            client: PersonClient::Tracker,
        },
        source_url: None,
    };
    let answered = queue.answer(question, answer).await;
    let answered = answered.expect("the queue answers");
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");

    assert!(assign(&queue).await.is_empty());
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    let ClaimAnswer::Assignments(assignments) = claim(&link, "a", 1).await else {
        panic!("a gets its job back");
    };
    assert_eq!(step_job(assignments[0].work.as_ref()), job);
}

#[tokio::test]
async fn an_unassigned_suspended_job_goes_to_the_runner_that_kept_it() {
    for (kept, chosen) in [(true, "a"), (false, "b")] {
        let (db, queue, admin) = setup().await;
        join(&queue, "a", 1).await;
        let job = insert(&queue, 1).await;
        assign(&queue).await;
        let wait = Duration::from_millis(50);
        let link = link_on(&db, &queue, wait, wait);
        let fence = claimed(&link, "a").await;
        suspend(&queue, fence).await;
        admin
            .execute(
                "UPDATE mintswarm.jobs SET assigned_runner = NULL, assigned_at = NULL \
                 WHERE id = $1",
                &[&key(&job)],
            )
            .await
            .expect("the assignment is cleared");
        join(&queue, "b", 4).await;
        let hb = Heartbeat {
            suspended_kept: if kept { vec![job.0.clone()] } else { vec![] },
            ..heartbeat(1)
        };
        queue
            .heartbeat_presence(&rid("a"), &hb, "i-1", LEASE)
            .await
            .expect("the queue answers");

        assign(&queue).await;

        assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some(chosen));
    }
}

async fn lease_expiry(admin: &Client, job: &JobId) -> SystemTime {
    admin
        .query_one(
            "SELECT lease_expires_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn heartbeat_renews_held_and_revokes_stale() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    let ClaimAnswer::Assignments(assignments) = claim(&link, "a", 1).await else {
        panic!("a has an assignment");
    };
    let attempt = step_attempt(assignments[0].work.as_ref());
    let epoch = lease_epoch(&assignments[0]).0;
    let before = lease_expiry(&admin, &job).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let answer = link
        .heartbeat(
            &rid("a"),
            &Heartbeat {
                held: vec![
                    held(&attempt.0, epoch),
                    held(&attempt.0, epoch - 1),
                    held("made-up", epoch),
                ],
                ..heartbeat(1)
            },
        )
        .await
        .unwrap();
    let after = lease_expiry(&admin, &job).await;
    assert!(after > before);
    let states: Vec<&LeaseState> = answer.leases.iter().map(|(_, state)| state).collect();
    match states[0] {
        LeaseState::Renewed { expires_at } => {
            let secs = after
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            assert!(expires_at.as_str() <= format_utc_seconds(secs).as_str());
        }
        LeaseState::Revoked => panic!("the current fence is renewed"),
    }
    assert_eq!(states[1], &LeaseState::Revoked);
    assert_eq!(states[2], &LeaseState::Revoked);
    assert_eq!(
        answer.leases[0].0,
        Fence {
            attempt,
            lease_epoch: LeaseEpoch(epoch)
        }
    );
    assert!(answer.presence_failed.is_none());
    assert!(answer.unreadable.is_empty());
}

#[tokio::test]
async fn heartbeat_with_fractional_throttle_still_renews() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    let ClaimAnswer::Assignments(assignments) = claim(&link, "a", 1).await else {
        panic!("a has an assignment");
    };
    let attempt = step_attempt(assignments[0].work.as_ref());
    let epoch = lease_epoch(&assignments[0]).0;
    let send = |throttle: Timestamp| Heartbeat {
        held: vec![held(&attempt.0, epoch)],
        throttled_until: Some(throttle),
        ..heartbeat(1)
    };
    let answer = link
        .heartbeat(
            &rid("a"),
            &send(Timestamp {
                seconds: 32_472_144_000,
                nanos: 123_456_789,
            }),
        )
        .await
        .unwrap();
    assert!(matches!(answer.leases[0].1, LeaseState::Renewed { .. }));
    assert!(answer.unreadable.is_empty());
    let stored = queue.runner_presence(&rid("a")).await.unwrap().unwrap();
    let micros = stored
        .throttled_until
        .expect("stored")
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_micros();
    // 2999-01-01T00:00:00Z is 32472144000 s after the epoch; Postgres keeps microseconds.
    assert_eq!(micros, 32_472_144_000_123_457);
    assert!(stored.throttled);
    for value in UNWRITABLE_THROTTLES {
        let answer = link.heartbeat(&rid("a"), &send(value)).await.unwrap();
        assert!(
            matches!(answer.leases[0].1, LeaseState::Renewed { .. }),
            "{value}"
        );
        assert_eq!(answer.unreadable, ["throttled_until"], "{value}");
        let stored = queue.runner_presence(&rid("a")).await.unwrap().unwrap();
        assert!(stored.throttled, "{value}");
    }
}

#[tokio::test]
async fn expired_job_keeps_live_runner_else_moves() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    join(&queue, "b", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    assert!(matches!(
        claim(&link, "a", 1).await,
        ClaimAnswer::Assignments(_)
    ));
    lapse(&queue, &admin, &job).await;
    assert!(assign(&queue).await.is_empty());
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    unsee(&admin, "a").await;
    let assigned = assign(&queue).await;
    assert_eq!(
        assigned.assigned[0].moved,
        Some((rid("a"), MoveReason::Unseen))
    );
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("b"));
    assert_eq!(reassigned(&admin, &job).await.len(), 1);
}

#[tokio::test]
async fn failed_job_keeps_its_assignment_after_backoff() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    join(&queue, "b", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    let link = link_on(
        &db,
        &queue,
        Duration::from_millis(50),
        Duration::from_millis(50),
    );
    let ClaimAnswer::Assignments(assignments) = claim(&link, "a", 1).await else {
        panic!("a has an assignment");
    };
    let fence = Fence {
        attempt: step_attempt(assignments[0].work.as_ref()),
        lease_epoch: lease_epoch(&assignments[0]),
    };
    queue
        .fail(
            fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            Retries::default(),
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET not_before = now() - interval '1 second' WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    assert!(assign(&queue).await.is_empty());
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    assert!(matches!(
        claim(&link, "a", 1).await,
        ClaimAnswer::Assignments(_)
    ));
}

#[tokio::test]
async fn budget_comes_from_latest_heartbeat() {
    let (_db, queue, admin) = setup().await;
    join_as(
        &queue,
        PROJECT,
        "a",
        hello(2),
        Heartbeat {
            budget: vec![limit(100.0, Some(FAR_FUTURE))],
            ..heartbeat(2)
        },
    )
    .await;
    let job = insert(&queue, 1).await;
    assert_eq!(
        assign(&queue).await.capacity_raised,
        std::slice::from_ref(&job)
    );
    // A hello leaves the budget as the last heartbeat gave it.
    queue
        .hello_presence(&rid("a"), &hello(2), "i-1", LEASE)
        .await
        .unwrap()
        .expect("a is registered");
    let stored = queue.runner_presence(&rid("a")).await.unwrap().unwrap();
    assert_eq!(stored.budget[0]["used_percent"], json!(100.0));
    assert!(assign(&queue).await.is_empty());
    queue
        .heartbeat_presence(
            &rid("a"),
            &Heartbeat {
                budget: vec![limit(40.0, Some(FAR_FUTURE))],
                ..heartbeat(2)
            },
            "i-1",
            LEASE,
        )
        .await
        .unwrap();
    let assigned = assign(&queue).await;
    assert_eq!(assigned.capacity_deleted.len(), 1);
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
}

#[tokio::test]
async fn a_heartbeat_that_changes_nothing_notifies_no_one() {
    let (db, queue, _admin) = setup().await;
    let (_client, count) = listener(&db).await;
    join(&queue, "a", 2).await;
    settle().await;
    assert!(count.load(Ordering::SeqCst) > 0, "a new runner notifies");
    count.store(0, Ordering::SeqCst);
    let written = queue
        .heartbeat_presence(&rid("a"), &heartbeat(1), "i-1", LEASE)
        .await
        .unwrap()
        .unwrap();
    assert!(!written.notified);
    settle().await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let written = queue
        .heartbeat_presence(
            &rid("a"),
            &Heartbeat {
                state: RunnerState::Draining.into(),
                ..heartbeat(1)
            },
            "i-1",
            LEASE,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(written.notified);
    settle().await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // An unknown runner writes nothing.
    assert!(
        queue
            .heartbeat_presence(&rid("nobody"), &heartbeat(1), "i-1", LEASE)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        queue
            .runner_presence(&rid("nobody"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_empty_pass_writes_and_notifies_nothing() {
    let (db, queue, admin) = setup().await;
    join(&queue, "a", 2).await;
    let job = insert(&queue, 1).await;
    set_assigned(&admin, &job, "a").await;
    // Stale, so the probe finds it, but no other runner fits, so the pass decides nothing.
    age_assignment(&admin, &job, 121.0).await;
    let (_client, count) = listener(&db).await;
    settle().await;
    count.store(0, Ordering::SeqCst);
    assert!(assign(&queue).await.is_empty());
    settle().await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    assert_eq!(assigned_to(&admin, &job).await.as_deref(), Some("a"));
    let attempts: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.job_attempts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(attempts, 0);
}
