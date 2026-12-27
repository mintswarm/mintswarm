//! The operations of `transaction.rs`, with [`PgJobQueue::end_leased_in`] and
//! [`PgJobQueue::continue_in`], composed in one locked transaction on a real database: what
//! commits together, what each refuses, and that a refusal passed to [`LockedTx::finish`] leaves
//! every table as it was. Every test inserts its own jobs on a database of its own.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::Fence;
use mintswarm_domain::ids::{
    AttemptId, ConsoleSessionId, IdentityId, InteractionId, IssueNumber, JobId, LeaseEpoch,
    ProjectId,
};
use mintswarm_domain::interaction::{
    AnswerRefusal, Answerer, AskKind, EndingRule, Extent, InteractionEnding,
};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries, RetryDecision};
use mintswarm_proto::job::interaction::{
    Answer, Answered, EndedInteraction, NewAsk, NewInteraction, RecordedJob,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::EscalationPayload;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, AttemptFailure, CheckpointRef, Coalesced, ContinueFor, Edge,
    EdgeEnd, Fenced, Holder, Job, JobQueue, LoggedOutcome, NewEdge, NewJob, NewJobScope,
    NewWorkItem, OfferTake, RetrySettings, Successors, SuspendedJob, TakeFilter, Taken,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{
    BlockReason, EscalationCause, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio_postgres::{AsyncMessage, Client, NoTls};

use super::postgres::ChargedJob;
use super::transaction::{AnsweredWait, Attempts, EndedWait};
use super::{
    InteractionOutcome, JobReads, JobRefusal, JobSelect, LockedTx, PgJobQueue, PgJobQueueError,
};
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
const REASON: &str = "the test deletes it";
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

/// An interactive job of `kind` on the work item of issue 1, with a record when its kind has one.
fn interaction(kind: InteractionKind) -> RecordedJob {
    let kind = Kind::Interaction(kind);
    RecordedJob {
        job: job(kind, Executor::Interactive),
        record: kind.has_record().then(|| NewInteraction {
            subject: json!({ "shown": kind.as_str_name() }),
            ..NewInteraction::default()
        }),
    }
}

fn answer_job() -> RecordedJob {
    interaction(InteractionKind::Answer)
}

/// A deletion's rule that withdraws what it ends, for [`REASON`].
fn withdraw(extent: Extent) -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: REASON.to_owned(),
        extent,
    }
}

/// How a person's answer ends an interaction.
fn answered() -> InteractionOutcome {
    InteractionOutcome::of(InteractionEnding::Answered)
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

/// Adds the edge "`blocked` blocked by `blocker`".
async fn link(queue: &PgJobQueue, blocked: &JobId, blocker: &JobId) {
    queue
        .link(edge(blocked, blocker))
        .await
        .expect("the edge is written");
}

/// The jobs of the `ended` interactions, in order.
fn jobs_of(ended: &[EndedInteraction]) -> Vec<JobId> {
    ended.iter().map(|ended| ended.job.clone()).collect()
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
        "job_checkpoints",
        "priority_share",
        "asks",
        "interactions",
        "interaction_outcomes",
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
            jobs: vec![plane_job().into()],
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
        PgJobQueue::delete_unleased_in(
            tx,
            std::slice::from_ref(&self.unwanted),
            &withdraw(Extent::Run),
        )
        .await?;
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
        PgJobQueue::delete_unleased_in(
            tx,
            std::slice::from_ref(&change.running.job.id),
            &withdraw(Extent::Run),
        )
        .await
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
        job: plane_job().into(),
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

    for ending in [interactive.clone(), external, exhausted] {
        let successors = run(&queue, async |tx| {
            let jobs = vec![plane_job().into(), plane_job().into()];
            let edges = vec![NewEdge {
                blocked: EdgeEnd::New(1),
                blocker: EdgeEnd::New(0),
                reason: BlockReason::Pipeline,
            }];
            let successors = if ending == interactive {
                PgJobQueue::end_interaction_in(tx, &ending, &answered(), jobs, edges)
                    .await?
                    .successors
            } else {
                PgJobQueue::end_unleased_in(tx, &ending, jobs, edges).await?
            };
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
    link(&queue, &interaction, &blocker).await;
    let answer = async || {
        run(&queue, async |tx| {
            let jobs = vec![plane_job().into()];
            PgJobQueue::end_interaction_in(tx, &interaction, &answered(), jobs, Vec::new()).await
        })
        .await
    };

    let ended = answer().await.expect("a blocked interaction ends");
    assert_eq!(jobs_of(&ended.withdrawn), std::slice::from_ref(&blocker));
    assert_eq!(read(&queue, &interaction).await, None);
    assert_eq!(read(&queue, &blocker).await, None);
    let before = world(&admin).await;
    assert_eq!(
        refusal(answer().await),
        JobRefusal::Gone(interaction.clone())
    );
    assert_eq!(world(&admin).await, before);
}

#[tokio::test]
async fn a_blocked_job_is_not_ended() {
    let (_db, queue, admin) = setup().await;
    let blocked = insert(&queue, plane_job()).await;
    let blocker = insert(&queue, plane_job()).await;
    link(&queue, &blocked, &blocker).await;
    let before = world(&admin).await;
    let end = async |job: &JobId| {
        run(&queue, async |tx| {
            PgJobQueue::end_unleased_in(tx, job, vec![plane_job().into()], Vec::new()).await
        })
        .await
    };

    assert_eq!(
        refusal(end(&blocked).await),
        JobRefusal::Blocked(blocked.clone())
    );
    assert_eq!(world(&admin).await, before);
    end(&blocker).await.expect("the blocker ends");
    end(&blocked).await.expect("nothing blocks it now");
}

#[tokio::test]
async fn a_suspended_job_waits_for_its_interaction() {
    for replacement in [None, Some(json!({ "answer": 42 }))] {
        let (_db, queue, admin) = setup().await;
        let charged = ChargedJob {
            job: plane_job().into(),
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
            PgJobQueue::end_interaction_in(tx, &interaction, &answered(), Vec::new(), Vec::new())
                .await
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
        PgJobQueue::end_interaction_in(tx, &interaction, &answered(), Vec::new(), Vec::new()).await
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
        job: keyed.clone().into(),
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
            let jobs = vec![plane_job().into()];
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
            jobs: vec![
                runner_job(JobKind::Plan).into(),
                runner_job(JobKind::Plan).into(),
            ],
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
            PgJobQueue::delete_unleased_in(tx, &replaced, &withdraw(Extent::Run)).await?;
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
            jobs: vec![runner_job(JobKind::Implement).into()],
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
        assert_ne!(table(tx.client().raw(), "priority_share").await, share);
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
            jobs: vec![runner_job(JobKind::Plan).into()],
            ..Successors::default()
        };
        let session = Some(continue_for(OTHER_SESSION));
        let ended =
            PgJobQueue::end_leased_in(tx, &fence, SUCCEEDED, &Value::Null, successors, session)
                .await;
        assert_eq!(
            world(tx.client().raw()).await,
            before,
            "refused before any write"
        );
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
            affinity_grace: AffinityGraces::default(),
        })
        .await
        .expect("the queue answers")
        .capacity_raised;
    assert_eq!(raised.len(), 2, "no runner fits either job");
    assert_eq!(table(&admin, "jobs").await.len(), 4);

    let absent = JobId("999999".to_owned());
    run(&queue, async |tx| {
        PgJobQueue::delete_unleased_in(tx, &[deleted.clone(), absent], &withdraw(Extent::Run)).await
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
        let deleted =
            PgJobQueue::delete_unleased_in(tx, &[unleased, leased.clone()], &withdraw(Extent::Run))
                .await;
        assert_eq!(
            world(tx.client().raw()).await,
            before,
            "refused before any write"
        );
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
                PgJobQueue::end_unleased_in(tx, job, vec![plane_job().into()], Vec::new()).await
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

/// A connection listening on `msw_jobs`, `msw_job_log` and `marker`, with the channel of each
/// notification, followed by its payload when it has one, on the receiver.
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
                let text = format!("{} {}", notification.channel(), notification.payload());
                let _ = heard.send(text.trim_end().to_owned());
            }
        }
    });
    client
        .batch_execute("LISTEN msw_jobs; LISTEN msw_job_log; LISTEN marker")
        .await
        .expect("the test database answers");
    (client, channels)
}

/// The notifications up to a marker sent now: notifications arrive in commit order.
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
            jobs: vec![runner_job(JobKind::Review).into()],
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

/// A person's answer.
fn answer() -> Answer {
    Answer {
        outcome: Some("chosen".to_owned()),
        answer: json!({ "choice": ["yes"] }),
        answerer: Answerer::Login {
            login: "ann".to_owned(),
            client: PersonClient::Tracker,
        },
        source_url: None,
    }
}

/// A `suspend` with a stale fence and a refused `answer` are answered as values, are rolled back
/// and wake no one; the job's own fence then suspends it, with a notification.
#[tokio::test]
async fn a_stale_suspend_and_a_refused_answer_wake_no_one() {
    let (db, queue, admin) = setup().await;
    let (id, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
    let blocked = insert(&queue, answer_job()).await;
    link(&queue, &blocked, &id).await;
    let blocked = interaction_of(&admin, &blocked).await;
    let checkpoint = CheckpointRef {
        wip_ref: "refs/wip/1".to_owned(),
        wip_commit: "c".to_owned(),
    };
    let (_listening, mut channels) = listener(&db).await;
    let before = world(&admin).await;
    let suspend = async |fence: &Fence| {
        queue
            .suspend(fence.clone(), Value::Null, Some(checkpoint.clone()))
            .await
            .expect("the queue answers")
    };

    let old = Fence {
        lease_epoch: LeaseEpoch(fence.lease_epoch.0 + 1),
        ..fence.clone()
    };
    assert_eq!(suspend(&old).await, Fenced::Stale);
    let refused = queue.answer(blocked, answer()).await;
    assert_eq!(
        refused.expect("the queue answers"),
        Answered::Refused(AnswerRefusal::Blocked)
    );
    assert_eq!(world(&admin).await, before);
    assert!(heard(&admin, &mut channels).await.is_empty());

    let suspended = SuspendedJob {
        job: id,
        waiting: false,
    };
    assert_eq!(suspend(&fence).await, Fenced::Accepted(suspended));
    assert_eq!(heard(&admin, &mut channels).await, ["msw_jobs"]);
}

/// Every interaction kind with a record that a work item may have: all but a notice, which never
/// has one (`notices_test.rs`).
fn recorded_kinds() -> impl Iterator<Item = InteractionKind> {
    specified::<InteractionKind>()
        .filter(|kind| Kind::Interaction(*kind).has_record() && *kind != InteractionKind::Notice)
}

/// An open question set or permission request of `kind` that `asker` asked.
fn asked(kind: InteractionKind, asker: &JobId) -> RecordedJob {
    let mut job = interaction(kind);
    if let Some(record) = &mut job.record {
        record.ask = Some(NewAsk {
            kind: AskKind::QuestionSet,
            job: asker.clone(),
            attempt: AttemptId("a".to_owned()),
            request_id: crate::watch::next_id(None).expect("an id").to_string(),
            agent: "planner".to_owned(),
            request: json!({ "questions": [] }),
        });
    }
    job
}

/// The job, ending and reason of every outcome, in order of job.
async fn outcomes(admin: &Client) -> Vec<(JobId, String, Option<String>)> {
    admin
        .query(
            "SELECT i.job_id, o.ending, o.reason FROM mintswarm.interaction_outcomes o \
             JOIN mintswarm.interactions i USING (interaction_id) ORDER BY i.job_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            let job: i64 = row.get(0);
            (JobId(job.to_string()), row.get(1), row.get(2))
        })
        .collect()
}

/// The outcome of `job` as [`outcomes`] gives a withdrawal for `reason`.
fn gone(job: &JobId, reason: &str) -> (JobId, String, Option<String>) {
    (job.clone(), "withdrawn".to_owned(), Some(reason.to_owned()))
}

/// The id of the record of `job`.
async fn interaction_of(admin: &Client, job: &JobId) -> InteractionId {
    let id: uuid::Uuid = admin
        .query_one(
            "SELECT interaction_id FROM mintswarm.interactions WHERE job_id = $1",
            &[&key(job)],
        )
        .await
        .expect("it has a record")
        .get(0);
    InteractionId(id.to_string())
}

/// Checks that every interaction has an outcome exactly when its job is gone, and that every live
/// interaction job but a `capacity` one has a record.
async fn check_records_match(admin: &Client) {
    let odd: Vec<i64> = admin
        .query(
            "SELECT i.job_id FROM mintswarm.interactions i \
             LEFT JOIN mintswarm.jobs j ON j.id = i.job_id \
             LEFT JOIN mintswarm.interaction_outcomes o USING (interaction_id) \
             WHERE (j.id IS NULL) <> (o.interaction_id IS NOT NULL) \
             UNION ALL \
             SELECT j.id FROM mintswarm.jobs j \
             WHERE j.kind LIKE 'INTERACTION_KIND_%' AND j.kind <> 'INTERACTION_KIND_CAPACITY' \
             AND NOT EXISTS (SELECT 1 FROM mintswarm.interactions i WHERE i.job_id = j.id)",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(odd.is_empty(), "{odd:?}");
}

/// `job` through each path that inserts: `insert`, `coalesce` under a key of its own, and the
/// successors of the leased job of `fence`.
async fn insert_every_way(
    queue: &PgJobQueue,
    fence: &Fence,
    job: &RecordedJob,
) -> [PgJobQueueError; 3] {
    let insert = queue.insert(vec![job.clone()], Vec::new()).await;
    let mut keyed = job.clone();
    keyed.job.coalesce_key = Some("its own".to_owned());
    let coalesce = queue.coalesce(keyed).await;
    let successors = Successors {
        jobs: vec![plane_job().into(), job.clone()],
        ..Successors::default()
    };
    let complete = queue
        .complete(fence.clone(), SUCCEEDED, Value::Null, successors, None)
        .await;
    [
        insert.expect_err("insert refuses"),
        coalesce.expect_err("coalesce refuses"),
        complete.expect_err("complete refuses"),
    ]
}

#[tokio::test]
async fn an_interaction_is_inserted_only_with_its_record() {
    let (_db, queue, admin) = setup().await;
    insert(&queue, plane_job()).await;
    let fence = take_one(&queue).await.fence;
    let before = world(&admin).await;

    for kind in recorded_kinds() {
        let mut bare = interaction(kind);
        bare.record = None;
        for error in insert_every_way(&queue, &fence, &bare).await {
            let missing =
                matches!(error, PgJobQueueError::MissingRecord(Kind::Interaction(k)) if k == kind);
            assert!(missing, "{kind}: {error:?}");
        }
    }
    let capacity = interaction(InteractionKind::Capacity).job;
    for job in [capacity.clone(), plane_job()] {
        let kind = job.kind;
        let record = Some(NewInteraction::default());
        for error in insert_every_way(&queue, &fence, &RecordedJob { job, record }).await {
            let unexpected = matches!(error, PgJobQueueError::UnexpectedRecord(k) if k == kind);
            assert!(unexpected, "{kind}: {error:?}");
        }
    }
    assert_eq!(world(&admin).await, before);
    insert(&queue, capacity).await;
    assert!(table(&admin, "interactions").await.is_empty());
}

/// The refusal of a coalesce does not depend on whether the key is held.
#[tokio::test]
async fn a_coalesce_without_its_record_is_refused_on_a_held_key_too() {
    let (_db, queue, admin) = setup().await;
    let mut keyed = answer_job();
    keyed.job.coalesce_key = Some("k".to_owned());
    insert(&queue, keyed.clone()).await;
    let before = world(&admin).await;
    let refused = queue.coalesce(keyed.job).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::MissingRecord(_))),
        "{refused:?}"
    );
    assert_eq!(world(&admin).await, before);
}

#[tokio::test]
async fn a_job_and_its_record_commit_together() {
    let (_db, queue, admin) = setup().await;
    let before = world(&admin).await;
    let given_up = run(&queue, async |tx| {
        PgJobQueue::insert_in(tx, vec![answer_job().into()], Vec::new()).await?;
        assert_eq!(table(tx.client().raw(), "interactions").await.len(), 1);
        Err::<(), _>(PgJobQueueError::OutOfRange("the caller's own".to_owned()))
    })
    .await;
    assert!(given_up.is_err());
    assert_eq!(world(&admin).await, before);

    insert(&queue, answer_job()).await;
    assert_eq!(table(&admin, "jobs").await.len(), 1);
    assert_eq!(table(&admin, "interactions").await.len(), 1);
    check_records_match(&admin).await;
}

/// A job with an interaction of each recorded kind behind it, ended through each path that
/// deletes a job.
#[tokio::test]
async fn every_path_that_deletes_an_interaction_writes_its_outcome() {
    for path in ["end_leased_in", "end_interaction_in", "delete", "delete_in"] {
        let (_db, queue, admin) = setup().await;
        let job = insert(&queue, plane_job()).await;
        let fence = take_one(&queue).await.fence;
        let mut blockers = Vec::new();
        for kind in recorded_kinds() {
            let blocker = insert(&queue, interaction(kind)).await;
            link(&queue, &job, &blocker).await;
            blockers.push(blocker);
        }
        check_records_match(&admin).await;
        let every = recorded_kinds().count();
        let ended = match path {
            "end_leased_in" => {
                let ended = run(&queue, async |tx| {
                    let none = Successors::default();
                    PgJobQueue::end_leased_in(tx, &fence, SUCCEEDED, &Value::Null, none, None).await
                })
                .await
                .expect("the job ends");
                assert_eq!(ended.withdrawn().len(), every - 2);
                every - 2
            }
            "end_interaction_in" => {
                for blocker in &blockers {
                    end_interaction(&queue, blocker, &answered())
                        .await
                        .expect("the interaction ends");
                    check_records_match(&admin).await;
                }
                every
            }
            "delete" => {
                let ended = queue.delete(vec![job], withdraw(Extent::Item)).await;
                assert_eq!(jobs_of(&ended.expect("the job is deleted")), blockers);
                every
            }
            _ => {
                let failure = AttemptOutcomeKind::Failed;
                let failed = queue.fail(fence, failure, Value::Null, RETRIES).await;
                failed.expect("the lease ends");
                let ended = run(&queue, async |tx| {
                    PgJobQueue::delete_unleased_in(tx, &[job], &withdraw(Extent::Item)).await
                })
                .await;
                assert_eq!(jobs_of(&ended.expect("the job is deleted")), blockers);
                every
            }
        };
        assert_eq!(outcomes(&admin).await.len(), ended, "{path}");
        check_records_match(&admin).await;
    }
}

/// Ends the interaction of `job` with `outcome` and no successors.
async fn end_interaction(
    queue: &PgJobQueue,
    job: &JobId,
    outcome: &InteractionOutcome,
) -> Result<EndedWait, PgJobQueueError> {
    run(queue, async |tx| {
        PgJobQueue::end_interaction_in(tx, job, outcome, Vec::new(), Vec::new()).await
    })
    .await
}

/// An offered take and an assigner pass delete only `capacity` jobs, which have no outcome.
#[tokio::test]
async fn a_capacity_job_goes_without_an_outcome() {
    let (_db, queue, admin) = setup().await;
    let offered = insert(&queue, runner_job(JobKind::Plan)).await;
    let assigned = insert(&queue, runner_job(JobKind::Plan)).await;
    let settings_of_pass = AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: LEASE,
        retries: settings(),
        affinity_grace: AffinityGraces::default(),
    };
    let pass = queue.assign(settings_of_pass.clone()).await;
    assert_eq!(pass.expect("the queue answers").capacity_raised.len(), 2);

    let session = Holder::Session(ConsoleSessionId(SESSION.to_owned()));
    let taken = queue
        .take_offered(offered, session, LEASE, settings())
        .await;
    let taken = taken.expect("the queue answers");
    assert!(matches!(taken, OfferTake::Granted(_)), "{taken:?}");
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.runners \
             (runner_id, project_id, connected_instance, state, mode, workers_total, \
              workers_free, public_key, capabilities) \
             VALUES ('r1', '{PROJECT}', 'i1', 'online', 'worker', 1, 1, \
              decode(repeat('ab', 32), 'hex'), \
              '{{\"harnesses\": [{{\"id\": \"claude\", \"version\": \"1\", \"models\": []}}]}}')"
        ))
        .await
        .expect("the runner is stored");
    let pass = queue.assign(settings_of_pass).await;
    let pass = pass.expect("the queue answers");
    assert_eq!(pass.capacity_deleted.len(), 1, "{pass:?}");
    assert_eq!(pass.assigned[0].job, assigned);

    assert_eq!(table(&admin, "jobs").await.len(), 2);
    assert!(table(&admin, "interactions").await.is_empty());
    assert!(outcomes(&admin).await.is_empty());
    assert!(table(&admin, "job_log").await.is_empty());
}

#[tokio::test]
async fn a_missing_ending_or_reason_is_refused() {
    let (_db, queue, admin) = setup().await;
    let question = insert(&queue, answer_job()).await;
    let plain = insert(&queue, plane_job()).await;
    let leased = insert(&queue, {
        let mut job = answer_job();
        job.job.executor = Executor::Plane;
        job.job.priority = 1;
        job
    })
    .await;
    let mut taken = take(&queue).await;
    let leased_fence = taken.remove(0).fence;
    let plain_fence = taken.remove(0).fence;
    let failed = queue.fail(
        plain_fence,
        AttemptOutcomeKind::Failed,
        Value::Null,
        RETRIES,
    );
    failed.await.expect("the lease ends");
    let before = world(&admin).await;

    let successors = || Successors {
        jobs: vec![plane_job().into()],
        ..Successors::default()
    };
    let ended = run(&queue, async |tx| {
        PgJobQueue::end_leased_in(
            tx,
            &leased_fence,
            SUCCEEDED,
            &Value::Null,
            successors(),
            None,
        )
        .await
    })
    .await;
    assert_eq!(refusal(ended), JobRefusal::NoEnding(leased.clone()));
    let completed = queue
        .complete(leased_fence, SUCCEEDED, Value::Null, successors(), None)
        .await;
    assert_eq!(refusal(completed), JobRefusal::NoEnding(leased));
    let ended = run(&queue, async |tx| {
        PgJobQueue::end_unleased_in(tx, &question, vec![plane_job().into()], Vec::new()).await
    })
    .await;
    assert_eq!(refusal(ended), JobRefusal::NoEnding(question.clone()));

    for ending in [DeletionReason::Deadline, DeletionReason::Withdrawn] {
        for reason in ["", "  "] {
            let rule = EndingRule {
                ending,
                reason: reason.to_owned(),
                extent: Extent::Item,
            };
            let deleted = queue.delete(vec![question.clone()], rule.clone()).await;
            assert_eq!(refusal(deleted), JobRefusal::NoReason);
            let deleted = run(&queue, async |tx| {
                PgJobQueue::delete_unleased_in(tx, std::slice::from_ref(&question), &rule).await
            })
            .await;
            assert_eq!(refusal(deleted), JobRefusal::NoReason);
        }
        let outcome = InteractionOutcome::of(ending.into());
        let ended = end_interaction(&queue, &question, &outcome).await;
        assert_eq!(refusal(ended), JobRefusal::NoReason);
    }
    let ended = end_interaction(&queue, &plain, &answered()).await;
    assert_eq!(refusal(ended), JobRefusal::NoRecord(plain));
    assert_eq!(world(&admin).await, before);
}

/// The interactions behind a job: a question with another one behind it, and behind that an
/// escalation, and an escalation and a `cancelled` interaction of the job's own.
struct Behind {
    job: JobId,
    question: JobId,
    second: JobId,
    stay: [JobId; 3],
}

impl Behind {
    async fn insert(queue: &PgJobQueue, job: RecordedJob) -> Self {
        let job = insert(queue, job).await;
        let question = insert(queue, answer_job()).await;
        let second = insert(queue, interaction(InteractionKind::Permission)).await;
        let stay = [
            insert(queue, interaction(InteractionKind::Escalation)).await,
            insert(queue, interaction(InteractionKind::Cancelled)).await,
            insert(queue, interaction(InteractionKind::Escalation)).await,
        ];
        link(queue, &job, &question).await;
        link(queue, &question, &second).await;
        link(queue, &job, &stay[0]).await;
        link(queue, &job, &stay[1]).await;
        link(queue, &second, &stay[2]).await;
        Self {
            job,
            question,
            second,
            stay,
        }
    }
}

/// Deletes `jobs` through `JobQueue::delete`, or through `delete_unleased_in` when `composed`.
async fn delete(
    queue: &PgJobQueue,
    composed: bool,
    jobs: Vec<JobId>,
    rule: EndingRule,
) -> Vec<JobId> {
    let ended = if composed {
        run(queue, async |tx| {
            PgJobQueue::delete_unleased_in(tx, &jobs, &rule).await
        })
        .await
    } else {
        queue.delete(jobs, rule).await
    };
    jobs_of(&ended.expect("the jobs are deleted"))
}

#[tokio::test]
async fn a_deletion_withdraws_what_blocks_the_jobs() {
    for composed in [false, true] {
        for name_them in [false, true] {
            // Inside a run, what outlives it stays, also when the caller names it.
            let (_db, queue, admin) = setup().await;
            let behind = Behind::insert(&queue, plane_job().into()).await;
            let dependant = insert(&queue, plane_job()).await;
            link(&queue, &dependant, &behind.question).await;
            let mut jobs = vec![behind.job.clone()];
            if name_them {
                jobs.extend(behind.stay.clone());
            }
            let ended = delete(&queue, composed, jobs.clone(), withdraw(Extent::Run)).await;
            let both = [behind.question.clone(), behind.second.clone()];
            assert_eq!(ended, both);
            assert_eq!(outcomes(&admin).await, both.map(|job| gone(&job, REASON)));
            assert_eq!(read(&queue, &behind.job).await, None);
            for stays in &behind.stay {
                assert!(read(&queue, stays).await.is_some());
            }
            assert_eq!(take_one(&queue).await.job.id, dependant);
            check_records_match(&admin).await;

            // On the whole item, they go as well.
            let (_db, queue, admin) = setup().await;
            let behind = Behind::insert(&queue, plane_job().into()).await;
            let mut jobs = vec![behind.job.clone()];
            if name_them {
                jobs.extend(behind.stay.clone());
            }
            let ended = delete(&queue, composed, jobs, withdraw(Extent::Item)).await;
            assert_eq!(ended.len(), 5);
            assert!(table(&admin, "jobs").await.is_empty());
            assert_eq!(outcomes(&admin).await.len(), 5);
            check_records_match(&admin).await;
        }
    }
}

/// Only an interaction the caller names gets the rule's ending; what goes along is withdrawn.
#[tokio::test]
async fn a_deadline_is_recorded_only_for_the_named_interaction() {
    for composed in [false, true] {
        let (_db, queue, admin) = setup().await;
        let behind = Behind::insert(&queue, interaction(InteractionKind::HumanCall)).await;
        let rule = EndingRule {
            ending: DeletionReason::Deadline,
            reason: "the reminder step fired".to_owned(),
            extent: Extent::Run,
        };
        let reason = rule.reason.clone();
        let ended = delete(&queue, composed, vec![behind.job.clone()], rule).await;
        let expected = [&behind.job, &behind.question, &behind.second];
        assert_eq!(ended, expected.map(Clone::clone));
        let deadline = (
            behind.job.clone(),
            "deadline".to_owned(),
            Some(reason.clone()),
        );
        assert_eq!(
            outcomes(&admin).await,
            [
                deadline,
                gone(&behind.question, &reason),
                gone(&behind.second, &reason)
            ]
        );
        check_records_match(&admin).await;
    }
}

/// A leased job that asked a question set, a permission request and two assumptions, all open
/// and, but for the second assumption, blocking the item's `release`.
struct Asker {
    job: JobId,
    fence: Fence,
    release: JobId,
    sets: [JobId; 2],
    assumptions: [JobId; 2],
}

impl Asker {
    async fn insert(queue: &PgJobQueue, coalesce_key: Option<&str>) -> Self {
        let keyed = NewJob {
            coalesce_key: coalesce_key.map(str::to_owned),
            ..plane_job()
        };
        let job = insert(queue, keyed).await;
        let fence = take_one(queue).await.fence;
        let release = insert(
            queue,
            self::job(Kind::Job(JobKind::Release), Executor::Plane),
        )
        .await;
        link(queue, &release, &job).await;
        let question = insert(queue, asked(InteractionKind::Answer, &job)).await;
        let permission = insert(queue, asked(InteractionKind::Permission, &job)).await;
        for set in [&question, &permission] {
            link(queue, &job, set).await;
            link(queue, &release, set).await;
        }
        let assumptions = [
            insert(queue, asked(InteractionKind::Assumption, &job)).await,
            insert(queue, asked(InteractionKind::Assumption, &job)).await,
        ];
        link(queue, &release, &assumptions[0]).await;
        Self {
            job,
            fence,
            release,
            sets: [question, permission],
            assumptions,
        }
    }

    /// The jobs that block the item's `release`.
    async fn blockers_of_release(&self, queue: &PgJobQueue) -> Vec<JobId> {
        let listed = queue.jobs(&JobSelect::One(key(&self.release))).await;
        listed.expect("the queue answers").rows.remove(0).blocked_by
    }
}

#[tokio::test]
async fn a_normal_end_withdraws_what_the_job_asked() {
    let (_db, queue, admin) = setup().await;
    let asker = Asker::insert(&queue, None).await;

    let (successor, withdrawn) = run(&queue, async |tx| {
        let successors = Successors {
            jobs: vec![asked(InteractionKind::Answer, &asker.job)],
            ..Successors::default()
        };
        let ended =
            PgJobQueue::end_leased_in(tx, &asker.fence, SUCCEEDED, &Value::Null, successors, None)
                .await?;
        Ok((ended.successors()[0].clone(), jobs_of(ended.withdrawn())))
    })
    .await
    .expect("the job ends");

    assert_eq!(withdrawn, asker.sets);
    let reason = "the job has ended";
    assert_eq!(
        outcomes(&admin).await,
        asker.sets.clone().map(|set| gone(&set, reason))
    );
    assert_eq!(read(&queue, &asker.job).await, None);
    assert_eq!(
        asker.blockers_of_release(&queue).await,
        [asker.assumptions[0].clone()]
    );
    for open in asker.assumptions.iter().chain([&successor]) {
        assert!(read(&queue, open).await.is_some(), "{open:?} stays open");
    }
    check_records_match(&admin).await;
}

#[tokio::test]
async fn a_reopened_job_does_not_wait_for_its_old_question() {
    for rerun in [true, false] {
        let (_db, queue, admin) = setup().await;
        let asker = Asker::insert(&queue, Some("k")).await;
        // A runner job that only the question blocks: the withdrawal frees it.
        let freed = insert(&queue, runner_job(JobKind::Plan)).await;
        link(&queue, &freed, &asker.sets[0]).await;
        admin
            .execute(
                "UPDATE mintswarm.jobs SET lease_holder = $2 WHERE id = $1",
                &[&key(&asker.job), &format!("session:{SESSION}")],
            )
            .await
            .expect("the session holds it");
        let mut successors = Successors::default();
        if rerun {
            let again = NewJob {
                coalesce_key: Some("k".to_owned()),
                ..plane_job()
            };
            let merged = queue.coalesce(again).await.expect("the queue answers");
            assert_eq!(merged, Coalesced::Rerun(asker.job.clone()));
        } else {
            successors.repeat_after = Some(Duration::ZERO);
        }

        let completed = queue
            .complete(
                asker.fence.clone(),
                SUCCEEDED,
                Value::Null,
                successors,
                Some(continue_for(SESSION)),
            )
            .await
            .expect("the queue answers");

        let Fenced::Accepted(completed) = completed else {
            panic!("the lease is the session's");
        };
        assert!(completed.continued.is_empty(), "{completed:?}");
        assert_eq!(
            outcomes(&admin).await,
            asker
                .sets
                .clone()
                .map(|set| gone(&set, "the job has ended"))
        );
        let job = read(&queue, &asker.job).await.expect("it is re-opened");
        assert_eq!(job.status, JobStatus::Open);
        for assumption in &asker.assumptions {
            assert!(read(&queue, assumption).await.is_some());
        }
        assert_eq!(
            take_one(&queue).await.job.id,
            asker.job,
            "nothing blocks it"
        );
        check_records_match(&admin).await;
    }
}

/// With a deleted job, a job the withdrawal frees is a candidate for the continued grants.
#[tokio::test]
async fn a_job_a_withdrawal_frees_is_continued() {
    let (_db, queue, admin) = setup().await;
    let (job, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
    let question = insert(&queue, asked(InteractionKind::Answer, &job)).await;
    let freed = insert(&queue, runner_job(JobKind::Review)).await;
    link(&queue, &freed, &question).await;
    let none = Successors::default();
    let session = Some(continue_for(SESSION));
    let completed = queue
        .complete(fence, SUCCEEDED, Value::Null, none, session)
        .await
        .expect("the queue answers");
    let Fenced::Accepted(completed) = completed else {
        panic!("the lease is the session's");
    };
    let continued: Vec<JobId> = completed
        .continued
        .into_iter()
        .map(|taken| taken.job.id)
        .collect();
    assert_eq!(continued, [freed]);
}

#[tokio::test]
async fn a_failed_or_lapsed_attempt_keeps_its_question() {
    for lapsed in [false, true] {
        let (_db, queue, admin) = setup().await;
        let asker = Asker::insert(&queue, None).await;
        if lapsed {
            admin
                .batch_execute(
                    "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
                     WHERE status = 'JOB_STATUS_LEASED'",
                )
                .await
                .expect("the lease lapses");
            let expired = queue.expire(settings()).await.expect("the queue answers");
            assert_eq!(expired.len(), 1);
        } else {
            let failure = AttemptOutcomeKind::Failed;
            let failed = queue.fail(asker.fence.clone(), failure, Value::Null, RETRIES);
            failed.await.expect("the queue answers");
        }

        assert!(read(&queue, &asker.job).await.is_some());
        assert!(outcomes(&admin).await.is_empty());
        for set in &asker.sets {
            assert!(read(&queue, set).await.is_some());
            assert!(take(&queue).await.is_empty(), "the question blocks it");
            end_interaction(&queue, set, &answered())
                .await
                .expect("the question is answered");
        }
        assert_eq!(take_one(&queue).await.job.id, asker.job);
        check_records_match(&admin).await;
    }
}

#[tokio::test]
async fn an_escalation_reads_back_from_its_record_and_its_payload() {
    let (_db, queue, _admin) = setup().await;
    let escalated = EscalationPayload {
        cause: EscalationCause::GateCap,
        resume: Kind::Job(JobKind::Implement),
    };
    let escalation = |escalated: EscalationPayload| {
        let mut job = interaction(InteractionKind::Escalation);
        job.job.payload = escalated.payload();
        job.job.coalesce_key = Some("escalation".to_owned());
        job.record = Some(NewInteraction {
            subject: escalated.subject(),
            ..NewInteraction::default()
        });
        job
    };
    let id = insert(&queue, escalation(escalated)).await;
    let read_back = async |job: &JobId| {
        run(&queue, async |tx| PgJobQueue::escalation_in(tx, job).await)
            .await
            .expect("the queue answers")
    };
    assert_eq!(read_back(&id).await, Some(escalated));

    // A later escalation under the key changes neither part.
    let other = EscalationPayload {
        cause: EscalationCause::ReviewCap,
        resume: Kind::Job(JobKind::Address),
    };
    let merged = queue.coalesce(escalation(other)).await;
    let merged = merged.expect("the queue answers");
    assert_eq!(merged, Coalesced::Merged(id.clone()));
    assert_eq!(read_back(&id).await, Some(escalated));
    let stored = read(&queue, &id).await.expect("it is open");
    assert_eq!(stored.payload, escalated.payload());

    let mut no_cause = interaction(InteractionKind::Escalation);
    no_cause.job.payload = escalated.payload();
    let no_cause = insert(&queue, no_cause).await;
    let question = insert(&queue, answer_job()).await;
    for none in [
        no_cause,
        question,
        JobId("999999".into()),
        JobId("x".into()),
    ] {
        assert_eq!(read_back(&none).await, None, "{none:?}");
    }
}

#[tokio::test]
async fn an_emptied_work_item_closes_its_assumptions() {
    let (_db, queue, admin) = setup().await;
    let on = |issue: u64, mut job: RecordedJob| {
        job.job.scope = NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        });
        job
    };
    let mut jobs = Vec::new();
    for issue in [1, 2] {
        for kind in [
            InteractionKind::Assumption,
            InteractionKind::Assumption,
            InteractionKind::Answer,
        ] {
            jobs.push(insert(&queue, on(issue, interaction(kind))).await);
        }
    }
    let last = insert(&queue, on(1, plane_job().into())).await;
    admin
        .execute(
            "UPDATE mintswarm.interactions SET closed_at = 'epoch' WHERE job_id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("an approval closed it");
    let closed = async || -> Vec<bool> {
        admin
            .query(
                "SELECT closed_at IS NOT NULL FROM mintswarm.interactions ORDER BY job_id",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| row.get(0))
            .collect()
    };

    delete(&queue, true, jobs[..3].to_vec(), withdraw(Extent::Item)).await;
    let only_the_first = [true, false, false, false, false, false];
    assert_eq!(closed().await, only_the_first, "the item still has a job");
    delete(&queue, true, vec![last], withdraw(Extent::Item)).await;
    assert_eq!(closed().await, [true, true, false, false, false, false]);
    let kept: bool = admin
        .query_one(
            "SELECT closed_at = 'epoch' FROM mintswarm.interactions WHERE job_id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert!(kept, "an earlier time stays");
}

/// An observed ending keeps every part it is given, whatever the interaction: open, held, an
/// escalation, or a `cancelled` one, each with an escalation and a question behind it.
#[tokio::test]
async fn an_observed_ending_is_stored_whole() {
    let observed = InteractionOutcome {
        ending: InteractionEnding::Observed,
        outcome: Some("approved".to_owned()),
        answer: json!({ "state": "APPROVED" }),
        reason: None,
        identity: Some(IdentityId("identity-1".to_owned())),
        login: Some("ann".to_owned()),
        client: Some(PersonClient::Tracker),
        source_url: Some("https://example.test/pull/1#review".to_owned()),
    };
    for (kind, held) in [
        (InteractionKind::ReviewPr, false),
        (InteractionKind::ReviewPr, true),
        (InteractionKind::Escalation, false),
        (InteractionKind::Cancelled, false),
    ] {
        let (_db, queue, admin) = setup().await;
        let behind = Behind::insert(&queue, interaction(kind)).await;
        if held {
            admin
                .execute(
                    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
                    &[&key(&behind.job)],
                )
                .await
                .expect("the interaction is held");
        }
        let id = interaction_of(&admin, &behind.job).await;
        let open = queue.interaction(&id).await.expect("the queue answers");
        let open = open.expect("a record");
        assert_eq!(open.ended, None);

        let ended = end_interaction(&queue, &behind.job, &observed).await;
        let ended = ended.expect("the interaction ends");

        assert_eq!(
            jobs_of(&ended.withdrawn),
            [behind.question.clone(), behind.second.clone()]
        );
        assert_eq!(read(&queue, &behind.job).await, None);
        for stays in &behind.stay {
            assert!(read(&queue, stays).await.is_some());
        }
        let mut record = queue
            .interaction(&id)
            .await
            .expect("the queue answers")
            .expect("the record stays");
        let (_, outcome) = record.ended.take().expect("it has ended");
        assert_eq!(outcome, observed);
        assert_eq!(record, open);
        let reason = "the interaction it blocked has ended";
        assert_eq!(
            outcomes(&admin).await[1..],
            [gone(&behind.question, reason), gone(&behind.second, reason)]
        );
        check_records_match(&admin).await;
    }
}

/// Answers the interaction `id` in the caller's transaction, with one plane job as its
/// successor.
async fn answer_with_successor(
    tx: &LockedTx,
    id: &InteractionId,
) -> Result<AnsweredWait, PgJobQueueError> {
    let jobs = vec![plane_job().into()];
    match PgJobQueue::answer_in(
        tx,
        id,
        answer(),
        InteractionEnding::Answered,
        jobs,
        Vec::new(),
    )
    .await?
    {
        Answered::Accepted(wait) => Ok(wait),
        Answered::Refused(refusal) => panic!("not answered: {refusal:?}"),
    }
}

#[tokio::test]
async fn an_answer_commits_or_rolls_back_whole() {
    for kind in recorded_kinds() {
        let (_db, queue, admin) = setup().await;
        let job = insert(&queue, interaction(kind)).await;
        let id = interaction_of(&admin, &job).await;
        let before = world(&admin).await;

        let given_up = run(&queue, async |tx| {
            answer_with_successor(tx, &id).await?;
            Err::<(), _>(PgJobQueueError::OutOfRange("the caller's own".to_owned()))
        })
        .await;

        assert!(given_up.is_err());
        assert_eq!(world(&admin).await, before, "{kind:?}");
        assert!(read(&queue, &job).await.is_some());

        let wait = run(&queue, async |tx| answer_with_successor(tx, &id).await)
            .await
            .expect("the answer commits");

        let ended = EndedInteraction {
            interaction: id.clone(),
            job: job.clone(),
            kind,
        };
        assert_eq!(wait.ended, ended);
        assert_eq!(read(&queue, &job).await, None);
        assert_eq!(
            outcomes(&admin).await,
            [(job, "answered".to_owned(), None)],
            "{kind:?}"
        );
        assert_eq!(wait.successors, [take_one(&queue).await.job.id]);
        check_records_match(&admin).await;
    }
}

/// A human call answered with the ending `observed`, as a review seen on the tracker ends it,
/// keeps that ending and the answer's parts in its outcome row.
#[tokio::test]
async fn an_answer_ends_as_the_ending_given() {
    let (_db, queue, admin) = setup().await;
    let job = insert(&queue, interaction(InteractionKind::HumanCall)).await;
    let id = interaction_of(&admin, &job).await;
    let review = Answer {
        source_url: Some("https://example.test/pull/1#pullrequestreview-1".to_owned()),
        ..answer()
    };

    let answered = run(&queue, async |tx| {
        let ending = InteractionEnding::Observed;
        PgJobQueue::answer_in(tx, &id, review, ending, Vec::new(), Vec::new()).await
    })
    .await
    .expect("the answer commits");

    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
    assert_eq!(read(&queue, &job).await, None);
    assert_eq!(outcomes(&admin).await, [(job, "observed".to_owned(), None)]);
    let (_, outcome) = queue
        .interaction(&id)
        .await
        .expect("the queue answers")
        .expect("the record stays")
        .ended
        .expect("it has ended");
    assert_eq!(outcome.login.as_deref(), Some("ann"));
    assert_eq!(outcome.client, Some(PersonClient::Tracker));
    assert_eq!(
        outcome.source_url.as_deref(),
        Some("https://example.test/pull/1#pullrequestreview-1")
    );
    check_records_match(&admin).await;
}

/// An answer given any ending other than `answered` or `observed` is refused before it writes.
#[tokio::test]
async fn an_answer_refuses_another_ending() {
    let (_db, queue, admin) = setup().await;
    let job = insert(&queue, interaction(InteractionKind::HumanCall)).await;
    let id = interaction_of(&admin, &job).await;
    let before = world(&admin).await;

    for ending in [
        InteractionEnding::Deadline,
        InteractionEnding::Closed,
        InteractionEnding::Withdrawn,
    ] {
        let refused = run(&queue, async |tx| {
            PgJobQueue::answer_in(tx, &id, answer(), ending, Vec::new(), Vec::new()).await
        })
        .await;

        assert_eq!(refusal(refused), JobRefusal::AnswerEnding(ending));
        assert_eq!(world(&admin).await, before, "{ending:?}");
    }
    assert!(read(&queue, &job).await.is_some());
}

/// An answered escalation leaves its exhausted job exhausted, and an answered `cancelled`
/// interaction its cancelled job cancelled. Only the caller's own re-opening brings a job back.
#[tokio::test]
async fn an_answer_reopens_nothing_behind_an_escalation() {
    for reopens in [false, true] {
        let (_db, queue, admin) = setup().await;
        let charged = ChargedJob {
            job: plane_job().into(),
            attempts: RETRIES.max_attempts - 1,
        };
        let id = insert(&queue, charged).await;
        let fence = take_one(&queue).await.fence;
        let failed = queue
            .fail(fence, AttemptOutcomeKind::Failed, Value::Null, RETRIES)
            .await
            .expect("the queue answers");
        assert_eq!(failed, Fenced::Accepted(RetryDecision::Escalate));
        let escalation = insert(&queue, interaction(InteractionKind::Escalation)).await;
        link(&queue, &id, &escalation).await;
        let escalation = interaction_of(&admin, &escalation).await;

        run(&queue, async |tx| {
            let (jobs, edges) = (Vec::new(), Vec::new());
            let answered = PgJobQueue::answer_in(
                tx,
                &escalation,
                answer(),
                InteractionEnding::Answered,
                jobs,
                edges,
            )
            .await?;
            assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
            if reopens {
                PgJobQueue::reopen_in(tx, &id, Attempts::Reset).await?;
            }
            Ok(())
        })
        .await
        .expect("the answer commits");

        if reopens {
            assert_eq!(take_one(&queue).await.job.id, id);
        } else {
            let job = read(&queue, &id).await.expect("it is kept");
            assert_eq!(job.attempts, RETRIES.max_attempts);
            assert!(take(&queue).await.is_empty(), "it stays exhausted");
        }
    }

    let (_db, queue, admin) = setup().await;
    let id = insert(&queue, plane_job()).await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .expect("the job is cancelled");
    let cancelled = insert(&queue, interaction(InteractionKind::Cancelled)).await;
    link(&queue, &id, &cancelled).await;
    let cancelled = interaction_of(&admin, &cancelled).await;
    let answered = queue.answer(cancelled, answer()).await;
    let answered = answered.expect("the queue answers");
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
    let job = read(&queue, &id).await.expect("it is kept");
    assert_eq!(job.status, JobStatus::Cancelled);
}

/// The job and kind of every job-log row in `item_seq` order, which are then deleted, so the next
/// call gives only newer ones.
async fn new_rows(admin: &Client) -> Vec<(JobId, String)> {
    let rows = admin
        .query(
            "SELECT job_id, kind FROM mintswarm.job_log ORDER BY item_seq",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            let job: i64 = row.get(0);
            (JobId(job.to_string()), row.get(1))
        })
        .collect();
    admin
        .batch_execute("DELETE FROM mintswarm.job_log")
        .await
        .expect("the test database answers");
    rows
}

/// The row [`new_rows`] gives for the interaction of `job` that has opened.
fn opened(job: &JobId) -> (JobId, String) {
    (job.clone(), "interaction_opened".to_owned())
}

/// The row [`new_rows`] gives for the interaction of `job` that lost its last blocker.
fn unblocked(job: &JobId) -> (JobId, String) {
    (job.clone(), "interaction_unblocked".to_owned())
}

/// The row [`new_rows`] gives for the interaction of `job` that has ended.
fn over(job: &JobId) -> (JobId, String) {
    (job.clone(), "interaction_ended".to_owned())
}

#[tokio::test]
async fn each_ending_logs_one_opened_and_one_ended_row() {
    let (_db, queue, admin) = setup().await;
    for ending in [
        InteractionEnding::Answered,
        InteractionEnding::Deadline,
        InteractionEnding::Observed,
        InteractionEnding::Closed,
        InteractionEnding::Withdrawn,
    ] {
        let job = insert(&queue, answer_job()).await;
        assert_eq!(new_rows(&admin).await, [opened(&job)]);
        let outcome = InteractionOutcome {
            reason: ending.needs_reason().then(|| REASON.to_owned()),
            ..InteractionOutcome::of(ending)
        };
        end_interaction(&queue, &job, &outcome)
            .await
            .expect("the interaction ends");
        assert_eq!(new_rows(&admin).await, [over(&job)], "{ending:?}");
    }
    for ending in [DeletionReason::Deadline, DeletionReason::Withdrawn] {
        for composed in [false, true] {
            let job = insert(&queue, answer_job()).await;
            let rule = EndingRule {
                ending,
                ..withdraw(Extent::Item)
            };
            delete(&queue, composed, vec![job.clone()], rule).await;
            assert_eq!(new_rows(&admin).await, [opened(&job), over(&job)]);
        }
    }
}

/// A job that ends normally logs the end of each interaction it withdraws, whether the job is
/// deleted or re-opened.
#[tokio::test]
async fn a_normal_end_logs_the_withdrawals() {
    for repeat_after in [None, Some(Duration::ZERO)] {
        let (_db, queue, admin) = setup().await;
        let asker = Asker::insert(&queue, None).await;
        let asked = asker.sets.iter().chain(&asker.assumptions).map(opened);
        assert_eq!(new_rows(&admin).await, asked.collect::<Vec<_>>());
        let successors = Successors {
            repeat_after,
            ..Successors::default()
        };
        let ended = queue
            .complete(asker.fence, SUCCEEDED, Value::Null, successors, None)
            .await
            .expect("the queue answers");
        assert!(matches!(ended, Fenced::Accepted(_)), "{ended:?}");
        assert_eq!(new_rows(&admin).await, asker.sets.each_ref().map(over));
    }
}

#[tokio::test]
async fn the_last_blocker_logs_one_unblocked_row() {
    for path in ["delete", "delete_unleased_in", "complete", "unlink"] {
        for held in [false, true] {
            let (_db, queue, admin) = setup().await;
            let waiting = insert(&queue, answer_job()).await;
            let blockers = [
                insert(&queue, plane_job()).await,
                insert(&queue, plane_job()).await,
            ];
            for blocker in &blockers {
                link(&queue, &waiting, blocker).await;
            }
            if held {
                admin
                    .execute(
                        "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
                        &[&key(&waiting)],
                    )
                    .await
                    .expect("the interaction is held");
            }
            let mut taken = if path == "complete" {
                take(&queue).await
            } else {
                Vec::new()
            };
            assert_eq!(new_rows(&admin).await, [opened(&waiting)]);

            for (blocker, rows) in blockers.iter().zip([vec![], vec![unblocked(&waiting)]]) {
                match path {
                    "unlink" => queue
                        .unlink(waiting.clone(), blocker.clone())
                        .await
                        .expect("the edge goes"),
                    "complete" => {
                        let at = taken.iter().position(|taken| taken.job.id == *blocker);
                        let fence = taken.remove(at.expect("it is leased")).fence;
                        let none = Successors::default();
                        queue
                            .complete(fence, SUCCEEDED, Value::Null, none, None)
                            .await
                            .expect("the job ends");
                    }
                    _ => {
                        let composed = path == "delete_unleased_in";
                        let rule = withdraw(Extent::Item);
                        delete(&queue, composed, vec![blocker.clone()], rule).await;
                    }
                }
                assert_eq!(new_rows(&admin).await, rows, "{path}, held: {held}");
            }
            queue
                .unlink(waiting.clone(), blockers[1].clone())
                .await
                .expect("an absent edge is ignored");
            assert!(new_rows(&admin).await.is_empty());
        }
    }
}

#[tokio::test]
async fn an_interaction_that_ends_with_its_blocker_is_not_unblocked() {
    for composed in [false, true] {
        let (_db, queue, admin) = setup().await;
        let blocker = insert(&queue, plane_job()).await;
        let waiting = insert(&queue, answer_job()).await;
        link(&queue, &waiting, &blocker).await;
        new_rows(&admin).await;
        run(&queue, async |tx| {
            let rule = withdraw(Extent::Item);
            if composed {
                PgJobQueue::delete_unleased_in(tx, &[blocker], &rule).await?;
                let (jobs, edges) = (Vec::new(), Vec::new());
                PgJobQueue::end_interaction_in(tx, &waiting, &answered(), jobs, edges).await?;
            } else {
                let both = [blocker, waiting.clone()];
                PgJobQueue::delete_unleased_in(tx, &both, &rule).await?;
            }
            Ok(())
        })
        .await
        .expect("both go");
        assert_eq!(new_rows(&admin).await, [over(&waiting)]);
    }
}

#[tokio::test]
async fn only_the_state_at_the_end_counts() {
    let (_db, queue, admin) = setup().await;
    let blocker = insert(&queue, plane_job()).await;
    let waiting = insert(&queue, answer_job()).await;
    link(&queue, &waiting, &blocker).await;
    new_rows(&admin).await;
    let next = run(&queue, async |tx| {
        PgJobQueue::delete_unleased_in(tx, &[blocker], &withdraw(Extent::Item)).await?;
        let edges = vec![behind_first(&waiting, BlockReason::Pipeline)];
        PgJobQueue::insert_in(tx, vec![plane_job().into()], edges).await
    })
    .await
    .expect("the blocker is replaced")
    .remove(0);
    assert!(new_rows(&admin).await.is_empty());

    // The job ends with an interaction that was inserted behind it, and frees the waiting one.
    let taken = take_one(&queue).await;
    assert_eq!(taken.job.id, next);
    let successors = Successors {
        jobs: vec![answer_job()],
        edges: vec![NewEdge {
            blocked: EdgeEnd::New(0),
            blocker: EdgeEnd::Job(next),
            reason: BlockReason::Pipeline,
        }],
        ..Successors::default()
    };
    let completed = queue
        .complete(taken.fence, SUCCEEDED, Value::Null, successors, None)
        .await
        .expect("the queue answers");
    let Fenced::Accepted(completed) = completed else {
        panic!("the lease is the plane's");
    };
    assert_eq!(
        new_rows(&admin).await,
        [opened(&completed.successors[0]), unblocked(&waiting)]
    );
}

#[tokio::test]
async fn a_rollback_logs_nothing() {
    let (_db, queue, admin) = setup().await;
    let blocker = insert(&queue, plane_job()).await;
    let waiting = insert(&queue, answer_job()).await;
    let ending = insert(&queue, answer_job()).await;
    link(&queue, &waiting, &blocker).await;
    let before = [
        table(&admin, "job_log").await,
        table(&admin, "job_log_head").await,
    ];
    let given_up = run(&queue, async |tx| {
        let (jobs, edges) = (vec![answer_job().into()], Vec::new());
        PgJobQueue::insert_in(tx, jobs, edges).await?;
        PgJobQueue::delete_unleased_in(tx, &[blocker], &withdraw(Extent::Item)).await?;
        let (jobs, edges) = (Vec::new(), Vec::new());
        PgJobQueue::end_interaction_in(tx, &ending, &answered(), jobs, edges).await?;
        Err::<(), _>(PgJobQueueError::OutOfRange("the caller's own".to_owned()))
    })
    .await;
    assert!(given_up.is_err());
    let after = [
        table(&admin, "job_log").await,
        table(&admin, "job_log_head").await,
    ];
    assert_eq!(after, before);
}

#[tokio::test]
async fn one_deletion_logs_its_rows_in_one_sequence() {
    let (db, queue, admin) = setup().await;
    let behind = Behind::insert(&queue, plane_job().into()).await;
    new_rows(&admin).await;
    let (_listening, mut channels) = listener(&db).await;
    let ended = delete(&queue, false, vec![behind.job], withdraw(Extent::Item)).await;
    assert_eq!(ended.len(), 5);

    let rows = admin
        .query(
            "SELECT l.item_seq, l.job_id, l.kind, l.project_id, l.issue, l.body, l.at IS NULL, \
             l.runner_id IS NULL FROM mintswarm.job_log l ORDER BY l.item_seq",
            &[],
        )
        .await
        .expect("the test database answers");
    assert_eq!(rows.len(), 5);
    let mut notified = Vec::new();
    for (row, job) in rows.iter().zip(&ended) {
        let item_seq: uuid::Uuid = row.get(0);
        assert_eq!(item_seq.get_version_num(), 7);
        assert_eq!(row.get::<_, i64>(1), key(job));
        assert_eq!(row.get::<_, &str>(2), "interaction_ended");
        assert_eq!(row.get::<_, Option<&str>>(3), Some(PROJECT));
        assert_eq!(row.get::<_, Option<i64>>(4), Some(1));
        assert_eq!(row.get::<_, Option<&[u8]>>(5), Some(&b""[..]));
        assert!(row.get::<_, bool>(6) && row.get::<_, bool>(7));
        notified.push(format!("msw_job_log {}:{item_seq}", job.0));
    }
    let head: Option<uuid::Uuid> = admin
        .query_one("SELECT item_seq FROM mintswarm.job_log_head", &[])
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(head, rows[4].get(0));
    notified.push("msw_jobs".to_owned());
    assert_eq!(heard(&admin, &mut channels).await, notified);
}

#[tokio::test]
async fn only_interaction_changes_wait_for_the_head_row() {
    let (db, queue, admin) = setup().await;
    let queue = queue.with_lock_bounds(Duration::from_millis(200), Duration::from_secs(10));
    let (holder, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    holder
        .batch_execute("BEGIN; SELECT 1 FROM mintswarm.job_log_head FOR UPDATE")
        .await
        .expect("the head row is held");

    let blocked = insert(&queue, plane_job()).await;
    let blocker = insert(&queue, plane_job()).await;
    link(&queue, &blocked, &blocker).await;
    queue
        .unlink(blocked.clone(), blocker.clone())
        .await
        .expect("the edge goes");
    for taken in take(&queue).await {
        let none = Successors::default();
        queue
            .complete(taken.fence, SUCCEEDED, Value::Null, none, None)
            .await
            .expect("the job ends");
    }
    assert_eq!(read(&queue, &blocked).await, None);

    let before = world(&admin).await;
    let refused = queue.insert(vec![answer_job()], Vec::new()).await;
    let error = refused.expect_err("the head row is held");
    assert!(error.is_retryable(), "{error:?}");
    assert_eq!(world(&admin).await, before);
    assert!(new_rows(&admin).await.is_empty());

    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the head row is free");
    let job = insert(&queue, answer_job()).await;
    assert_eq!(new_rows(&admin).await, [opened(&job)]);
}

/// The kinds whose interactions assign the people they list.
const ASSIGNING: [InteractionKind; 4] = [
    InteractionKind::Answer,
    InteractionKind::Permission,
    InteractionKind::Escalation,
    InteractionKind::Cancelled,
];

/// [`interaction`] listing `logins`, when its kind has a record.
fn listing(kind: InteractionKind, logins: &[&str]) -> RecordedJob {
    let mut job = interaction(kind);
    if let Some(record) = &mut job.record {
        record.assigned_logins = logins.iter().map(|login| (*login).to_owned()).collect();
    }
    job
}

/// Every assignment job of the queue, read from its row: its project, issue, coalesce key and
/// payload. None has a work item or an edge.
async fn assignment_jobs(admin: &Client) -> Vec<(String, i64, String, Value)> {
    let rows = admin
        .query(
            "SELECT j.project_id, j.issue, j.coalesce_key, j.payload::text, \
             j.work_item_id IS NULL AND NOT EXISTS (SELECT 1 FROM mintswarm.job_blocks b \
             WHERE j.id IN (b.blocked_id, b.blocker_id)) \
             FROM mintswarm.jobs j WHERE j.payload ->> 'action' = 'sync_assignment' ORDER BY j.id",
            &[],
        )
        .await
        .expect("the test database answers");
    rows.iter()
        .map(|row| {
            assert!(row.get::<_, bool>(4), "it has no work item and no edge");
            let payload = serde_json::from_str(row.get(3)).expect("a payload is JSON");
            (row.get(0), row.get(1), row.get(2), payload)
        })
        .collect()
}

/// The value the one assignment job of issue 1 holds for the one interaction `id` it acts for.
async fn planned(admin: &Client, id: &InteractionId) -> Value {
    let jobs = assignment_jobs(admin).await;
    let [(project, 1, key, payload)] = jobs.as_slice() else {
        panic!("not the one job of issue 1: {jobs:?}");
    };
    assert_eq!(project, PROJECT);
    assert_eq!(key, "effect:sync_assignment:p:1");
    let value = payload[format!("interaction:{}", id.0)].clone();
    assert!(value.is_string(), "{payload}");
    assert_eq!(payload.as_object().map(serde_json::Map::len), Some(2));
    value
}

#[tokio::test]
async fn an_opening_and_every_ending_plan_the_assignment_job() {
    for kind in ASSIGNING {
        for path in ["answered", "observed", "deadline", "withdrawn", "job ends"] {
            if path == "job ends"
                && matches!(
                    kind,
                    InteractionKind::Escalation | InteractionKind::Cancelled
                )
            {
                continue; // These two outlive the job they block.
            }
            let (_db, queue, admin) = setup().await;
            let waiting = insert(&queue, runner_job(JobKind::Plan)).await;
            let (_, fence) = held(&queue, &admin, JobKind::Plan, SESSION).await;
            let leased = JobId(fence.attempt.0.trim_start_matches("attempt-").to_owned());
            assert_eq!(assignment_jobs(&admin).await, []);

            let job = insert(&queue, listing(kind, &["ann", "bob"])).await;
            let id = interaction_of(&admin, &job).await;
            let opened = planned(&admin, &id).await;

            match path {
                "answered" | "observed" => {
                    let ending = InteractionEnding::parse(path).expect("an ending");
                    end_interaction(&queue, &job, &InteractionOutcome::of(ending))
                        .await
                        .expect("the interaction ends");
                }
                "deadline" => {
                    let rule = EndingRule {
                        ending: DeletionReason::Deadline,
                        ..withdraw(Extent::Item)
                    };
                    assert_eq!(delete(&queue, false, vec![job], rule).await.len(), 1);
                }
                "withdrawn" => {
                    link(&queue, &waiting, &job).await;
                    let rule = withdraw(Extent::Item);
                    let ended = delete(&queue, true, vec![waiting], rule).await;
                    assert_eq!(ended, [job]);
                }
                _ => {
                    link(&queue, &leased, &job).await;
                    let ended = run(&queue, async |tx| {
                        let none = Successors::default();
                        PgJobQueue::end_leased_in(tx, &fence, SUCCEEDED, &Value::Null, none, None)
                            .await
                    })
                    .await
                    .expect("the job ends");
                    assert_eq!(ended.withdrawn().len(), 1);
                }
            }
            assert_eq!(outcomes(&admin).await.len(), 1, "{kind} {path}");
            assert_ne!(planned(&admin, &id).await, opened, "{kind} {path}");
        }
    }
}

#[tokio::test]
async fn the_plans_of_an_issue_coalesce_and_those_of_another_do_not() {
    let (_db, queue, admin) = setup().await;
    let mut other = listing(InteractionKind::Answer, &["ann"]);
    other.job.scope = NewJobScope::Item(NewWorkItem {
        project: ProjectId(PROJECT.to_owned()),
        issue: IssueNumber(2),
        kind: WorkItemKind::Implementation,
        parent: None,
    });
    for kind in ASSIGNING {
        insert(&queue, listing(kind, &["ann"])).await;
    }
    insert(&queue, other).await;
    let keys: Vec<(i64, usize)> = assignment_jobs(&admin)
        .await
        .iter()
        .map(|(_, issue, _, payload)| (*issue, payload.as_object().map_or(0, |keys| keys.len())))
        .collect();
    assert_eq!(keys, [(1, 1 + ASSIGNING.len()), (2, 2)]);
}

#[tokio::test]
async fn a_rolled_back_opening_or_ending_plans_nothing() {
    let (_db, queue, admin) = setup().await;
    let refused = run(&queue, async |tx| {
        let job = listing(InteractionKind::Answer, &["ann"]);
        PgJobQueue::insert_in(tx, vec![job.into()], Vec::new()).await?;
        Err::<(), _>(PgJobQueueError::Refused(JobRefusal::Stale))
    })
    .await;
    assert_eq!(refusal(refused), JobRefusal::Stale);
    assert_eq!(assignment_jobs(&admin).await, []);

    let job = insert(&queue, listing(InteractionKind::Answer, &["ann"])).await;
    admin
        .execute(
            "DELETE FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EFFECT'",
            &[],
        )
        .await
        .expect("the opening's plan is dropped");
    let refused = run(&queue, async |tx| {
        PgJobQueue::end_interaction_in(tx, &job, &answered(), Vec::new(), Vec::new()).await?;
        Err::<(), _>(PgJobQueueError::Refused(JobRefusal::Stale))
    })
    .await;
    assert_eq!(refusal(refused), JobRefusal::Stale);
    assert_eq!(assignment_jobs(&admin).await, []);
}

#[tokio::test]
async fn an_interaction_that_assigns_nobody_plans_nothing() {
    // A notice has no work item and assigns nobody (`notices_test.rs`).
    let others = specified::<InteractionKind>()
        .filter(|kind| !ASSIGNING.contains(kind) && *kind != InteractionKind::Notice)
        .map(|kind| listing(kind, &["ann"]));
    let empty = ASSIGNING.into_iter().map(|kind| listing(kind, &[]));
    let (_db, queue, admin) = setup().await;
    for job in others.chain(empty) {
        let kind = job.job.kind;
        let id = insert(&queue, job).await;
        assert_eq!(assignment_jobs(&admin).await, [], "{kind} opened");
        queue
            .delete(vec![id], withdraw(Extent::Item))
            .await
            .expect("the job is deleted");
        assert_eq!(assignment_jobs(&admin).await, [], "{kind} ended");
    }
}

#[tokio::test]
async fn the_assignment_job_outlives_its_work_item() {
    for every_job_at_once in [false, true] {
        let (_db, queue, admin) = setup().await;
        insert(&queue, interaction(InteractionKind::Assumption)).await;
        let job = insert(&queue, listing(InteractionKind::Answer, &["ann"])).await;
        let last = insert(&queue, plane_job()).await;
        link(&queue, &last, &job).await;
        let id = interaction_of(&admin, &job).await;

        run(&queue, async |tx| {
            let project = ProjectId(PROJECT.to_owned());
            let read = PgJobQueue::item_jobs_in(tx, &project, &IssueNumber(1)).await?;
            let jobs: Vec<JobId> = read.jobs.iter().map(|job| job.id.clone()).collect();
            assert_eq!(jobs.len(), 3, "the assignment job is none of the item's");
            let rule = withdraw(Extent::Item);
            if every_job_at_once {
                PgJobQueue::delete_unleased_in(tx, &jobs, &rule).await?;
            } else {
                for job in &jobs[..2] {
                    PgJobQueue::delete_unleased_in(tx, std::slice::from_ref(job), &rule).await?;
                }
                PgJobQueue::delete_unleased_in(tx, &jobs[2..], &rule).await?;
            }
            Ok(())
        })
        .await
        .expect("the jobs are deleted");

        planned(&admin, &id).await;
        assert_eq!(table(&admin, "jobs").await.len(), 1);
        assert_eq!(table(&admin, "work_items").await, Vec::<String>::new());
        let closed: bool = admin
            .query_one(
                "SELECT closed_at IS NOT NULL FROM mintswarm.interactions \
                 WHERE kind = 'INTERACTION_KIND_ASSUMPTION'",
                &[],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert!(closed, "the assumption is closed");
    }
}

#[tokio::test]
async fn a_deletion_keeps_the_named_blockers() {
    for keeping in [true, false] {
        let (_db, queue, admin) = setup().await;
        let release = insert(&queue, job(Kind::Job(JobKind::Release), Executor::Plane)).await;
        let waiting = insert(&queue, plane_job()).await;
        let human = insert(&queue, interaction(InteractionKind::HumanCall)).await;
        link(&queue, &waiting, &human).await;
        link(&queue, &release, &human).await;
        let keep = if keeping {
            vec![human.clone()]
        } else {
            Vec::new()
        };

        let ended = run(&queue, async |tx| {
            PgJobQueue::delete_unleased_keeping_in(
                tx,
                std::slice::from_ref(&waiting),
                &keep,
                &withdraw(Extent::Run),
            )
            .await
        })
        .await
        .expect("the job is deleted");

        assert_eq!(read(&queue, &waiting).await, None, "keeping: {keeping}");
        let outcomes: i64 = admin
            .query_one("SELECT count(*) FROM mintswarm.interaction_outcomes", &[])
            .await
            .expect("the test database answers")
            .get(0);
        if keeping {
            assert_eq!(jobs_of(&ended), Vec::<JobId>::new());
            assert!(read(&queue, &human).await.is_some(), "the call stays open");
            assert_eq!(outcomes, 0, "the kept call has no outcome");
            let blockers: Vec<i64> = admin
                .query(
                    "SELECT blocker_id FROM mintswarm.job_blocks WHERE blocked_id = $1",
                    &[&key(&release)],
                )
                .await
                .expect("the test database answers")
                .iter()
                .map(|row| row.get(0))
                .collect();
            assert_eq!(blockers, vec![key(&human)], "it still blocks release");
        } else {
            assert_eq!(jobs_of(&ended), vec![human.clone()]);
            assert_eq!(read(&queue, &human).await, None, "the call is withdrawn");
            assert_eq!(outcomes, 1);
        }
    }
}
