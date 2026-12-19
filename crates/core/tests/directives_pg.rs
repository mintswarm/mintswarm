//! `ObserveService.ListDirectives` over `PgJobQueue` on one real database: runner jobs an
//! assigner pass with no runner holds back with their `capacity` jobs are listed as pending in
//! the project's claim order, ranked from 1, followed by the jobs a console session leases;
//! the offer rule's exclusions and the `model` requirement; agent, command and runner built-in
//! calls listed and taken alike; and `ListStageRuns` of a stage a console session holds, with no
//! runner.
//!
//! `ControlService`'s writes over the same queue: an acknowledgement takes an offered job as a
//! runner take does, deleting its `capacity` job and charging its level, and records one action
//! row; repeats, refusals and replays record none and change nothing; renewals are scoped to
//! the caller's fences; releases fail the job retryably under its kind's retries, or are refused
//! when the fence or holder does not match; an unrenewed lease expires and its job is offered
//! again; and a `published` release is `UNIMPLEMENTED`.
//!
//! `JobQueue::complete` with `continue_for`: the completing session is granted the ready
//! successor runner jobs of its item that no live runner fits, a runner built-in call included,
//! charged as a take, and nothing else; a fitting, blocked, probing, foreign-harness, delayed or
//! plane successor is left to the assign pass; a complete without the option grants nothing, one
//! naming another session is stale, and a continued grant raises no `plane.directive_pending`.
//! Every test inserts its own jobs, and the assign passes run with no runner, or with runners the
//! test registers.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::control::{ACKNOWLEDGE_RPC, CLIENT_HEADER, ControlService, RELEASE_RPC};
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::migrations;
use mintswarm_core::observe::ObserveService;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::registry::RegistryError;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_core::watch::pending_events;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{
    AttemptId, ConsoleSessionId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId,
};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::plane::{Fence, HarnessInfo, Heartbeat, RunnerInfo, RunnerMode, RunnerState};
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::interaction::RecordedJob;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AssignSettings, Completed, ContinueFor, Edge, EdgeEnd, Fenced, Holder, JobQueue, LoggedOutcome,
    NewEdge, NewJob, NewJobScope, NewWorkItem, OfferTake, RetrySettings, Successors, TakeFilter,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use prost::Message;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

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

/// The ending a test's deletions give.
fn withdrawn() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Run,
    }
}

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

// ControlService's writes.

/// The service's lease in these tests: the production 60 s.
const SESSION_LEASE: Duration = Duration::from_secs(60);

/// The client the tests name in `x-mintswarm-client`.
const CLIENT: &str = "console-mcp";

/// The directive writes over `queue`, under [`settings`] and a lease of `lease`.
fn control_with(queue: &PgJobQueue, retries: RetrySettings, lease: Duration) -> ControlService {
    ControlService::new(queue.clone(), retries, lease, GitHost::default())
}

fn control(queue: &PgJobQueue) -> ControlService {
    control_with(queue, settings(), SESSION_LEASE)
}

/// A fresh request id.
fn request_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// `message` as a request naming [`CLIENT`].
fn from_client<T>(message: T) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert(CLIENT_HEADER, CLIENT.parse().expect("a header value"));
    request
}

async fn acknowledge(
    control: &ControlService,
    job: &JobId,
    session: &str,
    request_id: &str,
) -> Result<pb::Directive, Status> {
    control
        .acknowledge_directive(from_client(pb::AcknowledgeDirectiveRequest {
            job: job.0.clone(),
            session: session.to_owned(),
            request_id: request_id.to_owned(),
        }))
        .await
        .map(tonic::Response::into_inner)
}

/// The result of a release.
fn abandoned() -> pb::release_directive_request::Result {
    pb::release_directive_request::Result::Abandoned(pb::Abandoned {})
}

fn timed_out() -> pb::release_directive_request::Result {
    pb::release_directive_request::Result::TimedOut(pb::TimedOut {})
}

/// Releases the job of `held` by `session` under `held`'s fence with its epoch `epoch`.
async fn release_at(
    control: &ControlService,
    held: &pb::Directive,
    session: &str,
    epoch: u64,
    request_id: &str,
    result: pb::release_directive_request::Result,
) -> Result<pb::ReleaseDirectiveResponse, Status> {
    control
        .release_directive(from_client(pb::ReleaseDirectiveRequest {
            job: held.job.as_ref().expect("a job").job.clone(),
            session: session.to_owned(),
            attempt: held.attempt.clone(),
            lease_epoch: epoch,
            request_id: request_id.to_owned(),
            result: Some(result),
        }))
        .await
        .map(tonic::Response::into_inner)
}

async fn release(
    control: &ControlService,
    held: &pb::Directive,
    session: &str,
    request_id: &str,
    result: pb::release_directive_request::Result,
) -> Result<pb::ReleaseDirectiveResponse, Status> {
    release_at(control, held, session, held.lease_epoch, request_id, result).await
}

/// The fence `held` serves.
fn fence_of(held: &pb::Directive) -> pb::DirectiveFence {
    pb::DirectiveFence {
        job: held.job.as_ref().expect("a job").job.clone(),
        attempt: held.attempt.clone(),
        lease_epoch: held.lease_epoch,
    }
}

async fn renew(
    control: &ControlService,
    session: &str,
    fences: Vec<pb::DirectiveFence>,
) -> pb::RenewDirectivesResponse {
    control
        .renew_directives(Request::new(pb::RenewDirectivesRequest {
            session: session.to_owned(),
            fences,
        }))
        .await
        .expect("a renewal")
        .into_inner()
}

/// The status's code and `ErrorInfo` reason.
fn refusal(status: &Status) -> (Code, String) {
    (
        status.code(),
        status
            .get_details_error_info()
            .map(|info| info.reason)
            .unwrap_or_default(),
    )
}

fn refused(code: Code, reason: &str) -> (Code, String) {
    (code, reason.to_owned())
}

/// How many action rows there are.
async fn actions(admin: &Client) -> i64 {
    admin
        .query_one("SELECT count(*) FROM mintswarm.actions", &[])
        .await
        .expect("the test database answers")
        .get(0)
}

/// An offered implement job of the work item of `issue` at `priority`: inserted, then held back
/// by the `capacity` job an assign pass with no runner raises.
async fn offered(queue: &PgJobQueue, issue: u64, priority: i32) -> JobId {
    let job = insert(
        queue,
        runner_job(issue, JobKind::Implement, priority, json!({})),
    )
    .await;
    assert!(assign(queue).await.contains(&job), "{job:?} is offered");
    job
}

/// The job's status, lease holder, lease attempt, epoch and attempts.
async fn job_row(
    admin: &Client,
    job: &JobId,
) -> (String, Option<String>, Option<String>, i64, i32) {
    let row = admin
        .query_one(
            "SELECT status, lease_holder, lease_attempt, lease_epoch, attempts \
             FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the job is there");
    (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4))
}

/// How many `capacity` jobs block `job`, and how many edges block it.
async fn blockers(admin: &Client, job: &JobId) -> (i64, i64) {
    let row = admin
        .query_one(
            "SELECT count(*) FILTER (WHERE c.kind = 'INTERACTION_KIND_CAPACITY'), count(*) \
             FROM mintswarm.job_blocks b JOIN mintswarm.jobs c ON c.id = b.blocker_id \
             WHERE b.blocked_id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
}

/// How many attempt-log rows `job` has.
async fn logged(admin: &Client, job: &JobId) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.job_attempts WHERE job_id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// Project `p`'s stored stride schedule: each level's name, pass and active flag.
async fn share(admin: &Client) -> Vec<(String, i64, bool)> {
    admin
        .query(
            "SELECT level, pass, active FROM mintswarm.priority_share \
             WHERE project_id = $1 ORDER BY level",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

#[tokio::test]
async fn acknowledge_grants_deletes_capacity_and_charges() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 2).await;
    assert_eq!(blockers(&admin, &job).await, (1, 1));
    let capacity: i64 = admin
        .query_one(
            "SELECT blocker_id FROM mintswarm.job_blocks WHERE blocked_id = $1",
            &[&key(&job)],
        )
        .await
        .expect("a capacity edge")
        .get(0);
    assert!(share(&admin).await.is_empty(), "nothing is charged yet");

    let held = acknowledge(&control(&queue), &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    assert_eq!(held.state(), pb::DirectiveState::Held);
    assert_eq!(held.rank, 0);
    assert_eq!(held.lease_epoch, 1);
    assert!(!held.attempt.is_empty());
    assert!(held.granted_at.is_some());
    assert_eq!(held.url, "https://github.com/o/r/issues/1");
    let served = held.job.as_ref().expect("a job");
    assert_eq!(served.lease_holder, format!("session:{SESSION}"));

    let (status, holder, attempt, epoch, _) = job_row(&admin, &job).await;
    assert_eq!(status, "JOB_STATUS_LEASED");
    assert_eq!(holder, Some(format!("session:{SESSION}")));
    assert_eq!(attempt, Some(held.attempt.clone()));
    assert_eq!(epoch, 1);
    assert_eq!(blockers(&admin, &job).await, (0, 0), "the edge is gone");
    let gone: i64 = admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE id = $1",
            &[&capacity],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(gone, 0, "the capacity job is gone");
    let stamped: Option<SystemTime> = admin
        .query_one(
            "SELECT phase2_ready_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert!(stamped.is_some(), "phase2_ready_at is stamped");
    let high = share(&admin)
        .await
        .into_iter()
        .find(|(level, ..)| level == "high")
        .expect("the high level is saved");
    assert!(
        high.1 > 0 && high.2,
        "the take is charged to high: {high:?}"
    );
    assert_eq!(actions(&admin).await, 1);
}

/// A worker runner `runner` of project `p` with one free worker on `harness`, registered, said
/// hello and heartbeating.
async fn join(queue: &PgJobQueue, runner: &str, harness: &str) {
    let id = RunnerId(runner.to_owned());
    match register_runner(queue.pool(), &ProjectId(PROJECT.to_owned()), &id).await {
        Ok(_) | Err(RegistryError::RunnerExists(_)) => {}
        Err(error) => panic!("the runner registers: {error:?}"),
    }
    let info = RunnerInfo {
        runner: id.clone(),
        version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![HarnessInfo {
            id: harness.to_owned(),
            version: "1".into(),
            models: vec![],
        }],
        probes: vec![],
        account: None,
        workers: 1,
        repository: "o/r".into(),
        mode: RunnerMode::Worker,
        features: vec![],
        step_kinds: vec![],
        protocol_minor: 0,
        held_attempts: vec![],
    };
    let written = queue
        .hello_presence(&info, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner is registered");
    let heartbeat = Heartbeat {
        runner: id,
        state: RunnerState::Online,
        workers_free: 1,
        workers_total: 1,
        load: 0.0,
        throttled_until: None,
        held: vec![],
        suspended_kept: vec![],
        budget: vec![],
    };
    let written = queue
        .heartbeat_presence(&heartbeat, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner said hello");
}

/// The three entries of the charge parity, in three work items: the target at high asking for
/// Claude Code, medium asking for Codex, and low asking for a probe no runner has.
async fn three_entries(queue: &PgJobQueue) -> (JobId, JobId, JobId) {
    let target = insert(
        queue,
        runner_job(1, JobKind::Implement, 2, json!({ "harness": "claude" })),
    )
    .await;
    let medium = insert(
        queue,
        runner_job(2, JobKind::Implement, 1, json!({ "harness": "codex" })),
    )
    .await;
    let low = insert(
        queue,
        runner_job(3, JobKind::Implement, 0, json!({ "probes": ["gpu"] })),
    )
    .await;
    (target, medium, low)
}

/// The runners and jobs an assigner pass assigned, and the jobs it blocked with `capacity`.
async fn assign_with_runners(queue: &PgJobQueue) -> (Vec<(JobId, String)>, Vec<JobId>) {
    let assigned = queue
        .assign(AssignSettings {
            assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
            liveness: LEASE,
            retries: settings(),
        })
        .await
        .expect("the queue answers");
    (
        assigned
            .assigned
            .into_iter()
            .map(|job| (job.job, job.runner.0))
            .collect(),
        assigned.capacity_raised,
    )
}

#[tokio::test]
async fn session_take_charges_as_a_runner_take() {
    let (_runner_db, runner_queue, _, runner_admin) = setup().await;
    let (target, medium, low) = three_entries(&runner_queue).await;
    join(&runner_queue, "r1", "claude").await;
    join(&runner_queue, "r2", "codex").await;
    let (mut assigned, raised) = assign_with_runners(&runner_queue).await;
    assigned.sort();
    let mut expected = vec![
        (target.clone(), "r1".to_owned()),
        (medium.clone(), "r2".to_owned()),
    ];
    expected.sort();
    assert_eq!(assigned, expected);
    assert_eq!(raised, std::slice::from_ref(&low));
    let taken = runner_queue
        .take(
            TakeFilter {
                executor: Executor::Runner,
                runner: Some(RunnerId("r1".into())),
                kinds: None,
                limit: 1,
                retries: settings(),
            },
            Holder::Runner(RunnerId("r1".into())),
            LEASE,
        )
        .await
        .expect("the queue answers");
    assert_eq!(
        taken
            .iter()
            .map(|taken| taken.job.id.clone())
            .collect::<Vec<_>>(),
        std::slice::from_ref(&target)
    );

    let (_session_db, session_queue, _, session_admin) = setup().await;
    let (target, medium, low) = three_entries(&session_queue).await;
    join(&session_queue, "r2", "codex").await;
    let (assigned, mut raised) = assign_with_runners(&session_queue).await;
    assert_eq!(assigned, [(medium.clone(), "r2".to_owned())]);
    raised.sort();
    let mut expected = vec![target.clone(), low.clone()];
    expected.sort();
    assert_eq!(raised, expected);
    acknowledge(&control(&session_queue), &target, SESSION, &request_id())
        .await
        .expect("the session takes the target");

    let by_runner = share(&runner_admin).await;
    let by_session = share(&session_admin).await;
    assert!(!by_runner.is_empty(), "the runner take saved the schedule");
    assert_eq!(
        by_session, by_runner,
        "the session take charges as a runner take"
    );
    let medium_active = by_session
        .iter()
        .find(|(level, ..)| level == "medium")
        .is_some_and(|(_, _, active)| *active);
    assert!(medium_active, "both takes observed medium: {by_session:?}");
}

#[tokio::test]
async fn second_acknowledgement_is_taken_and_repeat_answers_held() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control(&queue);
    let held = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    assert_eq!(actions(&admin).await, 1);

    let taken = acknowledge(&control, &job, OTHER_SESSION, &request_id())
        .await
        .expect_err("another holder leases it");
    assert_eq!(
        refusal(&taken),
        refused(Code::FailedPrecondition, "DIRECTIVE_TAKEN")
    );
    assert_eq!(actions(&admin).await, 1);

    let repeat = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the holder's repeat answers");
    assert_eq!(repeat.state(), pb::DirectiveState::Held);
    assert_eq!(repeat.attempt, held.attempt);
    assert_eq!(repeat.lease_epoch, held.lease_epoch);
    assert_eq!(actions(&admin).await, 1, "a repeat writes no row");
}

#[tokio::test]
async fn a_session_lists_and_takes_agent_command_and_runner_built_in_calls() {
    let (_db, queue, service, admin) = setup().await;
    let mut offered = Vec::new();
    for (issue, kind) in [
        (1, JobKind::AgentCall),
        (2, JobKind::CommandCall),
        (3, JobKind::BuiltinCall),
    ] {
        offered.push(insert(&queue, runner_job(issue, kind, 0, json!({}))).await);
    }
    let mut elsewhere = Vec::new();
    for (issue, executor) in [(4, Executor::Plane), (5, Executor::External)] {
        let mut call = runner_job(issue, JobKind::BuiltinCall, 0, json!({}));
        call.executor = executor;
        elsewhere.push(insert(&queue, call).await);
    }
    let mut raised = assign(&queue).await;
    raised.sort_by_key(key);
    assert_eq!(raised, offered, "capacity holds back the runner calls only");

    let mut pending: Vec<(String, pb::DirectiveState)> = served(&list(&service).await)
        .into_iter()
        .map(|(job, state, _)| (job, state))
        .collect();
    pending.sort_by_key(|(job, _)| job.parse::<i64>().unwrap());
    let expected: Vec<(String, pb::DirectiveState)> = offered
        .iter()
        .map(|job| (job.0.clone(), pb::DirectiveState::Pending))
        .collect();
    assert_eq!(pending, expected, "the three runner calls are pending");

    let control = control(&queue);
    for job in &offered {
        let held = acknowledge(&control, job, SESSION, &request_id())
            .await
            .unwrap_or_else(|status| panic!("{job:?} is taken: {status:?}"));
        assert_eq!(held.state(), pb::DirectiveState::Held);
        let (status, holder, ..) = job_row(&admin, job).await;
        assert_eq!(status, "JOB_STATUS_LEASED");
        assert_eq!(holder, Some(format!("session:{SESSION}")));
    }
    for job in &elsewhere {
        let status = acknowledge(&control, job, SESSION, &request_id())
            .await
            .expect_err("a plane or external built-in call is no directive");
        assert_eq!(
            refusal(&status),
            refused(Code::NotFound, "DIRECTIVE_NOT_FOUND")
        );
        assert_open(&admin, job).await;
    }
}

#[tokio::test]
async fn replayed_request_id_gets_the_stored_answer() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control(&queue);
    let (acknowledged_with, released_with) = (request_id(), request_id());
    let held = acknowledge(&control, &job, SESSION, &acknowledged_with)
        .await
        .expect("the directive is taken");
    let released = release(&control, &held, SESSION, &released_with, abandoned())
        .await
        .expect("the release fails the job");
    let before = (
        job_row(&admin, &job).await,
        logged(&admin, &job).await,
        actions(&admin).await,
    );
    assert_eq!(before.0.0, "JOB_STATUS_FAILED");
    assert_eq!(before.2, 2);

    // Evaluated again, the acknowledgement would be refused: the job is in backoff.
    let replayed = acknowledge(&control, &job, SESSION, &acknowledged_with)
        .await
        .expect("the stored answer");
    assert_eq!(replayed.encode_to_vec(), held.encode_to_vec());
    let replayed = release(&control, &held, SESSION, &released_with, abandoned())
        .await
        .expect("the stored answer");
    assert_eq!(replayed.encode_to_vec(), released.encode_to_vec());
    let after = (
        job_row(&admin, &job).await,
        logged(&admin, &job).await,
        actions(&admin).await,
    );
    assert_eq!(after, before, "a replay changes nothing");

    admin
        .execute(
            "UPDATE mintswarm.actions SET recorded_at = recorded_at - interval '25 hours' \
             WHERE request_id = $1",
            &[&acknowledged_with],
        )
        .await
        .expect("the row is moved back");
    let late = acknowledge(&control, &job, SESSION, &acknowledged_with)
        .await
        .expect_err("a row older than 24 hours is not replayed");
    assert_eq!(
        refusal(&late),
        refused(Code::FailedPrecondition, "DIRECTIVE_NOT_READY")
    );
}

#[tokio::test]
async fn renew_renews_only_the_callers_fences() {
    let (_db, queue, _service, admin) = setup().await;
    let mine = offered(&queue, 1, 1).await;
    let theirs = offered(&queue, 2, 1).await;
    let control = control(&queue);
    let held = acknowledge(&control, &mine, SESSION, &request_id())
        .await
        .expect("the session takes its job");
    let foreign = acknowledge(&control, &theirs, OTHER_SESSION, &request_id())
        .await
        .expect("the other session takes its job");
    let expiry = |job: JobId| {
        let admin = &admin;
        async move {
            admin
                .query_one(
                    "SELECT lease_expires_at FROM mintswarm.jobs WHERE id = $1",
                    &[&key(&job)],
                )
                .await
                .expect("the test database answers")
                .get::<_, SystemTime>(0)
        }
    };
    let (mine_before, theirs_before) = (expiry(mine.clone()).await, expiry(theirs.clone()).await);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let renewed = renew(&control, SESSION, vec![fence_of(&held), fence_of(&foreign)]).await;
    assert_eq!(renewed.leases.len(), 2);
    let Some(pb::lease_state::State::Renewed(own)) = &renewed.leases[0].state else {
        panic!("the session's own fence is renewed: {renewed:?}");
    };
    let expires = own.expires_at.expect("an expiry");
    let mine_after = expiry(mine.clone()).await;
    assert!(mine_after > mine_before, "the lease is later");
    assert_eq!(
        SystemTime::try_from(expires).expect("a time"),
        mine_after,
        "the answer is the stored expiry"
    );
    assert_eq!(
        renewed.leases[1].state,
        Some(pb::lease_state::State::Revoked(pb::Revoked {}))
    );
    assert_eq!(
        expiry(theirs).await,
        theirs_before,
        "the other lease is kept as it was"
    );
    assert_eq!(renewed.held, [fence_of(&held)]);
    assert!(renewed.plane_time.is_some());
    assert_eq!(renewed.renew_after_seconds, 20);
}

#[tokio::test]
async fn release_with_foreign_holder_or_stale_fence_is_stale() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control(&queue);
    let held = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    let before = (job_row(&admin, &job).await, logged(&admin, &job).await);

    let foreign = release(&control, &held, OTHER_SESSION, &request_id(), abandoned())
        .await
        .expect_err("another holder cannot release it");
    assert_eq!(
        refusal(&foreign),
        refused(Code::Aborted, "DIRECTIVE_FENCE_STALE")
    );
    let stale = release_at(
        &control,
        &held,
        SESSION,
        held.lease_epoch - 1,
        &request_id(),
        abandoned(),
    )
    .await
    .expect_err("a stale fence cannot release it");
    assert_eq!(
        refusal(&stale),
        refused(Code::Aborted, "DIRECTIVE_FENCE_STALE")
    );
    assert_eq!(
        (job_row(&admin, &job).await, logged(&admin, &job).await),
        before,
        "the lease and the attempt log are as they were"
    );
    assert_eq!(actions(&admin).await, 1);

    let mut gone = held.clone();
    if let Some(served) = gone.job.as_mut() {
        served.job = "999999".to_owned();
    }
    let missing = release(&control, &gone, SESSION, &request_id(), abandoned())
        .await
        .expect_err("no such job");
    assert_eq!(
        refusal(&missing),
        refused(Code::NotFound, "DIRECTIVE_NOT_FOUND")
    );
    assert_eq!(actions(&admin).await, 1);
}

#[tokio::test]
async fn unrenewed_lease_expires_and_is_pending_again() {
    let (_db, queue, service, _admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control_with(&queue, settings(), Duration::from_secs(1));
    let first = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    assert_eq!(first.job.as_ref().map(|job| job.attempts), Some(0));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let expired = queue.expire(settings()).await.expect("the queue answers");
    assert_eq!(expired.len(), 1, "the lease expired");
    assert!(assign(&queue).await.contains(&job), "offered again");

    let listed = list(&service).await;
    assert_eq!(
        served(&listed),
        [(job.0.clone(), pb::DirectiveState::Pending, 1)]
    );
    assert_eq!(
        listed.directives[0].job.as_ref().map(|job| job.attempts),
        Some(1)
    );
    let second = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken again");
    assert_ne!(second.attempt, first.attempt, "a new attempt");
    assert_eq!(second.lease_epoch, first.lease_epoch + 1);
}

/// The job's status, attempts, whether it waits a backoff of 20 s to an hour from now, and
/// whether it is refused.
async fn failed_state(admin: &Client, job: &JobId) -> (String, i32, bool, bool) {
    let row = admin
        .query_one(
            "SELECT status, attempts, \
             not_before > now() + interval '20 seconds' AND not_before < now() + interval '1 hour', \
             refused_at IS NOT NULL FROM mintswarm.jobs WHERE id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

/// The outcome the attempt log records for `job`.
async fn outcome(admin: &Client, job: &JobId) -> String {
    admin
        .query_one(
            "SELECT outcome FROM mintswarm.job_attempts WHERE job_id = $1",
            &[&key(job)],
        )
        .await
        .expect("one attempt row")
        .get(0)
}

#[tokio::test]
async fn release_timed_out_or_abandoned_fails_retryably() {
    let (_db, queue, _service, admin) = setup().await;
    let control = control(&queue);
    for (issue, result, logged_as) in [
        (1, timed_out(), "ATTEMPT_OUTCOME_KIND_TIMED_OUT"),
        (2, abandoned(), "ATTEMPT_OUTCOME_KIND_FAILED"),
    ] {
        let job = offered(&queue, issue, 1).await;
        let held = acknowledge(&control, &job, SESSION, &request_id())
            .await
            .expect("the directive is taken");
        let released = release(&control, &held, SESSION, &request_id(), result)
            .await
            .expect("the release fails the job");
        let directive = released.directive.expect("the directive after the release");
        assert_eq!(directive.state(), pb::DirectiveState::Unspecified);
        assert!(directive.attempt.is_empty() && directive.lease_epoch == 0);
        assert!(released.granted.is_empty());
        let served = directive.job.expect("a job");
        assert_eq!(served.status, JOB_STATUS_FAILED);
        assert_eq!(served.attempts, 1);
        assert_eq!(
            failed_state(&admin, &job).await,
            ("JOB_STATUS_FAILED".to_owned(), 1, true, false),
            "{logged_as}: failed with a backoff, not refused"
        );
        assert_eq!(outcome(&admin, &job).await, logged_as);
    }

    let once = RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::from([(
            JobKind::Implement,
            Retries {
                max_attempts: 1,
                backoff_seconds: 30,
            },
        )]),
    };
    let control = control_with(&queue, once, SESSION_LEASE);
    let job = offered(&queue, 3, 1).await;
    let held = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    release(&control, &held, SESSION, &request_id(), abandoned())
        .await
        .expect("the release fails the job");
    let (status, attempts, _, refused) = failed_state(&admin, &job).await;
    assert_eq!(
        (status.as_str(), attempts, refused),
        ("JOB_STATUS_FAILED", 1, false),
        "exhausted under the kind's retries, not refused"
    );
}

const JOB_STATUS_FAILED: i32 = mintswarm_proto::job::v1::JobStatus::Failed as i32;

#[tokio::test]
async fn acknowledge_refusals_by_readiness_and_offer() {
    let (_db, queue, _service, admin) = setup().await;
    let control = control(&queue);

    let backoff = offered(&queue, 1, 1).await;
    let held = acknowledge(&control, &backoff, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    release(&control, &held, SESSION, &request_id(), abandoned())
        .await
        .expect("the release fails the job");
    let paused = offered(&queue, 2, 1).await;
    admin
        .execute(
            "UPDATE mintswarm.work_items SET paused = true \
             WHERE id = (SELECT work_item_id FROM mintswarm.jobs WHERE id = $1)",
            &[&key(&paused)],
        )
        .await
        .expect("the item is paused");
    let exhausted = offered(&queue, 3, 1).await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET attempts = 3 WHERE id = $1",
            &[&key(&exhausted)],
        )
        .await
        .expect("the job is exhausted");
    let refused_job = offered(&queue, 4, 1).await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET refused_at = now() WHERE id = $1",
            &[&key(&refused_job)],
        )
        .await
        .expect("the job is refused");

    let deleted = offered(&queue, 5, 1).await;
    queue
        .delete(vec![deleted.clone()], withdrawn())
        .await
        .expect("the job is deleted");
    let blocker = insert(&queue, runner_job(6, JobKind::Plan, 1, json!({}))).await;
    let blocked = insert(&queue, runner_job(6, JobKind::Implement, 1, json!({}))).await;
    queue
        .link(Edge {
            blocked: blocked.clone(),
            blocker,
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the edge is added");
    let codex = insert(
        &queue,
        runner_job(7, JobKind::Implement, 1, json!({ "harness": "codex" })),
    )
    .await;
    let mut plane = runner_job(8, JobKind::Pin, 1, json!({}));
    plane.executor = Executor::Plane;
    let plane = insert(&queue, plane).await;
    assign(&queue).await;
    let fitting = insert(&queue, runner_job(9, JobKind::Implement, 1, json!({}))).await;
    join(&queue, "r1", "claude").await;
    let (assigned, _) = assign_with_runners(&queue).await;
    assert!(
        assigned.iter().any(|(job, _)| *job == fitting),
        "the fitting runner is assigned {fitting:?}: {assigned:?}"
    );

    let rows = actions(&admin).await;
    let not_ready = refused(Code::FailedPrecondition, "DIRECTIVE_NOT_READY");
    let not_found = refused(Code::NotFound, "DIRECTIVE_NOT_FOUND");
    for (job, expected) in [
        (&backoff, &not_ready),
        (&paused, &not_ready),
        (&exhausted, &not_ready),
        (&refused_job, &not_ready),
        (&deleted, &not_found),
        (&blocked, &not_found),
        (&codex, &not_found),
        (&plane, &not_found),
        (&fitting, &not_found),
    ] {
        let before = blockers(&admin, job).await;
        let status = acknowledge(&control, job, SESSION, &request_id())
            .await
            .expect_err("the acknowledgement is refused");
        assert_eq!(&refusal(&status), expected, "{job:?}");
        assert_eq!(actions(&admin).await, rows, "{job:?} records no row");
        assert_eq!(
            blockers(&admin, job).await,
            before,
            "{job:?} keeps its edges"
        );
        if *job != deleted {
            let (status, holder, ..) = job_row(&admin, job).await;
            assert_ne!(status, "JOB_STATUS_LEASED", "{job:?} is not leased");
            assert_eq!(holder, None, "{job:?} has no lease");
        }
    }
}

#[tokio::test]
async fn offered_job_waits_for_a_session() {
    let (_db, queue, service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    queue.expire(settings()).await.expect("the queue answers");
    assign(&queue).await;
    let (status, holder, ..) = job_row(&admin, &job).await;
    assert_eq!((status.as_str(), holder), ("JOB_STATUS_OPEN", None));
    assert_eq!(
        blockers(&admin, &job).await,
        (1, 1),
        "its one capacity job stays"
    );
    let capacity_jobs: i64 = admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'INTERACTION_KIND_CAPACITY'",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(capacity_jobs, 1);
    assert_eq!(
        served(&list(&service).await),
        [(job.0.clone(), pb::DirectiveState::Pending, 1)]
    );
}

/// An action row: identity, client, request id, RPC, target, answer and whether it was recorded
/// by the database clock.
type ActionRow = (
    String,
    Option<String>,
    String,
    String,
    String,
    Vec<u8>,
    bool,
);

#[tokio::test]
async fn committed_writes_record_one_action_row() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control(&queue);
    let (acknowledged_with, released_with) = (request_id(), request_id());
    let held = acknowledge(&control, &job, SESSION, &acknowledged_with)
        .await
        .expect("the directive is taken");
    let released = release(&control, &held, SESSION, &released_with, timed_out())
        .await
        .expect("the release fails the job");
    let rows = admin
        .query(
            "SELECT identity, client, request_id, rpc, target, answer, \
             recorded_at <= now() FROM mintswarm.actions ORDER BY id",
            &[],
        )
        .await
        .expect("the test database answers");
    let identity = format!("session:{SESSION}");
    let read: Vec<ActionRow> = rows
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
                row.get(6),
            )
        })
        .collect();
    assert_eq!(
        read,
        [
            (
                identity.clone(),
                Some(CLIENT.to_owned()),
                acknowledged_with,
                ACKNOWLEDGE_RPC.to_owned(),
                job.0.clone(),
                held.encode_to_vec(),
                true,
            ),
            (
                identity,
                Some(CLIENT.to_owned()),
                released_with,
                RELEASE_RPC.to_owned(),
                job.0.clone(),
                released.encode_to_vec(),
                true,
            ),
        ]
    );
}

#[tokio::test]
async fn rolled_back_write_records_nothing() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 2).await;
    let share_before = share(&admin).await;
    admin
        .batch_execute(
            "CREATE FUNCTION mintswarm.refuse_actions() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'no action rows'; END $$; \
             CREATE TRIGGER refuse_actions BEFORE INSERT ON mintswarm.actions \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.refuse_actions();",
        )
        .await
        .expect("the trigger is installed");
    let failed = acknowledge(&control(&queue), &job, SESSION, &request_id())
        .await
        .expect_err("the action row is refused");
    assert_eq!(failed.code(), Code::Internal);
    let (status, holder, ..) = job_row(&admin, &job).await;
    assert_eq!((status.as_str(), holder), ("JOB_STATUS_OPEN", None));
    assert_eq!(
        blockers(&admin, &job).await,
        (1, 1),
        "the capacity job is back"
    );
    assert_eq!(share(&admin).await, share_before, "the charge rolled back");
    assert_eq!(actions(&admin).await, 0);
}

#[tokio::test]
async fn refusals_record_nothing_and_rerun() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control(&queue);
    let held = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    release(&control, &held, SESSION, &request_id(), abandoned())
        .await
        .expect("the release fails the job");
    assert_eq!(actions(&admin).await, 2);

    let retried = request_id();
    let refused_now = acknowledge(&control, &job, SESSION, &retried)
        .await
        .expect_err("the job is in backoff");
    assert_eq!(
        refusal(&refused_now),
        refused(Code::FailedPrecondition, "DIRECTIVE_NOT_READY")
    );
    assert_eq!(actions(&admin).await, 2, "a refusal records nothing");

    admin
        .execute(
            "UPDATE mintswarm.jobs SET not_before = now() - interval '1 second' WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .expect("the backoff is over");
    assert!(assign(&queue).await.contains(&job), "offered again");
    let granted = acknowledge(&control, &job, SESSION, &retried)
        .await
        .expect("the same request id is evaluated again");
    assert_eq!(granted.state(), pb::DirectiveState::Held);
    assert_eq!(actions(&admin).await, 3);
}

#[tokio::test]
async fn published_release_is_unimplemented() {
    let (_db, queue, _service, admin) = setup().await;
    let job = offered(&queue, 1, 1).await;
    let control = control(&queue);
    let held = acknowledge(&control, &job, SESSION, &request_id())
        .await
        .expect("the directive is taken");
    let before = job_row(&admin, &job).await;
    let published = pb::release_directive_request::Result::Published(pb::Published {
        place: Some(pb::published::Place::Head(
            "0123456789abcdef0123456789abcdef01234567".to_owned(),
        )),
    });
    let status = release(&control, &held, SESSION, &request_id(), published)
        .await
        .expect_err("a published release is not served yet");
    assert_eq!(
        refusal(&status),
        refused(Code::Unimplemented, "PUBLISHED_UNIMPLEMENTED")
    );
    assert_eq!(job_row(&admin, &job).await, before, "the lease stays held");
    let renewed = renew(&control, SESSION, vec![fence_of(&held)]).await;
    assert!(
        matches!(
            renewed.leases[0].state,
            Some(pb::lease_state::State::Renewed(_))
        ),
        "the lease stays renewable: {renewed:?}"
    );
    assert_eq!(actions(&admin).await, 1);
}

// `complete` with `continue_for`.

/// The grant settings of a continued grant to `session`.
fn continue_for(session: &str) -> ContinueFor {
    ContinueFor {
        session: ConsoleSessionId(session.to_owned()),
        lease: LEASE,
        retries: settings(),
        liveness: LEASE,
    }
}

/// A plan job of the work item of `issue` that [`SESSION`] holds, with its fence.
async fn session_held(queue: &PgJobQueue, admin: &Client, issue: u64) -> (JobId, Fence) {
    let job = insert(queue, runner_job(issue, JobKind::Plan, 0, json!({}))).await;
    let attempt = format!("attempt-{}", job.0);
    hold(admin, &job, SESSION, &attempt).await;
    let fence = Fence {
        attempt: AttemptId(attempt),
        lease_epoch: LeaseEpoch(1),
    };
    (job, fence)
}

/// Completes the attempt of `fence` as succeeded, with `successors` and `continue_for`.
async fn complete(
    queue: &PgJobQueue,
    fence: Fence,
    successors: Successors,
    continue_for: Option<ContinueFor>,
) -> Fenced<Completed> {
    queue
        .complete(
            fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            successors,
            continue_for,
        )
        .await
        .expect("the queue answers")
}

/// The accepted completion of `completed`.
fn accepted(completed: Fenced<Completed>) -> Completed {
    match completed {
        Fenced::Accepted(completed) => completed,
        Fenced::Stale => panic!("the fence matched"),
    }
}

/// The ids of the continued grants, sorted.
fn continued_ids(completed: &Completed) -> Vec<JobId> {
    let mut ids: Vec<JobId> = completed
        .continued
        .iter()
        .map(|taken| taken.job.id.clone())
        .collect();
    ids.sort_by_key(key);
    ids
}

/// Asserts `job` is open with no lease.
async fn assert_open(admin: &Client, job: &JobId) {
    let (status, holder, ..) = job_row(admin, job).await;
    assert_eq!(status, "JOB_STATUS_OPEN", "{job:?} stays open");
    assert_eq!(holder, None, "{job:?} is leased by no one");
}

/// The setup of the first criterion: a session-held plan job of item 1, a review job of item 1
/// that only it blocks, and its complete's successors, a plan job of item 1 and one of item 2.
/// Gives the held job's fence, the waiting job and the successors.
async fn grant_setup(queue: &PgJobQueue, admin: &Client) -> (Fence, JobId, Successors) {
    let (completed, fence) = session_held(queue, admin, 1).await;
    let waiting = insert(queue, runner_job(1, JobKind::Review, 0, json!({}))).await;
    queue
        .link(Edge {
            blocked: waiting.clone(),
            blocker: completed,
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the queue answers");
    let successors = Successors {
        jobs: vec![
            runner_job(1, JobKind::Plan, 0, json!({})).into(),
            runner_job(2, JobKind::Plan, 0, json!({})).into(),
        ],
        ..Successors::default()
    };
    (fence, waiting, successors)
}

#[tokio::test]
async fn continue_for_grants_a_successor_no_runner_fits() {
    let (_db, queue, service, admin) = setup().await;
    let (fence, waiting, successors) = grant_setup(&queue, &admin).await;

    let completed =
        accepted(complete(&queue, fence, successors, Some(continue_for(SESSION))).await);
    let [same_item, other_item] = completed.successors.as_slice() else {
        panic!("two successors: {completed:?}");
    };
    let mut expected = vec![same_item.clone(), waiting.clone()];
    expected.sort_by_key(key);
    assert_eq!(
        continued_ids(&completed),
        expected,
        "the item-1 successor and the job the complete unblocked are granted"
    );
    for taken in &completed.continued {
        let lease = taken.job.lease.as_ref().expect("a granted lease");
        assert_eq!(
            lease.holder,
            Holder::Session(ConsoleSessionId(SESSION.to_owned()))
        );
        let (status, holder, attempt, epoch, _) = job_row(&admin, &taken.job.id).await;
        assert_eq!(status, "JOB_STATUS_LEASED");
        assert_eq!(holder, Some(format!("session:{SESSION}")));
        assert_eq!(attempt, Some(taken.fence.attempt.0.clone()));
        assert_eq!(epoch, i64::try_from(taken.fence.lease_epoch.0).unwrap());
    }
    assert_open(&admin, other_item).await;

    let mut held: Vec<String> = list(&service)
        .await
        .directives
        .iter()
        .filter(|directive| directive.state() == pb::DirectiveState::Held)
        .map(|directive| directive.job.as_ref().expect("a job").job.clone())
        .collect();
    held.sort_by_key(|id| id.parse::<i64>().unwrap());
    assert_eq!(
        held,
        expected.iter().map(|id| id.0.clone()).collect::<Vec<_>>(),
        "the grants are listed held"
    );
}

#[tokio::test]
async fn continue_for_grants_a_runner_built_in_call() {
    let (_db, queue, _service, admin) = setup().await;
    let (_, fence) = session_held(&queue, &admin, 1).await;
    let successors = Successors {
        jobs: vec![runner_job(1, JobKind::BuiltinCall, 0, json!({})).into()],
        ..Successors::default()
    };

    let completed =
        accepted(complete(&queue, fence, successors, Some(continue_for(SESSION))).await);
    assert_eq!(continued_ids(&completed), completed.successors);
    let (status, holder, ..) = job_row(&admin, &completed.successors[0]).await;
    assert_eq!(status, "JOB_STATUS_LEASED");
    assert_eq!(holder, Some(format!("session:{SESSION}")));
}

#[tokio::test]
async fn continue_for_leaves_a_fitting_successor_to_the_assign_pass() {
    let (_db, queue, _service, admin) = setup().await;
    let (_, fence) = session_held(&queue, &admin, 1).await;
    join(&queue, "r1", "claude").await;
    let successors = Successors {
        jobs: vec![runner_job(1, JobKind::Plan, 0, json!({})).into()],
        ..Successors::default()
    };

    let completed =
        accepted(complete(&queue, fence, successors, Some(continue_for(SESSION))).await);
    assert!(completed.continued.is_empty(), "a runner fits it");
    let successor = completed.successors[0].clone();
    assert_open(&admin, &successor).await;
    let (assigned, raised) = assign_with_runners(&queue).await;
    assert_eq!(assigned, [(successor, "r1".to_owned())]);
    assert!(raised.is_empty());
}

#[tokio::test]
async fn continue_for_grants_no_blocked_probing_or_foreign_harness_successor() {
    let (_db, queue, _service, admin) = setup().await;
    let (_, fence) = session_held(&queue, &admin, 1).await;
    let plain = runner_job(1, JobKind::Plan, 0, json!({}));
    let blocked = runner_job(1, JobKind::Review, 0, json!({}));
    let probing = runner_job(1, JobKind::Analyse, 0, json!({ "probes": ["gpu"] }));
    let codex = runner_job(1, JobKind::Design, 0, json!({ "harness": "codex" }));
    let plane = NewJob {
        executor: Executor::Plane,
        ..runner_job(1, JobKind::Assess, 0, json!({}))
    };
    let delayed = NewJob {
        delay: Duration::from_secs(3600),
        ..runner_job(1, JobKind::Decompose, 0, json!({}))
    };
    let successors = Successors {
        jobs: [plain, blocked, probing, codex, plane, delayed]
            .map(RecordedJob::from)
            .to_vec(),
        edges: vec![NewEdge {
            blocked: EdgeEnd::New(1),
            blocker: EdgeEnd::New(0),
            reason: BlockReason::Pipeline,
        }],
        ..Successors::default()
    };

    let completed =
        accepted(complete(&queue, fence, successors, Some(continue_for(SESSION))).await);
    let ids = completed.successors.clone();
    assert_eq!(
        continued_ids(&completed),
        [ids[0].clone()],
        "only the plain successor is granted"
    );
    for left in &ids[1..] {
        assert_open(&admin, left).await;
    }
}

#[tokio::test]
async fn continued_grant_charges_as_a_take() {
    let (_grant_db, grant_queue, _, grant_admin) = setup().await;
    let (_take_db, take_queue, _, take_admin) = setup().await;
    let entry = || Successors {
        jobs: vec![runner_job(1, JobKind::Implement, 2, json!({})).into()],
        ..Successors::default()
    };

    let (_, fence) = session_held(&grant_queue, &grant_admin, 1).await;
    let granted =
        accepted(complete(&grant_queue, fence, entry(), Some(continue_for(SESSION))).await);
    assert_eq!(granted.continued.len(), 1, "the entry is granted");

    let (_, fence) = session_held(&take_queue, &take_admin, 1).await;
    let completed = accepted(complete(&take_queue, fence, entry(), None).await);
    let job = completed.successors[0].clone();
    assert!(
        assign(&take_queue).await.contains(&job),
        "{job:?} is offered"
    );
    let taken = take_queue
        .take_offered(
            job,
            Holder::Session(ConsoleSessionId(SESSION.to_owned())),
            LEASE,
            settings(),
        )
        .await
        .expect("the queue answers");
    assert!(matches!(taken, OfferTake::Granted(_)), "{taken:?}");

    let charged = share(&grant_admin).await;
    assert_eq!(
        charged,
        share(&take_admin).await,
        "the same charge as a take"
    );
    let high = charged
        .iter()
        .find(|(level, ..)| level == "high")
        .expect("the high level is saved");
    assert!(
        high.1 > 0 && high.2,
        "the grant is charged to high: {high:?}"
    );
}

#[tokio::test]
async fn complete_without_continue_for_grants_nothing() {
    let (_db, queue, _service, admin) = setup().await;
    let (fence, waiting, successors) = grant_setup(&queue, &admin).await;

    let completed = accepted(complete(&queue, fence, successors, None).await);
    assert!(completed.continued.is_empty());
    assert_eq!(completed.successors.len(), 2);
    for job in completed.successors.iter().chain([&waiting]) {
        assert_open(&admin, job).await;
    }
    assert!(share(&admin).await.is_empty(), "nothing is charged");
}

#[tokio::test]
async fn continue_for_naming_another_session_is_stale() {
    let (_db, queue, _service, admin) = setup().await;
    let (fence, waiting, successors) = grant_setup(&queue, &admin).await;
    let jobs = || async {
        admin
            .query_one("SELECT count(*) FROM mintswarm.jobs", &[])
            .await
            .expect("the test database answers")
            .get::<_, i64>(0)
    };
    let before = jobs().await;

    let completed = complete(&queue, fence, successors, Some(continue_for(OTHER_SESSION))).await;
    assert_eq!(completed, Fenced::Stale);
    assert_eq!(jobs().await, before, "nothing is written");
    assert_eq!(
        blockers(&admin, &waiting).await,
        (0, 1),
        "the job stays blocked"
    );
}

#[tokio::test]
async fn continued_grant_raises_no_directive_pending() {
    let (_db, queue, _service, admin) = setup().await;
    let (fence, _, successors) = grant_setup(&queue, &admin).await;
    let completed =
        accepted(complete(&queue, fence, successors, Some(continue_for(SESSION))).await);
    let granted = continued_ids(&completed);
    assert_eq!(granted.len(), 2);

    let raised = assign(&queue).await;
    assert_eq!(
        raised,
        [completed.successors[1].clone()],
        "only the item-2 successor is held back by capacity"
    );
    let events = pending_events(&queue, &GitHost::default(), &raised, &settings())
        .await
        .expect("the queue answers");
    assert_eq!(events.len(), 1);
    for job in &granted {
        assert!(
            events
                .iter()
                .all(|event| !event.delivery.contains(&format!(":{}:", job.0))),
            "no event for the granted job {job:?}"
        );
    }
    let none = pending_events(&queue, &GitHost::default(), &granted, &settings())
        .await
        .expect("the queue answers");
    assert!(none.is_empty(), "a granted job gives no event: {none:?}");
}
