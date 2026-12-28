//! The endings of a question set's assumptions on a real database: a failed or lost attempt
//! withdraws its own, a failover keeps them, and a completed `release` closes the item's, whether
//! it completes leased or on unblocking. Every test opens its sets through
//! [`PgJobQueue::open_question_set_in`] on a database of its own.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{AttemptId, Fence, InteractionId, IssueNumber, JobId, ProjectId};
use mintswarm_domain::interaction::{Answerer, EndingRule, Extent, InteractionEnding};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::queue::Retries;
use mintswarm_proto::job::interaction::{Answer, Answered, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Fenced, Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem, RetrySettings,
    Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::{
    AttemptOutcomeKind, Question, QuestionKind, QuestionOption, QuestionRecommendation,
    QuestionShape, question_set_acknowledgement,
};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::question_sets::{SetAsker, UNREVIEWED};
use super::{LockedTx, PgJobQueue, PgJobQueueError};
use crate::migrations;
use crate::testing::pg::{self, TestDatabase};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 0,
};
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

/// The work item of `issue`.
fn item(issue: u64) -> NewWorkItem {
    NewWorkItem {
        project: ProjectId(PROJECT.to_owned()),
        issue: IssueNumber(issue),
        kind: WorkItemKind::Implementation,
        parent: None,
    }
}

/// A job of `kind` for `executor` on the work item of `issue`.
fn job(issue: u64, kind: JobKind, executor: Executor) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(item(issue)),
        kind: Kind::Job(kind),
        executor,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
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

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![RecordedJob::from(job)], Vec::new())
        .await
        .expect("the job is inserted")
        .remove(0)
}

/// Takes the one ready plane job.
async fn take_one(queue: &PgJobQueue) -> Taken {
    let mut taken = queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: None,
                limit: 10,
                retries: settings(),
            },
            Holder::Plane("i1".to_owned()),
            LEASE,
        )
        .await
        .expect("the queue answers");
    assert_eq!(taken.len(), 1, "one job is ready");
    taken.remove(0)
}

/// A leased plane job on the work item of issue 1, with its fence.
async fn leased(queue: &PgJobQueue) -> (JobId, Fence) {
    let id = insert(queue, job(1, JobKind::Effect, Executor::Plane)).await;
    let taken = take_one(queue).await;
    assert_eq!(taken.job.id, id);
    (id, taken.fence)
}

fn option(id: &str, recommended: Option<u32>, selected: bool) -> QuestionOption {
    QuestionOption {
        id: id.to_owned(),
        label: format!("Option {id}"),
        consequence: "It follows.".to_owned(),
        trade_off: None,
        recommended,
        selected: selected.then_some(true),
    }
}

/// A valid assumption `id`.
fn assumption(id: &str) -> Question {
    Question {
        id: id.to_owned(),
        kind: QuestionKind::Assumption.into(),
        question: "Which?".to_owned(),
        why: "It matters.".to_owned(),
        shape: QuestionShape::One.into(),
        options: vec![option("a", Some(80), true), option("b", Some(20), false)],
        recommendation: Some(QuestionRecommendation {
            answer: None,
            reason: "It fits.".to_owned(),
            confidence: None,
        }),
        references: Vec::new(),
    }
}

/// A valid must-decide question `id`.
fn must_decide(id: &str) -> Question {
    Question {
        kind: QuestionKind::MustDecide.into(),
        options: vec![option("a", None, false), option("b", None, false)],
        recommendation: None,
        ..assumption(id)
    }
}

/// Opens the set `questions` that `attempt` of `job`, on the work item of `issue`, asks under a
/// new request id, and gives the request id.
async fn open(
    queue: &PgJobQueue,
    job: &JobId,
    issue: u64,
    attempt: &str,
    questions: Vec<Question>,
) -> Uuid {
    let request_id = crate::watch::next_id(None).expect("an id");
    let asker = SetAsker {
        job: job.clone(),
        item: item(issue),
        attempt: AttemptId(attempt.to_owned()),
        request_id,
        agent: "implement".to_owned(),
    };
    let opened = run(queue, async |tx| {
        PgJobQueue::open_question_set_in(tx, &asker, &questions).await
    })
    .await
    .expect("the set opens");
    assert!(
        matches!(opened, question_set_acknowledgement::Result::Opened(_)),
        "{opened:?}"
    );
    request_id
}

/// The jobs of the request `request_id`'s interactions of `kind`, in the order they opened.
async fn jobs_of(admin: &Client, request_id: Uuid, kind: &str) -> Vec<JobId> {
    admin
        .query(
            "SELECT i.job_id FROM mintswarm.interactions i \
             JOIN mintswarm.asks a ON a.ask_id = i.ask_id \
             WHERE a.request_id = $1 AND i.kind = $2 ORDER BY i.interaction_id",
            &[&request_id, &kind],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| JobId(row.get::<_, i64>(0).to_string()))
        .collect()
}

async fn assumptions_of(admin: &Client, request_id: Uuid) -> Vec<JobId> {
    jobs_of(admin, request_id, "INTERACTION_KIND_ASSUMPTION").await
}

/// How the interaction of a job stands: whether its job is live, its ending, outcome and
/// reason, and whether it is closed.
#[derive(Debug, PartialEq, Eq)]
struct Standing {
    live: bool,
    ending: Option<String>,
    outcome: Option<String>,
    reason: Option<String>,
    closed: bool,
}

impl Standing {
    /// An open interaction, neither ended nor closed.
    fn open() -> Self {
        Self {
            live: true,
            ending: None,
            outcome: None,
            reason: None,
            closed: false,
        }
    }

    /// An interaction withdrawn for `reason`.
    fn withdrawn(reason: &str) -> Self {
        Self {
            live: false,
            ending: Some("withdrawn".to_owned()),
            outcome: None,
            reason: Some(reason.to_owned()),
            closed: false,
        }
    }

    /// An assumption that its item's `release` closed.
    fn closed() -> Self {
        Self {
            live: false,
            ending: Some("closed".to_owned()),
            outcome: Some(UNREVIEWED.to_owned()),
            reason: None,
            closed: true,
        }
    }
}

async fn standing(admin: &Client, job: &JobId) -> Standing {
    let key: i64 = job.0.parse().expect("a decimal id");
    let row = admin
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs j WHERE j.id = i.job_id), \
             o.ending, o.outcome, o.reason, i.closed_at IS NOT NULL \
             FROM mintswarm.interactions i \
             LEFT JOIN mintswarm.interaction_outcomes o ON o.interaction_id = i.interaction_id \
             WHERE i.job_id = $1",
            &[&key],
        )
        .await
        .expect("the job has a record");
    Standing {
        live: row.get(0),
        ending: row.get(1),
        outcome: row.get(2),
        reason: row.get(3),
        closed: row.get(4),
    }
}

/// Answers the interaction of `job` as a person.
async fn answer(queue: &PgJobQueue, admin: &Client, job: &JobId) {
    let key: i64 = job.0.parse().expect("a decimal id");
    let id: Uuid = admin
        .query_one(
            "SELECT interaction_id FROM mintswarm.interactions WHERE job_id = $1",
            &[&key],
        )
        .await
        .expect("it has a record")
        .get(0);
    let interaction = InteractionId(id.to_string());
    let answer = Answer {
        outcome: Some("chosen".to_owned()),
        answer: json!({ "choice": ["a"] }),
        answerer: Answerer::Login {
            login: "ann".to_owned(),
            client: PersonClient::Tracker,
        },
        source_url: None,
    };
    let answered = run(queue, async |tx| {
        PgJobQueue::answer_in(
            tx,
            &interaction,
            answer,
            InteractionEnding::Answered,
            Vec::new(),
            Vec::new(),
        )
        .await
    })
    .await
    .expect("the queue answers");
    assert!(matches!(answered, Answered::Accepted(_)), "{answered:?}");
}

/// How the attempt ends.
#[derive(Clone, Copy, Debug)]
enum End {
    /// It reports a failure.
    Failed,
    /// Its lease lapses.
    Lost,
}

/// Ends a leased attempt by `end` among an answered set and two assumptions of its own, an
/// earlier attempt's assumption on the same job and another job's assumption: only its own
/// assumptions are withdrawn, with the path's reason.
async fn withdrawal(end: End) {
    let (_db, queue, admin) = setup().await;
    let (asker, fence) = leased(&queue).await;
    let attempt = fence.attempt.0.clone();
    let earlier = open(&queue, &asker, 1, "earlier", vec![assumption("q1")]).await;
    let other_job = insert(&queue, job(1, JobKind::Implement, Executor::Runner)).await;
    let other = open(&queue, &other_job, 1, "other", vec![assumption("q1")]).await;
    let blocking = open(&queue, &asker, 1, &attempt, vec![must_decide("q1")]).await;
    let answered = jobs_of(&admin, blocking, "INTERACTION_KIND_ANSWER").await;
    answer(&queue, &admin, &answered[0]).await;
    let own = open(
        &queue,
        &asker,
        1,
        &attempt,
        vec![assumption("q1"), assumption("q2")],
    )
    .await;

    let reason = match end {
        End::Failed => {
            let failed = queue
                .fail(fence, AttemptOutcomeKind::Failed, Value::Null, RETRIES)
                .await
                .expect("the queue answers");
            assert!(matches!(failed, Fenced::Accepted(_)), "{failed:?}");
            "the attempt failed"
        }
        End::Lost => {
            admin
                .batch_execute(
                    "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
                     WHERE status = 'JOB_STATUS_LEASED'",
                )
                .await
                .expect("the lease lapses");
            let expired = queue.expire(settings()).await.expect("the queue answers");
            assert_eq!(expired.len(), 1);
            assert_eq!(expired[0].job, asker);
            "the attempt's lease lapsed"
        }
    };

    let own = assumptions_of(&admin, own).await;
    assert_eq!(own.len(), 2);
    for job in &own {
        assert_eq!(
            standing(&admin, job).await,
            Standing::withdrawn(reason),
            "{end:?}"
        );
    }
    for request in [earlier, other] {
        for job in assumptions_of(&admin, request).await {
            assert_eq!(standing(&admin, &job).await, Standing::open(), "{end:?}");
        }
    }
    let kept = standing(&admin, &answered[0]).await;
    assert_eq!(kept.ending.as_deref(), Some("answered"), "{end:?}");
}

#[tokio::test]
async fn a_failed_attempt_withdraws_its_assumptions() {
    withdrawal(End::Failed).await;
}

#[tokio::test]
async fn a_lost_attempt_withdraws_its_assumptions() {
    withdrawal(End::Lost).await;
}

#[tokio::test]
async fn a_failover_keeps_the_assumptions() {
    let (_db, queue, admin) = setup().await;
    let (asker, fence) = leased(&queue).await;
    let attempt = fence.attempt.0.clone();
    let set = open(
        &queue,
        &asker,
        1,
        &attempt,
        vec![must_decide("q1"), assumption("q2")],
    )
    .await;
    let suspended = queue
        .suspend(fence, Value::Null, None)
        .await
        .expect("the queue answers");
    assert!(matches!(suspended, Fenced::Accepted(_)), "{suspended:?}");

    // The failover deletes the suspended job, which its replacement stands in for.
    let rule = EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the failover replaced it".to_owned(),
        extent: Extent::Run,
    };
    run(&queue, async |tx| {
        PgJobQueue::delete_unleased_keeping_in(tx, std::slice::from_ref(&asker), &[], &rule).await
    })
    .await
    .expect("the failover deletes the job");

    let answer = jobs_of(&admin, set, "INTERACTION_KIND_ANSWER").await;
    assert_eq!(
        standing(&admin, &answer[0]).await,
        Standing::withdrawn("the failover replaced it")
    );
    let assumptions = assumptions_of(&admin, set).await;
    assert_eq!(assumptions.len(), 1);
    assert_eq!(standing(&admin, &assumptions[0]).await, Standing::open());
}

/// Opens two assumptions on the work item of issue 1 and one on issue 2, each asked by an open
/// job that keeps its work item when the item's `release` goes; gives the assumptions of issue 1
/// and of issue 2.
async fn assumptions_around_a_release(
    queue: &PgJobQueue,
    admin: &Client,
) -> (Vec<JobId>, Vec<JobId>) {
    let asker = insert(queue, job(1, JobKind::Implement, Executor::Runner)).await;
    let own = open(
        queue,
        &asker,
        1,
        "a1",
        vec![assumption("q1"), assumption("q2")],
    )
    .await;
    let elsewhere = insert(queue, job(2, JobKind::Implement, Executor::Runner)).await;
    let other = open(queue, &elsewhere, 2, "a2", vec![assumption("q1")]).await;
    (
        assumptions_of(admin, own).await,
        assumptions_of(admin, other).await,
    )
}

#[tokio::test]
async fn completing_a_leased_release_closes_the_assumptions() {
    let (_db, queue, admin) = setup().await;
    let (own, other) = assumptions_around_a_release(&queue, &admin).await;
    assert_eq!(own.len(), 2);
    insert(&queue, job(1, JobKind::Release, Executor::Plane)).await;
    let release = take_one(&queue).await;

    let completed = queue
        .complete(
            release.fence,
            SUCCEEDED,
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .expect("the queue answers");
    assert!(matches!(completed, Fenced::Accepted(_)), "{completed:?}");

    for job in &own {
        assert_eq!(standing(&admin, job).await, Standing::closed());
    }
    for job in &other {
        assert_eq!(standing(&admin, job).await, Standing::open());
    }
}

#[tokio::test]
async fn closing_on_unblocking_closes_the_assumptions() {
    let (_db, queue, admin) = setup().await;
    let (own, other) = assumptions_around_a_release(&queue, &admin).await;
    assert_eq!(own.len(), 2);

    // The completion of a `release` on unblocking calls the same routine in its transaction.
    run(&queue, async |tx| {
        PgJobQueue::close_assumptions_in(tx, &ProjectId(PROJECT.to_owned()), &IssueNumber(1)).await
    })
    .await
    .expect("the assumptions close");

    for job in &own {
        assert_eq!(standing(&admin, job).await, Standing::closed());
    }
    for job in &other {
        assert_eq!(standing(&admin, job).await, Standing::open());
    }
}

#[tokio::test]
async fn a_suspension_and_a_normal_end_keep_the_assumptions() {
    let (_db, queue, admin) = setup().await;
    let (asker, fence) = leased(&queue).await;
    let attempt = fence.attempt.0.clone();
    let set = open(&queue, &asker, 1, &attempt, vec![assumption("q1")]).await;
    // Another job keeps the work item when the asking job goes.
    insert(&queue, job(1, JobKind::Implement, Executor::Runner)).await;
    let suspended = queue
        .suspend(fence, Value::Null, None)
        .await
        .expect("the queue answers");
    assert!(matches!(suspended, Fenced::Accepted(_)), "{suspended:?}");
    let assumptions = assumptions_of(&admin, set).await;
    assert_eq!(standing(&admin, &assumptions[0]).await, Standing::open());

    let again = take_one(&queue).await;
    assert_eq!(again.job.id, asker);
    let completed = queue
        .complete(
            again.fence,
            SUCCEEDED,
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .expect("the queue answers");
    assert!(matches!(completed, Fenced::Accepted(_)), "{completed:?}");
    assert_eq!(standing(&admin, &assumptions[0]).await, Standing::open());
}
