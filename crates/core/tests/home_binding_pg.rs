//! A run's bound jobs and its home runner on the Postgres harness: the first runner to claim a
//! bound job becomes the home, and from then on the assigner, the claims, the session offers and
//! the continued grants serve the run's bound jobs to the home alone, while the run is active.
//! Unbound jobs, and the bound jobs of an ended run or of a run with no home, are served as
//! before. A bound job whose home is away is stamped and waits within its affinity grace, which
//! `affinity_grace_pg.rs` follows past its end. Each test admits its runs with an admin insert
//! into `pipeline_runs` and binds its jobs with `PgJobQueue::bind_run`.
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
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_core::watch::pending_events;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{
    AttemptId, ConsoleSessionId, Fence, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId,
};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, Assigned, Completed, ContinueFor, Edge, Fenced, Holder,
    JobQueue, LoggedOutcome, MoveReason, NewJob, NewJobScope, NewWorkItem, OfferRefusal, OfferTake,
    RetrySettings, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::{AttemptOutcomeKind, Heartbeat, Hello, RunnerMode, RunnerState};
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

fn assign_settings() -> AssignSettings {
    AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: LEASE,
        retries: settings(),
        affinity_grace: AffinityGraces::default(),
    }
}

fn rid(name: &str) -> RunnerId {
    RunnerId(name.into())
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a decimal id")
}

fn session() -> Holder {
    Holder::Session(ConsoleSessionId(SESSION.to_owned()))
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

/// A runner job of `kind` on the work item of `issue`, which every worker runner of the project
/// and a console session fit.
fn job_of(issue: u64, kind: JobKind) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Runner,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// An implement job of issue 1.
fn runner_job() -> NewJob {
    job_of(1, JobKind::Implement)
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
}

/// Inserts `job` and binds it to `run`.
async fn insert_bound(queue: &PgJobQueue, job: NewJob, run: &RunId) -> JobId {
    let id = insert(queue, job).await;
    let bound = queue
        .bind_run(std::slice::from_ref(&id), run)
        .await
        .expect("the queue answers");
    assert_eq!(bound, 1, "the job is bound");
    id
}

/// Admits an active run of issue 1 with no home.
async fn admit(admin: &Client) -> RunId {
    let row = admin
        .query_one(
            "INSERT INTO mintswarm.pipeline_runs \
             (run_id, project_id, issue, pipeline, definitions_digest, program_sha256, \
             trigger_kind, trigger_subject, status, admitted_at) \
             VALUES (gen_random_uuid(), $1, 1, 'implement', repeat('1', 64), repeat('2', 64), \
             'issue', '{}', 'active', now()) RETURNING run_id",
            &[&PROJECT],
        )
        .await
        .expect("the run is stored");
    RunId(row.get(0))
}

/// The run's home runner and status.
async fn run_of(admin: &Client, run: &RunId) -> (Option<String>, String) {
    let row = admin
        .query_one(
            "SELECT home_runner, status FROM mintswarm.pipeline_runs WHERE run_id = $1",
            &[&run.0],
        )
        .await
        .expect("the run is stored");
    (row.get(0), row.get(1))
}

async fn set_home(admin: &Client, run: &RunId, home: &str) {
    admin
        .execute(
            "UPDATE mintswarm.pipeline_runs SET home_runner = $2 WHERE run_id = $1",
            &[&run.0, &home],
        )
        .await
        .expect("the home is set");
}

/// Registers `runner` unless it is registered, says hello, and reports `state` with `free` free
/// workers.
async fn join(queue: &PgJobQueue, runner: &str, free: u32, state: RunnerState) {
    let registered = queue
        .runner_presence(&rid(runner))
        .await
        .expect("the queue answers")
        .is_some();
    if !registered {
        match register_runner(queue.pool(), &ProjectId(PROJECT.into()), &rid(runner)).await {
            Ok(_) | Err(RegistryError::RunnerExists(_)) => {}
            Err(error) => panic!("the runner registers: {error:?}"),
        }
    }
    let hello = Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        workers_total: free.max(1),
        mode: RunnerMode::Worker.into(),
        ..Hello::default()
    };
    queue
        .hello_presence(&rid(runner), &hello, "i-1", LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner is registered");
    let heartbeat = Heartbeat {
        state: state.into(),
        workers_free: free,
        workers_total: free.max(1),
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

/// The jobs `runner`'s take of up to `limit` grants.
async fn claim(queue: &PgJobQueue, runner: &str, limit: u32) -> Vec<JobId> {
    let filter = TakeFilter {
        executor: Executor::Runner,
        runner: Some(rid(runner)),
        kinds: None,
        limit,
        retries: settings(),
    };
    queue
        .take_unless_revoked(filter, Holder::Runner(rid(runner)), LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner is not revoked")
        .into_iter()
        .map(|taken: Taken| taken.job.id)
        .collect()
}

/// The job's status and lease holder.
async fn lease_of(admin: &Client, job: &JobId) -> (String, Option<String>) {
    let row = admin
        .query_one(
            "SELECT status, lease_holder FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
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

/// Every job row and edge, as JSON, sorted.
async fn queue_rows(admin: &Client) -> Vec<String> {
    let mut rows = Vec::new();
    for table in ["jobs", "job_blocks", "job_attempts", "pipeline_runs"] {
        for row in admin
            .query(
                &format!("SELECT row_to_json(t)::text FROM mintswarm.{table} t"),
                &[],
            )
            .await
            .expect("the test database answers")
        {
            rows.push(format!("{table} {}", row.get::<_, String>(0)));
        }
    }
    rows.sort();
    rows
}

/// The usage of the job's `reassigned` rows.
async fn reassigned(admin: &Client, job: &JobId) -> Vec<Value> {
    admin
        .query(
            "SELECT usage::text FROM mintswarm.job_attempts \
             WHERE job_id = $1 AND outcome = 'reassigned' ORDER BY id",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| serde_json::from_str(&row.get::<_, String>(0)).expect("usage is JSON"))
        .collect()
}

/// Two bound jobs of a homeless run, split by a pass between `a` and `b`, one free worker each.
async fn split(queue: &PgJobQueue, admin: &Client) -> (RunId, JobId, JobId) {
    join(queue, "a", 1, RunnerState::Online).await;
    join(queue, "b", 1, RunnerState::Online).await;
    let run = admit(admin).await;
    let first = insert_bound(queue, runner_job(), &run).await;
    let second = insert_bound(queue, runner_job(), &run).await;
    assign(queue).await;
    assert_eq!(assigned_to(admin, &first).await.as_deref(), Some("a"));
    assert_eq!(assigned_to(admin, &second).await.as_deref(), Some("b"));
    (run, first, second)
}

#[tokio::test]
async fn the_first_runner_to_claim_a_bound_job_becomes_the_home() {
    let (_db, queue, _service, admin) = setup().await;
    let (run, first, second) = split(&queue, &admin).await;
    assert_eq!(run_of(&admin, &run).await.0, None, "no home before a claim");

    assert_eq!(claim(&queue, "a", 1).await, std::slice::from_ref(&first));
    assert_eq!(run_of(&admin, &run).await.0.as_deref(), Some("a"));
    assert!(
        claim(&queue, "b", 1).await.is_empty(),
        "b's assignment is no longer its to claim"
    );
    assert_eq!(lease_of(&admin, &second).await.0, "JOB_STATUS_OPEN");

    let mut passes = Vec::new();
    let moved = assign(&queue).await;
    assert_eq!(moved.assigned.len(), 1, "{moved:?}");
    assert_eq!(moved.assigned[0].job, second);
    assert_eq!(moved.assigned[0].runner, rid("a"));
    assert_eq!(moved.assigned[0].moved, Some((rid("b"), MoveReason::Home)));
    assert_eq!(
        reassigned(&admin, &second).await,
        [json!({"to": "a", "reason": "home"})]
    );
    passes.push(moved);
    assert_eq!(claim(&queue, "a", 1).await, std::slice::from_ref(&second));

    // b now has more free workers, and the third bound job still goes to a.
    join(&queue, "b", 4, RunnerState::Online).await;
    let third = insert_bound(&queue, runner_job(), &run).await;
    let pass = assign(&queue).await;
    assert_eq!(assigned_to(&admin, &third).await.as_deref(), Some("a"));
    passes.push(pass);
    passes.push(assign(&queue).await);
    let bound = [first, second, third];
    for pass in &passes {
        for assigned in &pass.assigned {
            assert!(
                !(bound.contains(&assigned.job) && assigned.runner == rid("b")),
                "a bound job went to b: {pass:?}"
            );
        }
    }
    assert_eq!(run_of(&admin, &run).await.0.as_deref(), Some("a"));
}

#[tokio::test]
async fn two_concurrent_claims_of_a_homeless_run_grant_one_runner() {
    let (_db, queue, _service, admin) = setup().await;
    let (run, first, second) = split(&queue, &admin).await;
    let (by_a, by_b) = tokio::join!(claim(&queue, "a", 1), claim(&queue, "b", 1));
    let holders: Vec<&str> = [("a", &by_a), ("b", &by_b)]
        .into_iter()
        .filter(|(_, granted)| !granted.is_empty())
        .map(|(runner, _)| runner)
        .collect();
    assert_eq!(holders.len(), 1, "a {by_a:?}, b {by_b:?}");
    let home = run_of(&admin, &run).await.0;
    assert_eq!(home.as_deref(), Some(holders[0]));
    let leased = [
        lease_of(&admin, &first).await.1,
        lease_of(&admin, &second).await.1,
    ];
    let held: Vec<&String> = leased.iter().flatten().collect();
    assert_eq!(held, [&holders[0].to_owned()], "one runner holds a lease");
}

#[tokio::test]
async fn an_unbound_job_of_a_homed_run_goes_to_any_fitting_runner() {
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", 1, RunnerState::Online).await;
    join(&queue, "b", 2, RunnerState::Online).await;
    let run = admit(&admin).await;
    set_home(&admin, &run, "a").await;
    let unbound = insert(&queue, runner_job()).await;
    assign(&queue).await;
    assert_eq!(assigned_to(&admin, &unbound).await.as_deref(), Some("b"));
    assert_eq!(claim(&queue, "b", 1).await, [unbound]);
    assert_eq!(run_of(&admin, &run).await.0.as_deref(), Some("a"));
}

#[tokio::test]
async fn an_ended_runs_home_binds_nothing() {
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", 1, RunnerState::Online).await;
    join(&queue, "b", 2, RunnerState::Online).await;
    let run = admit(&admin).await;
    set_home(&admin, &run, "a").await;
    admin
        .execute(
            "UPDATE mintswarm.pipeline_runs SET status = 'ended', outcome = 'done', \
             ended_at = now(), ended_by = 'exit' WHERE run_id = $1",
            &[&run.0],
        )
        .await
        .expect("the run ends");
    let late = insert_bound(&queue, runner_job(), &run).await;
    assign(&queue).await;
    assert_eq!(assigned_to(&admin, &late).await.as_deref(), Some("b"));
    assert_eq!(claim(&queue, "b", 1).await, [late]);
    assert_eq!(
        run_of(&admin, &run).await,
        (Some("a".to_owned()), "ended".to_owned()),
        "the ended run keeps its home as it was"
    );
}

#[tokio::test]
async fn a_bound_prepare_makes_its_claimer_the_home() {
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", 1, RunnerState::Online).await;
    join(&queue, "b", 1, RunnerState::Online).await;
    let pin = insert(
        &queue,
        NewJob {
            executor: Executor::Plane,
            ..job_of(1, JobKind::Pin)
        },
    )
    .await;
    let run = admit(&admin).await;
    let prepare = insert_bound(&queue, job_of(1, JobKind::Prepare), &run).await;
    queue
        .link(Edge {
            blocked: prepare.clone(),
            blocker: pin.clone(),
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the queue answers");
    assign(&queue).await;
    assert_eq!(
        assigned_to(&admin, &prepare).await,
        None,
        "the pin holds it"
    );
    queue
        .delete(
            vec![pin],
            EndingRule {
                ending: DeletionReason::Withdrawn,
                reason: "the pin ends".to_owned(),
                extent: Extent::Run,
            },
        )
        .await
        .expect("the queue answers");
    assign(&queue).await;
    let claimer = assigned_to(&admin, &prepare)
        .await
        .expect("the prepare is assigned once the pin ends");
    assert_eq!(claim(&queue, &claimer, 1).await, [prepare]);
    assert_eq!(run_of(&admin, &run).await.0, Some(claimer));
}

#[tokio::test]
async fn a_bound_job_left_on_another_runner_is_not_pending_there() {
    let (_db, queue, _service, admin) = setup().await;
    join(&queue, "a", 1, RunnerState::Draining).await;
    join(&queue, "b", 1, RunnerState::Online).await;
    join(&queue, "c", 1, RunnerState::Online).await;
    let run = admit(&admin).await;
    let left = insert_bound(&queue, runner_job(), &run).await;
    set_assigned(&admin, &left, "b").await;
    set_home(&admin, &run, "a").await;
    let unbound = insert(&queue, job_of(2, JobKind::Implement)).await;
    let pass = assign(&queue).await;
    assert_eq!(pass.assigned.len(), 1, "{pass:?}");
    assert_eq!(
        assigned_to(&admin, &unbound).await.as_deref(),
        Some("b"),
        "b's free worker is not counted against the bound job it cannot claim"
    );
    assert_eq!(assigned_to(&admin, &left).await.as_deref(), Some("b"));
    assert_eq!(claim(&queue, "b", 2).await, [unbound]);
    assert_eq!(lease_of(&admin, &left).await.0, "JOB_STATUS_OPEN");
}

#[tokio::test]
async fn a_waiting_bound_job_raises_no_capacity_and_loses_one_it_held() {
    let (_db, queue, _service, admin) = setup().await;
    let run = admit(&admin).await;
    let waiting = insert_bound(&queue, runner_job(), &run).await;
    let raised = assign(&queue).await;
    assert_eq!(
        raised.capacity_raised,
        std::slice::from_ref(&waiting),
        "no runner fits"
    );
    let held = capacity_of(&admin, &waiting).await;
    assert_eq!(held.len(), 1);

    join(&queue, "a", 1, RunnerState::Draining).await;
    set_home(&admin, &run, "a").await;
    // The home is away: the pass stamps the job, and within the grace it raises no capacity
    // job and deletes the one the job held.
    let pass = assign(&queue).await;
    assert!(pass.capacity_raised.is_empty(), "{pass:?}");
    assert!(pass.assigned.is_empty(), "{pass:?}");
    assert_eq!(
        pass.home_stamped,
        std::slice::from_ref(&waiting),
        "{pass:?}"
    );
    assert_eq!(pass.capacity_deleted, [JobId(held[0].to_string())]);
    assert!(capacity_of(&admin, &waiting).await.is_empty());
    assert!(!queue.assign_probe(&assign_settings()).await.unwrap());
    assert!(assign(&queue).await.is_empty());

    unsee(&admin, "a").await;
    assert!(!queue.assign_probe(&assign_settings()).await.unwrap());
    assert!(assign(&queue).await.is_empty());
    assert!(capacity_of(&admin, &waiting).await.is_empty());
}

/// How a standing home is away: not live, or live but draining.
#[derive(Clone, Copy, Debug)]
enum Away {
    NotLive,
    Draining,
}

/// Makes `a` the run's home, away as `away` says.
async fn home_away(queue: &PgJobQueue, admin: &Client, run: &RunId, away: Away) {
    join(queue, "a", 1, RunnerState::Draining).await;
    if let Away::NotLive = away {
        join(queue, "a", 1, RunnerState::Online).await;
        unsee(admin, "a").await;
    }
    set_home(admin, run, "a").await;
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
        .take_offered(job.clone(), session(), LEASE, settings())
        .await
        .expect("the queue answers")
}

#[tokio::test]
async fn a_session_cannot_take_a_bound_job_while_its_home_stands() {
    for away in [Away::NotLive, Away::Draining] {
        let (_db, queue, service, admin) = setup().await;
        let run = admit(&admin).await;
        let bound = insert_bound(&queue, runner_job(), &run).await;
        let twin = insert(&queue, runner_job()).await;
        let raised = assign(&queue).await.capacity_raised;
        assert_eq!(raised, [bound.clone(), twin.clone()], "{away:?}");
        home_away(&queue, &admin, &run, away).await;
        assert_eq!(capacity_of(&admin, &bound).await.len(), 1, "{away:?}");

        assert_eq!(
            list(&service).await,
            std::slice::from_ref(&twin.0),
            "{away:?}"
        );
        let events = pending_events(&queue, &GitHost::default(), &raised, &settings())
            .await
            .expect("the queue answers");
        assert_eq!(events.len(), 1, "{away:?}: {events:?}");
        assert!(
            events[0].delivery.contains(&format!(":{}:", twin.0)),
            "{away:?}: {events:?}"
        );

        let before = queue_rows(&admin).await;
        let refused = take_offered(&queue, &bound).await;
        assert_eq!(
            refused,
            OfferTake::Refused(OfferRefusal::NotFound),
            "{away:?}"
        );
        assert_eq!(
            queue_rows(&admin).await,
            before,
            "{away:?}: nothing changes"
        );
        let granted = take_offered(&queue, &twin).await;
        assert!(
            matches!(granted, OfferTake::Granted(_)),
            "{away:?}: {granted:?}"
        );
        assert_eq!(run_of(&admin, &run).await.0.as_deref(), Some("a"));
    }
}

/// A plan job of issue 1 that [`SESSION`] holds, with its fence.
async fn session_held(queue: &PgJobQueue, admin: &Client) -> (JobId, Fence) {
    let job = insert(queue, job_of(1, JobKind::Plan)).await;
    let attempt = format!("attempt-{}", job.0);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_LEASED', lease_holder = $2, \
             last_executor = $2, lease_attempt = $3, lease_epoch = lease_epoch + 1, \
             lease_granted_at = now(), lease_expires_at = now() + interval '60 seconds' \
             WHERE id = $1",
            &[&key(&job), &format!("session:{SESSION}"), &attempt],
        )
        .await
        .expect("the lease is written");
    let fence = Fence {
        attempt: AttemptId(attempt),
        lease_epoch: LeaseEpoch(1),
    };
    (job, fence)
}

/// Makes `held` block `job`.
async fn behind(queue: &PgJobQueue, job: &JobId, held: &JobId) {
    queue
        .link(Edge {
            blocked: job.clone(),
            blocker: held.clone(),
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the queue answers");
}

/// Completes the attempt of `fence` with no successors, continued for [`SESSION`].
async fn complete_continued(queue: &PgJobQueue, fence: Fence) -> Completed {
    let completed = queue
        .complete(
            fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors::default(),
            Some(ContinueFor {
                session: ConsoleSessionId(SESSION.to_owned()),
                lease: LEASE,
                retries: settings(),
                liveness: LEASE,
            }),
        )
        .await
        .expect("the queue answers");
    match completed {
        Fenced::Accepted(completed) => completed,
        Fenced::Stale => panic!("the fence matched"),
    }
}

fn continued(completed: &Completed) -> Vec<JobId> {
    completed
        .continued
        .iter()
        .map(|taken| taken.job.id.clone())
        .collect()
}

#[tokio::test]
async fn continue_for_grants_no_bound_job_of_a_homed_run() {
    for away in [Away::NotLive, Away::Draining] {
        let (_db, queue, _service, admin) = setup().await;
        let run = admit(&admin).await;
        let (held, fence) = session_held(&queue, &admin).await;
        let bound = insert_bound(&queue, runner_job(), &run).await;
        let twin = insert(&queue, runner_job()).await;
        behind(&queue, &bound, &held).await;
        behind(&queue, &twin, &held).await;
        home_away(&queue, &admin, &run, away).await;

        let completed = complete_continued(&queue, fence).await;
        assert_eq!(
            continued(&completed),
            std::slice::from_ref(&twin),
            "{away:?}"
        );
        assert_eq!(
            lease_of(&admin, &bound).await,
            ("JOB_STATUS_OPEN".to_owned(), None),
            "{away:?}"
        );
        assert_eq!(run_of(&admin, &run).await.0.as_deref(), Some("a"));
    }
}

#[tokio::test]
async fn a_session_takes_a_homeless_bound_job_and_sets_no_home() {
    let (_db, queue, _service, admin) = setup().await;
    let run = admit(&admin).await;
    let offered = insert_bound(&queue, runner_job(), &run).await;
    assert_eq!(
        assign(&queue).await.capacity_raised,
        std::slice::from_ref(&offered)
    );
    let taken = take_offered(&queue, &offered).await;
    assert!(matches!(taken, OfferTake::Granted(_)), "{taken:?}");
    assert_eq!(run_of(&admin, &run).await.0, None, "a session sets no home");

    let (held, fence) = session_held(&queue, &admin).await;
    let next = insert_bound(&queue, runner_job(), &run).await;
    behind(&queue, &next, &held).await;
    let completed = complete_continued(&queue, fence).await;
    assert_eq!(continued(&completed), [next]);
    assert_eq!(run_of(&admin, &run).await.0, None, "a session sets no home");
}
