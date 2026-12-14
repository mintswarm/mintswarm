//! `ObserveService.ListDirectives` over `PgJobQueue` on one real database: runner jobs an
//! assigner pass with no runner holds back with their `capacity` jobs are listed as pending in
//! the project's claim order, ranked from 1, followed by the jobs a console session leases;
//! the offer rule's exclusions and the `model` requirement; and `ListStageRuns` of a stage a
//! console session holds, with no runner.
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
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AssignSettings, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::Request;

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

/// The console session that holds directives in these tests, in its canonical text.
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

/// Another console session.
const OTHER_SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-000000000000";

type Service = ObserveService<PgItemDag, PgJobQueue>;

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

/// A migrated database holding [`PROJECT`], whose decision tracker is `O/R`, the queue and the
/// service on it, and an admin connection.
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
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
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

/// A runner job of `kind` on the work item of `issue`, of `priority`, with `requirements`.
fn runner_job(issue: u64, kind: JobKind, priority: i32, requirements: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Runner,
        requirements,
        payload: json!({}),
        priority,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
}

/// Runs an assigner pass with no runner registered, so every candidate gets a `capacity` job,
/// and gives the jobs it blocked.
async fn assign(queue: &PgJobQueue) -> Vec<JobId> {
    queue
        .assign(AssignSettings {
            assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
            liveness: LEASE,
            retries: settings(),
        })
        .await
        .expect("the queue answers")
        .capacity_raised
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a decimal id")
}

/// Leases `job` to the console session `session` under `attempt`, as a take would, and drops
/// its edges.
async fn hold(admin: &Client, job: &JobId, session: &str, attempt: &str) {
    let holder = format!("session:{session}");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_LEASED', lease_holder = $2, \
             last_executor = $2, lease_attempt = $3, lease_epoch = lease_epoch + 1, \
             lease_granted_at = now(), lease_expires_at = now() + interval '60 seconds' \
             WHERE id = $1",
            &[&key(job), &holder, &attempt],
        )
        .await
        .expect("the lease is written");
    admin
        .execute(
            "DELETE FROM mintswarm.job_blocks WHERE blocked_id = $1",
            &[&key(job)],
        )
        .await
        .expect("the edges are dropped");
}

async fn list(service: &Service) -> pb::ListDirectivesResponse {
    service
        .list_directives(Request::new(pb::ListDirectivesRequest {
            project: PROJECT.to_owned(),
            session: SESSION.to_owned(),
            ..pb::ListDirectivesRequest::default()
        }))
        .await
        .expect("a directive list")
        .into_inner()
}

/// Each directive's job id, state and rank.
fn served(response: &pb::ListDirectivesResponse) -> Vec<(String, pb::DirectiveState, u32)> {
    response
        .directives
        .iter()
        .map(|directive| {
            (
                directive.job.as_ref().expect("a job").job.clone(),
                directive.state(),
                directive.rank,
            )
        })
        .collect()
}

#[tokio::test]
async fn offered_jobs_rank_in_claim_order_and_the_sessions_held_ones_follow() {
    let (_db, queue, service, admin) = setup().await;
    let urgent_entry = insert(&queue, runner_job(1, JobKind::Implement, 3, json!({}))).await;
    let low_entry = insert(&queue, runner_job(2, JobKind::Implement, 0, json!({}))).await;
    let stage = insert(&queue, runner_job(3, JobKind::Plan, 0, json!({}))).await;
    let held = insert(&queue, runner_job(4, JobKind::Plan, 0, json!({}))).await;
    let foreign = insert(&queue, runner_job(5, JobKind::Plan, 0, json!({}))).await;
    let raised = assign(&queue).await;
    for job in [&urgent_entry, &low_entry, &stage, &held, &foreign] {
        assert!(
            raised.contains(job),
            "the pass blocked {job:?} with capacity"
        );
    }
    hold(&admin, &held, SESSION, "attempt-held").await;
    hold(&admin, &foreign, OTHER_SESSION, "attempt-foreign").await;

    let response = list(&service).await;
    use pb::DirectiveState::{Held, Pending};
    assert_eq!(
        served(&response),
        [
            (stage.0.clone(), Pending, 1),
            (urgent_entry.0.clone(), Pending, 2),
            (low_entry.0.clone(), Pending, 3),
            (held.0.clone(), Held, 0),
        ],
        "the phase-1 stage, then the entries by the stride schedule, then the held job"
    );
    assert!(response.next_page_token.is_empty());
    let first = &response.directives[0];
    assert_eq!(first.url, "https://github.com/o/r/issues/3");
    assert_eq!(first.attempt, "");
    assert_eq!(first.lease_epoch, 0);
    assert!(!first.continued);
    let held = &response.directives[3];
    assert_eq!(held.attempt, "attempt-held");
    assert_eq!(held.lease_epoch, 1);
    assert!(held.granted_at.is_some());
    assert_eq!(
        held.job.as_ref().map(|job| job.lease_holder.clone()),
        Some(format!("session:{SESSION}"))
    );

    let upper = service
        .list_directives(Request::new(pb::ListDirectivesRequest {
            project: PROJECT.to_owned(),
            session: SESSION.to_uppercase(),
            states: vec![Held as i32],
            ..pb::ListDirectivesRequest::default()
        }))
        .await
        .expect("a directive list")
        .into_inner();
    assert_eq!(served(&upper), [(held.job.clone().unwrap().job, Held, 0)]);
}

#[tokio::test]
async fn the_offer_rule_leaves_out_what_a_session_cannot_take_and_passes_the_model_on() {
    let (_db, queue, service, admin) = setup().await;
    let paused = insert(&queue, runner_job(1, JobKind::Plan, 0, json!({}))).await;
    let backoff = insert(&queue, runner_job(2, JobKind::Plan, 0, json!({}))).await;
    let refused = insert(&queue, runner_job(3, JobKind::Plan, 0, json!({}))).await;
    let exhausted = insert(&queue, runner_job(4, JobKind::Plan, 0, json!({}))).await;
    let probes = insert(
        &queue,
        runner_job(5, JobKind::Plan, 0, json!({ "probes": ["gpu"] })),
    )
    .await;
    let codex = insert(
        &queue,
        runner_job(6, JobKind::Plan, 0, json!({ "harness": "codex" })),
    )
    .await;
    let model = insert(
        &queue,
        runner_job(
            7,
            JobKind::Plan,
            0,
            json!({ "harness": "claude", "model": "opus" }),
        ),
    )
    .await;
    let raised = assign(&queue).await;
    assert_eq!(raised.len(), 7, "every job is held back by capacity");
    admin
        .execute(
            "UPDATE mintswarm.work_items SET paused = true \
             WHERE id = (SELECT work_item_id FROM mintswarm.jobs WHERE id = $1)",
            &[&key(&paused)],
        )
        .await
        .expect("the item is paused");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET not_before = now() + interval '1 hour' WHERE id = $1",
            &[&key(&backoff)],
        )
        .await
        .expect("the job backs off");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET refused_at = now() WHERE id = $1",
            &[&key(&refused)],
        )
        .await
        .expect("the job is refused");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 3 WHERE id = $1",
            &[&key(&exhausted)],
        )
        .await
        .expect("the job is exhausted");

    let response = list(&service).await;
    assert_eq!(
        served(&response),
        [(model.0.clone(), pb::DirectiveState::Pending, 1)],
        "only the job a Claude Code session can take is pending; \
         {paused:?}, {backoff:?}, {refused:?}, {exhausted:?}, {probes:?} and {codex:?} are not"
    );
    assert_eq!(response.directives[0].model, "opus");
}

#[tokio::test]
async fn a_stage_a_session_holds_lists_with_no_runner() {
    let (_db, queue, service, admin) = setup().await;
    let stage = insert(&queue, runner_job(8, JobKind::Plan, 0, json!({}))).await;
    hold(&admin, &stage, SESSION, "attempt-run").await;
    let runs = service
        .list_stage_runs(Request::new(pb::ListStageRunsRequest {
            project: PROJECT.to_owned(),
            ..pb::ListStageRunsRequest::default()
        }))
        .await
        .expect("a stage-run list")
        .into_inner();
    assert_eq!(runs.stage_runs.len(), 1);
    let run = &runs.stage_runs[0];
    assert_eq!(run.attempt, "attempt-run");
    assert_eq!(run.job, stage.0);
    assert_eq!(run.runner, "");
    let jobs = service
        .list_jobs(Request::new(pb::ListJobsRequest {
            project: PROJECT.to_owned(),
            ..pb::ListJobsRequest::default()
        }))
        .await
        .expect("a job list")
        .into_inner();
    assert_eq!(
        jobs.jobs
            .iter()
            .find(|job| job.job == stage.0)
            .map(|job| job.lease_holder.clone()),
        Some(format!("session:{SESSION}")),
        "the job reads back with its session holder"
    );
}
