//! The operations of `transaction.rs`, with [`PgJobQueue::end_leased_in`] and
//! [`PgJobQueue::continue_in`], composed in one locked transaction on a real database: what
//! commits together, what each refuses, and that a refusal passed to [`LockedTx::finish`] leaves
//! every table as it was. Every test inserts its own jobs on a database of its own.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_domain::ids::{
    AttemptId, ConsoleSessionId, IssueNumber, JobId, LeaseEpoch, ProjectId,
};
use mintswarm_domain::plane::Fence;
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries, RetryDecision};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AssignSettings, AttemptFailure, Coalesced, ContinueFor, Edge, EdgeEnd, Fenced, Holder, Job,
    JobQueue, LoggedOutcome, NewEdge, NewJob, NewJobScope, NewWorkItem, RetrySettings, Successors,
    TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_postgres::{AsyncMessage, Client, NoTls};

use super::postgres::ChargedJob;
use super::transaction::{Attempts, SuspendedJob};
use super::{JobReads, JobRefusal, JobSelect, LockedTx, PgJobQueue, PgJobQueueError};
use crate::migrations;
use crate::testing::pg::{self, TestDatabase};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 0,
};
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";
const OTHER_SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-000000000000";
const SUCCEEDED: LoggedOutcome = LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded);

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
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, PgJobQueue::new(pool), admin)
}

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

/// A job of `kind` for `executor` on the work item of issue 1.
fn job(kind: Kind, executor: Executor) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(1),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind,
        executor,
        requirements: json!({}),
        payload: json!({ "own": true }),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

fn plane_job() -> NewJob {
    job(Kind::Job(JobKind::Effect), Executor::Plane)
}

fn runner_job(kind: JobKind) -> NewJob {
    job(Kind::Job(kind), Executor::Runner)
}

fn answer_job() -> NewJob {
    job(
        Kind::Interaction(InteractionKind::Answer),
        Executor::Interactive,
    )
}

/// The edge "`blocked` blocked by the call's first new job".
fn behind_first(blocked: &JobId, reason: BlockReason) -> NewEdge {
    NewEdge {
        blocked: EdgeEnd::Job(blocked.clone()),
        blocker: EdgeEnd::New(0),
        reason,
    }
}

fn edge(blocked: &JobId, blocker: &JobId) -> Edge {
    Edge {
        blocked: blocked.clone(),
        blocker: blocker.clone(),
        reason: BlockReason::Pipeline,
    }
}

async fn insert(queue: &PgJobQueue, job: impl Into<ChargedJob>) -> JobId {
    let job = job.into();
    run(queue, async |tx| {
        PgJobQueue::insert_in(tx, vec![job], Vec::new()).await
    })
    .await
    .expect("the job is inserted")
    .remove(0)
}

/// Runs `body` in one locked transaction, as a caller does: its result goes to `finish`.
async fn run<T>(
    queue: &PgJobQueue,
    body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgJobQueueError>,
) -> Result<T, PgJobQueueError> {
    let tx = queue.begin_locked().await?;
    let result = body(&tx).await;
    tx.finish(result).await
}

/// The refusal `result` holds.
#[track_caller]
fn refusal<T: std::fmt::Debug>(result: Result<T, PgJobQueueError>) -> JobRefusal {
    match result {
        Err(PgJobQueueError::Refused(refusal)) => refusal,
        other => panic!("not refused: {other:?}"),
    }
}

fn instance() -> Holder {
    Holder::Plane("i1".to_owned())
}

/// Takes every ready plane job.
async fn take(queue: &PgJobQueue) -> Vec<Taken> {
    queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: None,
                limit: 10,
                retries: settings(),
            },
            instance(),
            LEASE,
        )
        .await
        .expect("the queue answers")
}

/// Takes the one ready plane job.
async fn take_one(queue: &PgJobQueue) -> Taken {
    let mut taken = take(queue).await;
    assert_eq!(taken.len(), 1, "one job is ready");
    taken.remove(0)
}

/// The job `id` as stored, or `None` when it is gone.
async fn read(queue: &PgJobQueue, id: &JobId) -> Option<Job> {
    queue
        .jobs(&JobSelect::One(key(id)))
        .await
        .expect("the queue answers")
        .rows
        .pop()
        .map(|listed| listed.job)
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a decimal id")
}

/// Every row of `table`, as text.
async fn table(client: &Client, table: &str) -> Vec<String> {
    client
        .query(
            &format!("SELECT t::text FROM mintswarm.{table} t ORDER BY t::text"),
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// Every row of the tables the operations write.
async fn world(client: &Client) -> Vec<Vec<String>> {
    let mut tables = Vec::new();
    for name in [
        "work_items",
        "jobs",
        "job_blocks",
        "job_attempts",
        "priority_share",
    ] {
        tables.push(table(client, name).await);
    }
    tables
}

/// The outcomes logged for `job`, oldest first.
async fn logged(admin: &Client, job: &JobId) -> Vec<String> {
    admin
        .query(
            "SELECT outcome FROM mintswarm.job_attempts WHERE job_id = $1 ORDER BY id",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// A runner job of `kind` that the console session `session` leases, with its fence.
async fn held(queue: &PgJobQueue, admin: &Client, kind: JobKind, session: &str) -> (JobId, Fence) {
    let id = insert(queue, runner_job(kind)).await;
    let attempt = format!("attempt-{}", id.0);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_LEASED', lease_holder = $2, \
             last_executor = $2, lease_attempt = $3, lease_epoch = 1, \
             lease_granted_at = now(), lease_expires_at = now() + interval '60 seconds' \
             WHERE id = $1",
            &[&key(&id), &format!("session:{session}"), &attempt],
        )
        .await
        .expect("the lease is written");
    let fence = Fence {
        attempt: AttemptId(attempt),
        lease_epoch: LeaseEpoch(1),
    };
    (id, fence)
}

fn continue_for(session: &str) -> ContinueFor {
    ContinueFor {
        session: ConsoleSessionId(session.to_owned()),
        lease: LEASE,
        retries: settings(),
        liveness: LEASE,
    }
}

/// The jobs a whole change works on: two leased plane jobs and an open one.
struct Change {
    ending: Taken,
    running: Taken,
    unwanted: JobId,
}

impl Change {
    async fn prepare(queue: &PgJobQueue) -> Self {
        insert(queue, plane_job()).await;
        insert(queue, plane_job()).await;
        let mut taken = take(queue).await;
        let running = taken.pop().expect("two jobs are ready");
        let ending = taken.pop().expect("two jobs are ready");
        Self {
            ending,
            running,
            unwanted: insert(queue, plane_job()).await,
        }
    }

    /// Ends a job with a successor, inserts another job, links the successor behind it, deletes
    /// a job and replaces a leased job's payload. Gives the successor and the inserted job.
    async fn write(
        &self,
        queue: &PgJobQueue,
        tx: &LockedTx,
    ) -> Result<(JobId, JobId), PgJobQueueError> {
        let successors = Successors {
            jobs: vec![plane_job()],
            ..Successors::default()
        };
        let ended = PgJobQueue::end_leased_in(
            tx,
            &self.ending.fence,
            SUCCEEDED,
            &Value::Null,
            successors,
            None,
        )
        .await?;
        let successor = ended.successors()[0].clone();
        let inserted = PgJobQueue::insert_in(tx, vec![plane_job().into()], Vec::new()).await?;
        PgJobQueue::link_in(tx, &edge(&successor, &inserted[0])).await?;
        PgJobQueue::delete_unleased_in(tx, std::slice::from_ref(&self.unwanted)).await?;
        let payload = json!({ "new": 1 });
        PgJobQueue::replace_payload_in(tx, &self.running.job.id, &payload).await?;
        let completed = queue.continue_in(tx, ended, &inserted).await?;
        assert_eq!(completed.successors, std::slice::from_ref(&successor));
        assert!(completed.continued.is_empty(), "no session continues");
        Ok((successor, inserted[0].clone()))
    }
}

#[tokio::test]
async fn a_whole_change_commits_together() {
    let (_db, queue, admin) = setup().await;
    let change = Change::prepare(&queue).await;

    let (successor, inserted) = run(&queue, async |tx| change.write(&queue, tx).await)
        .await
        .expect("the change commits");

    assert_eq!(read(&queue, &change.ending.job.id).await, None);
    assert_eq!(
        logged(&admin, &change.ending.job.id).await,
        ["ATTEMPT_OUTCOME_KIND_SUCCEEDED"]
    );
    assert_eq!(read(&queue, &change.unwanted).await, None);
    let running = read(&queue, &change.running.job.id).await.expect("it runs");
    assert_eq!(running.payload, json!({ "new": 1 }));
    assert!(running.fence_matches(&change.running.fence));
    let ready: Vec<JobId> = take(&queue)
        .await
        .into_iter()
        .map(|taken| taken.job.id)
        .collect();
    assert_eq!(ready, [inserted], "{successor:?} waits behind it");
}

#[tokio::test]
async fn a_refused_write_stores_nothing() {
    let (_db, queue, admin) = setup().await;
    let change = Change::prepare(&queue).await;
    let before = world(&admin).await;

    let refused = run(&queue, async |tx| {
        change.write(&queue, tx).await?;
        PgJobQueue::delete_unleased_in(tx, std::slice::from_ref(&change.running.job.id)).await
    })
    .await;

    assert_eq!(
        refusal(refused),
        JobRefusal::Leased(change.running.job.id.clone())
    );
    assert_eq!(world(&admin).await, before);
    let ending = read(&queue, &change.ending.job.id).await.expect("it stays");
    assert!(ending.fence_matches(&change.ending.fence));
}

#[tokio::test]
async fn jobs_without_a_lease_end_with_successors() {
    let (_db, queue, admin) = setup().await;
    let exhausted = ChargedJob {
        job: plane_job(),
        attempts: 2,
    };
    let exhausted = insert(&queue, exhausted).await;
    let failed = queue
        .fail(
            take_one(&queue).await.fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            RETRIES,
        )
        .await
        .expect("the queue answers");
    assert_eq!(failed, Fenced::Accepted(RetryDecision::Escalate));
    let interactive = insert(&queue, answer_job()).await;
    let external = job(Kind::Job(JobKind::AwaitMerged), Executor::External);
    let external = insert(&queue, external).await;
    let attempts = table(&admin, "job_attempts").await;

    for ending in [interactive, external, exhausted] {
        let successors = run(&queue, async |tx| {
            let jobs = vec![plane_job(), plane_job()];
            let edges = vec![NewEdge {
                blocked: EdgeEnd::New(1),
                blocker: EdgeEnd::New(0),
                reason: BlockReason::Pipeline,
            }];
            let successors = PgJobQueue::end_unleased_in(tx, &ending, jobs, edges).await?;
            assert!(!PgJobQueue::job_exists_in(tx, key(&ending)).await?);
            assert!(PgJobQueue::job_exists_in(tx, key(&successors[0])).await?);
            Ok(successors)
        })
        .await
        .expect("the job ends");
        assert_eq!(read(&queue, &ending).await, None);
        assert_eq!(successors.len(), 2);
        assert_eq!(take_one(&queue).await.job.id, successors[0]);
    }
    assert_eq!(
        table(&admin, "job_attempts").await,
        attempts,
        "no attempt ended"
    );
}

#[tokio::test]
async fn a_blocked_interaction_ends_once() {
    let (_db, queue, admin) = setup().await;
    let interaction = insert(&queue, answer_job()).await;
    let blocker = insert(&queue, answer_job()).await;
    run(&queue, async |tx| {
        PgJobQueue::link_in(tx, &edge(&interaction, &blocker)).await
    })
    .await
    .expect("the edge is written");
    let before = world(&admin).await;
    let answer = async |job: &JobId| {
        run(&queue, async |tx| {
            PgJobQueue::end_unleased_in(tx, job, vec![plane_job()], Vec::new()).await
        })
        .await
    };

    assert_eq!(
        refusal(answer(&interaction).await),
        JobRefusal::Blocked(interaction.clone())
    );
    assert_eq!(world(&admin).await, before);
    answer(&blocker).await.expect("the blocker ends");
    answer(&interaction).await.expect("nothing blocks it now");
    let before = world(&admin).await;
    assert_eq!(
        refusal(answer(&interaction).await),
        JobRefusal::Gone(interaction.clone())
    );
    assert_eq!(world(&admin).await, before);
}

#[tokio::test]
async fn a_suspended_job_waits_for_its_interaction() {
    for replacement in [None, Some(json!({ "answer": 42 }))] {
        let (_db, queue, admin) = setup().await;
        let charged = ChargedJob {
            job: plane_job(),
            attempts: 1,
        };
        let id = insert(&queue, charged).await;
        let taken = take_one(&queue).await;

        let interaction = run(&queue, async |tx| {
            let opened = PgJobQueue::insert_in(
                tx,
                vec![answer_job().into()],
                vec![behind_first(&id, BlockReason::Interaction)],
            )
            .await?;
            let suspended = PgJobQueue::suspend_in(tx, &taken.fence, &Value::Null).await?;
            let waiting = SuspendedJob {
                job: id.clone(),
                waiting: true,
            };
            assert_eq!(suspended, waiting);
            Ok(opened[0].clone())
        })
        .await
        .expect("the job is suspended");

        let suspended = read(&queue, &id).await.expect("it is kept");
        assert!(suspended.suspended(&[BlockReason::Interaction]));
        assert_eq!(suspended.status, JobStatus::Open);
        assert_eq!(suspended.lease, None);
        assert_eq!(suspended.attempts, 1);
        assert_eq!(suspended.last_executor, Some(instance()));
        assert_eq!(logged(&admin, &id).await, ["suspended"]);
        assert!(take(&queue).await.is_empty(), "the interaction blocks it");

        run(&queue, async |tx| {
            if let Some(payload) = &replacement {
                PgJobQueue::replace_payload_in(tx, &id, payload).await?;
            }
            PgJobQueue::end_unleased_in(tx, &interaction, Vec::new(), Vec::new()).await
        })
        .await
        .expect("the interaction ends");
        let resumed = take_one(&queue).await;
        assert_eq!(resumed.job.id, id);
        assert_eq!(
            resumed.job.payload,
            replacement.unwrap_or(taken.job.payload)
        );
    }
}

#[tokio::test]
async fn a_job_answered_before_it_suspends_is_ready() {
    let (_db, queue, _admin) = setup().await;
    let keyed = NewJob {
        coalesce_key: Some("k".to_owned()),
        ..plane_job()
    };
    let id = insert(&queue, keyed.clone()).await;
    let taken = take_one(&queue).await;
    let interaction = run(&queue, async |tx| {
        let edges = vec![behind_first(&id, BlockReason::Interaction)];
        PgJobQueue::insert_in(tx, vec![answer_job().into()], edges).await
    })
    .await
    .expect("the interaction is opened")
    .remove(0);
    run(&queue, async |tx| {
        PgJobQueue::end_unleased_in(tx, &interaction, Vec::new(), Vec::new()).await
    })
    .await
    .expect("the interaction ends");
    let merged = queue.coalesce(keyed).await.expect("the queue answers");
    assert_eq!(merged, Coalesced::Rerun(id.clone()));

    let suspended = run(&queue, async |tx| {
        PgJobQueue::suspend_in(tx, &taken.fence, &Value::Null).await
    })
    .await
    .expect("the job is suspended");

    assert!(!suspended.waiting);
    assert!(read(&queue, &id).await.expect("it is kept").rerun);
    assert_eq!(take_one(&queue).await.job.id, id);
}

#[tokio::test]
async fn starting_attempts_count() {
    let (_db, queue, _admin) = setup().await;
    let keyed = NewJob {
        coalesce_key: Some("k".to_owned()),
        ..plane_job()
    };
    let charged = ChargedJob {
        job: keyed.clone(),
        attempts: 2,
    };
    let id = insert(&queue, charged).await;
    let taken = take_one(&queue).await;
    assert_eq!(taken.job.attempts, 2);
    queue.coalesce(keyed).await.expect("the queue answers");
    let failed = queue
        .fail(
            taken.fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            RETRIES,
        )
        .await
        .expect("the queue answers");
    assert_eq!(failed, Fenced::Accepted(RetryDecision::Escalate));
    assert!(take(&queue).await.is_empty(), "it is exhausted");

    let reopen = async |attempts| {
        run(&queue, async |tx| {
            PgJobQueue::reopen_in(tx, &id, attempts).await
        })
        .await
        .expect("the job is re-opened");
        let job = read(&queue, &id).await.expect("it is kept");
        (job.status, job.attempts, job.rerun)
    };
    assert_eq!(reopen(Attempts::Keep).await, (JobStatus::Open, 3, true));
    assert!(take(&queue).await.is_empty(), "it stays exhausted");
    assert_eq!(reopen(Attempts::Reset).await, (JobStatus::Open, 0, false));
    assert_eq!(take_one(&queue).await.job.id, id);
}

#[tokio::test]
async fn release_keeps_a_blocker() {
    for leased in [true, false] {
        let (_db, queue, _admin) = setup().await;
        let ending = insert(&queue, plane_job()).await;
        let fence = if leased {
            Some(take_one(&queue).await.fence)
        } else {
            None
        };
        let release = job(Kind::Job(JobKind::Release), Executor::Plane);
        let release = run(&queue, async |tx| {
            let edges = vec![NewEdge {
                blocked: EdgeEnd::New(0),
                blocker: EdgeEnd::Job(ending.clone()),
                reason: BlockReason::Pipeline,
            }];
            PgJobQueue::insert_in(tx, vec![release.into()], edges).await
        })
        .await
        .expect("the release is inserted")
        .remove(0);
        let open_since = read(&queue, &release).await.expect("a release").open_since;
        let item = (ProjectId(PROJECT.to_owned()), IssueNumber(1));

        let successor = run(&queue, async |tx| {
            let jobs = vec![plane_job()];
            let edges = vec![behind_first(&release, BlockReason::Pipeline)];
            let successor = match &fence {
                Some(fence) => {
                    let successors = Successors {
                        jobs,
                        edges,
                        ..Successors::default()
                    };
                    let ended = PgJobQueue::end_leased_in(
                        tx,
                        fence,
                        SUCCEEDED,
                        &Value::Null,
                        successors,
                        None,
                    )
                    .await?;
                    ended.successors()[0].clone()
                }
                None => PgJobQueue::end_unleased_in(tx, &ending, jobs, edges)
                    .await?
                    .remove(0),
            };
            let read = PgJobQueue::item_jobs_in(tx, &item.0, &item.1).await?;
            assert_eq!(read.release, Some(release.clone()));
            assert_eq!(read.edges, [edge(&release, &successor)]);
            Ok(successor)
        })
        .await
        .expect("the job ends");

        let stored = run(&queue, async |tx| {
            PgJobQueue::item_jobs_in(tx, &item.0, &item.1).await
        })
        .await
        .expect("the queue answers");
        assert_eq!(stored.edges, [edge(&release, &successor)]);
        let release = read(&queue, &release).await.expect("a release");
        assert_eq!(release.open_since, open_since, "it was never unblocked");
    }
}

#[tokio::test]
async fn an_items_jobs_are_read_with_their_edges() {
    let (_db, queue, _admin) = setup().await;
    let prepare = || runner_job(JobKind::Prepare);
    insert(&queue, prepare()).await;
    let newest = insert(&queue, prepare()).await;
    let mut other = plane_job();
    other.scope = NewJobScope::Item(NewWorkItem {
        project: ProjectId(PROJECT.to_owned()),
        issue: IssueNumber(2),
        kind: WorkItemKind::Implementation,
        parent: None,
    });
    let other = insert(&queue, other).await;

    run(&queue, async |tx| {
        PgJobQueue::link_in(tx, &edge(&other, &newest)).await?;
        let project = ProjectId(PROJECT.to_owned());
        let read = PgJobQueue::item_jobs_in(tx, &project, &IssueNumber(1)).await?;
        assert_eq!(read.jobs.len(), 2, "the other item's job is left out");
        assert_eq!(read.edges, [edge(&other, &newest)], "its edge is not");
        assert_eq!(read.prepare, Some(newest.clone()));
        assert_eq!(read.release, None);
        let none = PgJobQueue::item_jobs_in(tx, &project, &IssueNumber(3)).await?;
        assert!(none.jobs.is_empty() && none.edges.is_empty());
        Ok(())
    })
    .await
    .expect("the queue answers");
}

#[tokio::test]
async fn grants_are_judged_last() {
    let (_db, queue, admin) = setup().await;
    let (_, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
    let live = insert(&queue, plane_job()).await;

    let (completed, inserted) = run(&queue, async |tx| {
        let successors = Successors {
            jobs: vec![runner_job(JobKind::Plan), runner_job(JobKind::Plan)],
            ..Successors::default()
        };
        let ended = PgJobQueue::end_leased_in(
            tx,
            &fence,
            SUCCEEDED,
            &Value::Null,
            successors,
            Some(continue_for(SESSION)),
        )
        .await?;
        PgJobQueue::link_in(tx, &edge(&ended.successors()[0], &live)).await?;
        let jobs = vec![runner_job(JobKind::Review).into()];
        let inserted = PgJobQueue::insert_in(tx, jobs, Vec::new()).await?;
        let completed = queue.continue_in(tx, ended, &inserted).await?;
        Ok((completed, inserted))
    })
    .await
    .expect("the change commits");

    let mut granted: Vec<JobId> = completed
        .continued
        .iter()
        .map(|taken| taken.job.id.clone())
        .collect();
    granted.sort_by_key(key);
    let [blocked, free] = completed.successors.as_slice() else {
        panic!("two successors: {completed:?}");
    };
    assert_eq!(granted, [free.clone(), inserted[0].clone()]);
    for id in &granted {
        let lease = read(&queue, id).await.and_then(|job| job.lease);
        let holder = lease.expect("a granted lease").holder;
        assert_eq!(
            holder,
            Holder::Session(ConsoleSessionId(SESSION.to_owned()))
        );
    }
    let blocked = read(&queue, blocked).await.expect("it waits");
    assert_eq!((blocked.status, blocked.lease), (JobStatus::Open, None));
}

/// A replacement inserted before its work item's last job goes keeps the item, with its pause
/// flag, and can be granted; one inserted afterwards gets a new item and is not.
#[tokio::test]
async fn a_replacement_is_inserted_before_the_last_job_goes() {
    for before in [true, false] {
        let (_db, queue, admin) = setup().await;
        let (_, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
        let replacement = || vec![runner_job(JobKind::Review).into()];

        let (granted, replaced) = run(&queue, async |tx| {
            let mut inserted = Vec::new();
            if before {
                inserted = PgJobQueue::insert_in(tx, replacement(), Vec::new()).await?;
            }
            let session = Some(continue_for(SESSION));
            let none = Successors::default();
            let ended =
                PgJobQueue::end_leased_in(tx, &fence, SUCCEEDED, &Value::Null, none, session)
                    .await?;
            if !before {
                inserted = PgJobQueue::insert_in(tx, replacement(), Vec::new()).await?;
            }
            let completed = queue.continue_in(tx, ended, &inserted).await?;
            Ok((completed.continued.len(), inserted))
        })
        .await
        .expect("the change commits");
        assert_eq!(granted, usize::from(before));

        admin
            .batch_execute(
                "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_OPEN', lease_holder = NULL, \
                 lease_attempt = NULL, lease_granted_at = NULL, lease_expires_at = NULL; \
                 UPDATE mintswarm.work_items SET paused = true",
            )
            .await
            .expect("the item is paused");
        run(&queue, async |tx| {
            if before {
                PgJobQueue::insert_in(tx, replacement(), Vec::new()).await?;
            }
            PgJobQueue::delete_unleased_in(tx, &replaced).await?;
            if !before {
                PgJobQueue::insert_in(tx, replacement(), Vec::new()).await?;
            }
            Ok(())
        })
        .await
        .expect("the change commits");
        let paused: bool = admin
            .query_one("SELECT paused FROM mintswarm.work_items", &[])
            .await
            .expect("one work item")
            .get(0);
        assert_eq!(paused, before);
    }
}

#[tokio::test]
async fn rolled_back_grants_leave_nothing() {
    let (_db, queue, admin) = setup().await;
    let (_, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
    let before = world(&admin).await;
    let share = table(&admin, "priority_share").await;

    let given_up = run(&queue, async |tx| {
        let successors = Successors {
            jobs: vec![runner_job(JobKind::Implement)],
            ..Successors::default()
        };
        let session = Some(continue_for(SESSION));
        let ended =
            PgJobQueue::end_leased_in(tx, &fence, SUCCEEDED, &Value::Null, successors, session)
                .await?;
        let completed = queue.continue_in(tx, ended, &[]).await?;
        assert_eq!(completed.continued.len(), 1, "the entry is granted");
        let granted = key(&completed.continued[0].job.id);
        let row = PgJobQueue::directive_in(tx, granted)
            .await?
            .expect("a granted job");
        let holder = row.listed.job.lease.map(|lease| lease.holder.to_string());
        assert_eq!(holder, Some(format!("session:{SESSION}")));
        assert_ne!(table(tx.client(), "priority_share").await, share);
        Err::<(), _>(PgJobQueueError::OutOfRange("the caller's own".to_owned()))
    })
    .await;

    assert!(matches!(given_up, Err(PgJobQueueError::OutOfRange(_))));
    assert_eq!(world(&admin).await, before);
}

#[tokio::test]
async fn another_sessions_lease_is_stale() {
    let (_db, queue, admin) = setup().await;
    let (_, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
    let before = world(&admin).await;

    let ended = run(&queue, async |tx| {
        let successors = Successors {
            jobs: vec![runner_job(JobKind::Plan)],
            ..Successors::default()
        };
        let session = Some(continue_for(OTHER_SESSION));
        let ended =
            PgJobQueue::end_leased_in(tx, &fence, SUCCEEDED, &Value::Null, successors, session)
                .await;
        assert_eq!(world(tx.client()).await, before, "refused before any write");
        ended
    })
    .await;

    assert_eq!(refusal(ended), JobRefusal::Stale);
    assert_eq!(world(&admin).await, before);
}

#[tokio::test]
async fn deleting_takes_the_capacity_job() {
    let (_db, queue, admin) = setup().await;
    let deleted = insert(&queue, runner_job(JobKind::Plan)).await;
    let other = insert(&queue, runner_job(JobKind::Plan)).await;
    let raised = queue
        .assign(AssignSettings {
            assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
            liveness: LEASE,
            retries: settings(),
        })
        .await
        .expect("the queue answers")
        .capacity_raised;
    assert_eq!(raised.len(), 2, "no runner fits either job");
    assert_eq!(table(&admin, "jobs").await.len(), 4);

    let absent = JobId("999999".to_owned());
    run(&queue, async |tx| {
        PgJobQueue::delete_unleased_in(tx, &[deleted.clone(), absent]).await
    })
    .await
    .expect("the job is deleted");

    assert_eq!(read(&queue, &deleted).await, None);
    let left: Vec<(i64, String)> = admin
        .query("SELECT id, kind FROM mintswarm.jobs ORDER BY id", &[])
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let [(job, _), (_, capacity)] = left.as_slice() else {
        panic!("the other job and its own capacity job stay: {left:?}");
    };
    assert_eq!(*job, key(&other));
    assert_eq!(capacity, "INTERACTION_KIND_CAPACITY");
}

#[tokio::test]
async fn a_leased_job_is_not_deleted() {
    let (_db, queue, admin) = setup().await;
    let leased = insert(&queue, plane_job()).await;
    take_one(&queue).await;
    let unleased = insert(&queue, plane_job()).await;
    let before = world(&admin).await;

    let deleted = run(&queue, async |tx| {
        let deleted = PgJobQueue::delete_unleased_in(tx, &[unleased, leased.clone()]).await;
        assert_eq!(world(tx.client()).await, before, "refused before any write");
        deleted
    })
    .await;

    assert_eq!(refusal(deleted), JobRefusal::Leased(leased));
    assert_eq!(world(&admin).await, before);
}

/// Each form refuses a job in the wrong state for it, and changes nothing.
#[tokio::test]
async fn a_job_in_the_wrong_state_is_refused() {
    let (_db, queue, admin) = setup().await;
    let never = insert(&queue, plane_job()).await;
    let failure = AttemptFailure::refused(AttemptOutcomeKind::Failed);
    queue
        .fail(take_one(&queue).await.fence, failure, Value::Null, RETRIES)
        .await
        .expect("the queue answers");
    let leased = insert(&queue, plane_job()).await;
    let fence = take_one(&queue).await.fence;
    let cancelled = insert(&queue, plane_job()).await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&key(&cancelled)],
        )
        .await
        .expect("the job is cancelled");
    let absent = JobId("999999".to_owned());
    let no_id = JobId("none".to_owned());
    let before = world(&admin).await;

    let end = async |job: &JobId| {
        refusal(
            run(&queue, async |tx| {
                PgJobQueue::end_unleased_in(tx, job, vec![plane_job()], Vec::new()).await
            })
            .await,
        )
    };
    let reopen = async |job: &JobId| {
        refusal(
            run(&queue, async |tx| {
                PgJobQueue::reopen_in(tx, job, Attempts::Reset).await
            })
            .await,
        )
    };
    let replace = async |job: &JobId| {
        refusal(
            run(&queue, async |tx| {
                PgJobQueue::replace_payload_in(tx, job, &json!({})).await
            })
            .await,
        )
    };
    assert_eq!(end(&leased).await, JobRefusal::Leased(leased.clone()));
    assert_eq!(
        end(&cancelled).await,
        JobRefusal::Cancelled(cancelled.clone())
    );
    assert_eq!(reopen(&leased).await, JobRefusal::Leased(leased.clone()));
    assert_eq!(
        reopen(&cancelled).await,
        JobRefusal::Cancelled(cancelled.clone())
    );
    assert_eq!(reopen(&never).await, JobRefusal::NeverRetry(never.clone()));
    for gone in [&absent, &no_id] {
        assert_eq!(end(gone).await, JobRefusal::Gone(gone.clone()));
        assert_eq!(reopen(gone).await, JobRefusal::Gone(gone.clone()));
        assert_eq!(replace(gone).await, JobRefusal::Gone(gone.clone()));
    }
    let old = Fence {
        lease_epoch: LeaseEpoch(fence.lease_epoch.0 + 1),
        ..fence
    };
    let suspended = run(&queue, async |tx| {
        PgJobQueue::suspend_in(tx, &old, &Value::Null).await
    })
    .await;
    assert_eq!(refusal(suspended), JobRefusal::Stale);
    assert_eq!(world(&admin).await, before);

    run(&queue, async |tx| {
        PgJobQueue::end_unleased_in(tx, &never, Vec::new(), Vec::new()).await
    })
    .await
    .expect("a job that is never retried can end");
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

/// A stale `complete` is answered as a value, is rolled back and wakes no one, whether its fence
/// or its session is wrong; the job's own fence then still completes it, with a notification.
#[tokio::test]
async fn a_stale_complete_writes_nothing_and_wakes_no_one() {
    let (db, queue, admin) = setup().await;
    let (id, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
    let (_listening, mut channels) = listener(&db).await;
    let before = world(&admin).await;
    let complete = async |fence: &Fence, session: &str| {
        let successors = Successors {
            jobs: vec![runner_job(JobKind::Review)],
            ..Successors::default()
        };
        queue
            .complete(
                fence.clone(),
                SUCCEEDED,
                Value::Null,
                successors,
                Some(continue_for(session)),
            )
            .await
            .expect("the queue answers")
    };

    let old = Fence {
        lease_epoch: LeaseEpoch(fence.lease_epoch.0 + 1),
        ..fence.clone()
    };
    assert_eq!(complete(&old, SESSION).await, Fenced::Stale);
    assert_eq!(complete(&fence, OTHER_SESSION).await, Fenced::Stale);
    assert_eq!(world(&admin).await, before);
    assert!(heard(&admin, &mut channels).await.is_empty());

    let Fenced::Accepted(completed) = complete(&fence, SESSION).await else {
        panic!("the lease is still the session's");
    };
    assert_eq!(completed.continued.len(), 1);
    assert_eq!(read(&queue, &id).await, None);
    assert_eq!(heard(&admin, &mut channels).await, ["msw_jobs"]);
}
