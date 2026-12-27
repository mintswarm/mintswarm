//! Runner directives issued in a locked transaction on a real database: a rollback stores and
//! feeds nothing, a Cancel issued with the end or the deletion of its leased job reaches the feed
//! only once that transaction commits, and a directive for an unregistered runner fails its
//! transaction. Every test runs on a database of its own, with a runner link on it whose feed is
//! open.

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{Fence, IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem, RetrySettings, Successors,
    TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::{AttemptOutcomeKind, Directive, directive};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

use super::interactions::{Named, delete_in};
use super::rows::job_key;
use super::{PgJobQueue, PgJobQueueError};
use crate::migrations;
use crate::runner_link::{LinkSettings, RunnerDirectiveFeed, RunnerLink};
use crate::testing::pg::{self, TestDatabase};
use crate::testing::registry::register_runner;

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const LEASE: Duration = Duration::from_secs(60);
/// The link's poll: the feed's fallback wake-up.
const POLL: Duration = Duration::from_millis(200);
/// The bound on a wait for a directive that must come.
const DEADLINE: Duration = Duration::from_secs(5);

/// A migrated database holding [`PROJECT`] and the registered [`RUNNER`], the queue on it, an
/// admin connection, and a runner link on the queue.
async fn setup() -> (TestDatabase, PgJobQueue, Client, RunnerLink) {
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
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let queue = PgJobQueue::new(pool);
    register_runner(queue.pool(), &ProjectId(PROJECT.to_owned()), &runner())
        .await
        .expect("the runner registers");
    let link = RunnerLink::start(
        queue.clone(),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: Duration::from_millis(100),
            poll: POLL,
        },
        RetrySettings::default(),
        |_| {},
    );
    (db, queue, admin, link)
}

fn runner() -> RunnerId {
    RunnerId(RUNNER.to_owned())
}

async fn feed(link: &RunnerLink) -> RunnerDirectiveFeed {
    link.directive_feed(&runner())
        .await
        .expect("the runner is admitted")
}

/// A Cancel of the attempt `fence` names.
fn cancel(fence: &Fence) -> directive::Kind {
    directive::Kind::Cancel(directive::Cancel {
        attempt_id: fence.attempt.0.clone(),
        lease_epoch: fence.lease_epoch.0,
    })
}

/// A Drain with no deadline.
fn drain() -> directive::Kind {
    directive::Kind::Drain(directive::Drain { deadline: None })
}

/// The next directive of `feed`, or `None` when none comes within `wait`.
async fn next_within(feed: &mut RunnerDirectiveFeed, wait: Duration) -> Option<Directive> {
    tokio::time::timeout(wait, feed.next())
        .await
        .ok()
        .map(|next| next.expect("the feed reads"))
}

async fn directive_rows(admin: &Client) -> i64 {
    admin
        .query_one("SELECT count(*) FROM mintswarm.directives", &[])
        .await
        .expect("the test database answers")
        .get(0)
}

async fn job_rows(admin: &Client, job: &JobId) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE id = $1",
            &[&job_key(job).expect("a stored id")],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// A runner `gates` job assigned to [`RUNNER`] and taken by it under a lease: its id and fence.
async fn leased(queue: &PgJobQueue, admin: &Client) -> (JobId, Fence) {
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(1),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Gates),
        executor: Executor::Runner,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    let id = queue
        .insert(vec![job], vec![])
        .await
        .expect("the job is inserted")
        .remove(0);
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() WHERE id = $1",
            &[&job_key(&id).expect("a stored id"), &RUNNER],
        )
        .await
        .expect("the job is assigned");
    let filter = TakeFilter {
        executor: Executor::Runner,
        runner: Some(runner()),
        kinds: None,
        limit: 1,
        retries: RetrySettings::default(),
    };
    let mut taken = queue
        .take(filter, Holder::Runner(runner()), LEASE)
        .await
        .expect("the take is answered");
    assert_eq!(taken.len(), 1, "the runner takes its job");
    (id, taken.remove(0).fence)
}

/// AC1: a directive issued in a transaction that rolls back is neither stored nor fed.
#[tokio::test]
async fn a_rolled_back_directive_is_neither_stored_nor_fed() {
    let (_db, queue, admin, link) = setup().await;
    let mut feed = feed(&link).await;
    let tx = queue.begin_locked().await.expect("the transaction begins");
    PgJobQueue::issue_runner_directive_in(&tx, &runner(), drain())
        .await
        .expect("the directive is issued");
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(directive_rows(&admin).await, 0);
    assert_eq!(next_within(&mut feed, POLL * 3).await, None);
}

/// AC3: a Cancel issued in the transaction that ends its leased job as cancelled reaches the feed
/// only once that transaction commits.
#[tokio::test]
async fn a_cancel_issued_with_the_end_of_its_job_is_fed_after_the_commit() {
    let (_db, queue, admin, link) = setup().await;
    let (job, fence) = leased(&queue, &admin).await;
    let mut feed = feed(&link).await;
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let issued = PgJobQueue::issue_runner_directive_in(&tx, &runner(), cancel(&fence))
        .await
        .expect("the directive is issued");
    let _ended = PgJobQueue::end_leased_in(
        &tx,
        &fence,
        LoggedOutcome::Attempt(AttemptOutcomeKind::Cancelled),
        &Value::Null,
        Successors::default(),
        None,
    )
    .await
    .expect("the job ends");
    assert_eq!(next_within(&mut feed, POLL * 3).await, None);
    assert_eq!(directive_rows(&admin).await, 0);
    tx.finish(Ok::<_, PgJobQueueError>(()))
        .await
        .expect("the transaction commits");
    let fed = next_within(&mut feed, DEADLINE)
        .await
        .expect("the Cancel is fed");
    assert_eq!(fed.directive_id, issued.0);
    assert_eq!(fed.kind, Some(cancel(&fence)));
    assert_eq!(job_rows(&admin, &job).await, 0);
}

/// AC3: a Cancel issued in the transaction that deletes its leased job reaches the feed only once
/// that transaction commits.
#[tokio::test]
async fn a_cancel_issued_with_the_deletion_of_its_job_is_fed_after_the_commit() {
    let (_db, queue, admin, link) = setup().await;
    let (job, fence) = leased(&queue, &admin).await;
    let mut feed = feed(&link).await;
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let issued = PgJobQueue::issue_runner_directive_in(&tx, &runner(), cancel(&fence))
        .await
        .expect("the directive is issued");
    let rule = EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Item,
    };
    let key = job_key(&job).expect("a stored id");
    delete_in(&tx, &[key], &[], Named::ByExtent, Some(&rule))
        .await
        .expect("the job is deleted");
    assert_eq!(next_within(&mut feed, POLL * 3).await, None);
    assert_eq!(directive_rows(&admin).await, 0);
    tx.finish(Ok::<_, PgJobQueueError>(()))
        .await
        .expect("the transaction commits");
    let fed = next_within(&mut feed, DEADLINE)
        .await
        .expect("the Cancel is fed");
    assert_eq!(fed.directive_id, issued.0);
    assert_eq!(fed.kind, Some(cancel(&fence)));
    assert_eq!(job_rows(&admin, &job).await, 0);
}

/// A directive for a runner that is not registered fails its transaction, and nothing is stored.
#[tokio::test]
async fn a_directive_for_an_unregistered_runner_fails_its_transaction() {
    let (_db, queue, admin, _link) = setup().await;
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let issued =
        PgJobQueue::issue_runner_directive_in(&tx, &RunnerId("nobody".to_owned()), drain()).await;
    let finished = tx.finish(issued).await;
    assert!(
        matches!(finished, Err(PgJobQueueError::Postgres(_))),
        "{finished:?}"
    );
    assert_eq!(directive_rows(&admin).await, 0);
}
