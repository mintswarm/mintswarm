//! The affinity grace on the Postgres harness: a bound job whose home runner is away is stamped
//! by the assigner pass, waits for its home until `pipeline.affinity_grace` has passed on the
//! plane's clock, and only then is its run in `PgJobQueue::lost_homes`, when another live runner
//! fits it. With no other runner it gets one `capacity` job, which goes when the home or another
//! runner fits. A busy or usage-limited home is never away. Each test admits its run with an
//! admin insert into `pipeline_runs`, binds its jobs with `PgJobQueue::bind_run`, and moves the
//! clock past the grace by aging the stamps, or by a grace of zero.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::migrations;
use mintswarm_core::observe::ObserveService;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::registry::RegistryError;
use mintswarm_core::runs::RunId;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::watch::{ProjectAdmission, pending_events};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ConsoleSessionId, IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::assignment::{HomeLoss, capacity_key};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, Assigned, Edge, Holder, JobQueue, NewJob, NewJobScope,
    NewWorkItem, OfferRefusal, OfferTake, RetrySettings,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::{Harness, Heartbeat, Hello, RunnerMode, RunnerState};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::Request;

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

/// The console session of these tests, in its canonical text.
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

type Service = ObserveService<PgItemDag, PgJobQueue>;

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

/// The pass's settings under the default affinity grace, 15 minutes.
fn assign_settings() -> AssignSettings {
    with_grace(AffinityGraces::default())
}

fn with_grace(affinity_grace: AffinityGraces) -> AssignSettings {
    AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: LEASE,
        retries: settings(),
        affinity_grace,
    }
}

/// The pass's settings with a grace of zero for the project, so a stamp is past it at once.
fn no_grace() -> AssignSettings {
    with_grace(AffinityGraces {
        projects: BTreeMap::from([(project(), Duration::ZERO)]),
        ..AffinityGraces::default()
    })
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a decimal id")
}

/// A migrated database holding [`PROJECT`], whose decision tracker is `O/R`, the queue and the
/// directive service on it, and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Service, Client) {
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
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default');"
        ))
        .await
        .expect("the test database answers");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let queue = PgJobQueue::new(pool.clone());
    let service = ObserveService::new(
        PgItemDag::new(pool),
        queue.clone(),
        settings(),
        ProjectAdmission::default(),
        GitHost::default(),
    );
    (db, queue, service, admin)
}

/// A runner job of `kind` on the work item of `issue`, with `requirements`.
fn job_of(issue: u64, kind: JobKind, requirements: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Runner,
        requirements,
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// An implement job of issue 1 that asks for nothing.
fn runner_job() -> NewJob {
    job_of(1, JobKind::Implement, json!({}))
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
}

/// Admits an active run of issue 1 whose home is `a`, inserts `job` and binds it to the run.
async fn bound_on_a(queue: &PgJobQueue, admin: &Client, job: NewJob) -> (RunId, JobId) {
    let row = admin
        .query_one(
            "INSERT INTO mintswarm.pipeline_runs \
             (run_id, project_id, issue, pipeline, definitions_digest, program_sha256, \
             trigger_kind, trigger_subject, status, admitted_at, home_runner) \
             VALUES (gen_random_uuid(), $1, 1, 'implement', repeat('1', 64), repeat('2', 64), \
             'issue', '{}', 'active', now(), 'a') RETURNING run_id",
            &[&PROJECT],
        )
        .await
        .expect("the run is stored");
    let run = RunId(row.get(0));
    let id = insert(queue, job).await;
    let bound = queue
        .bind_run(std::slice::from_ref(&id), &run)
        .await
        .expect("the queue answers");
    assert_eq!(bound, 1, "the job is bound");
    (run, id)
}

/// How a runner joins: its state, its free workers, and whether it has the `claude` harness.
#[derive(Clone, Copy)]
struct Joins {
    state: RunnerState,
    free: u32,
    claude: bool,
}

const ONLINE: Joins = Joins {
    state: RunnerState::Online,
    free: 1,
    claude: true,
};

/// Registers `runner` unless it is registered, says hello and reports as `joins` says.
async fn join(queue: &PgJobQueue, runner: &str, joins: Joins) {
    let registered = queue
        .runner_presence(&rid(runner))
        .await
        .expect("the queue answers")
        .is_some();
    if !registered {
        match register_runner(queue.pool(), &project(), &rid(runner)).await {
            Ok(_) | Err(RegistryError::RunnerExists(_)) => {}
            Err(error) => panic!("the runner registers: {error:?}"),
        }
    }
    let harnesses = if joins.claude {
        vec![Harness {
            id: "claude".into(),
            version: "1".into(),
            ..Harness::default()
        }]
    } else {
        Vec::new()
    };
    let hello = Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        workers_total: joins.free.max(1),
        mode: RunnerMode::Worker.into(),
        harnesses,
        ..Hello::default()
    };
    queue
        .hello_presence(&rid(runner), &hello, "i-1", LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner is registered");
    let heartbeat = Heartbeat {
        state: joins.state.into(),
        workers_free: joins.free,
        workers_total: joins.free.max(1),
        ..Heartbeat::default()
    };
    queue
        .heartbeat_presence(&rid(runner), &heartbeat, "i-1", LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner said hello");
}

/// Moves the runner's `last_seen` past the liveness window.
async fn unsee(admin: &Client, runner: &str) {
    admin
        .execute(
            "UPDATE mintswarm.runners SET last_seen = now() - interval '1 hour' \
             WHERE runner_id = $1",
            &[&runner],
        )
        .await
        .expect("the test database answers");
}

async fn assign(queue: &PgJobQueue) -> Assigned {
    assign_with(queue, assign_settings()).await
}

async fn assign_with(queue: &PgJobQueue, settings: AssignSettings) -> Assigned {
    queue.assign(settings).await.expect("the queue answers")
}

async fn lost_homes(queue: &PgJobQueue) -> Vec<HomeLoss> {
    queue
        .lost_homes(&assign_settings())
        .await
        .expect("the queue answers")
}

/// The job's stamp, as seconds before the plane's clock; `None` without one.
async fn stamp_age(admin: &Client, job: &JobId) -> Option<f64> {
    admin
        .query_one(
            "SELECT extract(epoch FROM now() - home_away_since)::double precision \
             FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// Moves the job's stamp `seconds` back.
async fn age_stamp(admin: &Client, job: &JobId, seconds: f64) {
    let aged = admin
        .execute(
            "UPDATE mintswarm.jobs \
             SET home_away_since = home_away_since - make_interval(secs => $2::double precision) \
             WHERE id = $1 AND home_away_since IS NOT NULL",
            &[&key(job), &seconds],
        )
        .await
        .expect("the test database answers");
    assert_eq!(aged, 1, "the job is stamped");
}

/// Moves the job past its grace: its stamp an hour back.
async fn past_the_grace(admin: &Client, job: &JobId) {
    age_stamp(admin, job, 3600.0).await;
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

/// The `capacity` jobs keyed for the job.
async fn capacity_jobs(admin: &Client, job: &JobId) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE coalesce_key = $1",
            &[&capacity_key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// The `capacity` jobs blocking the job.
async fn capacity_of(admin: &Client, job: &JobId) -> Vec<i64> {
    admin
        .query(
            "SELECT b.blocker_id FROM mintswarm.job_blocks b \
             WHERE b.blocked_id = $1 AND b.reason = 'BLOCK_REASON_CAPACITY'",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// The one report the job's run gives.
fn reported(job: &JobId, run: &RunId) -> Vec<HomeLoss> {
    vec![HomeLoss {
        job: job.clone(),
        run: mintswarm_domain::ids::RunId(run.0.hyphenated().to_string()),
        project: Some(project()),
        issue: Some(IssueNumber(1)),
    }]
}

#[tokio::test]
async fn a_dead_home_is_reported_only_after_the_grace() {
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", ONLINE).await;
    join(&queue, "b", ONLINE).await;
    let (run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
    unsee(&admin, "a").await;
    assert!(
        lost_homes(&queue).await.is_empty(),
        "nothing is stamped yet"
    );
    let pass = assign(&queue).await;
    assert_eq!(pass.home_stamped, std::slice::from_ref(&waiting));
    assert!(
        pass.assigned.is_empty(),
        "only the home can have it: {pass:?}"
    );
    assert!(stamp_age(&admin, &waiting).await.is_some());
    assert!(lost_homes(&queue).await.is_empty(), "within the grace");
    // Fourteen minutes on, the grace of fifteen has not passed.
    age_stamp(&admin, &waiting, 14.0 * 60.0).await;
    assert!(
        lost_homes(&queue).await.is_empty(),
        "still within the grace"
    );
    age_stamp(&admin, &waiting, 2.0 * 60.0).await;
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
    // The report is a read: it changes nothing, and asks again gives the same.
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
    assert!(capacity_of(&admin, &waiting).await.is_empty());
}

#[tokio::test]
async fn a_home_with_no_runners_row_is_away() {
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", ONLINE).await;
    join(&queue, "b", ONLINE).await;
    let (run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
    // The home's row is gone, as `PRUNE_OFFLINE` deletes it.
    admin
        .execute("DELETE FROM mintswarm.runners WHERE runner_id = 'a'", &[])
        .await
        .expect("the test database answers");
    let pass = assign(&queue).await;
    assert_eq!(pass.home_stamped, std::slice::from_ref(&waiting));
    assert!(lost_homes(&queue).await.is_empty(), "within the grace");
    past_the_grace(&admin, &waiting).await;
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
}

#[tokio::test]
async fn each_away_home_is_reported_after_the_grace() {
    let paused = Joins {
        state: RunnerState::Paused,
        ..ONLINE
    };
    let draining = Joins {
        state: RunnerState::Draining,
        ..ONLINE
    };
    for (why, home) in [("paused", paused), ("draining", draining)] {
        let (_db, queue, _service, admin) = setup().await;
        join(&queue, "a", home).await;
        join(&queue, "b", ONLINE).await;
        let (run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
        let pass = assign(&queue).await;
        assert_eq!(pass.home_stamped, std::slice::from_ref(&waiting), "{why}");
        assert!(
            lost_homes(&queue).await.is_empty(),
            "{why}: within the grace"
        );
        past_the_grace(&admin, &waiting).await;
        assert_eq!(lost_homes(&queue).await, reported(&waiting, &run), "{why}");
    }

    // A home that loses the harness its job needs, the job already on it: the pass sees it
    // once the assignment is stale.
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", ONLINE).await;
    join(&queue, "b", ONLINE).await;
    let needs = job_of(1, JobKind::Implement, json!({"harness": "claude"}));
    let (run, waiting) = bound_on_a(&queue, &admin, needs).await;
    assign(&queue).await;
    assert_eq!(assigned_to(&admin, &waiting).await.as_deref(), Some("a"));
    join(
        &queue,
        "a",
        Joins {
            claude: false,
            ..ONLINE
        },
    )
    .await;
    assert!(assign(&queue).await.is_empty(), "a fresh assignment waits");
    assert_eq!(stamp_age(&admin, &waiting).await, None);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_at = now() - interval '1 hour', \
             open_since = now() - interval '1 hour', not_before = now() - interval '1 hour' \
             WHERE id = $1",
            &[&key(&waiting)],
        )
        .await
        .expect("the test database answers");
    let pass = assign(&queue).await;
    assert_eq!(
        pass.home_stamped,
        std::slice::from_ref(&waiting),
        "{pass:?}"
    );
    assert!(
        pass.assigned.is_empty(),
        "it never moves off the home: {pass:?}"
    );
    assert!(lost_homes(&queue).await.is_empty(), "within the grace");
    past_the_grace(&admin, &waiting).await;
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
}

#[tokio::test]
async fn a_usage_limited_home_is_never_stamped_or_reported() {
    for limit in [
        "UPDATE mintswarm.runners SET throttled_until = now() + interval '1 hour' \
         WHERE runner_id = 'a'",
        "UPDATE mintswarm.runners SET budget = '[{\"used_percent\": 100}]'::jsonb \
         WHERE runner_id = 'a'",
    ] {
        let (_db, queue, _service, admin) = setup().await;
        join(&queue, "a", ONLINE).await;
        join(&queue, "b", ONLINE).await;
        let (_run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
        admin
            .execute(limit, &[])
            .await
            .expect("the test database answers");
        // With a grace of zero, any stamp would be past it at once.
        for _ in 0..3 {
            let pass = assign_with(&queue, no_grace()).await;
            assert!(pass.home_stamped.is_empty(), "{limit}: {pass:?}");
            assert!(pass.capacity_raised.is_empty(), "{limit}: {pass:?}");
        }
        assert_eq!(stamp_age(&admin, &waiting).await, None, "{limit}");
        assert_eq!(capacity_jobs(&admin, &waiting).await, 0, "{limit}");
        let report = queue
            .lost_homes(&no_grace())
            .await
            .expect("the queue answers");
        assert!(report.is_empty(), "{limit}: {report:?}");
        // A stamp left from an earlier absence is cleared while the home is held back only by
        // its limit.
        admin
            .execute(
                "UPDATE mintswarm.jobs SET home_away_since = now() - interval '1 hour' \
                 WHERE id = $1",
                &[&key(&waiting)],
            )
            .await
            .expect("the test database answers");
        let pass = assign_with(&queue, no_grace()).await;
        assert_eq!(
            pass.home_unstamped,
            std::slice::from_ref(&waiting),
            "{limit}"
        );
        assert!(pass.capacity_raised.is_empty(), "{limit}: {pass:?}");
        assert_eq!(stamp_age(&admin, &waiting).await, None, "{limit}");
    }
}

#[tokio::test]
async fn a_returning_home_clears_the_stamp_and_a_new_absence_starts_afresh() {
    let (_db, queue, _service, admin) = setup().await;
    let draining = Joins {
        state: RunnerState::Draining,
        ..ONLINE
    };
    join(&queue, "a", draining).await;
    join(&queue, "b", ONLINE).await;
    let (run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
    assert_eq!(
        assign(&queue).await.home_stamped,
        std::slice::from_ref(&waiting)
    );
    // A long wait, nearly the whole grace.
    age_stamp(&admin, &waiting, 14.0 * 60.0).await;
    join(&queue, "a", ONLINE).await;
    let pass = assign(&queue).await;
    assert_eq!(pass.home_unstamped, std::slice::from_ref(&waiting));
    assert_eq!(pass.assigned.len(), 1, "{pass:?}");
    assert_eq!(assigned_to(&admin, &waiting).await.as_deref(), Some("a"));
    assert_eq!(stamp_age(&admin, &waiting).await, None);

    // A second absence stamps a new time: the long wait before costs nothing.
    join(&queue, "a", draining).await;
    let pass = assign(&queue).await;
    assert_eq!(pass.home_stamped, std::slice::from_ref(&waiting));
    let age = stamp_age(&admin, &waiting).await.expect("a new stamp");
    assert!(age < 60.0, "the stamp is new: {age}");
    age_stamp(&admin, &waiting, 2.0 * 60.0).await;
    assert!(lost_homes(&queue).await.is_empty(), "the new grace runs");
    age_stamp(&admin, &waiting, 14.0 * 60.0).await;
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
}

#[tokio::test]
async fn a_blocked_job_loses_its_stamp_when_its_home_returns() {
    let (_db, queue, _service, admin) = setup().await;
    let draining = Joins {
        state: RunnerState::Draining,
        ..ONLINE
    };
    join(&queue, "a", draining).await;
    let (_run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
    assert_eq!(
        assign(&queue).await.home_stamped,
        std::slice::from_ref(&waiting)
    );
    // Another edge blocks it, so it is no candidate.
    let blocker = insert(
        &queue,
        NewJob {
            executor: Executor::Plane,
            ..job_of(1, JobKind::Gates, json!({}))
        },
    )
    .await;
    queue
        .link(Edge {
            blocked: waiting.clone(),
            blocker,
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the queue answers");
    assert!(
        !queue.assign_probe(&assign_settings()).await.unwrap(),
        "the stamp stays while the home is away"
    );
    join(&queue, "a", ONLINE).await;
    assert!(queue.assign_probe(&assign_settings()).await.unwrap());
    let pass = assign(&queue).await;
    assert_eq!(pass.home_unstamped, std::slice::from_ref(&waiting));
    assert!(pass.assigned.is_empty(), "the job is blocked: {pass:?}");
    assert_eq!(stamp_age(&admin, &waiting).await, None);
    assert!(!queue.assign_probe(&assign_settings()).await.unwrap());
}

#[tokio::test]
async fn a_busy_home_is_never_reported() {
    let (_db, queue, _service, admin) = setup().await;
    let busy = Joins { free: 0, ..ONLINE };
    join(&queue, "a", busy).await;
    join(&queue, "b", ONLINE).await;
    let (_run, waiting) = bound_on_a(&queue, &admin, runner_job()).await;
    for _ in 0..3 {
        let pass = assign_with(&queue, no_grace()).await;
        assert!(pass.home_stamped.is_empty(), "{pass:?}");
        assert!(pass.capacity_raised.is_empty(), "{pass:?}");
    }
    assert_eq!(assigned_to(&admin, &waiting).await.as_deref(), Some("a"));
    assert_eq!(stamp_age(&admin, &waiting).await, None);
    let report = queue
        .lost_homes(&no_grace())
        .await
        .expect("the queue answers");
    assert!(report.is_empty(), "{report:?}");
}

async fn list(service: &Service) -> Vec<String> {
    service
        .list_directives(Request::new(pb::ListDirectivesRequest {
            project: PROJECT.to_owned(),
            session: SESSION.to_owned(),
            ..pb::ListDirectivesRequest::default()
        }))
        .await
        .expect("a directive list")
        .into_inner()
        .directives
        .iter()
        .map(|directive| directive.job.as_ref().expect("a job").job.clone())
        .collect()
}

async fn take_offered(queue: &PgJobQueue, job: &JobId) -> OfferTake {
    queue
        .take_offered(
            job.clone(),
            Holder::Session(ConsoleSessionId(SESSION.to_owned())),
            LEASE,
            settings(),
        )
        .await
        .expect("the queue answers")
}

/// A bound job whose home `a` is dead, with no other runner, after its grace: the pass raises
/// its one `capacity` job. Gives the run, the job and the pass that raised it.
async fn waiting_past_the_grace(queue: &PgJobQueue, admin: &Client) -> (RunId, JobId, Assigned) {
    join(queue, "a", ONLINE).await;
    let (run, waiting) = bound_on_a(queue, admin, runner_job()).await;
    unsee(admin, "a").await;
    assert_eq!(
        assign(queue).await.home_stamped,
        std::slice::from_ref(&waiting)
    );
    assert_eq!(capacity_jobs(admin, &waiting).await, 0, "within the grace");
    past_the_grace(admin, &waiting).await;
    let pass = assign(queue).await;
    assert_eq!(pass.capacity_raised, std::slice::from_ref(&waiting));
    (run, waiting, pass)
}

#[tokio::test]
async fn after_the_grace_with_no_other_runner_one_capacity_job() {
    let (_db, queue, service, admin) = setup().await;
    let (run, waiting, pass) = waiting_past_the_grace(&queue, &admin).await;
    assert!(lost_homes(&queue).await.is_empty(), "no other runner fits");
    for _ in 0..3 {
        assert!(assign(&queue).await.is_empty(), "the capacity job is kept");
        assert_eq!(capacity_jobs(&admin, &waiting).await, 1);
        assert_eq!(capacity_of(&admin, &waiting).await.len(), 1);
    }
    // No session can take the job through its capacity job.
    assert_eq!(
        take_offered(&queue, &waiting).await,
        OfferTake::Refused(OfferRefusal::NotFound)
    );
    assert!(list(&service).await.is_empty(), "no directive is offered");
    let events = pending_events(
        &queue,
        &GitHost::default(),
        &pass.capacity_raised,
        &settings(),
    )
    .await
    .expect("the queue answers");
    assert!(events.is_empty(), "no plane.directive_pending: {events:?}");

    // Another runner that fits: the run is reported, and the next pass deletes the capacity
    // job, which the report's failover would delete too.
    join(&queue, "b", ONLINE).await;
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
    let pass = assign(&queue).await;
    assert_eq!(pass.capacity_deleted.len(), 1, "{pass:?}");
    assert!(
        pass.assigned.is_empty(),
        "only the home can have it: {pass:?}"
    );
    assert_eq!(capacity_jobs(&admin, &waiting).await, 0);
    assert_eq!(lost_homes(&queue).await, reported(&waiting, &run));
}

#[tokio::test]
async fn after_the_grace_the_returning_home_deletes_the_capacity_job() {
    let (_db, queue, _service, admin) = setup().await;
    let (_run, waiting, _pass) = waiting_past_the_grace(&queue, &admin).await;
    assert_eq!(capacity_jobs(&admin, &waiting).await, 1);
    join(&queue, "a", ONLINE).await;
    let pass = assign(&queue).await;
    assert_eq!(pass.capacity_deleted.len(), 1, "{pass:?}");
    assert_eq!(pass.home_unstamped, std::slice::from_ref(&waiting));
    assert_eq!(capacity_jobs(&admin, &waiting).await, 0);
    assert_eq!(assigned_to(&admin, &waiting).await.as_deref(), Some("a"));
    assert!(lost_homes(&queue).await.is_empty());
}
