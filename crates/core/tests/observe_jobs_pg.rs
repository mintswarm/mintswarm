//! `ObserveService`'s job and stage-run reads over `PgJobQueue` and `PgItemDag` on one real
//! database: one project's live queue with its tracker repository, pull phases and blockers,
//! readiness on the Postgres clock, `GetJob` of plane-wide and completed jobs, and the stage runs
//! of the leased jobs and the attempt log, their order, filters, paging and page tokens.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::migrations;
use mintswarm_core::observe::{ERROR_DOMAIN, ObserveService, PAGE_SIZE_DEFAULT, PAGE_SIZE_MAX};
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId};
use mintswarm_domain::queue::Retries;
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptRecord, EdgeEnd, Fenced, Holder, JobQueue, LoggedOutcome, NewEdge, NewJob, NewJobScope,
    NewWorkItem, RetrySettings, ServiceScope, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

const PROJECT: &str = "p";
const OTHER: &str = "q";
const LEASE: Duration = Duration::from_secs(60);
const SHORT_LEASE: Duration = Duration::from_millis(50);
const LAPSE: Duration = Duration::from_millis(200);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

type Service = ObserveService<PgItemDag, PgJobQueue>;

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

/// A migrated database holding [`PROJECT`], whose decision tracker is `O/R`, and [`OTHER`],
/// the queue and the service on it, and an admin connection.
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
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'), \
             ('{OTHER}', '{OTHER}', 1, 1, NULL); \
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

/// A plane job of `kind` on the work item of `issue` in `project`.
fn item_job(project: &str, issue: u64, kind: JobKind) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(project.to_owned()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// A plane service job of `kind` in [`PROJECT`] with number `issue` and `payload`.
fn service_job(kind: JobKind, issue: Option<u64>, payload: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.to_owned()),
            issue: issue.map(IssueNumber),
        }),
        payload,
        ..item_job(PROJECT, 0, kind)
    }
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
}

/// Takes the one ready job of `kind`, held by `holder`, for `lease`.
async fn take(queue: &PgJobQueue, kind: JobKind, holder: Holder, lease: Duration) -> Taken {
    let mut taken = queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: Some(vec![Kind::Job(kind)]),
                limit: 1,
                retries: settings(),
            },
            holder,
            lease,
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1, "one ready {kind:?} job");
    taken.remove(0)
}

fn runner() -> Holder {
    Holder::Runner(RunnerId("r1".to_owned()))
}

async fn complete(queue: &PgJobQueue, taken: &Taken) {
    let done = queue
        .complete(
            taken.fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            json!({}),
            Successors::default(),
            None,
        )
        .await
        .expect("the queue answers");
    assert!(matches!(done, Fenced::Accepted(_)));
}

/// Panics unless `result` is an error of `code` whose `ErrorInfo` has `reason`, and gives its
/// metadata.
fn assert_status<T: std::fmt::Debug>(
    result: Result<T, Status>,
    code: Code,
    reason: &str,
) -> BTreeMap<String, String> {
    let status = result.expect_err("an error");
    assert_eq!(status.code(), code, "{status:?}");
    let details = status.get_error_details();
    let info = details.error_info().expect("an ErrorInfo");
    assert_eq!(info.reason, reason);
    assert_eq!(info.domain, ERROR_DOMAIN);
    info.metadata.clone().into_iter().collect()
}

fn jobs_request(project: &str) -> pb::ListJobsRequest {
    pb::ListJobsRequest {
        project: project.to_owned(),
        ..pb::ListJobsRequest::default()
    }
}

async fn list_jobs(service: &Service, request: pb::ListJobsRequest) -> pb::ListJobsResponse {
    service
        .list_jobs(Request::new(request))
        .await
        .expect("a job list")
        .into_inner()
}

async fn get_job(service: &Service, id: &JobId) -> Result<pb::Job, Status> {
    service
        .get_job(Request::new(pb::GetJobRequest { job: id.0.clone() }))
        .await
        .map(tonic::Response::into_inner)
}

fn runs_request() -> pb::ListStageRunsRequest {
    pb::ListStageRunsRequest {
        project: PROJECT.to_owned(),
        ..pb::ListStageRunsRequest::default()
    }
}

async fn list_runs(
    service: &Service,
    request: pb::ListStageRunsRequest,
) -> pb::ListStageRunsResponse {
    service
        .list_stage_runs(Request::new(request))
        .await
        .expect("a stage-run list")
        .into_inner()
}

fn attempts(response: &pb::ListStageRunsResponse) -> Vec<String> {
    response
        .stage_runs
        .iter()
        .map(|run| run.attempt.clone())
        .collect()
}

fn attempt(taken: &Taken) -> String {
    taken.fence.attempt.0.clone()
}

#[tokio::test]
async fn list_jobs_reads_one_projects_live_queue() {
    let (_db, queue, service, admin) = setup().await;
    let ids = queue
        .insert(
            vec![
                item_job(PROJECT, 10, JobKind::Plan),
                service_job(
                    JobKind::ReconcilePull,
                    Some(7),
                    json!({ "repository": "O/Code" }),
                ),
                service_job(
                    JobKind::ReconcilePull,
                    Some(8),
                    json!({ "repository": "o/code" }),
                ),
                service_job(JobKind::Evaluate, Some(11), json!({})),
                item_job(OTHER, 10, JobKind::Plan),
                NewJob {
                    scope: NewJobScope::Plane,
                    ..item_job(PROJECT, 0, JobKind::PruneAttempts)
                },
            ],
            vec![NewEdge {
                blocked: EdgeEnd::New(0),
                blocker: EdgeEnd::New(3),
                reason: BlockReason::Pipeline,
            }],
        )
        .await
        .expect("the queue answers");
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.item_dag_pulls (project_id, repository, number, title, \
             head_branch, head_sha, state, draft, phase, phase_since, reconciled_at, \
             row_version) \
             VALUES ('{PROJECT}', 'o/code', 7, 'A pull', 'feat/1-x', 'abc', 'open', false, \
             'approved', timestamptz 'epoch', timestamptz 'epoch', 1)"
        ))
        .await
        .expect("the pull row is written");
    let listed = list_jobs(&service, jobs_request(PROJECT)).await;
    let served: Vec<&str> = listed.jobs.iter().map(|job| job.job.as_str()).collect();
    let mut expected = vec![
        ids[3].0.as_str(),
        ids[2].0.as_str(),
        ids[1].0.as_str(),
        ids[0].0.as_str(),
    ];
    expected.sort_by_key(|id| std::cmp::Reverse(id.parse::<i64>().unwrap()));
    assert_eq!(served, expected, "the project's jobs only, newest first");
    let by_id: BTreeMap<&str, &pb::Job> = listed
        .jobs
        .iter()
        .map(|job| (job.job.as_str(), job))
        .collect();
    let plan = by_id[ids[0].0.as_str()];
    assert_eq!((plan.repository.as_str(), plan.number), ("o/r", 10));
    assert_eq!(plan.project, PROJECT);
    assert_eq!(plan.blocked_by, [ids[3].0.clone()]);
    assert!(!plan.ready, "blocked by the evaluate job");
    let pull = by_id[ids[1].0.as_str()];
    assert_eq!((pull.repository.as_str(), pull.number), ("", 0));
    assert_eq!(
        pull.pull,
        Some(pb::PullRef {
            repository: "o/code".to_owned(),
            number: 7,
            phase: pb::PullPhase::Approved as i32,
        })
    );
    assert_eq!(
        by_id[ids[2].0.as_str()]
            .pull
            .as_ref()
            .map(|pull| pull.phase),
        Some(pb::PullPhase::Unspecified as i32),
        "no pull row yet"
    );
    let evaluate = by_id[ids[3].0.as_str()];
    assert_eq!((evaluate.repository.as_str(), evaluate.number), ("o/r", 11));
    assert!(evaluate.ready);
    let other = list_jobs(&service, jobs_request(OTHER)).await;
    assert_eq!(other.jobs.len(), 1);
    assert_eq!(other.jobs[0].job, ids[4].0);
    assert_eq!(
        (other.jobs[0].repository.as_str(), other.jobs[0].number),
        ("", 0),
        "a project with no tracker serves no place"
    );
    assert_status(
        service
            .list_jobs(Request::new(jobs_request("nobody")))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    );
}

#[tokio::test]
async fn ready_is_judged_on_the_postgres_clock() {
    let (_db, queue, service, _admin) = setup().await;
    let delayed = insert(
        &queue,
        NewJob {
            delay: Duration::from_secs(2),
            ..item_job(PROJECT, 10, JobKind::Plan)
        },
    )
    .await;
    let job = get_job(&service, &delayed).await.expect("the job");
    assert!(!job.ready, "not before its delay");
    assert!(job.not_before.is_some(), "a not_before ahead of the clock");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let job = get_job(&service, &delayed).await.expect("the job");
        if job.ready {
            assert_eq!(job.not_before, None, "a passed not_before is not served");
            break;
        }
        assert!(Instant::now() < deadline, "the job becomes ready");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn get_job_reads_a_plane_wide_job() {
    let (_db, queue, service, _admin) = setup().await;
    let id = insert(
        &queue,
        NewJob {
            scope: NewJobScope::Plane,
            ..item_job(PROJECT, 0, JobKind::PruneAttempts)
        },
    )
    .await;
    let job = get_job(&service, &id).await.expect("the plane-wide job");
    assert_eq!(job.project, "");
    assert_eq!((job.repository.as_str(), job.number), ("", 0));
    assert!(job.ready);
    let listed = list_jobs(&service, jobs_request(PROJECT)).await;
    assert!(listed.jobs.is_empty(), "no project lists a plane-wide job");
}

#[tokio::test]
async fn get_job_of_a_completed_job_is_not_found() {
    let (_db, queue, service, _admin) = setup().await;
    let id = insert(&queue, item_job(PROJECT, 10, JobKind::Plan)).await;
    get_job(&service, &id).await.expect("the live job");
    let taken = take(&queue, JobKind::Plan, runner(), LEASE).await;
    let leased = get_job(&service, &id).await.expect("the leased job");
    assert_eq!(leased.lease_holder, "r1");
    assert!(!leased.ready);
    complete(&queue, &taken).await;
    let metadata = assert_status(
        get_job(&service, &id).await,
        Code::NotFound,
        "JOB_NOT_FOUND",
    );
    assert_eq!(metadata.get("job"), Some(&id.0));
}

/// Four stage attempts: `plan` on item 10 completed, `plan` on item 10 failed, `implement` on
/// item 11 lost, and `review` on item 11 running; their attempt ids in that order.
async fn seed_runs(queue: &PgJobQueue) -> [String; 4] {
    insert(queue, item_job(PROJECT, 10, JobKind::Plan)).await;
    let completed = take(queue, JobKind::Plan, runner(), LEASE).await;
    complete(queue, &completed).await;
    insert(queue, item_job(PROJECT, 10, JobKind::Plan)).await;
    let failed = take(queue, JobKind::Plan, runner(), LEASE).await;
    queue
        .fail(
            failed.fence.clone(),
            AttemptOutcomeKind::Failed,
            json!({}),
            RETRIES,
        )
        .await
        .expect("the queue answers");
    insert(queue, item_job(PROJECT, 11, JobKind::Implement)).await;
    let lost = take(queue, JobKind::Implement, runner(), SHORT_LEASE).await;
    tokio::time::sleep(LAPSE).await;
    let expired = queue.expire(settings()).await.expect("the queue answers");
    assert_eq!(expired.len(), 1, "the implement lease lapsed");
    insert(queue, item_job(PROJECT, 11, JobKind::Review)).await;
    let running = take(queue, JobKind::Review, runner(), LEASE).await;
    [
        attempt(&completed),
        attempt(&failed),
        attempt(&lost),
        attempt(&running),
    ]
}

#[tokio::test]
async fn stage_runs_are_stage_attempts_newest_first() {
    let (_db, queue, service, _admin) = setup().await;
    let [completed, failed, lost, running] = seed_runs(&queue).await;
    let listed = list_runs(&service, runs_request()).await;
    assert_eq!(
        attempts(&listed),
        [
            running.clone(),
            lost.clone(),
            failed.clone(),
            completed.clone()
        ]
    );
    assert!(listed.next_page_token.is_empty());
    let outcomes: Vec<(String, i32, u64, i32)> = listed
        .stage_runs
        .iter()
        .map(|run| (run.attempt.clone(), run.kind, run.item, run.outcome))
        .collect();
    assert_eq!(
        outcomes,
        [
            (running, JobKind::Review as i32, 11, 0),
            (
                lost,
                JobKind::Implement as i32,
                11,
                AttemptOutcomeKind::Lost as i32
            ),
            (
                failed,
                JobKind::Plan as i32,
                10,
                AttemptOutcomeKind::Failed as i32
            ),
            (
                completed,
                JobKind::Plan as i32,
                10,
                AttemptOutcomeKind::Succeeded as i32
            ),
        ]
    );
    for run in &listed.stage_runs {
        assert_eq!(run.project, PROJECT);
        assert_eq!(run.executor, Executor::Runner as i32);
        assert_eq!(run.runner, "r1");
    }
    let starts: Vec<SystemTime> = listed
        .stage_runs
        .iter()
        .map(|run| SystemTime::try_from(run.started_at.unwrap()).unwrap())
        .collect();
    assert!(
        starts.windows(2).all(|pair| pair[0] >= pair[1]),
        "newest start first"
    );
}

#[tokio::test]
async fn a_running_attempt_has_no_end_or_outcome() {
    let (_db, queue, service, _admin) = setup().await;
    let job = insert(&queue, item_job(PROJECT, 10, JobKind::Analyse)).await;
    let taken = take(&queue, JobKind::Analyse, runner(), LEASE).await;
    let listed = list_runs(&service, runs_request()).await;
    assert_eq!(listed.stage_runs.len(), 1);
    let run = &listed.stage_runs[0];
    assert_eq!(run.attempt, attempt(&taken));
    assert_eq!(run.job, job.0);
    assert_eq!(run.ended_at, None);
    assert_eq!(run.outcome, AttemptOutcomeKind::Unspecified as i32);
    assert!(run.started_at.is_some());
    complete(&queue, &taken).await;
    let ended = list_runs(&service, runs_request()).await;
    assert_eq!(attempts(&ended), [attempt(&taken)]);
    assert_eq!(
        ended.stage_runs[0].started_at, run.started_at,
        "the logged start is the lease grant"
    );
    assert!(ended.stage_runs[0].ended_at.is_some());
    assert_eq!(
        ended.stage_runs[0].outcome,
        AttemptOutcomeKind::Succeeded as i32
    );
}

#[tokio::test]
async fn log_only_and_non_stage_rows_are_not_stage_runs() {
    let (_db, queue, service, _admin) = setup().await;
    for (number, outcome) in [
        (1, LoggedOutcome::Reassigned),
        (2, LoggedOutcome::Suspended),
        (3, LoggedOutcome::Dropped),
    ] {
        queue
            .log_attempt(AttemptRecord {
                job: JobId(number.to_string()),
                project: Some(ProjectId(PROJECT.to_owned())),
                issue: Some(IssueNumber(10)),
                kind: Kind::Job(JobKind::Plan),
                attempt: AttemptId(format!("log-{number}")),
                lease_epoch: LeaseEpoch(1),
                executor: runner(),
                started_at: SystemTime::UNIX_EPOCH + Duration::from_secs(number),
                ended_at: SystemTime::UNIX_EPOCH + Duration::from_secs(number + 1),
                outcome,
                usage: json!({}),
            })
            .await
            .expect("the queue answers");
    }
    insert(&queue, item_job(PROJECT, 10, JobKind::Gates)).await;
    let step = take(&queue, JobKind::Gates, runner(), LEASE).await;
    complete(&queue, &step).await;
    insert(&queue, service_job(JobKind::Evaluate, Some(10), json!({}))).await;
    let service_attempt = take(&queue, JobKind::Evaluate, runner(), LEASE).await;
    complete(&queue, &service_attempt).await;
    insert(&queue, item_job(PROJECT, 11, JobKind::Push)).await;
    take(&queue, JobKind::Push, runner(), LEASE).await;
    let listed = list_runs(&service, runs_request()).await;
    assert!(listed.stage_runs.is_empty(), "{:?}", listed.stage_runs);
}

#[tokio::test]
async fn stage_runs_filters_narrow_the_runs() {
    let (_db, queue, service, _admin) = setup().await;
    let [completed, failed, lost, running] = seed_runs(&queue).await;
    let all = list_runs(&service, runs_request()).await;
    let failed_end = all.stage_runs[2].ended_at;
    let cases: Vec<(&str, pb::ListStageRunsRequest, Vec<String>)> = vec![
        (
            "item",
            pb::ListStageRunsRequest {
                item: 10,
                ..runs_request()
            },
            vec![failed.clone(), completed.clone()],
        ),
        (
            "kinds",
            pb::ListStageRunsRequest {
                kinds: vec![JobKind::Plan as i32],
                ..runs_request()
            },
            vec![failed.clone(), completed.clone()],
        ),
        (
            "kinds OR",
            pb::ListStageRunsRequest {
                kinds: vec![JobKind::Review as i32, JobKind::Implement as i32],
                ..runs_request()
            },
            vec![running.clone(), lost.clone()],
        ),
        (
            "running",
            pb::ListStageRunsRequest {
                running: Some(true),
                ..runs_request()
            },
            vec![running.clone()],
        ),
        (
            "ended",
            pb::ListStageRunsRequest {
                running: Some(false),
                ..runs_request()
            },
            vec![lost.clone(), failed.clone(), completed.clone()],
        ),
        (
            "ended after, running left out",
            pb::ListStageRunsRequest {
                ended_after: failed_end,
                ..runs_request()
            },
            vec![lost.clone()],
        ),
        (
            "AND across filters",
            pb::ListStageRunsRequest {
                item: 11,
                running: Some(false),
                ..runs_request()
            },
            vec![lost.clone()],
        ),
    ];
    for (what, request, expected) in cases {
        assert_eq!(
            attempts(&list_runs(&service, request).await),
            expected,
            "{what}"
        );
    }
    let metadata = assert_status(
        service
            .list_stage_runs(Request::new(pb::ListStageRunsRequest {
                kinds: vec![JobKind::Gates as i32],
                ..runs_request()
            }))
            .await,
        Code::InvalidArgument,
        "FILTER_INVALID",
    );
    assert_eq!(metadata.get("field").map(String::as_str), Some("kinds"));
    assert_status(
        service
            .list_stage_runs(Request::new(pb::ListStageRunsRequest {
                project: "nobody".to_owned(),
                ..runs_request()
            }))
            .await,
        Code::NotFound,
        "PROJECT_NOT_FOUND",
    );
}

/// Logs `count` succeeded `plan` attempts of `project`, one second apart.
async fn log_runs(queue: &PgJobQueue, project: &str, count: u64) {
    for number in 0..count {
        queue
            .log_attempt(AttemptRecord {
                job: JobId(number.to_string()),
                project: Some(ProjectId(project.to_owned())),
                issue: Some(IssueNumber(10)),
                kind: Kind::Job(JobKind::Plan),
                attempt: AttemptId(format!("{project}-{number:04}")),
                lease_epoch: LeaseEpoch(1),
                executor: runner(),
                started_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + number),
                ended_at: SystemTime::UNIX_EPOCH + Duration::from_secs(2_000 + number),
                outcome: LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                usage: json!({}),
            })
            .await
            .expect("the queue answers");
    }
}

#[tokio::test]
async fn stage_runs_page_by_size() {
    let (_db, queue, service, _admin) = setup().await;
    log_runs(&queue, PROJECT, 250).await;
    let sized = |page_size: i32| pb::ListStageRunsRequest {
        page_size,
        ..runs_request()
    };
    assert_eq!(
        list_runs(&service, sized(0)).await.stage_runs.len(),
        PAGE_SIZE_DEFAULT
    );
    assert_eq!(
        list_runs(&service, sized(1_000)).await.stage_runs.len(),
        PAGE_SIZE_MAX
    );
    assert_status(
        service.list_stage_runs(Request::new(sized(-1))).await,
        Code::InvalidArgument,
        "PAGE_SIZE_INVALID",
    );
    let mut seen = Vec::new();
    let mut token = String::new();
    loop {
        let page = list_runs(
            &service,
            pb::ListStageRunsRequest {
                page_size: 40,
                page_token: token.clone(),
                ..runs_request()
            },
        )
        .await;
        seen.extend(attempts(&page));
        if page.next_page_token.is_empty() {
            break;
        }
        token = page.next_page_token;
    }
    let expected: Vec<String> = (0..250)
        .rev()
        .map(|n| format!("{PROJECT}-{n:04}"))
        .collect();
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn an_attempt_ending_between_pages_keeps_its_place() {
    let (_db, queue, service, _admin) = setup().await;
    let mut taken = Vec::new();
    for (issue, kind) in [
        (10, JobKind::Plan),
        (11, JobKind::Review),
        (12, JobKind::Implement),
    ] {
        insert(&queue, item_job(PROJECT, issue, kind)).await;
        taken.push(take(&queue, kind, runner(), LEASE).await);
    }
    let page = |token: String| pb::ListStageRunsRequest {
        page_size: 1,
        page_token: token,
        ..runs_request()
    };
    let first = list_runs(&service, page(String::new())).await;
    assert_eq!(attempts(&first), [attempt(&taken[2])]);
    complete(&queue, &taken[1]).await;
    let second = list_runs(&service, page(first.next_page_token)).await;
    assert_eq!(attempts(&second), [attempt(&taken[1])]);
    assert!(second.stage_runs[0].ended_at.is_some(), "it has ended");
    let third = list_runs(&service, page(second.next_page_token)).await;
    assert_eq!(attempts(&third), [attempt(&taken[0])]);
    assert!(third.next_page_token.is_empty());
}

#[tokio::test]
async fn stage_runs_page_tokens_are_bound_to_their_read() {
    let (_db, queue, service, _admin) = setup().await;
    log_runs(&queue, PROJECT, 3).await;
    log_runs(&queue, OTHER, 3).await;
    insert(&queue, item_job(PROJECT, 10, JobKind::Plan)).await;
    insert(&queue, item_job(PROJECT, 11, JobKind::Plan)).await;
    let jobs_token = list_jobs(
        &service,
        pb::ListJobsRequest {
            page_size: 1,
            ..jobs_request(PROJECT)
        },
    )
    .await
    .next_page_token;
    let other_token = list_runs(
        &service,
        pb::ListStageRunsRequest {
            project: OTHER.to_owned(),
            page_size: 1,
            ..runs_request()
        },
    )
    .await
    .next_page_token;
    let item_token = list_runs(
        &service,
        pb::ListStageRunsRequest {
            item: 10,
            page_size: 1,
            ..runs_request()
        },
    )
    .await
    .next_page_token;
    let tokens: BTreeSet<&str> = [
        jobs_token.as_str(),
        other_token.as_str(),
        item_token.as_str(),
    ]
    .into();
    assert!(!tokens.contains(""), "every read has a next page");
    // A ListJobs token, another project's, another filter's and malformed text.
    for token in [
        jobs_token,
        other_token,
        item_token,
        "not a token!".to_owned(),
    ] {
        assert_status(
            service
                .list_stage_runs(Request::new(pb::ListStageRunsRequest {
                    page_size: 1,
                    page_token: token,
                    ..runs_request()
                }))
                .await,
            Code::InvalidArgument,
            "PAGE_TOKEN_INVALID",
        );
    }
    let first = list_runs(
        &service,
        pb::ListStageRunsRequest {
            page_size: 1,
            ..runs_request()
        },
    )
    .await;
    assert_eq!(
        first.stage_runs[0].started_at,
        Some(Timestamp::from(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_002)
        ))
    );
}
