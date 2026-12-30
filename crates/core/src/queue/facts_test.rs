//! [`PgJobQueue::complete_with_facts`] and [`PgJobQueue::fail_with_facts`] on a real database:
//! the facts are stored with the end that commits, appended after the body's row locks and before
//! the job log's head, never by an end that rolls back or whose fence is stale, not at all when
//! there are none, and without deadlock beside other appenders of the facts and the job log. A
//! failing's facts are built after the fail, from the decision, the failed attempt's number and
//! the transaction's kept clock, and never for a stale fence.
//!
//! Every completion here inserts an answer interaction and every failure withdraws an assumption
//! its attempt asked, so each end writes job-log rows and takes the job log's head. Lock probes
//! are an admin transaction's `FOR UPDATE NOWAIT`, refused with `55P03` when another transaction
//! holds the row, and rolled back either way.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_domain::ids::{AttemptId, Fence, IssueNumber, JobId, LeaseEpoch, ProjectId};
use mintswarm_domain::queue::{Retries, RetryDecision};
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Fenced, Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem,
    RetrySettings, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, WorkItemKind};
use mintswarm_proto::otlp::{self, Export, Origin};
use mintswarm_proto::runner::v1::{
    AttemptOutcomeKind, Question, QuestionKind, QuestionOption, QuestionRecommendation,
    QuestionShape,
};
use mintswarm_proto::test_fixtures::JOURNAL_LINES;
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::question_sets::SetAsker;
use super::{FailedAttempt, LimitedClient, PgJobQueue, PgJobQueueError};
use crate::facts::{FactsAppended, PgFacts};
use crate::job_log::{NewEvent, PgJobLog, Source};
use crate::limited::LimitedTx;
use crate::migrations;
use crate::queue::LockBounds;
use crate::testing::pg::silent::pool;
use crate::testing::pg::{self, TestDatabase};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 0,
};
/// What a failing with facts answers.
type Failed = Result<Fenced<(RetryDecision, FactsAppended)>, PgJobQueueError>;

const SUCCEEDED: LoggedOutcome = LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded);

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

/// The lock wait of every queue but the one that must give up.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// The rounds each shape of the deadlock test runs.
const ROUNDS: usize = 20;

const LOCK_FACTS_HEAD: &str = "SELECT feed_id FROM mintswarm.facts_head FOR UPDATE";
const LOCK_JOB_LOG_HEAD: &str = "SELECT item_seq FROM mintswarm.job_log_head FOR UPDATE";

/// A migrated database holding [`PROJECT`], the queue on it, waiting at most `lock_wait` for a
/// lock, and an admin connection.
async fn setup_with(lock_wait: Duration) -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1)"
        ))
        .await
        .expect("the project is stored");
    let queue =
        PgJobQueue::new(pool(db.config())).with_lock_bounds(lock_wait, Duration::from_secs(30));
    (db, queue, admin)
}

async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    setup_with(LOCK_WAIT).await
}

/// A connection of its own to the test database.
async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: Default::default(),
    }
}

/// The work item of issue 1.
fn item() -> NewWorkItem {
    NewWorkItem {
        project: ProjectId(PROJECT.to_owned()),
        issue: IssueNumber(1),
        kind: WorkItemKind::Implementation,
        parent: None,
    }
}

/// A job of `kind` for `executor` on the work item of issue 1.
fn job(kind: Kind, executor: Executor) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(item()),
        kind,
        executor,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// An answer interaction with its record: a successor whose insert writes a job-log row.
fn answer_job() -> RecordedJob {
    let kind = Kind::Interaction(InteractionKind::Answer);
    RecordedJob {
        job: job(kind, Executor::Interactive),
        record: Some(NewInteraction {
            subject: json!({ "shown": "answer" }),
            ..NewInteraction::default()
        }),
    }
}

/// Successors that insert one answer interaction, so the completion takes the job log's head.
fn logged_successors() -> Successors {
    Successors {
        jobs: vec![answer_job()],
        ..Successors::default()
    }
}

/// A leased `effect` plane job on the work item of issue 1, as taken.
async fn leased(queue: &PgJobQueue) -> Taken {
    let id = queue
        .insert(
            vec![RecordedJob::from(job(
                Kind::Job(JobKind::Effect),
                Executor::Plane,
            ))],
            Vec::new(),
        )
        .await
        .expect("the job is inserted")
        .remove(0);
    let taken = take_effect(queue).await;
    assert_eq!(taken.job.id, id);
    taken
}

/// The one ready `effect` plane job, taken.
async fn take_effect(queue: &PgJobQueue) -> Taken {
    let mut taken = queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: Some(vec![Kind::Job(JobKind::Effect)]),
                limit: 1,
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

/// A fence of `taken`'s attempt with another lease epoch.
fn stale(taken: &Taken) -> Fence {
    Fence {
        attempt: taken.fence.attempt.clone(),
        lease_epoch: LeaseEpoch(taken.fence.lease_epoch.0 + 1),
    }
}

/// A valid assumption `id`.
fn assumption(id: &str) -> Question {
    let option = |id: &str, recommended, selected: bool| QuestionOption {
        id: id.to_owned(),
        label: format!("Option {id}"),
        consequence: "It follows.".to_owned(),
        trade_off: None,
        recommended: Some(recommended),
        selected: selected.then_some(true),
    };
    Question {
        id: id.to_owned(),
        kind: QuestionKind::Assumption.into(),
        question: "Which?".to_owned(),
        why: "It matters.".to_owned(),
        shape: QuestionShape::One.into(),
        options: vec![option("a", 80, true), option("b", 20, false)],
        recommendation: Some(QuestionRecommendation {
            answer: None,
            reason: "It fits.".to_owned(),
            confidence: None,
        }),
        references: Vec::new(),
    }
}

/// A leased job whose attempt asked an assumption, so failing it withdraws the assumption and
/// takes the job log's head.
async fn leased_with_assumption(queue: &PgJobQueue) -> Taken {
    let taken = leased(queue).await;
    let asker = SetAsker {
        job: taken.job.id.clone(),
        item: item(),
        attempt: AttemptId(taken.fence.attempt.0.clone()),
        request_id: crate::watch::next_id(None).expect("an id"),
        agent: "implement".to_owned(),
    };
    let tx = queue.begin_locked().await.expect("the queue lock is taken");
    let opened = PgJobQueue::open_question_set_in(&tx, &asker, &[assumption("q1")]).await;
    tx.finish(opened).await.expect("the set opens");
    taken
}

/// A record no other call appends: the first golden log line's fact, written by an origin whose
/// host names `shape` and `round` and whose instance id is fresh, so its bytes and hash are its
/// own and it is never deduplicated as an exact copy.
fn record(shape: &str, round: usize) -> Export {
    let line = JOURNAL_LINES
        .lines()
        .find(|line| line.starts_with(r#"{"resourceLogs""#))
        .expect("the golden lines hold a log record");
    let fact = otlp::decode_line(line).expect("a golden line decodes");
    let origin = Origin {
        service_name: "mintswarm-test".into(),
        service_version: "0.1.0".into(),
        instance_id: Uuid::now_v7().to_string(),
        host_name: format!("{shape}-{round}.example"),
    };
    otlp::encode(&fact, &origin).expect("a golden fact encodes")
}

fn records(count: usize) -> Vec<Export> {
    (0..count).map(|round| record("test", round)).collect()
}

async fn scalar<T: for<'a> tokio_postgres::types::FromSql<'a>>(admin: &Client, sql: &str) -> T {
    admin
        .query_one(sql, &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn fact_rows(admin: &Client) -> i64 {
    scalar(admin, "SELECT count(*) FROM mintswarm.facts").await
}

async fn facts_head(admin: &Client) -> Option<Uuid> {
    scalar(admin, "SELECT feed_id FROM mintswarm.facts_head").await
}

/// Waits until a session of the test database waits on a lock.
async fn until_waiting(admin: &Client) {
    tokio::time::timeout(DEADLINE, async {
        loop {
            let waiting: i64 = scalar(
                admin,
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await;
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the end waits on a lock");
}

/// Whether another transaction holds the rows `select` names: `select ... FOR UPDATE NOWAIT`
/// in a transaction of `prober`'s, rolled back after.
async fn held(prober: &Client, select: &str) -> bool {
    prober.batch_execute("BEGIN").await.expect("a transaction");
    let probed = prober
        .query(&format!("{select} FOR UPDATE NOWAIT"), &[])
        .await;
    prober
        .batch_execute("ROLLBACK")
        .await
        .expect("the probe rolls back");
    match probed {
        Ok(_) => false,
        Err(error) if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) => true,
        Err(error) => panic!("the probe failed: {error}"),
    }
}

/// The probe of job `id`'s row.
fn job_row(id: &JobId) -> String {
    format!("SELECT id FROM mintswarm.jobs WHERE id = {}", id.0)
}

const FACTS_HEAD_ROW: &str = "SELECT feed_id FROM mintswarm.facts_head";
const JOB_LOG_HEAD_ROW: &str = "SELECT item_seq FROM mintswarm.job_log_head";

/// Opens a transaction on `holder` that takes `lock`.
async fn hold(holder: &Client, lock: &str) {
    holder.batch_execute("BEGIN").await.expect("a transaction");
    holder.batch_execute(lock).await.expect("the lock is taken");
}

#[tokio::test]
async fn a_completion_with_two_facts_stores_both() {
    let (_db, queue, admin) = setup().await;
    let taken = leased(&queue).await;
    let facts = records(2);
    let completed = queue
        .complete_with_facts(
            taken.fence,
            SUCCEEDED,
            Value::Null,
            logged_successors(),
            None,
            &facts,
        )
        .await
        .expect("the queue answers");
    let Fenced::Accepted((_, appended)) = completed else {
        panic!("the fence is current");
    };
    assert_eq!(appended.stored, 2);
    assert!(appended.refused.is_empty());
    for export in &facts {
        let hash = otlp::sha256(&otlp::to_bytes(export)).to_vec();
        let stored: i64 = admin
            .query_one(
                "SELECT count(*) FROM mintswarm.facts WHERE sha256 = $1",
                &[&hash],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(stored, 1);
    }
    assert_eq!(fact_rows(&admin).await, 2);
}

#[tokio::test]
async fn completion_facts_follow_the_row_locks() {
    let (db, queue, admin) = setup().await;
    let holder = connect(&db).await;
    let taken = leased(&queue).await;
    let id = taken.job.id.clone();
    hold(&holder, LOCK_FACTS_HEAD).await;
    let completing = tokio::spawn(async move {
        queue
            .complete_with_facts(
                taken.fence,
                SUCCEEDED,
                Value::Null,
                logged_successors(),
                None,
                &records(2),
            )
            .await
    });
    until_waiting(&admin).await;
    assert!(held(&admin, &job_row(&id)).await, "the job's row is locked");
    assert!(
        !held(&admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    let completed = tokio::time::timeout(DEADLINE, completing)
        .await
        .expect("the completion ends")
        .expect("the completion does not panic")
        .expect("the queue answers");
    let Fenced::Accepted((_, appended)) = completed else {
        panic!("the fence is current");
    };
    assert_eq!(appended.stored, 2);
    assert_eq!(fact_rows(&admin).await, 2);
}

#[tokio::test]
async fn completion_facts_precede_the_job_log_head() {
    let (db, queue, admin) = setup().await;
    let holder = connect(&db).await;
    let taken = leased(&queue).await;
    hold(&holder, LOCK_JOB_LOG_HEAD).await;
    let completing = tokio::spawn(async move {
        queue
            .complete_with_facts(
                taken.fence,
                SUCCEEDED,
                Value::Null,
                logged_successors(),
                None,
                &records(2),
            )
            .await
    });
    until_waiting(&admin).await;
    assert!(
        held(&admin, FACTS_HEAD_ROW).await,
        "the facts are appended before the job log's head"
    );
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    let completed = tokio::time::timeout(DEADLINE, completing)
        .await
        .expect("the completion ends")
        .expect("the completion does not panic")
        .expect("the queue answers");
    assert!(matches!(completed, Fenced::Accepted(_)), "{completed:?}");
    assert_eq!(fact_rows(&admin).await, 2);
}

#[tokio::test]
async fn a_rolled_back_completion_leaves_no_fact() {
    let (db, queue, admin) = setup_with(Duration::from_millis(200)).await;
    let holder = connect(&db).await;
    let taken = leased(&queue).await;
    let id = taken.job.id.clone();
    hold(&holder, LOCK_JOB_LOG_HEAD).await;
    let completed = queue
        .complete_with_facts(
            taken.fence,
            SUCCEEDED,
            Value::Null,
            logged_successors(),
            None,
            &records(2),
        )
        .await;
    assert!(
        matches!(completed, Err(PgJobQueueError::Lock(_))),
        "{completed:?}"
    );
    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the hold ends");
    assert_eq!(fact_rows(&admin).await, 0);
    assert_eq!(facts_head(&admin).await, None);
    let status: String = admin
        .query_one(
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&id.0.parse::<i64>().expect("a decimal id")],
        )
        .await
        .expect("the job is kept")
        .get(0);
    assert_eq!(status, "JOB_STATUS_LEASED");
}

#[tokio::test]
async fn a_stale_completion_stores_no_fact() {
    let (_db, queue, admin) = setup().await;
    let taken = leased(&queue).await;
    let completed = queue
        .complete_with_facts(
            stale(&taken),
            SUCCEEDED,
            Value::Null,
            logged_successors(),
            None,
            &records(2),
        )
        .await
        .expect("the queue answers");
    assert_eq!(completed, Fenced::Stale);
    assert_eq!(fact_rows(&admin).await, 0);
}

/// Fails a job whose attempt asked an assumption, with two facts, while `holder` holds `lock`,
/// and gives the job's id, the failing task and the probing client.
async fn failing_under(
    lock: &str,
) -> (
    TestDatabase,
    Client,
    Client,
    JobId,
    tokio::task::JoinHandle<Failed>,
) {
    let (db, queue, admin) = setup().await;
    let holder = connect(&db).await;
    let taken = leased_with_assumption(&queue).await;
    let id = taken.job.id.clone();
    hold(&holder, lock).await;
    let failing = tokio::spawn(async move {
        queue
            .fail_with_facts(
                taken.fence,
                AttemptOutcomeKind::Failed.into(),
                Value::Null,
                RETRIES,
                |_: &FailedAttempt| records(2),
            )
            .await
    });
    until_waiting(&admin).await;
    (db, admin, holder, id, failing)
}

/// Ends `holder`'s hold and gives what the failing ended with.
async fn release(holder: &Client, failing: tokio::task::JoinHandle<Failed>) -> FactsAppended {
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    let failed = tokio::time::timeout(DEADLINE, failing)
        .await
        .expect("the failing ends")
        .expect("the failing does not panic")
        .expect("the queue answers");
    let Fenced::Accepted((_, appended)) = failed else {
        panic!("the fence is current");
    };
    appended
}

#[tokio::test]
async fn failure_facts_follow_the_row_locks_and_precede_the_head() {
    let (_db, admin, holder, id, failing) = failing_under(LOCK_FACTS_HEAD).await;
    assert!(held(&admin, &job_row(&id)).await, "the job's row is locked");
    assert!(
        !held(&admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    assert_eq!(release(&holder, failing).await.stored, 2);
    assert_eq!(fact_rows(&admin).await, 2);

    let (_db, admin, holder, _, failing) = failing_under(LOCK_JOB_LOG_HEAD).await;
    assert!(
        held(&admin, FACTS_HEAD_ROW).await,
        "the facts are appended before the job log's head"
    );
    assert_eq!(release(&holder, failing).await.stored, 2);
    assert_eq!(fact_rows(&admin).await, 2);
}

#[tokio::test]
async fn a_stale_failure_stores_no_fact() {
    let (_db, queue, admin) = setup().await;
    let taken = leased_with_assumption(&queue).await;
    let mut built = false;
    let failed = queue
        .fail_with_facts(
            stale(&taken),
            AttemptOutcomeKind::Failed.into(),
            Value::Null,
            RETRIES,
            |_: &FailedAttempt| {
                built = true;
                records(2)
            },
        )
        .await
        .expect("the queue answers");
    assert_eq!(failed, Fenced::Stale);
    assert!(!built, "a stale fence never builds the facts");
    assert_eq!(fact_rows(&admin).await, 0);
}

/// The end stamp the attempt log holds for the attempt of `fence`.
async fn ended_at(admin: &Client, fence: &Fence) -> SystemTime {
    admin
        .query_one(
            "SELECT ended_at FROM mintswarm.job_attempts WHERE attempt = $1",
            &[&fence.attempt.0],
        )
        .await
        .expect("the attempt is logged")
        .get(0)
}

#[tokio::test]
async fn built_failure_facts_see_the_decision_and_attempt() {
    let (_db, queue, admin) = setup().await;
    let mut taken = leased(&queue).await;
    for (attempt, decision) in [
        (1, RETRIES.decide(1)),
        (2, RETRIES.decide(2)),
        (3, RetryDecision::Escalate),
    ] {
        let seen = Arc::new(Mutex::new(None));
        let builder_seen = Arc::clone(&seen);
        let fence = taken.fence.clone();
        let failed = queue
            .fail_with_facts(
                taken.fence,
                AttemptOutcomeKind::Failed.into(),
                Value::Null,
                RETRIES,
                move |failed: &FailedAttempt| {
                    *builder_seen.lock().unwrap() = Some(*failed);
                    records(1)
                },
            )
            .await
            .expect("the queue answers");
        let Fenced::Accepted((answered, appended)) = failed else {
            panic!("the fence is current");
        };
        let seen = seen.lock().unwrap().expect("the builder ran");
        assert_eq!(seen.attempt, attempt);
        assert_eq!(seen.decision, decision);
        assert_eq!(answered, decision);
        assert_eq!(seen.at, ended_at(&admin, &fence).await);
        assert_eq!(appended.stored, 1);
        if attempt < 3 {
            taken = take_effect(&queue).await;
        } else {
            break;
        }
    }
}

#[tokio::test]
async fn a_completion_without_facts_touches_no_facts_table() {
    let (db, queue, admin) = setup().await;
    let holder = connect(&db).await;
    hold(
        &holder,
        "LOCK TABLE mintswarm.facts, mintswarm.facts_head IN ACCESS EXCLUSIVE MODE",
    )
    .await;
    let taken = leased(&queue).await;
    let completed = tokio::time::timeout(
        DEADLINE,
        queue.complete_with_facts(
            taken.fence,
            SUCCEEDED,
            Value::Null,
            logged_successors(),
            None,
            &[],
        ),
    )
    .await
    .expect("a completion without facts waits on no facts lock")
    .expect("the queue answers");
    let Fenced::Accepted((_, appended)) = completed else {
        panic!("the fence is current");
    };
    assert_eq!(appended, FactsAppended::default());
    let taken = leased(&queue).await;
    let completed = tokio::time::timeout(
        DEADLINE,
        queue.complete(
            taken.fence,
            SUCCEEDED,
            Value::Null,
            logged_successors(),
            None,
        ),
    )
    .await
    .expect("the trait's completion waits on no facts lock")
    .expect("the queue answers");
    assert!(matches!(completed, Fenced::Accepted(_)), "{completed:?}");

    let taken = leased(&queue).await;
    let control = tokio::spawn(async move {
        queue
            .complete_with_facts(
                taken.fence,
                SUCCEEDED,
                Value::Null,
                logged_successors(),
                None,
                &records(1),
            )
            .await
    });
    until_waiting(&admin).await;
    assert!(!control.is_finished(), "a completion with a fact waits");
    holder
        .batch_execute("ROLLBACK")
        .await
        .expect("the hold ends");
    let completed = tokio::time::timeout(DEADLINE, control)
        .await
        .expect("the control ends")
        .expect("the control does not panic")
        .expect("the queue answers");
    assert!(matches!(completed, Fenced::Accepted(_)), "{completed:?}");
    assert_eq!(fact_rows(&admin).await, 1);
}

/// A plane event of job `job_id`.
fn plane_event(job_id: i64) -> NewEvent {
    NewEvent {
        job_id: Some(job_id),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: "k".into(),
        body: Vec::new(),
        runner_job: None,
    }
}

/// A READ COMMITTED transaction on a connection of `pool`.
async fn begin(pool: &Pool) -> LimitedTx {
    let object = pool.get().await.expect("the database accepts connections");
    let bounds = LockBounds::new(LOCK_WAIT, Duration::from_secs(30));
    LimitedTx::begin(object, &bounds.tx_limits(false))
        .await
        .expect("a transaction")
}

/// Holds the locks it has a little, so the shapes overlap.
async fn pause(client: &LimitedClient) {
    client
        .batch_execute("SELECT pg_sleep(0.01)")
        .await
        .expect("the database sleeps");
}

/// The completion shape: a leased job completed with one fact and an answer successor.
async fn completion_with_facts(queue: &PgJobQueue, round: usize) {
    let taken = leased(queue).await;
    let completed = queue
        .complete_with_facts(
            taken.fence,
            SUCCEEDED,
            Value::Null,
            logged_successors(),
            None,
            &[record("completion", round)],
        )
        .await
        .expect("the completion commits");
    let Fenced::Accepted((_, appended)) = completed else {
        panic!("the fence is current");
    };
    assert_eq!(appended.stored, 1);
}

/// The log shapes: facts then a job-log row in one transaction, and a job-log row alone in
/// another.
async fn log_appends(pool: &Pool, round: usize) {
    let tx = begin(pool).await;
    let appended = PgFacts::append_in(tx.client(), &[record("log", round)])
        .await
        .expect("the facts append");
    assert_eq!(appended.stored, 1);
    pause(tx.client()).await;
    PgJobLog::append_in(&tx, plane_event(1))
        .await
        .expect("the job log appends");
    tx.commit().await.expect("facts and log commit");
    let tx = begin(pool).await;
    PgJobLog::append_in(&tx, plane_event(2))
        .await
        .expect("the job log appends");
    tx.commit().await.expect("the log alone commits");
}

/// The failing shape: a leased job whose attempt asked an assumption, refused with one fact, so
/// no later round takes it again.
async fn failure_with_facts(queue: &PgJobQueue, round: usize) {
    let taken = leased_with_assumption(queue).await;
    let failed = queue
        .fail_with_facts(
            taken.fence,
            AttemptFailure::refused(AttemptOutcomeKind::Failed),
            Value::Null,
            RETRIES,
            |_: &FailedAttempt| vec![record("failure", round)],
        )
        .await
        .expect("the failing commits");
    let Fenced::Accepted((_, appended)) = failed else {
        panic!("the fence is current");
    };
    assert_eq!(appended.stored, 1);
}

/// The own-transaction shape: facts alone.
async fn facts_alone(facts: &PgFacts, round: usize) {
    let appended = facts
        .append(&[record("alone", round)])
        .await
        .expect("the facts alone commit");
    assert_eq!(appended.stored, 1);
}

#[tokio::test]
async fn completions_with_facts_run_with_log_and_fact_appends_without_deadlock() {
    let (db, queue, admin) = setup().await;
    let logs = pool(db.config());
    let facts = PgFacts::new(pool(db.config())).with_lock_wait(LOCK_WAIT);
    let logged_before: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log").await;
    let completions = async {
        for round in 0..ROUNDS {
            completion_with_facts(&queue, round).await;
        }
    };
    let log = async {
        for round in 0..ROUNDS {
            log_appends(&logs, round).await;
        }
    };
    let alone = async {
        for round in 0..ROUNDS {
            facts_alone(&facts, round).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(completions, log, alone)
    })
    .await
    .expect("every shape ends");
    let rounds = i64::try_from(ROUNDS).unwrap();
    assert_eq!(fact_rows(&admin).await, 3 * rounds);
    let logged: i64 = scalar(&admin, "SELECT count(*) FROM mintswarm.job_log").await;
    // Each completion logs its answer's opening; each log round logs two plane events.
    assert_eq!(logged - logged_before, 3 * rounds);
    let ids: BTreeSet<Uuid> = admin
        .query("SELECT feed_id FROM mintswarm.facts", &[])
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(facts_head(&admin).await, ids.last().copied());
}

#[tokio::test]
async fn failures_with_facts_run_with_log_and_fact_appends_without_deadlock() {
    let (db, queue, admin) = setup().await;
    let logs = pool(db.config());
    let facts = PgFacts::new(pool(db.config())).with_lock_wait(LOCK_WAIT);
    let failures = async {
        for round in 0..ROUNDS {
            failure_with_facts(&queue, round).await;
        }
    };
    let log = async {
        for round in 0..ROUNDS {
            log_appends(&logs, round).await;
        }
    };
    let alone = async {
        for round in 0..ROUNDS {
            facts_alone(&facts, round).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(failures, log, alone)
    })
    .await
    .expect("every shape ends");
    let rounds = i64::try_from(ROUNDS).unwrap();
    assert_eq!(fact_rows(&admin).await, 3 * rounds);
    let ids: BTreeSet<Uuid> = admin
        .query("SELECT feed_id FROM mintswarm.facts", &[])
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(facts_head(&admin).await, ids.last().copied());
}
