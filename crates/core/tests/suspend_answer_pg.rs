//! Suspending a leased job and answering an interaction through the public queue: what a
//! suspended job waits for, its checkpoint, the first answer, and what each refused answer is
//! told.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, Instant};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::{
    InteractionOutcome, InteractionRecord, JOB_QUEUE_LOCK_KEY, JobReads, JobSelect, ListedJob,
    PgJobQueue,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{IdentityId, InteractionId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::interaction::{
    AnswerRefusal, Answerer, EndingRule, Extent, InteractionEnding,
};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::plane::Fence;
use mintswarm_proto::job::interaction::{
    Answer, Answered, EndedInteraction, NewInteraction, RecordedJob,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    CheckpointRef, EdgeEnd, Fenced, Holder, JobQueue, LoggedOutcome, NewEdge, NewJob, NewJobScope,
    NewWorkItem, RetrySettings, Successors, SuspendedJob, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{
    BlockReason, Executor, InteractionKind, JobKind, JobStatus, WorkItemKind,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const DEADLINE: Duration = Duration::from_secs(10);

async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A migrated database with the project, its queue and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the project is stored");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, PgJobQueue::new(pool), admin)
}

fn new_job(kind: Kind, executor: Executor) -> NewJob {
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
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// Inserts a plane job.
async fn insert_job(queue: &PgJobQueue) -> JobId {
    let job = new_job(Kind::Job(JobKind::Effect), Executor::Plane);
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
}

/// An open interaction: its job and its record's id.
struct Open {
    job: JobId,
    id: InteractionId,
}

/// Opens an interaction of `kind`, which blocks `waiting` when one is given.
async fn open(
    queue: &PgJobQueue,
    admin: &Client,
    kind: InteractionKind,
    waiting: Option<&JobId>,
) -> Open {
    let interaction = RecordedJob {
        job: new_job(Kind::Interaction(kind), Executor::Interactive),
        record: Some(NewInteraction {
            subject: json!({ "shown": true }),
            ..NewInteraction::default()
        }),
    };
    let edges = waiting.map(|job| NewEdge {
        blocked: EdgeEnd::Job(job.clone()),
        blocker: EdgeEnd::New(0),
        reason: BlockReason::Interaction,
    });
    let job = queue
        .insert(vec![interaction], edges.into_iter().collect())
        .await
        .expect("the queue answers")
        .remove(0);
    let id: Uuid = admin
        .query_one(
            "SELECT interaction_id FROM mintswarm.interactions WHERE job_id = $1",
            &[&key(&job)],
        )
        .await
        .expect("it has a record")
        .get(0);
    Open {
        job,
        id: InteractionId(id.to_string()),
    }
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

fn instance() -> Holder {
    Holder::Plane("i-1".to_owned())
}

/// Takes every ready plane job.
async fn take(queue: &PgJobQueue) -> Vec<Taken> {
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(JobKind::Effect)]),
        limit: 10,
        retries: RetrySettings::default(),
    };
    queue
        .take(filter, instance(), LEASE)
        .await
        .expect("the queue answers")
}

/// Takes `job`, the one ready plane job, and gives its fence.
async fn take_one(queue: &PgJobQueue, job: &JobId) -> Fence {
    let taken = take(queue).await;
    let [taken] = taken.as_slice() else {
        panic!("one job is ready: {taken:?}");
    };
    assert_eq!(taken.job.id, *job);
    taken.fence.clone()
}

async fn suspend(
    queue: &PgJobQueue,
    fence: &Fence,
    checkpoint: Option<CheckpointRef>,
) -> Fenced<SuspendedJob> {
    queue
        .suspend(fence.clone(), json!({ "tokens": 7 }), checkpoint)
        .await
        .expect("the queue answers")
}

fn ann() -> Answerer {
    Answerer::Linked {
        identity: IdentityId("identity-ann".to_owned()),
        login: "ann".to_owned(),
        client: PersonClient::ConsoleMcp,
    }
}

fn bob() -> Answerer {
    Answerer::Login {
        login: "bob".to_owned(),
        client: PersonClient::Tracker,
    }
}

fn answer_by(answerer: Answerer) -> Answer {
    Answer {
        outcome: Some("chosen".to_owned()),
        answer: json!({ "choice": ["yes"] }),
        answerer,
        source_url: Some("https://example.test/issues/1#comment".to_owned()),
    }
}

async fn answer(
    queue: &PgJobQueue,
    id: &InteractionId,
    answerer: Answerer,
) -> Answered<EndedInteraction> {
    queue
        .answer(id.clone(), answer_by(answerer))
        .await
        .expect("the queue answers")
}

/// What the accepted answer to `open` of `kind` gives.
fn accepted(open: &Open, kind: InteractionKind) -> Answered<EndedInteraction> {
    Answered::Accepted(EndedInteraction {
        interaction: open.id.clone(),
        job: open.job.clone(),
        kind,
    })
}

async fn record(queue: &PgJobQueue, id: &InteractionId) -> InteractionRecord {
    queue
        .interaction(id)
        .await
        .expect("the queue answers")
        .expect("the record stays")
}

/// The job `id` with its blockers, or `None` when it is gone.
async fn read(queue: &PgJobQueue, id: &JobId) -> Option<ListedJob> {
    queue
        .jobs(&JobSelect::One(key(id)))
        .await
        .expect("the queue answers")
        .rows
        .pop()
}

/// Checks that `job` is open without a lease, keeps its last executor and is blocked by exactly
/// `blockers`.
async fn check_suspended(queue: &PgJobQueue, job: &JobId, blockers: &[&Open]) {
    let listed = read(queue, job).await.expect("it is kept");
    assert_eq!(listed.job.status, JobStatus::Open);
    assert_eq!(listed.job.lease, None);
    assert_eq!(listed.job.last_executor, Some(instance()));
    let blockers: Vec<JobId> = blockers.iter().map(|open| open.job.clone()).collect();
    assert_eq!(listed.blocked_by, blockers);
}

/// Every row of every table an operation here writes, as text.
async fn world(admin: &Client) -> Vec<Vec<String>> {
    let mut tables = Vec::new();
    for table in [
        "work_items",
        "jobs",
        "job_blocks",
        "job_attempts",
        "job_checkpoints",
        "interactions",
        "interaction_outcomes",
        "job_log",
        "job_log_head",
    ] {
        let rows = admin
            .query(
                &format!("SELECT t::text FROM mintswarm.{table} t ORDER BY t::text"),
                &[],
            )
            .await
            .expect("the test database answers");
        tables.push(rows.iter().map(|row| row.get(0)).collect());
    }
    tables
}

#[tokio::test]
async fn the_first_answer_frees_the_suspended_job() {
    for kind in [InteractionKind::Answer, InteractionKind::Permission] {
        let (_db, queue, admin) = setup().await;
        let job = insert_job(&queue).await;
        let fence = take_one(&queue, &job).await;
        let asked = open(&queue, &admin, kind, Some(&job)).await;
        let waiting = SuspendedJob {
            job: job.clone(),
            waiting: true,
        };
        assert_eq!(
            suspend(&queue, &fence, None).await,
            Fenced::Accepted(waiting)
        );
        assert!(take(&queue).await.is_empty(), "the interaction blocks it");

        let first = answer(&queue, &asked.id, ann()).await;

        assert_eq!(first, accepted(&asked, kind));
        assert_eq!(read(&queue, &asked.job).await, None);
        let (_, outcome) = record(&queue, &asked.id).await.ended.expect("it has ended");
        let whole = InteractionOutcome {
            outcome: Some("chosen".to_owned()),
            answer: json!({ "choice": ["yes"] }),
            identity: Some(IdentityId("identity-ann".to_owned())),
            login: Some("ann".to_owned()),
            client: Some(PersonClient::ConsoleMcp),
            source_url: Some("https://example.test/issues/1#comment".to_owned()),
            ..InteractionOutcome::of(InteractionEnding::Answered)
        };
        assert_eq!(outcome, whole);
        take_one(&queue, &job).await;
    }
}

#[tokio::test]
async fn a_second_answer_names_the_first() {
    let (_db, queue, admin) = setup().await;
    let identity = IdentityId("identity-ann".to_owned());
    let client = PersonClient::Ui;
    for first in [
        Answerer::Identity {
            identity: identity.clone(),
            client,
        },
        Answerer::Login {
            login: "ann".to_owned(),
            client,
        },
        Answerer::Linked {
            identity,
            login: "ann".to_owned(),
            client,
        },
    ] {
        let asked = open(&queue, &admin, InteractionKind::Answer, None).await;
        let accepting = answer(&queue, &asked.id, first.clone()).await;
        assert_eq!(accepting, accepted(&asked, InteractionKind::Answer));
        let before = world(&admin).await;

        let second = answer(&queue, &asked.id, bob()).await;

        let (at, _) = record(&queue, &asked.id).await.ended.expect("it has ended");
        let (identity, login, client) = first.into_parts();
        let refusal = AnswerRefusal::AlreadyAnswered {
            at,
            identity,
            login,
            client: Some(client),
        };
        assert_eq!(second, Answered::Refused(refusal));
        assert_eq!(world(&admin).await, before);
    }
}

/// Waits until `count` sessions wait for the queue's lock, seen from `observer`, a connection
/// outside the holder's transaction.
async fn waiters(observer: &Client, count: i64) {
    let begun = Instant::now();
    loop {
        let waiting: i64 = observer
            .query_one(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND wait_event = 'advisory'",
                &[],
            )
            .await
            .expect("the test database answers")
            .get(0);
        if waiting == count {
            return;
        }
        assert!(begun.elapsed() < DEADLINE, "{waiting} of {count} wait");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn of_two_racing_answers_one_wins() {
    let (db, queue, admin) = setup().await;
    let holder = connect(&db).await;
    let asked = open(&queue, &admin, InteractionKind::Answer, None).await;
    holder
        .batch_execute(&format!(
            "BEGIN; SELECT pg_advisory_xact_lock({JOB_QUEUE_LOCK_KEY})"
        ))
        .await
        .expect("the lock is free");
    let racing = [ann(), bob()].map(|person| {
        let (queue, id) = (queue.clone(), asked.id.clone());
        tokio::spawn(async move { answer(&queue, &id, person).await })
    });
    waiters(&admin, 2).await;
    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the lock is released");

    let mut results = Vec::new();
    for answering in racing {
        let result = tokio::time::timeout(DEADLINE, answering).await;
        results.push(result.expect("it ends").expect("no panic"));
    }

    let won = accepted(&asked, InteractionKind::Answer);
    let winner = results.iter().position(|result| *result == won);
    let winner = winner.expect("one answer is accepted");
    let (identity, login, client) = [ann(), bob()][winner].clone().into_parts();
    let (at, outcome) = record(&queue, &asked.id).await.ended.expect("it has ended");
    assert_eq!(outcome.login, login);
    let told = AnswerRefusal::AlreadyAnswered {
        at,
        identity,
        login,
        client: Some(client),
    };
    assert_eq!(results[1 - winner], Answered::Refused(told));
}

/// The ids of the interaction jobs in the queue, in order.
async fn interaction_jobs(admin: &Client) -> Vec<JobId> {
    admin
        .query(
            "SELECT id FROM mintswarm.jobs WHERE kind LIKE 'INTERACTION_KIND_%' ORDER BY id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| JobId(row.get::<_, i64>(0).to_string()))
        .collect()
}

#[tokio::test]
async fn a_suspended_job_waits_for_what_is_still_open() {
    let (_db, queue, admin) = setup().await;
    let job = insert_job(&queue).await;
    let fence = take_one(&queue, &job).await;
    let early = open(&queue, &admin, InteractionKind::Answer, Some(&job)).await;
    let late = open(&queue, &admin, InteractionKind::Permission, Some(&job)).await;
    let accepting = answer(&queue, &early.id, ann()).await;
    assert_eq!(accepting, accepted(&early, InteractionKind::Answer));
    let before = interaction_jobs(&admin).await;
    assert_eq!(before, std::slice::from_ref(&late.job));

    let suspended = suspend(&queue, &fence, None).await;

    let waiting = SuspendedJob {
        job: job.clone(),
        waiting: true,
    };
    assert_eq!(suspended, Fenced::Accepted(waiting));
    assert_eq!(interaction_jobs(&admin).await, before);
    check_suspended(&queue, &job, &[&late]).await;
    assert!(take(&queue).await.is_empty(), "one is still open");
}

#[tokio::test]
async fn a_job_with_nothing_open_is_ready_at_once() {
    for asks in [true, false] {
        let (_db, queue, admin) = setup().await;
        let job = insert_job(&queue).await;
        let fence = take_one(&queue, &job).await;
        if asks {
            let asked = open(&queue, &admin, InteractionKind::Answer, Some(&job)).await;
            let accepting = answer(&queue, &asked.id, ann()).await;
            assert_eq!(accepting, accepted(&asked, InteractionKind::Answer));
        }

        let suspended = suspend(&queue, &fence, None).await;

        let free = SuspendedJob {
            job: job.clone(),
            waiting: false,
        };
        assert_eq!(suspended, Fenced::Accepted(free));
        assert!(interaction_jobs(&admin).await.is_empty());
        check_suspended(&queue, &job, &[]).await;
        take_one(&queue, &job).await;
    }
}

#[tokio::test]
async fn each_suspension_is_logged_and_a_stale_one_is_not() {
    let (_db, queue, admin) = setup().await;
    let job = insert_job(&queue).await;
    let mut fences = Vec::new();
    for tokens in [1, 2] {
        let fence = take_one(&queue, &job).await;
        let usage = json!({ "tokens": tokens });
        let suspended = queue.suspend(fence.clone(), usage, None).await;
        let suspended = suspended.expect("the queue answers");
        assert!(matches!(suspended, Fenced::Accepted(_)), "{suspended:?}");
        fences.push(fence);
    }
    let logged: Vec<(String, String, Value)> = admin
        .query(
            "SELECT outcome, attempt, usage::text FROM mintswarm.job_attempts \
             WHERE job_id = $1 ORDER BY id",
            &[&key(&job)],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            let usage = serde_json::from_str(row.get(2)).expect("usage is JSON");
            (row.get(0), row.get(1), usage)
        })
        .collect();
    let row = |fence: &Fence, tokens: u32| {
        let usage = json!({ "tokens": tokens });
        ("suspended".to_owned(), fence.attempt.0.clone(), usage)
    };
    assert_eq!(logged, [row(&fences[0], 1), row(&fences[1], 2)]);

    take_one(&queue, &job).await;
    let before = world(&admin).await;
    let stale = suspend(&queue, &fences[0], Some(checkpoint("old"))).await;
    assert_eq!(stale, Fenced::Stale);
    assert_eq!(world(&admin).await, before);
}

/// The test sets the job's status itself: no operation holds an item's interactions yet.
#[tokio::test]
async fn a_held_interaction_takes_no_answer() {
    for blocked in [false, true] {
        let (_db, queue, admin) = setup().await;
        let asked = open(&queue, &admin, InteractionKind::Answer, None).await;
        if blocked {
            block(&queue, &asked.job).await;
        }
        admin
            .execute(
                "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
                &[&key(&asked.job)],
            )
            .await
            .expect("the interaction is held");
        let before = world(&admin).await;

        let refused = answer(&queue, &asked.id, ann()).await;

        assert_eq!(refused, Answered::Refused(AnswerRefusal::Held));
        assert_eq!(AnswerRefusal::Held.name(), Some("INTERACTION_HELD"));
        assert_eq!(world(&admin).await, before);
        assert_eq!(record(&queue, &asked.id).await.ended, None);
    }
}

/// Puts a new plane job in front of `job` and gives its id.
async fn block(queue: &PgJobQueue, job: &JobId) -> JobId {
    let edge = NewEdge {
        blocked: EdgeEnd::Job(job.clone()),
        blocker: EdgeEnd::New(0),
        reason: BlockReason::Pipeline,
    };
    let blocker = new_job(Kind::Job(JobKind::Effect), Executor::Plane);
    queue
        .insert(vec![blocker], vec![edge])
        .await
        .expect("the queue answers")
        .remove(0)
}

#[tokio::test]
async fn a_blocked_interaction_is_answerable_once_its_blocker_goes() {
    let (_db, queue, admin) = setup().await;
    let asked = open(&queue, &admin, InteractionKind::Answer, None).await;
    let blocker = block(&queue, &asked.job).await;
    let before = world(&admin).await;

    let early = answer(&queue, &asked.id, ann()).await;

    assert_eq!(early, Answered::Refused(AnswerRefusal::Blocked));
    assert_eq!(world(&admin).await, before);
    let fence = take_one(&queue, &blocker).await;
    let succeeded = LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded);
    let completed = queue
        .complete(fence, succeeded, Value::Null, Successors::default(), None)
        .await
        .expect("the queue answers");
    assert!(matches!(completed, Fenced::Accepted(_)), "{completed:?}");
    assert_eq!(
        answer(&queue, &asked.id, ann()).await,
        accepted(&asked, InteractionKind::Answer)
    );
}

#[tokio::test]
async fn an_ended_or_unknown_interaction_takes_no_answer() {
    let (_db, queue, admin) = setup().await;
    let mut ended = Vec::new();
    for (ending, reason) in [
        (DeletionReason::Withdrawn, "the work has gone"),
        (DeletionReason::Deadline, "nobody answered in time"),
    ] {
        let asked = open(&queue, &admin, InteractionKind::Answer, None).await;
        let rule = EndingRule {
            ending,
            reason: reason.to_owned(),
            extent: Extent::Run,
        };
        let deleted = queue.delete(vec![asked.job.clone()], rule).await;
        assert_eq!(deleted.expect("the queue answers").len(), 1);
        let (at, _) = record(&queue, &asked.id).await.ended.expect("it has ended");
        let refusal = AnswerRefusal::Ended {
            ending: ending.into(),
            reason: Some(reason.to_owned()),
            at,
        };
        ended.push((asked.id, refusal));
    }
    for unknown in [Uuid::nil().to_string(), "not a UUID".to_owned()] {
        ended.push((InteractionId(unknown), AnswerRefusal::NotFound));
    }
    let before = world(&admin).await;

    for (id, refusal) in ended {
        assert_eq!(
            answer(&queue, &id, ann()).await,
            Answered::Refused(refusal),
            "{id:?}"
        );
        assert_eq!(world(&admin).await, before);
    }
}

/// A checkpoint whose ref and commit are told apart by `name`.
fn checkpoint(name: &str) -> CheckpointRef {
    CheckpointRef {
        wip_ref: format!("refs/wip/{name}"),
        wip_commit: format!("commit-{name}"),
    }
}

/// The checkpoint of `job`: its attempt, ref, commit and manifest.
async fn stored_checkpoint(admin: &Client, job: &JobId) -> Option<[String; 4]> {
    admin
        .query_opt(
            "SELECT attempt, wip_ref, wip_commit, manifest::text \
             FROM mintswarm.job_checkpoints WHERE job_id = $1",
            &[&key(job)],
        )
        .await
        .expect("the test database answers")
        .map(|row| [row.get(0), row.get(1), row.get(2), row.get(3)])
}

#[tokio::test]
async fn a_job_keeps_its_newest_checkpoint() {
    let (_db, queue, admin) = setup().await;
    let job = insert_job(&queue).await;
    let mut expected = None;
    for name in [None, Some("first"), Some("second"), None] {
        let fence = take_one(&queue, &job).await;
        let suspended = suspend(&queue, &fence, name.map(checkpoint)).await;
        assert!(matches!(suspended, Fenced::Accepted(_)), "{suspended:?}");
        if let Some(name) = name {
            let CheckpointRef {
                wip_ref,
                wip_commit,
            } = checkpoint(name);
            expected = Some([fence.attempt.0, wip_ref, wip_commit, "{}".to_owned()]);
        }
        assert_eq!(stored_checkpoint(&admin, &job).await, expected, "{name:?}");
        if name == Some("first") {
            admin
                .execute(
                    "UPDATE mintswarm.job_checkpoints SET manifest = '{\"a\": 1}'",
                    &[],
                )
                .await
                .expect("the manifest is filled");
        }
    }
}
