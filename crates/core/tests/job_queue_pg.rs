//! The job queue in Postgres: the migration's tables, and `PgJobQueue`'s primitives against a
//! real database: successors written by `complete`, blocking by failed and cancelled jobs,
//! cycles, fences, work items deleted with their last job, the attempt log, the one clock and
//! refused jobs. Postgres refuses the revision facts' migration on a database whose
//! `run_revisions` holds a row. The operator's undo file removes the engine's tables while they
//! are empty, and the tree then applies again. The
//! `notice_kind` and `user_action_echoes` migrations apply headerless, below the code floor
//! cut-over.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations::{self, ApplyError, CODE_FLOOR_CUT_OVER};
use mintswarm_core::queue::{JobReads, JobSelect, PgJobQueue, PgJobQueueError};
use mintswarm_core::testing::merge_reads::unscripted_floors;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::interaction::notice::{NoticeHeader, NoticeKey, Recipients};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::queue::{Retries, RetryDecision};
use mintswarm_domain::records::{Mode, ReviewCaps, ReviewClear};
use mintswarm_proto::job::counters::{Facts, ItemCounters, JobCounters, WorkItem};
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::{EscalationPayload, PlanInput, plan};
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, AttemptFailure, Carry, Coalesced, Completed, Edge, EdgeEnd,
    Expiry, Fenced, Holder, JobQueue, JobScope, LoggedOutcome, NewEdge, NewJob, NewJobScope,
    NewWorkItem, RetrySettings, ServiceScope, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1;
use mintswarm_proto::job::v1::{
    AssignReason, BlockReason, EscalationCause, Executor, InteractionKind, JobKind, JobStatus,
    WorkItemKind,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::error::{DbError, SqlState};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const SHORT_LEASE: Duration = Duration::from_millis(50);
const LAPSE: Duration = Duration::from_millis(200);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

/// The ending a test's deletions give.
fn withdrawn() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Run,
    }
}

/// A pool on `db`. A checkout waits at most 5 seconds, so a lost permit fails instead of
/// hanging.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A plain connection to `db`, for set-up and checks.
async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A migrated database with project [`PROJECT`], its queue and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = admin(&db).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let queue = PgJobQueue::new(pool_on(&db));
    (db, queue, admin)
}

/// A plane job of `kind` on the work item of issue `issue`.
fn plane_job(issue: u64, kind: JobKind) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.into()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(kind),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({"n": issue}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

fn settings() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

fn plane_filter(limit: u32) -> TakeFilter {
    TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: None,
        limit,
        retries: settings(),
    }
}

fn holder() -> Holder {
    Holder::Plane("i-1".into())
}

fn edge(blocked: EdgeEnd, blocker: EdgeEnd) -> NewEdge {
    NewEdge {
        blocked,
        blocker,
        reason: BlockReason::Pipeline,
    }
}

async fn take(queue: &PgJobQueue, limit: u32, lease: Duration) -> Vec<Taken> {
    queue
        .take(plane_filter(limit), holder(), lease)
        .await
        .expect("the queue answers")
}

fn ids(taken: &[Taken]) -> Vec<JobId> {
    taken.iter().map(|taken| taken.job.id.clone()).collect()
}

fn key(id: &JobId) -> i64 {
    id.0.parse().expect("a stored id is a decimal")
}

async fn count(
    admin: &Client,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> i64 {
    admin
        .query_one(sql, params)
        .await
        .expect("the test database answers")
        .get(0)
}

async fn job_count(admin: &Client, id: &JobId) -> i64 {
    count(
        admin,
        "SELECT count(*) FROM mintswarm.jobs WHERE id = $1",
        &[&key(id)],
    )
    .await
}

async fn edges(admin: &Client) -> Vec<(i64, i64, String)> {
    admin
        .query(
            "SELECT blocked_id, blocker_id, reason FROM mintswarm.job_blocks \
             ORDER BY blocked_id, blocker_id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

async fn open_since(admin: &Client, id: &JobId) -> SystemTime {
    admin
        .query_one(
            "SELECT open_since FROM mintswarm.jobs WHERE id = $1",
            &[&key(id)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

async fn status(admin: &Client, id: &JobId) -> String {
    admin
        .query_one(
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&key(id)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

async fn attempt_rows(admin: &Client, id: &JobId) -> i64 {
    count(
        admin,
        "SELECT count(*) FROM mintswarm.job_attempts WHERE job_id = $1",
        &[&key(id)],
    )
    .await
}

#[tokio::test]
async fn pg_job_queue_is_a_job_queue() {
    fn is_a_job_queue<Q: JobQueue>(_: &Q) -> bool {
        true
    }
    let (_db, queue, _admin) = setup().await;
    assert!(is_a_job_queue(&queue));
}

#[tokio::test]
async fn the_migration_creates_the_queue_tables() {
    let (db, _queue, admin) = setup().await;
    let tables: Vec<String> = admin
        .query(
            "SELECT table_name::text FROM information_schema.tables \
             WHERE table_schema = 'mintswarm' AND table_name = ANY($1) ORDER BY table_name",
            &[&vec![
                "work_items",
                "jobs",
                "job_blocks",
                "job_attempts",
                "runners",
                "job_checkpoints",
                "checkpoint_files",
            ]],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(
        tables,
        [
            "checkpoint_files",
            "job_attempts",
            "job_blocks",
            "job_checkpoints",
            "jobs",
            "runners",
            "work_items"
        ]
    );
    let again = migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .unwrap();
    assert!(again.applied.is_empty(), "{:?}", again.applied);
}

#[tokio::test]
async fn complete_swaps_the_job_for_its_successors() {
    let (_db, queue, admin) = setup().await;
    // R is blocked by A.
    let inserted = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(1, JobKind::Release),
            ],
            vec![edge(EdgeEnd::New(1), EdgeEnd::New(0))],
        )
        .await
        .unwrap();
    let (a, r) = (inserted[0].clone(), inserted[1].clone());
    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(ids(&taken), std::slice::from_ref(&a), "R is blocked");

    // Completing A with successor S and the edge "R blocked by S".
    let accepted = queue
        .complete(
            taken[0].fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                jobs: vec![plane_job(1, JobKind::Gates).into()],
                edges: vec![edge(EdgeEnd::Job(r.clone()), EdgeEnd::New(0))],
                repeat_after: None,
                carry: None,
            },
            None,
        )
        .await
        .unwrap();
    let Fenced::Accepted(completed) = accepted else {
        panic!("the fence matched");
    };
    assert!(completed.continued.is_empty());
    assert_eq!(completed.successors.len(), 1);
    let s = completed.successors[0].clone();
    assert_eq!(job_count(&admin, &a).await, 0);
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM mintswarm.job_blocks WHERE blocked_id = $1 OR blocker_id = $1",
            &[&key(&a)]
        )
        .await,
        0
    );
    assert_eq!(
        edges(&admin).await,
        [(
            key(&r),
            key(&s),
            BlockReason::Pipeline.as_str_name().to_owned()
        )]
    );
    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(
        ids(&taken),
        std::slice::from_ref(&s),
        "R stays blocked by S"
    );

    // Completing S with no successors leaves R with no blocker.
    let before = open_since(&admin, &r).await;
    let accepted = queue
        .complete(
            taken[0].fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(accepted, Fenced::Accepted(Completed::default()));
    assert!(
        open_since(&admin, &r).await > before,
        "R joined the open list again"
    );
    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(ids(&taken), [r]);
}

#[tokio::test]
async fn complete_with_a_cycle_in_its_successors_changes_nothing() {
    let (_db, queue, admin) = setup().await;
    let a = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let taken = take(&queue, 1, LEASE).await;
    let refused = queue
        .complete(
            taken[0].fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                jobs: vec![
                    plane_job(1, JobKind::Gates).into(),
                    plane_job(1, JobKind::Push).into(),
                ],
                edges: vec![
                    edge(EdgeEnd::New(0), EdgeEnd::New(1)),
                    edge(EdgeEnd::New(1), EdgeEnd::New(0)),
                ],
                repeat_after: None,
                carry: None,
            },
            None,
        )
        .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::Cycle { .. })),
        "{refused:?}"
    );
    assert_eq!(status(&admin, &a).await, JobStatus::Leased.as_str_name());
    assert_eq!(
        count(&admin, "SELECT count(*) FROM mintswarm.jobs", &[]).await,
        1
    );
    assert_eq!(attempt_rows(&admin, &a).await, 0);
    let revoked = queue
        .renew(vec![taken[0].fence.clone()], LEASE)
        .await
        .unwrap();
    assert!(revoked.is_empty(), "the fence still holds");
}

#[tokio::test]
async fn failed_and_cancelled_blockers_keep_blocking() {
    let (_db, queue, admin) = setup().await;
    let inserted = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(1, JobKind::Gates),
            ],
            vec![edge(EdgeEnd::New(1), EdgeEnd::New(0))],
        )
        .await
        .unwrap();
    let a = inserted[0].clone();
    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(ids(&taken), std::slice::from_ref(&a));
    let decision = queue
        .fail(
            taken[0].fence.clone(),
            AttemptOutcomeKind::Failed,
            Value::Null,
            Retries {
                max_attempts: 3,
                backoff_seconds: 0,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        decision,
        Fenced::Accepted(RetryDecision::Retry {
            delay: Duration::ZERO
        })
    );
    // A is failed and due again, so it is the only job a take returns.
    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(
        ids(&taken),
        std::slice::from_ref(&a),
        "the failed A blocks B"
    );

    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED', lease_holder = NULL, \
             lease_attempt = NULL, lease_granted_at = NULL, lease_expires_at = NULL \
             WHERE id = $1",
            &[&key(&a)],
        )
        .await
        .unwrap();
    assert!(
        take(&queue, 10, LEASE).await.is_empty(),
        "the cancelled A blocks B"
    );
}

#[tokio::test]
async fn link_refuses_a_cycle() {
    let (_db, queue, admin) = setup().await;
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(1, JobKind::Gates),
                plane_job(1, JobKind::Push),
            ],
            vec![],
        )
        .await
        .unwrap();
    let (a, b, c) = (jobs[0].clone(), jobs[1].clone(), jobs[2].clone());
    let link = |blocked: &JobId, blocker: &JobId| Edge {
        blocked: blocked.clone(),
        blocker: blocker.clone(),
        reason: BlockReason::Pipeline,
    };
    queue.link(link(&a, &b)).await.unwrap();
    queue.link(link(&b, &c)).await.unwrap();
    let before = edges(&admin).await;
    let refused = queue.link(link(&c, &a)).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::Cycle { .. })),
        "{refused:?}"
    );
    let refused = queue.link(link(&a, &a)).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::Cycle { .. })),
        "{refused:?}"
    );
    assert_eq!(edges(&admin).await, before);

    let unknown = queue.link(link(&a, &JobId("999999".into()))).await;
    assert!(
        matches!(unknown, Err(PgJobQueueError::UnknownJob(_))),
        "{unknown:?}"
    );
    assert_eq!(edges(&admin).await, before);
}

#[tokio::test]
async fn unlink_reopens_a_job_left_with_no_blocker() {
    let (_db, queue, admin) = setup().await;
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(1, JobKind::Gates),
                plane_job(1, JobKind::Push),
            ],
            vec![
                edge(EdgeEnd::New(2), EdgeEnd::New(0)),
                edge(EdgeEnd::New(2), EdgeEnd::New(1)),
            ],
        )
        .await
        .unwrap();
    let before = open_since(&admin, &jobs[2]).await;
    queue
        .unlink(jobs[2].clone(), jobs[0].clone())
        .await
        .unwrap();
    assert_eq!(open_since(&admin, &jobs[2]).await, before, "still blocked");
    queue
        .unlink(jobs[2].clone(), jobs[1].clone())
        .await
        .unwrap();
    assert!(open_since(&admin, &jobs[2]).await > before);
}

#[tokio::test]
async fn renew_revokes_stale_and_expired_fences() {
    let (_db, queue, admin) = setup().await;
    let mut jobs = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap();
    // The first job: taken, lapsed, taken back and taken again, so its first fence is stale.
    let first = take(&queue, 1, SHORT_LEASE).await.remove(0);
    assert_eq!(first.job.id, jobs[0]);
    tokio::time::sleep(LAPSE).await;
    assert_eq!(queue.expire(settings()).await.unwrap().len(), 1);
    let again = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(again.job.id, jobs[0]);
    assert_ne!(again.fence, first.fence);

    // The second job: taken with a short lease and left to lapse.
    jobs.extend(
        queue
            .insert(vec![plane_job(2, JobKind::Implement)], vec![])
            .await
            .unwrap(),
    );
    let second = take(&queue, 1, SHORT_LEASE).await.remove(0);
    assert_eq!(second.job.id, jobs[1]);
    tokio::time::sleep(LAPSE).await;

    let expiries = |id: &JobId| {
        let id = key(id);
        let admin = &admin;
        async move {
            admin
                .query_one(
                    "SELECT lease_expires_at FROM mintswarm.jobs WHERE id = $1",
                    &[&id],
                )
                .await
                .unwrap()
                .get::<_, Option<SystemTime>>(0)
        }
    };
    let before = (expiries(&jobs[0]).await, expiries(&jobs[1]).await);
    let revoked = queue
        .renew(vec![first.fence.clone(), second.fence.clone()], LEASE)
        .await
        .unwrap();
    assert_eq!(revoked, [first.fence, second.fence]);
    assert_eq!((expiries(&jobs[0]).await, expiries(&jobs[1]).await), before);

    // The current fence renews.
    assert!(
        queue
            .renew(vec![again.fence.clone()], LEASE)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn last_job_takes_its_work_item() {
    let (_db, queue, admin) = setup().await;
    let items = || async {
        count(
            &admin,
            "SELECT count(*) FROM mintswarm.work_items WHERE issue = 1",
            &[],
        )
        .await
    };
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(1, JobKind::Gates),
            ],
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(items().await, 1, "one work item for both jobs");
    queue
        .delete(vec![jobs[0].clone()], withdrawn())
        .await
        .unwrap();
    assert_eq!(items().await, 1);
    queue
        .delete(vec![jobs[1].clone()], withdrawn())
        .await
        .unwrap();
    assert_eq!(items().await, 0);

    // The same for complete.
    queue
        .insert(vec![plane_job(1, JobKind::Release)], vec![])
        .await
        .unwrap();
    assert_eq!(items().await, 1);
    let taken = take(&queue, 1, LEASE).await.remove(0);
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(items().await, 0);
}

/// Installs a test-only trigger on `table` that raises on `event`.
async fn raise_on(admin: &Client, table: &str, event: &str) {
    admin
        .batch_execute(&format!(
            "CREATE FUNCTION mintswarm.raise_in_test() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'raised by the test'; END $$; \
             CREATE TRIGGER raise_in_test BEFORE {event} ON mintswarm.{table} \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.raise_in_test()"
        ))
        .await
        .expect("the test database answers");
}

#[tokio::test]
async fn delete_rolls_back_as_one_transaction() {
    let (_db, queue, admin) = setup().await;
    // J is the last job of item 1; D, of item 2, is blocked only by J.
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(2, JobKind::Implement),
            ],
            vec![edge(EdgeEnd::New(1), EdgeEnd::New(0))],
        )
        .await
        .unwrap();
    let (j, d) = (jobs[0].clone(), jobs[1].clone());
    raise_on(&admin, "jobs", "UPDATE OF open_since").await;
    let failed = queue.delete(vec![j.clone()], withdrawn()).await;
    assert!(
        matches!(failed, Err(PgJobQueueError::Postgres(_))),
        "{failed:?}"
    );
    assert_eq!(job_count(&admin, &j).await, 1);
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM mintswarm.work_items WHERE issue = 1",
            &[]
        )
        .await,
        1
    );
    assert_eq!(
        edges(&admin).await,
        [(
            key(&d),
            key(&j),
            BlockReason::Pipeline.as_str_name().to_owned()
        )]
    );
}

#[tokio::test]
async fn complete_rolls_back_as_one_transaction() {
    let (_db, queue, admin) = setup().await;
    let j = queue
        .insert(vec![plane_job(1, JobKind::Release)], vec![])
        .await
        .unwrap()
        .remove(0);
    let taken = take(&queue, 1, LEASE).await.remove(0);
    raise_on(&admin, "job_attempts", "INSERT").await;
    let failed = queue
        .complete(
            taken.fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                jobs: vec![plane_job(3, JobKind::Prepare).into()],
                edges: vec![],
                repeat_after: None,
                carry: None,
            },
            None,
        )
        .await;
    assert!(
        matches!(failed, Err(PgJobQueueError::Postgres(_))),
        "{failed:?}"
    );
    assert_eq!(status(&admin, &j).await, JobStatus::Leased.as_str_name());
    assert_eq!(
        count(&admin, "SELECT count(*) FROM mintswarm.jobs", &[]).await,
        1,
        "no successor"
    );
    assert_eq!(
        count(&admin, "SELECT count(*) FROM mintswarm.work_items", &[]).await,
        1
    );
    assert!(
        queue
            .renew(vec![taken.fence], LEASE)
            .await
            .unwrap()
            .is_empty(),
        "still leased under the same fence"
    );
}

#[tokio::test]
async fn each_ended_attempt_logs_one_row() {
    let (_db, queue, admin) = setup().await;
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(2, JobKind::Implement),
                plane_job(3, JobKind::Implement),
            ],
            vec![],
        )
        .await
        .unwrap();
    let completed = take(&queue, 1, LEASE).await.remove(0);
    let failed = take(&queue, 1, LEASE).await.remove(0);
    let expired = take(&queue, 1, SHORT_LEASE).await.remove(0);
    assert_eq!(
        ids(&[completed.clone(), failed.clone(), expired.clone()]),
        jobs
    );
    let granted = |id: JobId| {
        let admin = &admin;
        async move {
            admin
                .query_one(
                    "SELECT lease_granted_at FROM mintswarm.jobs WHERE id = $1",
                    &[&key(&id)],
                )
                .await
                .unwrap()
                .get::<_, SystemTime>(0)
        }
    };
    let starts = [
        granted(jobs[0].clone()).await,
        granted(jobs[1].clone()).await,
        granted(jobs[2].clone()).await,
    ];

    queue
        .complete(
            completed.fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            json!({"tokens": 1}),
            Successors::default(),
            None,
        )
        .await
        .unwrap();
    queue
        .fail(
            failed.fence.clone(),
            AttemptOutcomeKind::TimedOut,
            Value::Null,
            RETRIES,
        )
        .await
        .unwrap();
    tokio::time::sleep(LAPSE).await;
    queue.expire(settings()).await.unwrap();
    // A stale fence logs nothing.
    assert_eq!(
        queue
            .complete(
                completed.fence.clone(),
                LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                Value::Null,
                Successors::default(),
                None,
            )
            .await
            .unwrap(),
        Fenced::Stale
    );

    for (index, (taken, outcome)) in [
        (&completed, "ATTEMPT_OUTCOME_KIND_SUCCEEDED"),
        (&failed, "ATTEMPT_OUTCOME_KIND_TIMED_OUT"),
        (&expired, "ATTEMPT_OUTCOME_KIND_LOST"),
    ]
    .into_iter()
    .enumerate()
    {
        let rows = admin
            .query(
                "SELECT project_id, issue, kind, attempt, lease_epoch, executor, started_at, \
                 outcome FROM mintswarm.job_attempts WHERE job_id = $1",
                &[&key(&taken.job.id)],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{outcome}");
        let row = &rows[0];
        assert_eq!(row.get::<_, String>(0), PROJECT);
        assert_eq!(row.get::<_, Option<i64>>(1), Some(index as i64 + 1));
        assert_eq!(row.get::<_, String>(2), "JOB_KIND_IMPLEMENT");
        assert_eq!(row.get::<_, String>(3), taken.fence.attempt.0);
        assert_eq!(row.get::<_, i64>(4) as u64, taken.fence.lease_epoch.0);
        assert_eq!(row.get::<_, String>(5), "plane:i-1");
        assert_eq!(row.get::<_, SystemTime>(6), starts[index]);
        assert_eq!(row.get::<_, String>(7), outcome);
    }
}

#[tokio::test]
async fn stamps_come_from_the_plane_clock() {
    let (_db, queue, admin) = setup().await;
    let job = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let lease = Duration::from_millis(61_234);
    let taken = take(&queue, 1, lease).await.remove(0);
    let row = admin
        .query_one(
            "SELECT lease_granted_at, lease_expires_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    let (granted, expires): (SystemTime, SystemTime) = (row.get(0), row.get(1));
    assert_eq!(expires.duration_since(granted).unwrap(), lease);

    queue
        .fail(
            taken.fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            RETRIES,
        )
        .await
        .unwrap();
    let row = admin
        .query_one(
            "SELECT j.not_before, a.ended_at FROM mintswarm.jobs j \
             JOIN mintswarm.job_attempts a ON a.job_id = j.id WHERE j.id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    let (not_before, ended): (SystemTime, SystemTime) = (row.get(0), row.get(1));
    assert_eq!(
        not_before.duration_since(ended).unwrap(),
        Duration::from_secs(RETRIES.backoff_seconds)
    );
}

#[tokio::test]
async fn a_new_job_waits_its_delay_from_the_plane_clock() {
    let (_db, queue, admin) = setup().await;
    let mut delayed = plane_job(1, JobKind::Implement);
    delayed.delay = Duration::from_secs(3600);
    let job = queue.insert(vec![delayed], vec![]).await.unwrap().remove(0);
    let row = admin
        .query_one(
            "SELECT not_before, created_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .unwrap();
    let (not_before, created): (SystemTime, SystemTime) = (row.get(0), row.get(1));
    assert_eq!(
        not_before.duration_since(created).unwrap(),
        Duration::from_secs(3600)
    );
    assert!(take(&queue, 1, LEASE).await.is_empty());
}

#[tokio::test]
async fn plane_time_is_postgres_now() {
    let (_db, queue, admin) = setup().await;
    let now = || async {
        admin
            .query_one("SELECT clock_timestamp()", &[])
            .await
            .unwrap()
            .get::<_, SystemTime>(0)
    };
    let before = now().await;
    let plane = queue.plane_time().await.unwrap();
    let after = now().await;
    assert!(
        before <= plane && plane <= after,
        "{before:?} {plane:?} {after:?}"
    );
}

#[tokio::test]
async fn every_kind_round_trips_through_an_insert_and_a_take() {
    let (_db, queue, _admin) = setup().await;
    let kinds: Vec<Kind> = specified::<JobKind>()
        .map(Kind::Job)
        .chain(specified::<InteractionKind>().map(Kind::Interaction))
        .collect();
    let jobs = kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            let mut job = plane_job(index as u64 + 1, JobKind::Implement);
            job.kind = *kind;
            if kind.plane_wide() {
                job.scope = NewJobScope::Plane;
            }
            if *kind == Kind::Interaction(InteractionKind::Notice) {
                return notice_job(job, &format!("notice-{index}"));
            }
            recorded(job)
        })
        .collect();
    let inserted = queue.insert(jobs, vec![]).await.unwrap();
    let taken = take(&queue, 1000, LEASE).await;
    assert_eq!(taken.len(), kinds.len());
    for taken in taken {
        let index = inserted.iter().position(|id| *id == taken.job.id).unwrap();
        assert_eq!(taken.job.kind, kinds[index]);
        assert_eq!(taken.job.status, JobStatus::Leased);
        if kinds[index].plane_wide() {
            assert_eq!(taken.job.scope, JobScope::Plane);
        } else if kinds[index] == Kind::Interaction(InteractionKind::Notice) {
            assert!(matches!(taken.job.scope, JobScope::Service(_)));
        } else {
            assert!(matches!(taken.job.scope, JobScope::Item(_)));
        }
        assert_eq!(taken.job.payload, json!({"n": index + 1}));
    }
}

#[tokio::test]
async fn call_kinds_keep_the_executor_they_are_given() {
    let (_db, queue, _admin) = setup().await;
    let calls = [
        (Kind::Job(JobKind::AgentCall), Executor::Runner),
        (Kind::Job(JobKind::CommandCall), Executor::Runner),
        (Kind::Job(JobKind::BuiltinCall), Executor::Plane),
        (Kind::Job(JobKind::BuiltinCall), Executor::Runner),
        (Kind::Job(JobKind::BuiltinCall), Executor::External),
        (Kind::Job(JobKind::EventWait), Executor::External),
        (
            Kind::Interaction(InteractionKind::HumanCall),
            Executor::Interactive,
        ),
    ];
    let jobs = calls
        .iter()
        .zip(1..)
        .map(|((kind, executor), issue)| NewJob {
            kind: *kind,
            executor: *executor,
            ..plane_job(issue, JobKind::Implement)
        })
        .map(recorded)
        .collect();
    let inserted = queue.insert(jobs, vec![]).await.unwrap();
    let mut expected: Vec<(i64, Kind, Executor)> = inserted
        .iter()
        .zip(calls)
        .map(|(id, (kind, executor))| (key(id), kind, executor))
        .collect();

    for &(id, kind, executor) in &expected {
        let read = queue.jobs(&JobSelect::One(id)).await.unwrap();
        let [row] = read.rows.as_slice() else {
            panic!("one {kind} job: {read:?}");
        };
        assert_eq!((row.job.kind, row.job.executor), (kind, executor));
    }
    let project = JobSelect::Project(ProjectId(PROJECT.into()));
    let mut listed: Vec<(i64, Kind, Executor)> = queue
        .jobs(&project)
        .await
        .unwrap()
        .rows
        .iter()
        .map(|row| (key(&row.job.id), row.job.kind, row.job.executor))
        .collect();
    listed.sort_by_key(|(id, ..)| *id);
    expected.sort_by_key(|(id, ..)| *id);
    assert_eq!(listed, expected);
}

/// `job`, with a record when its kind has one.
fn recorded(job: NewJob) -> RecordedJob {
    let record = job.kind.has_record().then(|| NewInteraction {
        subject: json!({}),
        ..NewInteraction::default()
    });
    RecordedJob { job, record }
}

/// `job` as a notice of the project, with no work item, under `key`, with its record.
fn notice_job(mut job: NewJob, key: &str) -> RecordedJob {
    job.scope = NewJobScope::Service(ServiceScope {
        project: ProjectId(PROJECT.into()),
        issue: None,
    });
    let record = NewInteraction {
        subject: json!({}),
        notice: Some(NoticeHeader {
            key: NoticeKey::new(key).expect("the key is not blank"),
            recipients: Recipients::default(),
        }),
        ..NewInteraction::default()
    };
    RecordedJob {
        job,
        record: Some(record),
    }
}

/// An interactive job of `kind` on the work item of issue `issue`.
fn interaction_job(issue: u64, kind: InteractionKind) -> NewJob {
    NewJob {
        kind: Kind::Interaction(kind),
        executor: Executor::Interactive,
        ..plane_job(issue, JobKind::Implement)
    }
}

/// The interaction jobs of project [`PROJECT`] and another project `q`, keyed by name: open
/// ones of each kind, one blocked by a runner job, one held, a runner job, and one of `q`.
async fn interaction_jobs(queue: &PgJobQueue, admin: &Client) -> BTreeMap<&'static str, JobId> {
    let jobs = vec![
        interaction_job(1, InteractionKind::Assumption),
        interaction_job(2, InteractionKind::ReviewRequest),
        interaction_job(3, InteractionKind::Assumption),
        NewJob {
            executor: Executor::Runner,
            ..plane_job(3, JobKind::Implement)
        },
        interaction_job(4, InteractionKind::Assumption),
        interaction_job(5, InteractionKind::Answer),
        interaction_job(6, InteractionKind::Capacity),
        NewJob {
            executor: Executor::Runner,
            ..plane_job(7, JobKind::Implement)
        },
    ];
    let blocked = NewEdge {
        blocked: EdgeEnd::New(2),
        blocker: EdgeEnd::New(3),
        reason: BlockReason::BlockedBy,
    };
    let inserted = queue
        .insert(jobs.into_iter().map(recorded).collect(), vec![blocked])
        .await
        .expect("the test database answers");
    let names = [
        "assumption",
        "review_request",
        "blocked_assumption",
        "blocker",
        "held_assumption",
        "answer",
        "capacity",
        "runner",
    ];
    let mut by_name: BTreeMap<&'static str, JobId> = names.into_iter().zip(inserted).collect();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&key(&by_name["held_assumption"])],
        )
        .await
        .expect("the test database answers");
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ('q', 'q', 1, 1)",
            &[],
        )
        .await
        .expect("the test database answers");
    let mut other = interaction_job(1, InteractionKind::Assumption);
    other.scope = NewJobScope::Item(NewWorkItem {
        project: ProjectId("q".into()),
        issue: IssueNumber(1),
        kind: WorkItemKind::Implementation,
        parent: None,
    });
    let [other_id] = queue
        .insert(vec![recorded(other)], vec![])
        .await
        .expect("the test database answers")
        .try_into()
        .expect("one job is inserted");
    by_name.insert("other_project", other_id);
    by_name
}

/// The listed jobs as (id, kind, executor, blocked), in order of id.
fn listed_interactions(
    listed: &mintswarm_core::queue::ListedInteractions,
) -> Vec<(i64, Kind, Executor, bool)> {
    let mut rows: Vec<_> = listed
        .rows
        .iter()
        .map(|row| {
            let has_record = row.record.is_some();
            let row = &row.listed;
            assert_eq!(has_record, row.job.kind.has_record());
            (
                key(&row.job.id),
                row.job.kind,
                row.job.executor,
                row.blocked(),
            )
        })
        .collect();
    rows.sort_by_key(|(id, ..)| *id);
    rows
}

#[tokio::test]
async fn interaction_listing_by_kind_returns_the_open_interactive_jobs_of_that_kind() {
    let (_db, queue, admin) = setup().await;
    let jobs = interaction_jobs(&queue, &admin).await;
    let project = ProjectId(PROJECT.into());
    let assumption = Kind::Interaction(InteractionKind::Assumption);
    let review_request = Kind::Interaction(InteractionKind::ReviewRequest);

    let listed = queue
        .interaction_jobs(&project, Some(InteractionKind::Assumption), None)
        .await
        .unwrap();
    assert!(listed.known);
    let mut expected = vec![
        (
            key(&jobs["assumption"]),
            assumption,
            Executor::Interactive,
            false,
        ),
        (
            key(&jobs["blocked_assumption"]),
            assumption,
            Executor::Interactive,
            true,
        ),
    ];
    expected.sort_by_key(|(id, ..)| *id);
    assert_eq!(listed_interactions(&listed), expected);
    let blocked = listed
        .rows
        .iter()
        .find(|row| row.listed.job.id == jobs["blocked_assumption"])
        .unwrap();
    assert_eq!(blocked.listed.blocked_by, vec![jobs["blocker"].clone()]);

    let listed = queue
        .interaction_jobs(&project, Some(InteractionKind::ReviewRequest), None)
        .await
        .unwrap();
    assert_eq!(
        listed_interactions(&listed),
        vec![(
            key(&jobs["review_request"]),
            review_request,
            Executor::Interactive,
            false
        )]
    );

    let other = queue
        .interaction_jobs(
            &ProjectId("q".into()),
            Some(InteractionKind::Assumption),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        listed_interactions(&other),
        vec![(
            key(&jobs["other_project"]),
            assumption,
            Executor::Interactive,
            false
        )]
    );

    let unknown = queue
        .interaction_jobs(&ProjectId("unknown".into()), None, None)
        .await
        .unwrap();
    assert!(!unknown.known);
    assert!(unknown.rows.is_empty());
    assert!(matches!(
        queue
            .interaction_jobs(&project, Some(InteractionKind::Unspecified), None)
            .await,
        Err(PgJobQueueError::OutOfRange(_))
    ));
}

#[tokio::test]
async fn interaction_listing_without_a_kind_returns_every_kind_capacity_included() {
    let (_db, queue, admin) = setup().await;
    let jobs = interaction_jobs(&queue, &admin).await;
    let listed = queue
        .interaction_jobs(&ProjectId(PROJECT.into()), None, None)
        .await
        .unwrap();
    let mut expected: Vec<(i64, Kind, Executor, bool)> = [
        ("assumption", InteractionKind::Assumption, false),
        ("review_request", InteractionKind::ReviewRequest, false),
        ("blocked_assumption", InteractionKind::Assumption, true),
        ("answer", InteractionKind::Answer, false),
        ("capacity", InteractionKind::Capacity, false),
    ]
    .into_iter()
    .map(|(name, kind, blocked)| {
        (
            key(&jobs[name]),
            Kind::Interaction(kind),
            Executor::Interactive,
            blocked,
        )
    })
    .collect();
    expected.sort_by_key(|(id, ..)| *id);
    assert_eq!(listed_interactions(&listed), expected);
}

#[tokio::test]
async fn only_service_kinds_may_lack_a_work_item() {
    let (_db, queue, admin) = setup().await;
    let service = |kind: JobKind, issue: Option<u64>| {
        let mut job = plane_job(1, kind);
        job.scope = NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: issue.map(IssueNumber),
        });
        job
    };
    let jobs = queue
        .insert(
            vec![
                service(JobKind::Reconcile, Some(7)),
                service(JobKind::Replan, Some(7)),
                service(JobKind::Sweep, None),
                service(JobKind::ReconcilePull, None),
                service(JobKind::PriorityRead, None),
                service(JobKind::Effect, Some(7)),
                service(JobKind::InteractionDeadline, None),
                service(JobKind::InteractionDeadline, Some(7)),
            ],
            vec![],
        )
        .await
        .unwrap();
    assert_eq!(jobs.len(), 8);
    let taken = take(&queue, 10, LEASE).await;
    assert!(taken.iter().all(|taken| matches!(
        &taken.job.scope,
        JobScope::Service(scope) if scope.project.0 == PROJECT
    )));
    assert!(
        taken
            .iter()
            .any(|taken| taken.job.kind == Kind::Job(JobKind::ReconcilePull)
                && taken.job.scope
                    == JobScope::Service(ServiceScope {
                        project: ProjectId(PROJECT.into()),
                        issue: None,
                    })),
        "{taken:?}"
    );
    assert!(
        taken
            .iter()
            .any(|taken| taken.job.kind == Kind::Job(JobKind::PriorityRead)),
        "{taken:?}"
    );
    assert!(
        taken
            .iter()
            .any(|taken| taken.job.kind == Kind::Job(JobKind::Effect)
                && taken.job.scope
                    == JobScope::Service(ServiceScope {
                        project: ProjectId(PROJECT.into()),
                        issue: Some(IssueNumber(7)),
                    })),
        "{taken:?}"
    );
    for issue in [None, Some(IssueNumber(7))] {
        assert!(
            taken.iter().any(
                |taken| taken.job.kind == Kind::Job(JobKind::InteractionDeadline)
                    && taken.job.scope
                        == JobScope::Service(ServiceScope {
                            project: ProjectId(PROJECT.into()),
                            issue: issue.clone(),
                        })
            ),
            "{issue:?} {taken:?}"
        );
    }
    admin
        .execute(
            "INSERT INTO mintswarm.jobs (project_id, kind, executor) \
             VALUES ($1, 'JOB_KIND_INTERACTION_DEADLINE', 'EXECUTOR_PLANE')",
            &[&PROJECT],
        )
        .await
        .expect("jobs_service_kind admits a deadline job with no work item");

    let refused = queue
        .insert(vec![service(JobKind::Implement, Some(7))], vec![])
        .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::KindScope(_))),
        "{refused:?}"
    );

    for kind in specified::<JobKind>().filter(|kind| !Kind::Job(*kind).may_lack_work_item()) {
        let raw = admin
            .execute(
                "INSERT INTO mintswarm.jobs (project_id, kind, executor) VALUES ($1, $2, 'EXECUTOR_PLANE')",
                &[&PROJECT, &kind.as_str_name()],
            )
            .await
            .expect_err("a job of this kind needs a work item");
        assert_eq!(raw.code(), Some(&SqlState::CHECK_VIOLATION), "{kind}");
        assert_eq!(
            raw.as_db_error().and_then(DbError::constraint),
            Some("jobs_service_kind"),
            "{kind}"
        );
    }

    // Of the interactions, an escalation on a pull request, a review request and a notice alone
    // may carry a project and no work item.
    let mut admitted = Vec::new();
    for kind in specified::<InteractionKind>() {
        let raw = admin
            .execute(
                "INSERT INTO mintswarm.jobs (project_id, issue, kind, executor) \
                 VALUES ($1, 7, $2, 'EXECUTOR_INTERACTIVE')",
                &[&PROJECT, &kind.as_str_name()],
            )
            .await;
        if Kind::Interaction(kind).may_lack_work_item() {
            assert_eq!(raw.as_ref().ok(), Some(&1), "{kind:?}: {raw:?}");
            admitted.push(kind);
            continue;
        }
        let raw = raw.expect_err("an interaction of this kind needs a work item");
        assert_eq!(raw.code(), Some(&SqlState::CHECK_VIOLATION), "{kind:?}");
        assert_eq!(
            raw.as_db_error().and_then(DbError::constraint),
            Some("jobs_service_kind"),
            "{kind:?}"
        );
    }
    assert_eq!(
        admitted,
        [
            InteractionKind::Escalation,
            InteractionKind::ReviewRequest,
            InteractionKind::Notice
        ]
    );
    // An escalation without a work item needs its pull request's number.
    let raw = admin
        .execute(
            "INSERT INTO mintswarm.jobs (project_id, kind, executor) \
             VALUES ($1, 'INTERACTION_KIND_ESCALATION', 'EXECUTOR_INTERACTIVE')",
            &[&PROJECT],
        )
        .await
        .expect_err("an escalation with no work item needs a number");
    assert_eq!(
        raw.as_db_error().and_then(DbError::constraint),
        Some("jobs_service_kind")
    );
}

#[tokio::test]
async fn take_refuses_executors_without_leases() {
    let (_db, queue, _admin) = setup().await;
    for (executor, runner) in [
        (Executor::Interactive, None),
        (Executor::External, None),
        (Executor::Runner, None),
    ] {
        let filter = TakeFilter {
            executor,
            runner,
            kinds: None,
            limit: 1,
            retries: settings(),
        };
        let refused = queue.take(filter, holder(), LEASE).await;
        assert!(
            matches!(refused, Err(PgJobQueueError::Filter(_))),
            "{refused:?}"
        );
    }
    let refused = queue
        .take(
            TakeFilter {
                executor: Executor::Runner,
                runner: Some(RunnerId("r1".into())),
                kinds: None,
                limit: 1,
                retries: settings(),
            },
            Holder::Runner(RunnerId("plane:r1".into())),
            LEASE,
        )
        .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::Holder(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_runner_takes_only_its_assigned_jobs() {
    let (_db, queue, admin) = setup().await;
    let mut job = plane_job(1, JobKind::Implement);
    job.executor = Executor::Runner;
    let jobs = queue.insert(vec![job.clone(), job], vec![]).await.unwrap();
    register_runner(
        queue.pool(),
        &ProjectId(PROJECT.into()),
        &RunnerId("r1".into()),
    )
    .await
    .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = 'r1', assigned_at = now() WHERE id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .unwrap();
    let filter = |runner: &str| TakeFilter {
        executor: Executor::Runner,
        runner: Some(RunnerId(runner.into())),
        kinds: None,
        limit: 10,
        retries: settings(),
    };
    let runner = Holder::Runner(RunnerId("r1".into()));
    assert!(
        queue
            .take(filter("r2"), runner.clone(), LEASE)
            .await
            .unwrap()
            .is_empty()
    );
    let taken = queue
        .take(filter("r1"), runner.clone(), LEASE)
        .await
        .unwrap();
    assert_eq!(ids(&taken), [jobs[0].clone()]);
    assert_eq!(taken[0].job.last_executor, Some(runner));
}

#[tokio::test]
async fn a_coalesce_key_is_held_by_one_job() {
    let (_db, queue, _admin) = setup().await;
    let mut job = plane_job(1, JobKind::Evaluate);
    job.coalesce_key = Some("evaluate:p:1".into());
    queue.insert(vec![job.clone()], vec![]).await.unwrap();
    let refused = queue.insert(vec![job], vec![]).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::DuplicateCoalesceKey(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_edge_index_past_the_new_jobs_is_refused() {
    let (_db, queue, admin) = setup().await;
    let refused = queue
        .insert(
            vec![plane_job(1, JobKind::Implement)],
            vec![edge(EdgeEnd::New(0), EdgeEnd::New(1))],
        )
        .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::EdgeIndex(1))),
        "{refused:?}"
    );
    assert_eq!(
        count(&admin, "SELECT count(*) FROM mintswarm.jobs", &[]).await,
        0
    );
}

/// A plane job of `kind` on issue `issue`'s work item, planned under `key` with `payload`.
fn keyed(issue: u64, kind: JobKind, key: &str, payload: Value) -> NewJob {
    NewJob {
        payload,
        coalesce_key: Some(key.to_owned()),
        ..plane_job(issue, kind)
    }
}

async fn payload(admin: &Client, id: &JobId) -> (Value, bool) {
    let row = admin
        .query_one(
            "SELECT payload::text, rerun FROM mintswarm.jobs WHERE id = $1",
            &[&key(id)],
        )
        .await
        .expect("the test database answers");
    let text: String = row.get(0);
    (
        serde_json::from_str(&text).expect("a stored payload is JSON"),
        row.get(1),
    )
}

#[tokio::test]
async fn coalesce_inserts_on_a_free_key_and_merges_into_an_open_job() {
    let (_db, queue, admin) = setup().await;
    let inserted = queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"a": 1, "b": 1}),
        ))
        .await
        .unwrap();
    let Coalesced::Inserted(id) = inserted else {
        panic!("{inserted:?}");
    };
    let merged = queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"b": 2, "c": 3}),
        ))
        .await
        .unwrap();
    assert_eq!(merged, Coalesced::Merged(id.clone()));
    assert_eq!(
        payload(&admin, &id).await,
        (json!({"a": 1, "b": 2, "c": 3}), false)
    );
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM mintswarm.jobs WHERE coalesce_key = 'evaluate:p:1'",
            &[]
        )
        .await,
        1
    );
}

#[tokio::test]
async fn coalesce_onto_a_leased_job_sets_rerun_and_completion_reopens_it_once() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"a": 1})))
        .await
        .unwrap()
        .job()
        .clone();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(taken.job.id, id);
    let rerun = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"b": 2})))
        .await
        .unwrap();
    assert_eq!(rerun, Coalesced::Rerun(id.clone()));
    assert_eq!(payload(&admin, &id).await, (json!({"a": 1, "b": 2}), true));

    let done = LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded);
    let first = queue
        .complete(taken.fence, done, Value::Null, Successors::default(), None)
        .await
        .unwrap();
    assert_eq!(first, Fenced::Accepted(Completed::default()));
    assert_eq!(status(&admin, &id).await, JobStatus::Open.as_str_name());
    assert!(!payload(&admin, &id).await.1);

    let again = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(again.job.id, id);
    queue
        .complete(again.fence, done, Value::Null, Successors::default(), None)
        .await
        .unwrap();
    assert_eq!(
        job_count(&admin, &id).await,
        0,
        "the second completion deletes"
    );
}

#[tokio::test]
async fn coalesce_merges_into_a_failed_job_and_leaves_a_cancelled_one() {
    let (_db, queue, admin) = setup().await;
    let failed = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"a": 1})))
        .await
        .unwrap()
        .job()
        .clone();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    queue
        .fail(
            taken.fence,
            AttemptOutcomeKind::TimedOut,
            Value::Null,
            RETRIES,
        )
        .await
        .unwrap();
    let merged = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"a": 2})))
        .await
        .unwrap();
    assert_eq!(merged, Coalesced::Merged(failed.clone()));
    assert_eq!(payload(&admin, &failed).await, (json!({"a": 2}), false));

    let cancelled = queue
        .coalesce(keyed(2, JobKind::Evaluate, "evaluate:p:2", json!({"a": 1})))
        .await
        .unwrap()
        .job()
        .clone();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&key(&cancelled)],
        )
        .await
        .unwrap();
    let unchanged = queue
        .coalesce(keyed(2, JobKind::Evaluate, "evaluate:p:2", json!({"a": 2})))
        .await
        .unwrap();
    assert_eq!(unchanged, Coalesced::Unchanged(cancelled.clone()));
    assert_eq!(payload(&admin, &cancelled).await, (json!({"a": 1}), false));
}

#[tokio::test]
async fn coalesce_refuses_a_job_without_a_key_and_a_key_of_another_kind() {
    let (_db, queue, _admin) = setup().await;
    let refused = queue.coalesce(plane_job(1, JobKind::Evaluate)).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::NoCoalesceKey(_))),
        "{refused:?}"
    );
    queue
        .coalesce(keyed(1, JobKind::Evaluate, "k", json!({})))
        .await
        .unwrap();
    let refused = queue
        .coalesce(keyed(1, JobKind::Effect, "k", json!({})))
        .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::CoalesceKind { .. })),
        "{refused:?}"
    );
}

#[tokio::test]
async fn repeat_after_reopens_the_job_with_a_delayed_not_before() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .insert(vec![plane_job(1, JobKind::Evaluate)], vec![])
        .await
        .unwrap()
        .remove(0);
    // One counted failure first, so that the repeat has a count to reset.
    let failed = take(&queue, 1, LEASE).await.remove(0);
    queue
        .fail(
            failed.fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            RETRIES,
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET not_before = now() WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(taken.job.attempts, 1);
    let repeat = Duration::from_secs(3600);
    let before = queue.plane_time().await.unwrap();
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                repeat_after: Some(repeat),
                ..Successors::default()
            },
            None,
        )
        .await
        .unwrap();
    let after = queue.plane_time().await.unwrap();
    assert_eq!(status(&admin, &id).await, JobStatus::Open.as_str_name());
    let row = admin
        .query_one(
            "SELECT not_before, rerun, lease_holder, attempts FROM mintswarm.jobs \
             WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    let not_before: SystemTime = row.get(0);
    assert!(not_before >= before + repeat && not_before <= after + repeat);
    assert!(!row.get::<_, bool>(1));
    assert_eq!(row.get::<_, Option<String>>(2), None);
    assert_eq!(
        row.get::<_, i32>(3),
        0,
        "the repeat resets the counted failures"
    );
    assert!(
        take(&queue, 1, LEASE).await.is_empty(),
        "not before the delay"
    );
    assert_eq!(attempt_rows(&admin, &id).await, 2);
}

#[tokio::test]
async fn repeat_exhausted_reopens_only_an_exhausted_failure() {
    let (_db, queue, admin) = setup().await;
    let twice = Retries {
        max_attempts: 2,
        ..RETRIES
    };
    let id = queue
        .coalesce(keyed(1, JobKind::Evaluate, "k", json!({})))
        .await
        .unwrap()
        .job()
        .clone();
    let after = Duration::from_secs(3600);
    assert_eq!(
        queue.repeat_exhausted("k", twice, after).await.unwrap(),
        None
    );
    assert_eq!(
        queue.repeat_exhausted("none", twice, after).await.unwrap(),
        None
    );

    let taken = take(&queue, 1, LEASE).await.remove(0);
    queue
        .fail(taken.fence, AttemptOutcomeKind::Failed, Value::Null, twice)
        .await
        .unwrap();
    assert_eq!(status(&admin, &id).await, JobStatus::Failed.as_str_name());
    assert_eq!(
        queue.repeat_exhausted("k", twice, after).await.unwrap(),
        None,
        "a failure with retries left is the backoff's"
    );

    admin
        .execute(
            "UPDATE mintswarm.jobs SET not_before = now() WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    let decision = queue
        .fail(taken.fence, AttemptOutcomeKind::Failed, Value::Null, twice)
        .await
        .unwrap();
    assert_eq!(decision, Fenced::Accepted(RetryDecision::Escalate));
    let before = queue.plane_time().await.unwrap();
    assert_eq!(
        queue.repeat_exhausted("k", twice, after).await.unwrap(),
        Some(id.clone())
    );
    let now = queue.plane_time().await.unwrap();
    let row = admin
        .query_one(
            "SELECT status, attempts, not_before FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), JobStatus::Open.as_str_name());
    assert_eq!(row.get::<_, i32>(1), 0);
    let not_before: SystemTime = row.get(2);
    assert!(not_before >= before + after && not_before <= now + after);
    assert!(
        take(&queue, 1, LEASE).await.is_empty(),
        "not before `after`"
    );
}

#[tokio::test]
async fn repeat_exhausted_reopens_a_job_an_expiry_exhausted() {
    let (_db, queue, admin) = setup().await;
    let once = Retries {
        max_attempts: 1,
        ..RETRIES
    };
    let id = queue
        .coalesce(keyed(1, JobKind::Evaluate, "k", json!({})))
        .await
        .unwrap()
        .job()
        .clone();
    let after = Duration::from_secs(3600);
    let taken = take(&queue, 1, SHORT_LEASE).await.remove(0);
    assert_eq!(taken.job.id, id);
    let none_left = Retries {
        max_attempts: 0,
        ..RETRIES
    };
    assert_eq!(
        queue.repeat_exhausted("k", none_left, after).await.unwrap(),
        None,
        "a leased job is its holder's, whatever its count"
    );

    tokio::time::sleep(LAPSE).await;
    let expired = queue
        .expire(RetrySettings {
            default: once,
            by_kind: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].expiry, Expiry::Exhausted);
    let row = admin
        .query_one(
            "SELECT status, attempts FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), JobStatus::Open.as_str_name());
    assert_eq!(row.get::<_, i32>(1), 1);

    let before = queue.plane_time().await.unwrap();
    assert_eq!(
        queue.repeat_exhausted("k", once, after).await.unwrap(),
        Some(id.clone())
    );
    let now = queue.plane_time().await.unwrap();
    let row = admin
        .query_one(
            "SELECT status, attempts, not_before FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(0), JobStatus::Open.as_str_name());
    assert_eq!(row.get::<_, i32>(1), 0);
    let not_before: SystemTime = row.get(2);
    assert!(not_before >= before + after && not_before <= now + after);
    assert_eq!(
        queue.repeat_exhausted("k", once, after).await.unwrap(),
        None,
        "an open job with retries left is not exhausted"
    );
}

#[tokio::test]
async fn take_selects_only_the_named_kinds() {
    let (_db, queue, _admin) = setup().await;
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Evaluate),
                plane_job(2, JobKind::Effect),
            ],
            vec![],
        )
        .await
        .unwrap();
    let filter = TakeFilter {
        kinds: Some(vec![Kind::Job(JobKind::Effect)]),
        ..plane_filter(10)
    };
    let taken = queue.take(filter.clone(), holder(), LEASE).await.unwrap();
    assert_eq!(ids(&taken), [jobs[1].clone()]);
    assert!(
        queue
            .take(filter, holder(), LEASE)
            .await
            .unwrap()
            .is_empty()
    );
    let none = TakeFilter {
        kinds: Some(vec![]),
        ..plane_filter(10)
    };
    assert!(queue.take(none, holder(), LEASE).await.unwrap().is_empty());
    assert_eq!(ids(&take(&queue, 10, LEASE).await), [jobs[0].clone()]);
}

/// The plane-wide `prune_attempts` job.
fn prune_job() -> NewJob {
    NewJob {
        scope: NewJobScope::Plane,
        kind: Kind::Job(JobKind::PruneAttempts),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some("prune_attempts".to_owned()),
    }
}

#[tokio::test]
async fn a_plane_wide_job_has_no_project_and_logs_its_attempt_without_one() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .insert(vec![prune_job()], vec![])
        .await
        .unwrap()
        .remove(0);
    let taken = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(taken.job.scope, JobScope::Plane);
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .unwrap();
    let row = admin
        .query_one(
            "SELECT project_id, issue, kind, outcome FROM mintswarm.job_attempts \
             WHERE job_id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, Option<String>>(0), None);
    assert_eq!(row.get::<_, Option<i64>>(1), None);
    assert_eq!(row.get::<_, String>(2), "JOB_KIND_PRUNE_ATTEMPTS");
    assert_eq!(row.get::<_, String>(3), "ATTEMPT_OUTCOME_KIND_SUCCEEDED");

    let in_item = NewJob {
        scope: plane_job(1, JobKind::Evaluate).scope,
        ..prune_job()
    };
    let refused = queue.insert(vec![in_item], vec![]).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::KindScope(_))),
        "{refused:?}"
    );
    let plane_evaluate = NewJob {
        kind: Kind::Job(JobKind::Evaluate),
        ..prune_job()
    };
    let refused = queue.insert(vec![plane_evaluate], vec![]).await;
    assert!(
        matches!(refused, Err(PgJobQueueError::KindScope(_))),
        "{refused:?}"
    );
    let raw = admin
        .execute(
            "INSERT INTO mintswarm.jobs (kind, executor) VALUES ('JOB_KIND_EVALUATE', 'EXECUTOR_PLANE')",
            &[],
        )
        .await
        .expect_err("only a plane-wide kind may have neither a work item nor a project");
    assert_eq!(raw.code(), Some(&SqlState::CHECK_VIOLATION));
    assert_eq!(
        raw.as_db_error().and_then(DbError::constraint),
        Some("jobs_scope")
    );
    let raw = admin
        .execute(
            "INSERT INTO mintswarm.jobs (project_id, kind, executor) \
             VALUES ($1, 'JOB_KIND_PRUNE_ATTEMPTS', 'EXECUTOR_PLANE')",
            &[&PROJECT],
        )
        .await
        .expect_err("a plane-wide job has no project");
    assert_eq!(raw.code(), Some(&SqlState::CHECK_VIOLATION));
    assert_eq!(
        raw.as_db_error().and_then(DbError::constraint),
        Some("jobs_scope")
    );
}

/// An `evaluate` or `sweep_commit` service job of project [`PROJECT`].
fn service(kind: JobKind, issue: Option<u64>, key: Option<&str>, payload: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: issue.map(IssueNumber),
        }),
        payload,
        coalesce_key: key.map(str::to_owned),
        ..plane_job(1, kind)
    }
}

async fn not_before(admin: &Client, id: &JobId) -> SystemTime {
    admin
        .query_one(
            "SELECT not_before FROM mintswarm.jobs WHERE id = $1",
            &[&key(id)],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

#[tokio::test]
async fn evaluate_and_sweep_commit_are_service_jobs() {
    let (_db, queue, _admin) = setup().await;
    queue
        .insert(
            vec![
                service(JobKind::Evaluate, Some(7), Some("evaluate:p:7"), json!({})),
                service(JobKind::SweepCommit, None, None, json!({"since": "x"})),
            ],
            vec![],
        )
        .await
        .unwrap();
    let taken = take(&queue, 10, LEASE).await;
    let mut scopes: Vec<_> = taken
        .iter()
        .map(|taken| (taken.job.kind, taken.job.scope.clone()))
        .collect();
    scopes.sort_by_key(|(kind, _)| *kind);
    let project = ProjectId(PROJECT.into());
    assert_eq!(
        scopes,
        [
            (
                Kind::Job(JobKind::Evaluate),
                JobScope::Service(ServiceScope {
                    project: project.clone(),
                    issue: Some(IssueNumber(7)),
                })
            ),
            (
                Kind::Job(JobKind::SweepCommit),
                JobScope::Service(ServiceScope {
                    project,
                    issue: None,
                })
            ),
        ]
    );
}

#[tokio::test]
async fn coalesce_pulls_an_open_holder_forward_and_leaves_an_earlier_one_and_a_failed_one() {
    let (_db, queue, admin) = setup().await;
    let hour = Duration::from_secs(3600);
    let delayed = queue
        .coalesce(NewJob {
            delay: hour,
            ..keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"a": 1}))
        })
        .await
        .unwrap()
        .job()
        .clone();
    let before = queue.plane_time().await.unwrap();
    assert!(not_before(&admin, &delayed).await > before + hour / 2);
    let merged = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"b": 1})))
        .await
        .unwrap();
    assert_eq!(merged, Coalesced::Merged(delayed.clone()));
    let after = queue.plane_time().await.unwrap();
    let pulled = not_before(&admin, &delayed).await;
    assert!(pulled >= before && pulled <= after, "pulled to the clock");
    assert_eq!(take(&queue, 1, LEASE).await.len(), 1, "ready at once");

    let early = queue
        .coalesce(keyed(2, JobKind::Evaluate, "evaluate:p:2", json!({})))
        .await
        .unwrap()
        .job()
        .clone();
    let was = not_before(&admin, &early).await;
    queue
        .coalesce(NewJob {
            delay: hour,
            ..keyed(2, JobKind::Evaluate, "evaluate:p:2", json!({"c": 1}))
        })
        .await
        .unwrap();
    assert_eq!(not_before(&admin, &early).await, was, "the earlier stays");

    let failed = queue
        .coalesce(keyed(3, JobKind::Evaluate, "evaluate:p:3", json!({})))
        .await
        .unwrap()
        .job()
        .clone();
    let mut taken = take(&queue, 5, LEASE).await;
    let taken = taken
        .iter()
        .position(|taken| taken.job.id == failed)
        .map(|at| taken.swap_remove(at))
        .expect("the failed holder is taken");
    queue
        .fail(
            taken.fence,
            AttemptOutcomeKind::TimedOut,
            Value::Null,
            RETRIES,
        )
        .await
        .unwrap();
    let backoff = not_before(&admin, &failed).await;
    assert!(backoff > queue.plane_time().await.unwrap(), "in backoff");
    queue
        .coalesce(keyed(3, JobKind::Evaluate, "evaluate:p:3", json!({"d": 1})))
        .await
        .unwrap();
    assert_eq!(
        not_before(&admin, &failed).await,
        backoff,
        "the backoff stays"
    );
}

#[tokio::test]
async fn a_carried_rerun_keeps_the_base_and_the_new_keys() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"sweep": {"id": "1"}, "triggered": {"id": "2"}}),
        ))
        .await
        .unwrap()
        .job()
        .clone();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"triggered": {"id": "3"}, "pull": {"id": "4"}}),
        ))
        .await
        .unwrap();
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                carry: Some(Carry {
                    taken: taken.job.payload.clone(),
                    base: json!({"marker": 1}),
                }),
                ..Successors::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        payload(&admin, &id).await,
        (
            json!({"marker": 1, "triggered": {"id": "3"}, "pull": {"id": "4"}}),
            false
        )
    );
}

#[tokio::test]
async fn a_carried_repeat_with_no_change_leaves_exactly_the_base() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"triggered": {"id": "1"}}),
        ))
        .await
        .unwrap()
        .job()
        .clone();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    let base = json!({"triggered": {"repeat": true, "due": 1}});
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                repeat_after: Some(Duration::from_secs(60)),
                carry: Some(Carry {
                    taken: taken.job.payload.clone(),
                    base: base.clone(),
                }),
                ..Successors::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(payload(&admin, &id).await, (base, false));

    // With an empty base and no change, the payload is the empty object, never NULL.
    let other = queue
        .coalesce(keyed(2, JobKind::Evaluate, "evaluate:p:2", json!({"a": 1})))
        .await
        .unwrap()
        .job()
        .clone();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(taken.job.id, other);
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                repeat_after: Some(Duration::from_secs(60)),
                carry: Some(Carry {
                    taken: taken.job.payload.clone(),
                    base: json!({}),
                }),
                ..Successors::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(payload(&admin, &other).await, (json!({}), false));
}

#[tokio::test]
async fn a_carried_repeat_keeps_a_key_changed_during_the_attempt() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"label": {"id": "1"}}),
        ))
        .await
        .unwrap()
        .job()
        .clone();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    queue
        .coalesce(keyed(
            1,
            JobKind::Evaluate,
            "evaluate:p:1",
            json!({"label": {"id": "2"}}),
        ))
        .await
        .unwrap();
    // The rerun takes precedence over the repeat, and the carry applies to it.
    queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors {
                repeat_after: Some(Duration::from_secs(3600)),
                carry: Some(Carry {
                    taken: taken.job.payload.clone(),
                    base: json!({"b": true}),
                }),
                ..Successors::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        payload(&admin, &id).await,
        (json!({"b": true, "label": {"id": "2"}}), false)
    );
    assert_eq!(
        take(&queue, 1, LEASE).await.len(),
        1,
        "the rerun is at once"
    );
}

#[tokio::test]
async fn a_live_edge_end_on_a_deleted_job_is_skipped() {
    let (_db, queue, admin) = setup().await;
    let jobs = queue
        .insert(
            vec![
                service(JobKind::Evaluate, Some(1), Some("evaluate:p:1"), json!({})),
                service(JobKind::Evaluate, Some(2), Some("evaluate:p:2"), json!({})),
            ],
            vec![],
        )
        .await
        .unwrap();
    let (gone, live) = (jobs[0].clone(), jobs[1].clone());
    queue.delete(vec![gone.clone()], withdrawn()).await.unwrap();
    let commit = queue
        .insert(
            vec![service(JobKind::SweepCommit, None, None, json!({}))],
            vec![
                edge(EdgeEnd::New(0), EdgeEnd::Live(gone.clone())),
                edge(EdgeEnd::New(0), EdgeEnd::Live(live.clone())),
            ],
        )
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        edges(&admin).await,
        [(
            key(&commit),
            key(&live),
            BlockReason::Pipeline.as_str_name().to_owned()
        )]
    );

    let refused = queue
        .insert(
            vec![service(JobKind::SweepCommit, None, None, json!({}))],
            vec![edge(EdgeEnd::New(0), EdgeEnd::Job(gone))],
        )
        .await;
    assert!(
        matches!(refused, Err(PgJobQueueError::UnknownJob(_))),
        "{refused:?}"
    );

    // Once the live blocker finishes, nothing blocks the commit.
    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(ids(&taken), std::slice::from_ref(&live), "the commit waits");
    queue
        .complete(
            taken[0].fence.clone(),
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(ids(&take(&queue, 10, LEASE).await), [commit]);
}

#[tokio::test]
async fn repeat_exhausted_kind_reopens_every_exhausted_job_of_the_kind() {
    let (_db, queue, admin) = setup().await;
    let once = Retries {
        max_attempts: 1,
        ..RETRIES
    };
    let kinds = vec![Kind::Job(JobKind::Evaluate)];
    let filter = TakeFilter {
        kinds: Some(kinds),
        retries: RetrySettings {
            default: once,
            by_kind: BTreeMap::new(),
        },
        ..plane_filter(10)
    };
    let mut jobs = Vec::new();
    for number in 1..=4 {
        let key = format!("evaluate:p:{number}");
        jobs.push(
            queue
                .coalesce(service(
                    JobKind::Evaluate,
                    Some(number),
                    Some(&key),
                    json!({}),
                ))
                .await
                .unwrap()
                .job()
                .clone(),
        );
    }
    let other = queue
        .insert(
            vec![service(JobKind::Sweep, None, Some("sweep:p"), json!({}))],
            vec![],
        )
        .await
        .unwrap()
        .remove(0);
    let mut taken = queue.take(filter, holder(), LEASE).await.unwrap();
    taken.sort_by_key(|taken| key(&taken.job.id));
    assert_eq!(taken.len(), 4);
    let sweep = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(sweep.job.id, other);
    queue
        .fail(sweep.fence, AttemptOutcomeKind::Failed, Value::Null, once)
        .await
        .unwrap();
    // 1 and 2 fail for good, 3 stays leased and 4 is cancelled after failing.
    for taken in [&taken[0], &taken[1], &taken[3]] {
        queue
            .fail(
                taken.fence.clone(),
                AttemptOutcomeKind::Failed,
                Value::Null,
                once,
            )
            .await
            .unwrap();
    }
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&key(&jobs[3])],
        )
        .await
        .unwrap();
    let after = Duration::from_secs(3600);
    let mut reopened = queue
        .repeat_exhausted_kind(Kind::Job(JobKind::Evaluate), once, after)
        .await
        .unwrap();
    reopened.sort_by_key(key);
    assert_eq!(reopened, [jobs[0].clone(), jobs[1].clone()]);
    assert_eq!(
        status(&admin, &jobs[0]).await,
        JobStatus::Open.as_str_name()
    );
    assert_eq!(
        status(&admin, &jobs[2]).await,
        JobStatus::Leased.as_str_name()
    );
    assert_eq!(
        status(&admin, &jobs[3]).await,
        JobStatus::Cancelled.as_str_name()
    );
    assert_eq!(
        status(&admin, &other).await,
        JobStatus::Failed.as_str_name(),
        "another kind"
    );
}

const PLANE_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261203193607_plane.up.sql");
const PLANE_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261203193607_plane.down.sql");
const REGISTRY_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261203221632_runner_registry.up.sql");
const REGISTRY_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261203221632_runner_registry.down.sql");
const PINS_UP: &str = include_str!("../migrations/mintswarm/migrations/20261203231555_pins.up.sql");
const PINS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261203231555_pins.down.sql");
const SERVICE_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261204014144_runner_service.up.sql");
const SERVICE_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261204014144_runner_service.down.sql");
const FIELD_MAPS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261204153634_field_maps.up.sql");
const FIELD_MAPS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261204153634_field_maps.down.sql");
/// The migration that renames the stored executors, statuses, block reasons and work item
/// kinds to their generated `job/v1` names, by its file stem.
const JOB_V1_NAMES: &str = "20261205014607_job_v1_names";
const JOB_V1_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261205014607_job_v1_names.up.sql");
const JOB_V1_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261205014607_job_v1_names.down.sql");
/// The migration that renames the stored attempt outcomes to their generated `runner/v1` names,
/// by its file stem.
const ATTEMPT_OUTCOME_NAMES: &str = "20261205103737_attempt_outcome_names";
const ATTEMPT_OUTCOME_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261205103737_attempt_outcome_names.up.sql");
const ATTEMPT_OUTCOME_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261205103737_attempt_outcome_names.down.sql"
);

/// The migration that renames the stored job kinds, interaction kinds, resume counters and
/// escalation payloads to their generated `job/v1` names, by its file stem.
const JOB_KIND_NAMES: &str = "20261205104047_job_kind_names";
const JOB_KIND_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261205104047_job_kind_names.up.sql");
const JOB_KIND_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261205104047_job_kind_names.down.sql");

/// The migration that renames the assign reasons in effect payloads to their generated `job/v1`
/// names, by its file stem.
const ASSIGN_REASON_NAMES: &str = "20261205134030_assign_reason_names";
const ASSIGN_REASON_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261205134030_assign_reason_names.up.sql");
const ASSIGN_REASON_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261205134030_assign_reason_names.down.sql");

/// The migration that adds the CLA records' tables.
const CLA_UP: &str = include_str!("../migrations/mintswarm/migrations/20261208083542_cla.up.sql");
const CLA_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261208083542_cla.down.sql");

/// The migration that admits the pull request reconcile among the service kinds of
/// `jobs_service_kind`.
const RECONCILE_PULL_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261212105750_reconcile_pull_kind.up.sql");
const RECONCILE_PULL_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261212105750_reconcile_pull_kind.down.sql");

/// The migration that adds the raw issue type to the work-item DAG's rows.
const ITEM_DAG_ISSUE_TYPE_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261212141759_item_dag_issue_type.up.sql");
const ITEM_DAG_ISSUE_TYPE_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261212141759_item_dag_issue_type.down.sql");

/// The migration that adds the tracker fields to the work-item DAG's rows.
const ITEM_DAG_TRACKER_FIELDS_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261212162324_item_dag_tracker_fields.up.sql"
);
const ITEM_DAG_TRACKER_FIELDS_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261212162324_item_dag_tracker_fields.down.sql"
);

/// The migration that adds the priority columns to `jobs` and the `priority_share` table, by its
/// file stem.
const PRIORITY_STORE: &str = "20261212213231_priority_store";
const PRIORITY_STORE_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261212213231_priority_store.up.sql");
const PRIORITY_STORE_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261212213231_priority_store.down.sql");

/// The migration that adds the work-item DAG's pull rows.
const ITEM_DAG_PULLS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261212215211_item_dag_pulls.up.sql");
const ITEM_DAG_PULLS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261212215211_item_dag_pulls.down.sql");
/// The migration that adds the attempt log's index by project, issue and end.
const JOB_ATTEMPTS_ITEM_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261213110026_job_attempts_item.up.sql");
const JOB_ATTEMPTS_ITEM_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261213110026_job_attempts_item.down.sql");
/// The migration that adds a repository's required CI checks.
const REQUIRED_CI_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261213214145_project_repositories_required_ci.up.sql"
);
const REQUIRED_CI_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261213214145_project_repositories_required_ci.down.sql"
);

/// The migration that adds a pinned work item's compiled program sha256.
const PIN_PROGRAM_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261214110018_pin_program.up.sql");
const PIN_PROGRAM_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261214110018_pin_program.down.sql");

/// The migration that adds the Control API's action records.
const ACTIONS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261214195034_actions.up.sql");
const ACTIONS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261214195034_actions.down.sql");
/// The migration that adds the approved shape's record of pushed heads.
const PULL_HEAD_SHAPES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261214210251_pull_head_shapes.up.sql");
const PULL_HEAD_SHAPES_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261214210251_pull_head_shapes.down.sql");
/// The migration that adds the pipeline engine's state tables.
const PIPELINE_RUNS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261215093645_pipeline_runs.up.sql");
const PIPELINE_RUNS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261215093645_pipeline_runs.down.sql");

/// The migration that adds the facts of a revision to `run_revisions`.
const REVISION_FACTS: &str = "20261216152253_run_revision_facts";
const REVISION_FACTS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261216152253_run_revision_facts.up.sql");
const REVISION_FACTS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261216152253_run_revision_facts.down.sql");

/// The migration that adds `run_results` and the columns that tell apart the calls of one call
/// site.
const RUN_TABLES: &str = "20261218094106_run_tables";
const RUN_TABLES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261218094106_run_tables.up.sql");
const RUN_TABLES_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261218094106_run_tables.down.sql");

const INTERACTION_RECORDS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261219165617_interaction_records.up.sql");
const INTERACTION_RECORDS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261219165617_interaction_records.down.sql");

/// The migration that adds a pinned work item's policy sha256.
const PIN_POLICY_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261220101921_pin_policy.up.sql");
const PIN_POLICY_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261220101921_pin_policy.down.sql");

/// The migration that admits an `effect` job without a work item among the service kinds of
/// `jobs_service_kind`.
const EFFECT_KIND_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261220143505_effect_service_kind.up.sql");
const EFFECT_KIND_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261220143505_effect_service_kind.down.sql");

/// The migration that admits a review request interaction without a work item among the kinds
/// of `jobs_service_kind`.
const REVIEW_REQUEST_KIND_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261224211437_review_request_service_kind.up.sql"
);
const REVIEW_REQUEST_KIND_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261224211437_review_request_service_kind.down.sql"
);

/// The migration that admits a notice interaction without a work item among the kinds of
/// `jobs_service_kind`, and adds the notices' key and recipient columns to `interactions`.
const NOTICE_KIND_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261226153037_notice_kind.up.sql");
const NOTICE_KIND_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261226153037_notice_kind.down.sql");

/// The migration that adds the SecretStore's versioned entries, `secret_versions`.
const SECRET_STORE_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261223071137_secret_store.up.sql");
const SECRET_STORE_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261223071137_secret_store.down.sql");

/// The migration that adds the pipeline run a job is bound to.
const JOB_BOUND_RUN_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261223122944_job_bound_run.up.sql");
const JOB_BOUND_RUN_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261223122944_job_bound_run.down.sql");

/// The migration that adds the stamp of a bound job whose home is away.
const JOB_HOME_AWAY_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261223175542_job_home_away.up.sql");
const JOB_HOME_AWAY_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261223175542_job_home_away.down.sql");

/// The migration that adds the auth records' tables.
const AUTH_RECORDS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261224090506_auth_records.up.sql");
const AUTH_RECORDS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261224090506_auth_records.down.sql");
const LOGIN_TOKENS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261224104421_login_tokens.up.sql");
const LOGIN_TOKENS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261224104421_login_tokens.down.sql");
/// The migration that adds the github sessions' facts, the device logins and the RepoRole cache.
const GITHUB_LOGIN_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261224195319_github_login.up.sql");
const GITHUB_LOGIN_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261224195319_github_login.down.sql");
/// The migration that adds a pre-session's provider and what a web device login shows.
const PRE_SESSION_PROVIDER_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261226113121_pre_session_provider.up.sql");
const PRE_SESSION_PROVIDER_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261226113121_pre_session_provider.down.sql");
/// The migration that adds a loopback redirect's redirect URI to the pre-sessions.
const OIDC_LOGIN_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229210114_oidc_login.up.sql");
const OIDC_LOGIN_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229210114_oidc_login.down.sql");
const ADMIN_WINDOW_OPENER_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261230041118_admin_window_opener.up.sql");
const ADMIN_WINDOW_OPENER_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261230041118_admin_window_opener.down.sql");
/// The migration that adds the telemetry sink's table.
const RUNNER_TELEMETRY_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261230174646_runner_telemetry.up.sql");
const RUNNER_TELEMETRY_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261230174646_runner_telemetry.down.sql");
/// The migration that adds the plane's running totals.
const TOTALS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261230183125_totals.up.sql");
const TOTALS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261230183125_totals.down.sql");
/// The migration that admits the interaction deadline job without a work item.
const INTERACTION_DEADLINE_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20270102142449_interaction_deadline_kind.up.sql"
);
const INTERACTION_DEADLINE_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20270102142449_interaction_deadline_kind.down.sql"
);
/// The migration that adds the item rules of permission requests.
const ITEM_RULES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261226113634_item_permission_rules.up.sql");
const ITEM_RULES_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261226113634_item_permission_rules.down.sql"
);
/// The migration that adds the runner directives.
const RUNNER_DIRECTIVES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261227152515_runner_directives.up.sql");
const RUNNER_DIRECTIVES_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261227152515_runner_directives.down.sql");
/// The migration that adds the envoy's grants cache.
const APP_GRANTS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261228000051_app_grants.up.sql");
const APP_GRANTS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261228000051_app_grants.down.sql");

/// The file an operator runs to undo [`PIPELINE_RUNS_UP`], as `docs/architecture/job-queue.md`
/// says.
const UNDO_PIPELINE_RUNS: &str = include_str!("../operations/undo_pipeline_runs.sql");

/// The migration that adds the job-log follower's checkpoint and the attempt log's job index.
const JOB_LOG_FOLLOWER_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261216104722_job_log_follower.up.sql");
const JOB_LOG_FOLLOWER_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261216104722_job_log_follower.down.sql");

/// The migration that admits the priority read among the service kinds of `jobs_service_kind`
/// and lets `priority_from` name the issue a raised level came from.
const PRIORITY_READS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261213020659_priority_reads.up.sql");
const PRIORITY_READS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261213020659_priority_reads.down.sql");
const ACCOUNT_NICKNAME_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261216115108_runner_account_nickname.up.sql"
);
const ACCOUNT_NICKNAME_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261216115108_runner_account_nickname.down.sql"
);
/// The migration that adds the ticket drafts.
const TICKET_DRAFTS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261216201304_ticket_drafts.up.sql");
const TICKET_DRAFTS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261216201304_ticket_drafts.down.sql");
const REPLY_TABLES_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261228033110_item_drafts_and_steer_messages.up.sql"
);
const REPLY_TABLES_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261228033110_item_drafts_and_steer_messages.down.sql"
);
/// The migration that adds intake trust's collaborator permission cache.
const TRUST_PERMISSIONS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261228213343_trust_permissions.up.sql");
const TRUST_PERMISSIONS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261228213343_trust_permissions.down.sql");
const ADMITTED_PERMISSION_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261229010240_item_dag_admitted_permission.up.sql"
);
const ADMITTED_PERMISSION_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261229010240_item_dag_admitted_permission.down.sql"
);
/// The migration that adds the tracking items' recorded source items.
const ITEM_SOURCES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261228235511_item_sources.up.sql");
const ITEM_SOURCES_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261228235511_item_sources.down.sql");
/// The migration that admits an escalation on a pull request without a work item.
const PULL_ESCALATIONS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229010411_pull_escalations.up.sql");
const PULL_ESCALATIONS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229010411_pull_escalations.down.sql");
/// The migration that adds the field-id cache.
const FIELD_IDS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229022816_field_ids.up.sql");
const FIELD_IDS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229022816_field_ids.down.sql");
/// The migration that gives drafts a revision and the plane its highest issued revision.
const DRAFT_REVISION_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229063854_item_draft_revision.up.sql");
const DRAFT_REVISION_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229063854_item_draft_revision.down.sql");
/// The migration that adds the plane's facts table and its head row.
const FACTS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229080711_facts.up.sql");
const FACTS_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229080711_facts.down.sql");
/// The migration that adds the user action records' echo linking columns and indexes.
const USER_ACTION_ECHOES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261229195848_user_action_echoes.up.sql");
const USER_ACTION_ECHOES_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261229195848_user_action_echoes.down.sql");
/// The migration that keeps an installation's role from being null.
const ROLE_REQUIRED_UP: &str = include_str!(
    "../migrations/mintswarm/migrations/20261230104833_installation_role_required.up.sql"
);
const ROLE_REQUIRED_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261230104833_installation_role_required.down.sql"
);

/// The version of an embedded file: the leading 14 digits of its file name.
fn version_of_file(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.get(..14)
        .unwrap_or_else(|| panic!("{path} starts with a version"))
}

/// The embedded files of the migrations before the one with file stem `stem`.
fn tree_before(stem: &str) -> Vec<(&'static str, &'static [u8])> {
    let version = &stem[..14];
    migrations::embedded()
        .iter()
        .copied()
        .filter(|(path, _)| version_of_file(path) < version)
        .collect()
}

/// The embedded files of the migrations up to and including the one with file stem `stem`.
fn tree_through(stem: &str) -> Vec<(&'static str, &'static [u8])> {
    let version = &stem[..14];
    migrations::embedded()
        .iter()
        .copied()
        .filter(|(path, _)| version_of_file(path) <= version)
        .collect()
}

/// Runs migration text `sql` on `admin` in one transaction, in the `mintswarm` schema.
async fn run_migration(admin: &Client, sql: &str, what: &str) {
    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {sql} COMMIT;"
        ))
        .await
        .unwrap_or_else(|error| panic!("{what} applies: {error:?}"));
}

/// The `mintswarm` schema as the catalog holds it: its relations, their columns, constraints
/// and indexes, each as one line, sorted.
async fn catalog(admin: &Client) -> Vec<String> {
    admin
        .query(
            "SELECT 'relation ' || c.relname || ' ' || c.relkind::text \
             FROM pg_class c WHERE c.relnamespace = 'mintswarm'::regnamespace \
             UNION ALL \
             SELECT 'column ' || c.relname || '.' || a.attname || ' ' || a.attnum::text || ' ' \
                 || format_type(a.atttypid, a.atttypmod) || ' ' || a.attnotnull::text || ' ' \
                 || a.attidentity::text || ' ' || coalesce(pg_get_expr(d.adbin, d.adrelid), '') \
             FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE c.relnamespace = 'mintswarm'::regnamespace AND c.relkind = 'r' \
                 AND a.attnum > 0 AND NOT a.attisdropped \
             UNION ALL \
             SELECT 'constraint ' || c.relname || '.' || k.conname || ' ' \
                 || pg_get_constraintdef(k.oid) \
             FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
             WHERE k.connamespace = 'mintswarm'::regnamespace \
             UNION ALL \
             SELECT 'index ' || indexdef FROM pg_indexes WHERE schemaname = 'mintswarm' \
             ORDER BY 1",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// How many rows of `mintswarm` there are in each of `pg_class`, `pg_proc` and `pg_type`, the
/// last without table row types and their arrays.
async fn schema_objects(admin: &Client) -> (i64, i64, i64) {
    let row = admin
        .query_one(
            "SELECT \
               (SELECT count(*) FROM pg_class WHERE relnamespace = 'mintswarm'::regnamespace), \
               (SELECT count(*) FROM pg_proc WHERE pronamespace = 'mintswarm'::regnamespace), \
               (SELECT count(*) FROM pg_type t \
                WHERE t.typnamespace = 'mintswarm'::regnamespace AND t.typrelid = 0 \
                  AND NOT EXISTS (SELECT 1 FROM pg_type r \
                                  WHERE r.oid = t.typelem AND r.typrelid <> 0))",
            &[],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1), row.get(2))
}

#[tokio::test]
async fn the_plane_migration_reverts_and_applies_again() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    let before = catalog(&admin).await;
    assert!(!before.is_empty(), "the applier created the schema");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(&admin, TOTALS_DOWN, "the totals' down migration").await;
    run_migration(
        &admin,
        RUNNER_TELEMETRY_DOWN,
        "the runner telemetry's down migration",
    )
    .await;
    run_migration(
        &admin,
        ROLE_REQUIRED_DOWN,
        "the installation role's down migration",
    )
    .await;
    run_migration(
        &admin,
        ADMIN_WINDOW_OPENER_DOWN,
        "the admin window opener's down migration",
    )
    .await;
    run_migration(&admin, OIDC_LOGIN_DOWN, "the oidc login's down migration").await;
    run_migration(
        &admin,
        USER_ACTION_ECHOES_DOWN,
        "the user action echoes' down migration",
    )
    .await;
    run_migration(&admin, FACTS_DOWN, "the facts' down migration").await;
    run_migration(
        &admin,
        DRAFT_REVISION_DOWN,
        "the draft revision's down migration",
    )
    .await;
    run_migration(&admin, FIELD_IDS_DOWN, "the field ids' down migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    run_migration(
        &admin,
        ADMITTED_PERMISSION_DOWN,
        "the admitted permission's down migration",
    )
    .await;
    run_migration(
        &admin,
        ITEM_SOURCES_DOWN,
        "the item sources' down migration",
    )
    .await;
    run_migration(
        &admin,
        TRUST_PERMISSIONS_DOWN,
        "the trust permissions' down migration",
    )
    .await;
    run_migration(
        &admin,
        REPLY_TABLES_DOWN,
        "the reply tables' down migration",
    )
    .await;
    run_migration(&admin, APP_GRANTS_DOWN, "the app grants' down migration").await;
    run_migration(
        &admin,
        RUNNER_DIRECTIVES_DOWN,
        "the runner directives' down migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
    run_migration(&admin, ITEM_RULES_DOWN, "the item rules' down migration").await;
    run_migration(
        &admin,
        PRE_SESSION_PROVIDER_DOWN,
        "the pre-session provider's down migration",
    )
    .await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_DOWN,
        "the review request service kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        GITHUB_LOGIN_DOWN,
        "the github login's down migration",
    )
    .await;
    run_migration(
        &admin,
        LOGIN_TOKENS_DOWN,
        "the login tokens' down migration",
    )
    .await;
    run_migration(
        &admin,
        AUTH_RECORDS_DOWN,
        "the auth records' down migration",
    )
    .await;
    run_migration(
        &admin,
        JOB_HOME_AWAY_DOWN,
        "the job home away's down migration",
    )
    .await;
    run_migration(
        &admin,
        JOB_BOUND_RUN_DOWN,
        "the job bound run's down migration",
    )
    .await;
    run_migration(
        &admin,
        SECRET_STORE_DOWN,
        "the SecretStore's down migration",
    )
    .await;
    run_migration(
        &admin,
        EFFECT_KIND_DOWN,
        "the effect service kind's down migration",
    )
    .await;
    run_migration(&admin, PIN_POLICY_DOWN, "the pin policy's down migration").await;
    run_migration(
        &admin,
        INTERACTION_RECORDS_DOWN,
        "the interaction records' down migration",
    )
    .await;
    run_migration(&admin, RUN_TABLES_DOWN, "the run tables' down migration").await;
    run_migration(
        &admin,
        TICKET_DRAFTS_DOWN,
        "the ticket drafts' down migration",
    )
    .await;
    run_migration(
        &admin,
        REVISION_FACTS_DOWN,
        "the revision facts' down migration",
    )
    .await;
    run_migration(
        &admin,
        ACCOUNT_NICKNAME_DOWN,
        "the account nickname's down migration",
    )
    .await;
    run_migration(
        &admin,
        JOB_LOG_FOLLOWER_DOWN,
        "the job-log follower's down migration",
    )
    .await;
    run_migration(
        &admin,
        PIPELINE_RUNS_DOWN,
        "the pipeline runs' down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_HEAD_SHAPES_DOWN,
        "the pull head shapes' down migration",
    )
    .await;
    run_migration(&admin, ACTIONS_DOWN, "the action records' down migration").await;
    run_migration(&admin, PIN_PROGRAM_DOWN, "the pin program's down migration").await;
    run_migration(
        &admin,
        REQUIRED_CI_DOWN,
        "the required CI checks' down migration",
    )
    .await;
    run_migration(
        &admin,
        JOB_ATTEMPTS_ITEM_DOWN,
        "the attempt log item index's down migration",
    )
    .await;
    run_migration(
        &admin,
        PRIORITY_READS_DOWN,
        "the priority reads' down migration",
    )
    .await;
    run_migration(
        &admin,
        ITEM_DAG_PULLS_DOWN,
        "the DAG pull rows' down migration",
    )
    .await;
    run_migration(
        &admin,
        PRIORITY_STORE_DOWN,
        "the priority store's down migration",
    )
    .await;
    run_migration(
        &admin,
        ITEM_DAG_TRACKER_FIELDS_DOWN,
        "the DAG tracker fields' down migration",
    )
    .await;
    run_migration(
        &admin,
        ITEM_DAG_ISSUE_TYPE_DOWN,
        "the DAG issue type's down migration",
    )
    .await;
    run_migration(
        &admin,
        RECONCILE_PULL_DOWN,
        "the pull request reconcile kind's down migration",
    )
    .await;
    run_migration(&admin, CLA_DOWN, "the CLA records' down migration").await;
    run_migration(
        &admin,
        ASSIGN_REASON_DOWN,
        "the assign reason names' down migration",
    )
    .await;
    run_migration(&admin, JOB_KIND_DOWN, "the job kind names' down migration").await;
    run_migration(
        &admin,
        ATTEMPT_OUTCOME_DOWN,
        "the attempt outcome names' down migration",
    )
    .await;
    run_migration(&admin, JOB_V1_DOWN, "the job/v1 names' down migration").await;
    run_migration(&admin, FIELD_MAPS_DOWN, "the field maps' down migration").await;
    run_migration(&admin, SERVICE_DOWN, "the runner service's down migration").await;
    run_migration(&admin, PINS_DOWN, "the pins' down migration").await;
    run_migration(&admin, REGISTRY_DOWN, "the registry's down migration").await;
    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {REFUSED_DOWN} {PLANE_DOWN} COMMIT;"
        ))
        .await
        .expect("the down migration applies");
    assert_eq!(
        schema_objects(&admin).await,
        (0, 0, 0),
        "the down migration drops everything"
    );
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {PLANE_UP} {REFUSED_UP} COMMIT;"
        ))
        .await
        .expect("the up migration applies again");
    run_migration(&admin, REGISTRY_UP, "the registry's up migration").await;
    run_migration(&admin, PINS_UP, "the pins' up migration").await;
    run_migration(&admin, SERVICE_UP, "the runner service's up migration").await;
    run_migration(&admin, FIELD_MAPS_UP, "the field maps' up migration").await;
    run_migration(&admin, JOB_V1_UP, "the job/v1 names' up migration").await;
    run_migration(
        &admin,
        ATTEMPT_OUTCOME_UP,
        "the attempt outcome names' up migration",
    )
    .await;
    run_migration(&admin, JOB_KIND_UP, "the job kind names' up migration").await;
    run_migration(
        &admin,
        ASSIGN_REASON_UP,
        "the assign reason names' up migration",
    )
    .await;
    run_migration(&admin, CLA_UP, "the CLA records' up migration").await;
    run_migration(
        &admin,
        RECONCILE_PULL_UP,
        "the pull request reconcile kind's up migration",
    )
    .await;
    run_migration(
        &admin,
        ITEM_DAG_ISSUE_TYPE_UP,
        "the DAG issue type's up migration",
    )
    .await;
    run_migration(
        &admin,
        ITEM_DAG_TRACKER_FIELDS_UP,
        "the DAG tracker fields' up migration",
    )
    .await;
    run_migration(
        &admin,
        PRIORITY_STORE_UP,
        "the priority store's up migration",
    )
    .await;
    run_migration(&admin, ITEM_DAG_PULLS_UP, "the DAG pull rows' up migration").await;
    run_migration(
        &admin,
        PRIORITY_READS_UP,
        "the priority reads' up migration",
    )
    .await;
    run_migration(
        &admin,
        JOB_ATTEMPTS_ITEM_UP,
        "the attempt log item index's up migration",
    )
    .await;
    run_migration(
        &admin,
        REQUIRED_CI_UP,
        "the required CI checks' up migration",
    )
    .await;
    run_migration(&admin, PIN_PROGRAM_UP, "the pin program's up migration").await;
    run_migration(&admin, ACTIONS_UP, "the action records' up migration").await;
    run_migration(
        &admin,
        PULL_HEAD_SHAPES_UP,
        "the pull head shapes' up migration",
    )
    .await;
    run_migration(&admin, PIPELINE_RUNS_UP, "the pipeline runs' up migration").await;
    run_migration(
        &admin,
        JOB_LOG_FOLLOWER_UP,
        "the job-log follower's up migration",
    )
    .await;
    run_migration(
        &admin,
        ACCOUNT_NICKNAME_UP,
        "the account nickname's up migration",
    )
    .await;
    run_migration(
        &admin,
        REVISION_FACTS_UP,
        "the revision facts' up migration",
    )
    .await;
    run_migration(&admin, TICKET_DRAFTS_UP, "the ticket drafts' up migration").await;
    run_migration(&admin, RUN_TABLES_UP, "the run tables' up migration").await;
    run_migration(
        &admin,
        INTERACTION_RECORDS_UP,
        "the interaction records' up migration",
    )
    .await;
    run_migration(&admin, PIN_POLICY_UP, "the pin policy's up migration").await;
    run_migration(
        &admin,
        EFFECT_KIND_UP,
        "the effect service kind's up migration",
    )
    .await;
    run_migration(&admin, SECRET_STORE_UP, "the SecretStore's up migration").await;
    run_migration(&admin, JOB_BOUND_RUN_UP, "the job bound run's up migration").await;
    run_migration(&admin, JOB_HOME_AWAY_UP, "the job home away's up migration").await;
    run_migration(&admin, AUTH_RECORDS_UP, "the auth records' up migration").await;
    run_migration(&admin, LOGIN_TOKENS_UP, "the login tokens' up migration").await;
    run_migration(&admin, GITHUB_LOGIN_UP, "the github login's up migration").await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_UP,
        "the review request service kind's up migration",
    )
    .await;
    run_migration(
        &admin,
        PRE_SESSION_PROVIDER_UP,
        "the pre-session provider's up migration",
    )
    .await;
    run_migration(&admin, ITEM_RULES_UP, "the item rules' up migration").await;
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        RUNNER_DIRECTIVES_UP,
        "the runner directives' up migration",
    )
    .await;
    run_migration(&admin, APP_GRANTS_UP, "the app grants' up migration").await;
    run_migration(&admin, REPLY_TABLES_UP, "the reply tables' up migration").await;
    run_migration(
        &admin,
        TRUST_PERMISSIONS_UP,
        "the trust permissions' up migration",
    )
    .await;
    run_migration(&admin, ITEM_SOURCES_UP, "the item sources' up migration").await;
    run_migration(
        &admin,
        ADMITTED_PERMISSION_UP,
        "the admitted permission's up migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(&admin, FIELD_IDS_UP, "the field ids' up migration").await;
    run_migration(
        &admin,
        DRAFT_REVISION_UP,
        "the draft revision's up migration",
    )
    .await;
    run_migration(&admin, FACTS_UP, "the facts' up migration").await;
    run_migration(
        &admin,
        USER_ACTION_ECHOES_UP,
        "the user action echoes' up migration",
    )
    .await;
    run_migration(&admin, OIDC_LOGIN_UP, "the oidc login's up migration").await;
    run_migration(
        &admin,
        ADMIN_WINDOW_OPENER_UP,
        "the admin window opener's up migration",
    )
    .await;
    run_migration(
        &admin,
        ROLE_REQUIRED_UP,
        "the installation role's up migration",
    )
    .await;
    run_migration(
        &admin,
        RUNNER_TELEMETRY_UP,
        "the runner telemetry's up migration",
    )
    .await;
    run_migration(&admin, TOTALS_UP, "the totals' up migration").await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    assert_eq!(catalog(&admin).await, before);
    queue.schema_ready().await.expect("the schema is ready");
}

/// The tables the undo file drops.
const ENGINE_TABLES: [&str; 9] = [
    "pipeline_runs",
    "run_frames",
    "frame_counters",
    "run_revisions",
    "run_results",
    "run_resources",
    "run_limits",
    "work_item_owner",
    "pending_events",
];

/// Every row of every table of `mintswarm` but the engine's nine, each as its table's name and
/// its JSON, sorted.
async fn other_rows(admin: &Client) -> Vec<String> {
    let tables = admin
        .query(
            "SELECT relname::text FROM pg_class \
             WHERE relnamespace = 'mintswarm'::regnamespace AND relkind = 'r'",
            &[],
        )
        .await
        .expect("the test database answers");
    let mut rows = Vec::new();
    for table in tables.iter().map(|row| row.get::<_, String>(0)) {
        if ENGINE_TABLES.contains(&table.as_str()) {
            continue;
        }
        let read = format!("SELECT row_to_json(t)::text FROM mintswarm.{table} t");
        for row in admin
            .query(&read, &[])
            .await
            .expect("the test database answers")
        {
            rows.push(format!("{table} {}", row.get::<_, String>(0)));
        }
    }
    rows.sort();
    rows
}

/// The ledger's rows, each as its version and its JSON, the time it was applied included, by
/// version.
async fn ledger(admin: &Client) -> Vec<(String, String)> {
    admin
        .query(
            "SELECT version, row_to_json(l)::text FROM mintswarm_migrations.ledger l \
             ORDER BY version",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

/// A database as the version before the migration with file stem `stem` left it, with a row in
/// several tables that are not the engine's.
async fn migrated_before(stem: &str) -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(&tree_before(stem))
        .await
        .unwrap_or_else(|error| panic!("the test database is migrated up to {stem}: {error:?}"));
    let admin = admin(&db).await;
    admin
        .batch_execute(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('p', 'p', 1, 1); \
             INSERT INTO mintswarm.priority_share (project_id, level) VALUES ('p', 'high'); \
             INSERT INTO mintswarm.runners (runner_id, state, project_id, public_key) \
             VALUES ('r', 'online', 'p', decode(repeat('ab', 32), 'hex')); \
             INSERT INTO mintswarm.job_log (item_seq, runner_id, kind) \
             VALUES (gen_random_uuid(), 'r', 'runner event')",
        )
        .await
        .expect("the rows are stored");
    insert_priority_row(&admin, 1, None, None, 1, None)
        .await
        .expect("a work item and its job are stored");
    (db, admin)
}

/// A run in `pipeline_runs`.
const ENGINE_RUN: &str = "INSERT INTO mintswarm.pipeline_runs \
     (run_id, project_id, issue, pipeline, definitions_digest, program_sha256, trigger_kind, \
     trigger_subject, status, admitted_at) \
     VALUES (gen_random_uuid(), 'p', 1, 'implement', repeat('1', 64), repeat('2', 64), 'issue', \
     '{}', 'active', now())";

/// Runs the undo file as `psql` does, and gives the message it stops with, if any. `psql` ends its
/// session then, which rolls back the open transaction.
async fn undo(admin: &Client) -> Result<(), String> {
    let Err(error) = admin.batch_execute(UNDO_PIPELINE_RUNS).await else {
        return Ok(());
    };
    admin
        .batch_execute("ROLLBACK")
        .await
        .expect("the transaction rolls back");
    let error = error.as_db_error().expect("the database refuses");
    assert_eq!(error.code(), &SqlState::RAISE_EXCEPTION, "{error:?}");
    Err(error.message().to_owned())
}

/// The down file gives the tree before the migration back, and the up file the tree that ends
/// with it. Both run on that tree, so the migrations after it take no part.
#[tokio::test]
async fn the_revision_facts_migration_reverts_to_the_tree_before_it() {
    let (_before_db, before) = migrated_before(REVISION_FACTS).await;
    let (db, _) = pg::migrated_database(&tree_through(REVISION_FACTS))
        .await
        .expect("the test database is migrated through the revision facts");
    let admin = admin(&db).await;
    let full = catalog_by_name(&admin).await;
    for _ in 0..2 {
        run_migration(
            &admin,
            REVISION_FACTS_DOWN,
            "the revision facts' down migration",
        )
        .await;
        assert_eq!(
            catalog_by_name(&admin).await,
            catalog_by_name(&before).await
        );
        run_migration(
            &admin,
            REVISION_FACTS_UP,
            "the revision facts' up migration",
        )
        .await;
        assert_eq!(catalog_by_name(&admin).await, full);
    }
}

#[tokio::test]
async fn postgres_refuses_the_revision_facts_where_run_revisions_holds_a_row() {
    let (db, admin) = migrated_before(REVISION_FACTS).await;
    admin
        .batch_execute(&format!(
            "{ENGINE_RUN}; \
             INSERT INTO mintswarm.run_frames \
             (frame_id, run_id, call_path, position, pass, status) \
             SELECT gen_random_uuid(), run_id, 'root', 0, 1, 'active' \
             FROM mintswarm.pipeline_runs; \
             INSERT INTO mintswarm.run_revisions \
             (run_id, frame_id, call_path, output, pass, kind, sha256, validity, recorded_at) \
             SELECT run_id, frame_id, 'root/1', 'out', 1, 'plan', repeat('3', 64), 'valid', now() \
             FROM mintswarm.run_frames"
        ))
        .await
        .expect("a revision is stored");
    let revisions = async || -> Vec<String> {
        admin
            .query(
                "SELECT row_to_json(v)::text FROM mintswarm.run_revisions v",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| row.get(0))
            .collect()
    };
    let before = (
        catalog(&admin).await,
        ledger(&admin).await,
        revisions().await,
        other_rows(&admin).await,
    );
    assert_eq!(before.2.len(), 1);

    // The migration is the first pending one in both trees, so it is the one that fails, and
    // Postgres rolls it back.
    let through = tree_through(REVISION_FACTS);
    for tree in [&through[..], migrations::embedded()] {
        let refused = migrations::apply(db.config(), tree, &unscripted_floors()).await;
        let Err(ApplyError::Failed { file, .. }) = refused else {
            panic!("Postgres refuses the migration, not {refused:?}");
        };
        assert!(file.contains(REVISION_FACTS), "{file}");
        let after = (
            catalog(&admin).await,
            ledger(&admin).await,
            revisions().await,
            other_rows(&admin).await,
        );
        assert_eq!(after, before);
    }
}

/// The down file of the run tables gives the tree before them back, and the up file the tree that
/// ends with them.
#[tokio::test]
async fn the_run_tables_migration_reverts_to_the_tree_before_it() {
    let (_before_db, before) = migrated_before(RUN_TABLES).await;
    let (db, _) = pg::migrated_database(&tree_through(RUN_TABLES))
        .await
        .expect("the test database is migrated through the run tables");
    let admin = admin(&db).await;
    let full = catalog_by_name(&admin).await;
    for _ in 0..2 {
        run_migration(&admin, RUN_TABLES_DOWN, "the run tables' down migration").await;
        assert_eq!(
            catalog_by_name(&admin).await,
            catalog_by_name(&before).await
        );
        run_migration(&admin, RUN_TABLES_UP, "the run tables' up migration").await;
        assert_eq!(catalog_by_name(&admin).await, full);
    }
}

#[tokio::test]
async fn postgres_refuses_the_run_tables_where_run_revisions_holds_a_row() {
    let (db, admin) = migrated_before(RUN_TABLES).await;
    admin
        .batch_execute(&format!(
            "{ENGINE_RUN}; \
             INSERT INTO mintswarm.run_frames \
             (frame_id, run_id, call_path, position, pass, status) \
             SELECT gen_random_uuid(), run_id, 'root', 0, 1, 'active' \
             FROM mintswarm.pipeline_runs; \
             INSERT INTO mintswarm.run_revisions \
             (run_id, frame_id, call_path, output, pass, kind, sha256, validity, recorded_at, \
             revision_id) \
             SELECT run_id, frame_id, 'root/1', 'out', 1, 'plan', repeat('3', 64), 'valid', now(), \
             gen_random_uuid() FROM mintswarm.run_frames"
        ))
        .await
        .expect("a revision is stored");
    let revisions = async || -> Vec<String> {
        admin
            .query(
                "SELECT row_to_json(v)::text FROM mintswarm.run_revisions v",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| row.get(0))
            .collect()
    };
    let before = (
        catalog(&admin).await,
        ledger(&admin).await,
        revisions().await,
        other_rows(&admin).await,
    );
    assert_eq!(before.2.len(), 1);

    // The migration is the first pending one in both trees, so it is the one that fails, and
    // Postgres rolls it back.
    let through = tree_through(RUN_TABLES);
    for tree in [&through[..], migrations::embedded()] {
        let refused = migrations::apply(db.config(), tree, &unscripted_floors()).await;
        let Err(ApplyError::Failed { file, .. }) = refused else {
            panic!("Postgres refuses the migration, not {refused:?}");
        };
        assert!(file.contains(RUN_TABLES), "{file}");
        let after = (
            catalog(&admin).await,
            ledger(&admin).await,
            revisions().await,
            other_rows(&admin).await,
        );
        assert_eq!(after, before);
    }
}

const NOTICE_KIND: &str = "20261226153037_notice_kind";
const USER_ACTION_ECHOES: &str = "20261229195848_user_action_echoes";

#[tokio::test]
async fn the_notice_kind_and_user_action_echoes_migrations_apply_headerless_below_the_cut_over() {
    let tree = tree_through(USER_ACTION_ECHOES);
    for stem in [NOTICE_KIND, USER_ACTION_ECHOES] {
        assert!(&stem[..14] <= CODE_FLOOR_CUT_OVER, "{stem}");
        let up = format!("mintswarm/migrations/{stem}.up.sql");
        let (_, bytes) = tree
            .iter()
            .find(|(path, _)| *path == up)
            .unwrap_or_else(|| panic!("{up} is in the tree"));
        let text = std::str::from_utf8(bytes).expect("the file is UTF-8");
        assert!(
            !text.contains("code-floor"),
            "{up} has no code-floor header"
        );
    }

    let (db, admin) = migrated_before(NOTICE_KIND).await;
    let outcome = migrations::apply(db.config(), &tree, &unscripted_floors())
        .await
        .unwrap_or_else(|error| panic!("both migrations apply: {error:?}"));
    let applied: Vec<String> = outcome
        .applied
        .iter()
        .map(|applied| format!("{}_{}", applied.version, applied.name))
        .collect();
    assert_eq!(
        (applied.first(), applied.last()),
        (
            Some(&NOTICE_KIND.to_owned()),
            Some(&USER_ACTION_ECHOES.to_owned())
        ),
        "both are applied, in version order, with the files between them: {applied:?}"
    );

    let floors: Vec<(String, Option<i64>)> = admin
        .query(
            "SELECT version, floor_change FROM mintswarm_migrations.ledger \
             WHERE version = ANY($1) ORDER BY version",
            &[&vec![&NOTICE_KIND[..14], &USER_ACTION_ECHOES[..14]]],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        floors,
        [
            (NOTICE_KIND[..14].to_owned(), None),
            (USER_ACTION_ECHOES[..14].to_owned(), None),
        ]
    );
    for index in [
        "mintswarm.interactions_notice_key_unique",
        "mintswarm.user_actions_echo_delivery_id",
    ] {
        let exists: bool = admin
            .query_one("SELECT to_regclass($1) IS NOT NULL", &[&index])
            .await
            .expect("the test database answers")
            .get(0);
        assert!(exists, "{index}");
    }
}

/// The migrations the undo file undoes, by version. A later migration over the engine's tables
/// adds its version here, as the undo file's comment says it does there.
const UNDONE: [&str; 3] = ["20261215093645", "20261216152253", "20261218094106"];

/// One undo step on a database as `migrated_before` gives it, or as an earlier step left it, and
/// the run that applies `tree` after it. The undo step removes the engine's tables and the undone
/// migrations' ledger rows alone, and leaves the queue not ready, since the review log's facts
/// are gone. The run then applies every migration of `tree` that the ledger does not hold, and
/// gives the catalogue `full`. Returns the applied versions.
///
/// The rows of the other tables are compared after the undo step, and after the run when it
/// applied the undone migrations alone: a later migration may write to those tables itself.
async fn undo_and_apply(
    db: &TestDatabase,
    admin: &Client,
    tree: &[(&str, &[u8])],
    full: &[String],
) -> Vec<String> {
    let rows = other_rows(admin).await;
    let mut others = ledger(admin).await;
    others.retain(|(version, _)| !UNDONE.contains(&version.as_str()));

    assert_eq!(undo(admin).await, Ok(()));
    assert_eq!(ledger(admin).await, others);
    assert_eq!(other_rows(admin).await, rows);
    assert!(
        matches!(
            PgJobQueue::new(pool_on(db)).schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ),
        "the queue waits for the facts' migration"
    );

    // Run again, it says that there is nothing to undo and changes nothing.
    let after = catalog(admin).await;
    let refused = undo(admin).await.expect_err("nothing is left to undo");
    assert!(refused.starts_with("nothing to undo"), "{refused}");
    assert_eq!(catalog(admin).await, after);
    assert_eq!(ledger(admin).await, others);

    let mut pending: Vec<&str> = tree
        .iter()
        .filter(|(path, _)| path.ends_with(".up.sql"))
        .map(|(path, _)| version_of_file(path))
        .filter(|version| !others.iter().any(|(known, _)| known == version))
        .collect();
    pending.sort_unstable();
    let outcome = migrations::apply(db.config(), tree, &unscripted_floors())
        .await
        .expect("the tree applies after the undo step");
    let applied: Vec<String> = outcome.applied.into_iter().map(|a| a.version).collect();
    assert_eq!(applied, pending);
    assert_eq!(catalog(admin).await, full);
    let mut kept = ledger(admin).await;
    kept.retain(|(version, _)| !applied.contains(version));
    assert_eq!(kept, others);
    if applied == UNDONE {
        assert_eq!(other_rows(admin).await, rows);
    }
    applied
}

/// The catalogue of a new database that `tree` was applied to.
async fn fresh_catalog(tree: &[(&str, &[u8])]) -> Vec<String> {
    let (db, _) = pg::migrated_database(tree)
        .await
        .expect("the test database is migrated");
    catalog(&admin(&db).await).await
}

#[tokio::test]
async fn after_the_undo_step_the_tree_applies_and_every_other_row_is_still_there() {
    assert!(
        UNDO_PIPELINE_RUNS.contains(PIPELINE_RUNS_DOWN),
        "the undo file drops what the migration's down file drops"
    );

    // The tree that ends with the run tables, on a database that has the facts: the undone
    // migrations alone are applied, so every row of the other tables is compared after the run,
    // whatever the later migrations do.
    let through = tree_through(RUN_TABLES);
    let full = fresh_catalog(&through).await;
    let (db, database) = migrated_before(RUN_TABLES).await;
    let rows = other_rows(&database).await;
    for table in ["projects", "runners", "job_log", "work_items", "jobs"] {
        assert!(
            rows.iter().any(|row| row.starts_with(&format!("{table} "))),
            "{table} holds a row"
        );
    }
    let applied = undo_and_apply(&db, &database, &through, &full).await;
    assert_eq!(applied, UNDONE);

    // The embedded tree. The first time the undo step undoes the one migration, and the run
    // applies the later migrations too; the second time it undoes the facts' and the run tables'
    // migrations as well, `run_results` among the tables, and the run applies the undone ones
    // alone. The database starts without the facts, so the queue is not ready before the first
    // step, and it is ready after each run.
    let tree = migrations::embedded();
    let full = fresh_catalog(tree).await;
    let (db, database) = migrated_before(REVISION_FACTS).await;
    let queue = PgJobQueue::new(pool_on(&db));
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    let first = undo_and_apply(&db, &database, tree, &full).await;
    for version in UNDONE {
        assert!(first.iter().any(|applied| applied == version), "{first:?}");
    }
    queue
        .schema_ready()
        .await
        .expect("the schema is ready after the first run");
    let second = undo_and_apply(&db, &database, tree, &full).await;
    assert_eq!(second, UNDONE);
    queue
        .schema_ready()
        .await
        .expect("the schema is ready after the second run");
}

#[tokio::test]
async fn the_undo_step_refuses_while_an_engine_table_holds_a_row() {
    let (_db, admin) = migrated_before(REVISION_FACTS).await;
    let before = (catalog(&admin).await, ledger(&admin).await);
    // The other three tables cannot hold a row without one in `pipeline_runs`.
    for (table, insert) in [
        ("pipeline_runs", ENGINE_RUN),
        (
            "run_resources",
            "INSERT INTO mintswarm.run_resources \
             (resource_id, project_id, issue, run_id, effect, resource, owner_kind, created_at) \
             VALUES (gen_random_uuid(), 'p', 1, gen_random_uuid(), 'label', '{}', 'work_item', \
             now())",
        ),
        (
            "run_limits",
            "INSERT INTO mintswarm.run_limits VALUES ('p', 'pr', 12, 'recovery', 1)",
        ),
        (
            "work_item_owner",
            "INSERT INTO mintswarm.work_item_owner \
             VALUES ('p', 'work_item', 1, '', NULL, 1, now())",
        ),
        (
            "pending_events",
            "INSERT INTO mintswarm.pending_events \
             VALUES (gen_random_uuid(), 'p', 'work_item', 1, '', 'comment', 'comment', '{}', \
             now())",
        ),
    ] {
        admin
            .batch_execute(insert)
            .await
            .unwrap_or_else(|error| panic!("{table} takes a row: {error:?}"));
        let refused = undo(&admin).await.expect_err(table);
        assert!(refused.contains("holds a row"), "{table}: {refused}");
        assert_eq!(
            (catalog(&admin).await, ledger(&admin).await),
            before,
            "{table}"
        );
        let deleted = admin
            .execute(&format!("DELETE FROM mintswarm.{table}"), &[])
            .await
            .expect("the test database answers");
        assert_eq!(deleted, 1, "{table} still holds its row");
    }
    assert_eq!(
        undo(&admin).await,
        Ok(()),
        "it runs once every one is empty"
    );
}

#[tokio::test]
async fn schema_ready_needs_the_job_log_follower_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        JOB_LOG_FOLLOWER_DOWN,
        "the job-log follower's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        JOB_LOG_FOLLOWER_UP,
        "the job-log follower's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_interaction_records() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    // The item rules name interactions, so they go first and come back last.
    run_migration(&admin, ITEM_RULES_DOWN, "the item rules' down migration").await;
    run_migration(
        &admin,
        INTERACTION_RECORDS_DOWN,
        "the interaction records' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        INTERACTION_RECORDS_UP,
        "the interaction records' up migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    // The records' table comes back without the notices' columns, which the notice kind adds.
    run_migration(&admin, ITEM_RULES_UP, "the item rules' up migration").await;
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_pins_policy_column() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(&admin, PIN_POLICY_DOWN, "the pin policy's down migration").await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(&admin, PIN_POLICY_UP, "the pin policy's up migration").await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

#[tokio::test]
async fn schema_ready_needs_the_ticket_drafts_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        TICKET_DRAFTS_DOWN,
        "the ticket drafts' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, TICKET_DRAFTS_UP, "the ticket drafts' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_reply_tables() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    // The draft revision is a column of the drafts, so it goes first and comes back last.
    run_migration(
        &admin,
        DRAFT_REVISION_DOWN,
        "the draft revision's down migration",
    )
    .await;
    run_migration(
        &admin,
        REPLY_TABLES_DOWN,
        "the reply tables' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, REPLY_TABLES_UP, "the reply tables' up migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        DRAFT_REVISION_UP,
        "the draft revision's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_draft_revision() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(
            &admin,
            DRAFT_REVISION_DOWN,
            "the draft revision's down migration",
        )
        .await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(
            &admin,
            DRAFT_REVISION_UP,
            "the draft revision's up migration",
        )
        .await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

/// The draft revision's up migration deletes the drafts written before it, which no served call
/// wrote, and starts the plane's highest issued revision as NULL.
#[tokio::test]
async fn the_draft_revision_migration_deletes_the_old_drafts_and_starts_the_revision_empty() {
    let (_db, _queue, admin) = setup().await;
    run_migration(
        &admin,
        DRAFT_REVISION_DOWN,
        "the draft revision's down migration",
    )
    .await;
    admin
        .execute(
            "INSERT INTO mintswarm.item_drafts (project_id, issue, identity, reply, updated_at) \
             VALUES ($1, 7, 'session:x', '{}'::jsonb, now())",
            &[&PROJECT],
        )
        .await
        .expect("a draft is stored without a revision");
    run_migration(
        &admin,
        DRAFT_REVISION_UP,
        "the draft revision's up migration",
    )
    .await;
    let drafts: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.item_drafts", &[])
        .await
        .expect("the drafts read")
        .get(0);
    assert_eq!(drafts, 0, "the up migration deletes the old drafts");
    let rows = admin
        .query("SELECT latest FROM mintswarm.item_draft_revision", &[])
        .await
        .expect("the high-water row reads");
    assert_eq!(rows.len(), 1, "the high-water table holds one row");
    assert_eq!(rows[0].get::<_, Option<uuid::Uuid>>(0), None);
}

#[tokio::test]
async fn schema_ready_needs_the_login_tokens_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        LOGIN_TOKENS_DOWN,
        "the login tokens' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, LOGIN_TOKENS_UP, "the login tokens' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_repo_roles_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        PRE_SESSION_PROVIDER_DOWN,
        "the pre-session provider's down migration",
    )
    .await;
    run_migration(
        &admin,
        GITHUB_LOGIN_DOWN,
        "the github login's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, GITHUB_LOGIN_UP, "the github login's up migration").await;
    run_migration(
        &admin,
        PRE_SESSION_PROVIDER_UP,
        "the pre-session provider's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_pre_session_provider() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        PRE_SESSION_PROVIDER_DOWN,
        "the pre-session provider's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        PRE_SESSION_PROVIDER_UP,
        "the pre-session provider's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_oidc_login() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(&admin, OIDC_LOGIN_DOWN, "the oidc login's down migration").await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(&admin, OIDC_LOGIN_UP, "the oidc login's up migration").await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

#[tokio::test]
async fn schema_ready_needs_the_admin_window_opener() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(
            &admin,
            ADMIN_WINDOW_OPENER_DOWN,
            "the admin window opener's down migration",
        )
        .await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(
            &admin,
            ADMIN_WINDOW_OPENER_UP,
            "the admin window opener's up migration",
        )
        .await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

#[tokio::test]
async fn schema_ready_needs_the_runner_telemetry() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(
            &admin,
            RUNNER_TELEMETRY_DOWN,
            "the runner telemetry's down migration",
        )
        .await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(
            &admin,
            RUNNER_TELEMETRY_UP,
            "the runner telemetry's up migration",
        )
        .await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

#[tokio::test]
async fn schema_ready_needs_the_item_rules_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(&admin, ITEM_RULES_DOWN, "the item rules' down migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, ITEM_RULES_UP, "the item rules' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_runner_directives_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        RUNNER_DIRECTIVES_DOWN,
        "the runner directives' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        RUNNER_DIRECTIVES_UP,
        "the runner directives' up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_trust_permissions_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        TRUST_PERMISSIONS_DOWN,
        "the trust permissions' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        TRUST_PERMISSIONS_UP,
        "the trust permissions' up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_facts_tables() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(&admin, FACTS_DOWN, "the facts' down migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, FACTS_UP, "the facts' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_interaction_deadline_kind() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

/// The interaction deadline kind's down migration deletes every deadline job, with a work item
/// or without one, so an older build never meets a job of a kind it has no name for.
#[tokio::test]
async fn the_interaction_deadline_down_migration_deletes_every_deadline_job() {
    let (_db, queue, admin) = setup().await;
    let with_item = plane_job(1, JobKind::InteractionDeadline);
    let mut without_item = plane_job(1, JobKind::InteractionDeadline);
    without_item.scope = NewJobScope::Service(ServiceScope {
        project: ProjectId(PROJECT.into()),
        issue: None,
    });
    let jobs = queue
        .insert(vec![with_item, without_item], vec![])
        .await
        .expect("both deadline jobs are stored");
    assert_eq!(jobs.len(), 2);
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    let left: i64 = admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_INTERACTION_DEADLINE'",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(left, 0);
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_totals_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(&admin, TOTALS_DOWN, "the totals' down migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, TOTALS_UP, "the totals' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_user_action_echo_columns() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        USER_ACTION_ECHOES_DOWN,
        "the user action echoes' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        USER_ACTION_ECHOES_UP,
        "the user action echoes' up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_item_sources_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        ITEM_SOURCES_DOWN,
        "the item sources' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, ITEM_SOURCES_UP, "the item sources' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_field_ids_table() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(&admin, FIELD_IDS_DOWN, "the field ids' down migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, FIELD_IDS_UP, "the field ids' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_app_grants_tables() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(&admin, APP_GRANTS_DOWN, "the app grants' down migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, APP_GRANTS_UP, "the app grants' up migration").await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_revision_facts() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        REVISION_FACTS_DOWN,
        "the revision facts' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        REVISION_FACTS_UP,
        "the revision facts' up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_reconcile_pull_kind() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_DOWN,
        "the review request service kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        RECONCILE_PULL_DOWN,
        "the pull request reconcile kind's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        RECONCILE_PULL_UP,
        "the pull request reconcile kind's up migration",
    )
    .await;
    run_migration(
        &admin,
        PRIORITY_READS_UP,
        "the priority reads' up migration",
    )
    .await;
    run_migration(
        &admin,
        EFFECT_KIND_UP,
        "the effect service kind's up migration",
    )
    .await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_UP,
        "the review request service kind's up migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_priority_read_kind() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_DOWN,
        "the review request service kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PRIORITY_READS_DOWN,
        "the priority reads' down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        PRIORITY_READS_UP,
        "the priority reads' up migration",
    )
    .await;
    run_migration(
        &admin,
        EFFECT_KIND_UP,
        "the effect service kind's up migration",
    )
    .await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_UP,
        "the review request service kind's up migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_effect_service_kind() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_DOWN,
        "the review request service kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        EFFECT_KIND_DOWN,
        "the effect service kind's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        EFFECT_KIND_UP,
        "the effect service kind's up migration",
    )
    .await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_UP,
        "the review request service kind's up migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_review_request_service_kind() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_DOWN,
        "the review request service kind's down migration",
    )
    .await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        REVIEW_REQUEST_KIND_UP,
        "the review request service kind's up migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_notice_kind() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    run_migration(
        &admin,
        INTERACTION_DEADLINE_DOWN,
        "the interaction deadline kind's down migration",
    )
    .await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_DOWN,
        "the pull request escalations' down migration",
    )
    .await;
    run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
    run_migration(
        &admin,
        PULL_ESCALATIONS_UP,
        "the pull request escalations' up migration",
    )
    .await;
    run_migration(
        &admin,
        INTERACTION_DEADLINE_UP,
        "the interaction deadline kind's up migration",
    )
    .await;
    queue
        .schema_ready()
        .await
        .expect("the schema is ready again");
}

#[tokio::test]
async fn schema_ready_needs_the_bound_run_column() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(
            &admin,
            JOB_BOUND_RUN_DOWN,
            "the job bound run's down migration",
        )
        .await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(&admin, JOB_BOUND_RUN_UP, "the job bound run's up migration").await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

#[tokio::test]
async fn schema_ready_needs_the_home_away_column() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    for _ in 0..2 {
        run_migration(
            &admin,
            JOB_HOME_AWAY_DOWN,
            "the job home away's down migration",
        )
        .await;
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        run_migration(&admin, JOB_HOME_AWAY_UP, "the job home away's up migration").await;
        queue
            .schema_ready()
            .await
            .expect("the schema is ready again");
    }
}

#[tokio::test]
async fn the_effect_kinds_down_migration_deletes_only_the_effects_without_a_work_item() {
    let (_db, queue, admin) = setup().await;
    let service = |kind: JobKind| {
        let mut job = plane_job(1, kind);
        job.scope = NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.into()),
            issue: Some(IssueNumber(7)),
        });
        job
    };
    let jobs = queue
        .insert(
            vec![
                service(JobKind::Effect),
                plane_job(1, JobKind::Effect),
                service(JobKind::Reconcile),
            ],
            vec![],
        )
        .await
        .expect("the jobs are stored");
    run_migration(
        &admin,
        EFFECT_KIND_DOWN,
        "the effect service kind's down migration",
    )
    .await;
    let left: Vec<i64> = admin
        .query("SELECT id FROM mintswarm.jobs ORDER BY id", &[])
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(left, [key(&jobs[1]), key(&jobs[2])]);
    assert_check_violation(
        admin
            .execute(
                "INSERT INTO mintswarm.jobs (project_id, issue, kind, executor) \
                 VALUES ($1, 7, 'JOB_KIND_EFFECT', 'EXECUTOR_PLANE')",
                &[&PROJECT],
            )
            .await,
        "jobs_service_kind",
        "an effect without a work item",
    );
}

/// Inserts a work-item job of issue `issue` with the priority columns given, as raw SQL that the
/// CHECKs judge: `own` and `source` by name, `priority` as `jobs.priority` holds it.
async fn insert_priority_row(
    admin: &Client,
    issue: i64,
    own: Option<&str>,
    source: Option<&str>,
    priority: i32,
    from: Option<i64>,
) -> Result<u64, tokio_postgres::Error> {
    admin
        .execute(
            "WITH item AS (INSERT INTO mintswarm.work_items (project_id, issue, kind)              VALUES ($1, $2, 'WORK_ITEM_KIND_IMPLEMENTATION') RETURNING id)              INSERT INTO mintswarm.jobs (work_item_id, kind, executor, priority, priority_own,              priority_source, priority_from, priority_read_at)              SELECT id, 'JOB_KIND_IMPLEMENT', 'EXECUTOR_RUNNER', $3, $4, $5, $6,              CASE WHEN $4::text IS NULL THEN NULL ELSE statement_timestamp() END FROM item",
            &[&PROJECT, &issue, &priority, &own, &source, &from],
        )
        .await
}

#[tokio::test]
async fn priority_from_names_a_parent_or_the_issue_that_raised_the_level() {
    let (_db, _queue, admin) = setup().await;
    insert_priority_row(&admin, 1, Some("high"), Some("parent"), 2, Some(9))
        .await
        .expect("a parent-sourced row names its parent");
    insert_priority_row(&admin, 2, Some("low"), Some("tracker"), 3, Some(7))
        .await
        .expect("a raised row names the issue that raised it");
    assert_check_violation(
        insert_priority_row(&admin, 3, None, None, 1, Some(7)).await,
        "jobs_priority_from",
        "no own level",
    );
    assert_check_violation(
        admin
            .execute(
                "UPDATE mintswarm.jobs SET priority_source = NULL WHERE priority_from = 7",
                &[],
            )
            .await,
        "jobs_priority_read",
        "a NULL source with an own level",
    );
    assert_check_violation(
        insert_priority_row(&admin, 4, Some("high"), Some("tracker"), 2, Some(7)).await,
        "jobs_priority_from",
        "source tracker at the own rank",
    );
}

#[tokio::test]
async fn the_priority_reads_down_migration_clears_priority_from_on_raised_rows() {
    let (_db, _queue, admin) = setup().await;
    insert_priority_row(&admin, 1, Some("low"), Some("tracker"), 3, Some(7))
        .await
        .expect("a raised tracker row");
    insert_priority_row(&admin, 2, Some("medium"), Some("parent"), 2, Some(8))
        .await
        .expect("a raised parent row");
    insert_priority_row(&admin, 3, Some("high"), Some("parent"), 2, Some(9))
        .await
        .expect("an unraised parent row");
    run_migration(
        &admin,
        PRIORITY_READS_DOWN,
        "the priority reads' down migration",
    )
    .await;
    let from: Vec<(i64, Option<i64>)> = admin
        .query(
            "SELECT w.issue, j.priority_from FROM mintswarm.jobs j              JOIN mintswarm.work_items w ON w.id = j.work_item_id ORDER BY w.issue",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(from, [(1, None), (2, None), (3, Some(9))]);
    run_migration(
        &admin,
        PRIORITY_READS_UP,
        "the priority reads' up migration",
    )
    .await;
}

/// The columns of `mintswarm.table`, each as `name type nullable`, in column order.
async fn columns(admin: &Client, table: &str) -> Vec<String> {
    admin
        .query(
            "SELECT column_name || ' ' || data_type || ' ' || is_nullable \
             FROM information_schema.columns \
             WHERE table_schema = 'mintswarm' AND table_name = $1 ORDER BY ordinal_position",
            &[&table],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// The primary key columns of `mintswarm.table`, in key order.
async fn primary_key(admin: &Client, table: &str) -> Vec<String> {
    admin
        .query(
            "SELECT k.column_name FROM information_schema.table_constraints c \
             JOIN information_schema.key_column_usage k \
               ON k.constraint_schema = c.constraint_schema \
              AND k.constraint_name = c.constraint_name \
             WHERE c.table_schema = 'mintswarm' AND c.table_name = $1 \
               AND c.constraint_type = 'PRIMARY KEY' ORDER BY k.ordinal_position",
            &[&table],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// Panics unless `result` failed on the CHECK constraint `constraint`.
fn assert_check_violation(
    result: Result<u64, tokio_postgres::Error>,
    constraint: &str,
    what: &str,
) {
    let error = result.expect_err(what);
    assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION), "{what}");
    assert_eq!(
        error.as_db_error().and_then(DbError::constraint),
        Some(constraint),
        "{what}"
    );
}

#[tokio::test]
async fn the_priority_store_migration_adds_the_columns_and_the_table_and_a_second_run_changes_nothing()
 {
    let (db, _) = pg::migrated_database(&tree_before(PRIORITY_STORE))
        .await
        .expect("the test database is migrated up to the priority store");
    let admin = admin(&db).await;
    let field_maps: bool = admin
        .query_one(
            "SELECT to_regclass('mintswarm.field_maps') IS NOT NULL",
            &[],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert!(field_maps, "the schema before holds #299's field_maps");
    let jobs_before = columns(&admin, "jobs").await;
    assert!(columns(&admin, "priority_share").await.is_empty());

    let outcome = migrations::apply(
        db.config(),
        &tree_through(PRIORITY_STORE),
        &unscripted_floors(),
    )
    .await
    .expect("the priority store migration applies");
    let applied: Vec<&str> = outcome.applied.iter().map(|a| a.version.as_str()).collect();
    assert_eq!(applied, [&PRIORITY_STORE[..14]]);

    let jobs = columns(&admin, "jobs").await;
    let mut expected = jobs_before.clone();
    expected.extend(
        [
            "priority_own text YES",
            "priority_source text YES",
            "priority_value jsonb YES",
            "priority_from bigint YES",
            "priority_read_at timestamp with time zone YES",
            "phase2_ready_at timestamp with time zone YES",
        ]
        .map(str::to_owned),
    );
    assert_eq!(jobs, expected);
    let share = columns(&admin, "priority_share").await;
    assert_eq!(
        share,
        [
            "project_id text NO",
            "level text NO",
            "pass bigint NO",
            "active boolean NO",
            "updated_at timestamp with time zone NO",
            "row_version bigint NO",
        ]
    );
    assert_eq!(
        primary_key(&admin, "priority_share").await,
        ["project_id", "level"]
    );

    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the project is stored");
    assert_check_violation(
        admin
            .execute(
                "INSERT INTO mintswarm.priority_share (project_id, level) VALUES ($1, 'critical')",
                &[&PROJECT],
            )
            .await,
        "priority_share_level_check",
        "an unknown level",
    );
    assert_check_violation(
        admin
            .execute(
                "INSERT INTO mintswarm.jobs (project_id, kind, executor, priority_own) \
                 VALUES ($1, 'JOB_KIND_RECONCILE', 'EXECUTOR_PLANE', 'high')",
                &[&PROJECT],
            )
            .await,
        "jobs_priority_read",
        "an own level without a source",
    );
    assert_check_violation(
        admin
            .execute(
                "INSERT INTO mintswarm.jobs (project_id, kind, executor, priority_from) \
                 VALUES ($1, 'JOB_KIND_RECONCILE', 'EXECUTOR_PLANE', 5)",
                &[&PROJECT],
            )
            .await,
        "jobs_priority_from",
        "a parent issue without a source",
    );

    let catalogued = catalog(&admin).await;
    let again = migrations::apply(
        db.config(),
        &tree_through(PRIORITY_STORE),
        &unscripted_floors(),
    )
    .await
    .expect("a second run succeeds");
    assert!(again.applied.is_empty(), "a second run applies nothing");
    assert_eq!(columns(&admin, "jobs").await, jobs);
    assert_eq!(catalog(&admin).await, catalogued);
}

/// Whether each of the CLA records' tables exists.
async fn cla_tables(admin: &Client) -> (bool, bool) {
    let row = admin
        .query_one(
            "SELECT to_regclass('mintswarm.cla_signature') IS NOT NULL, \
                    to_regclass('mintswarm.cla_commit') IS NOT NULL",
            &[],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1))
}

#[tokio::test]
async fn the_cla_migration_reverts_and_applies_again() {
    let (_db, _queue, admin) = setup().await;
    let before = catalog(&admin).await;
    assert_eq!(cla_tables(&admin).await, (true, true));
    run_migration(&admin, CLA_DOWN, "the CLA records' down migration").await;
    assert_eq!(
        cla_tables(&admin).await,
        (false, false),
        "the down drops both"
    );
    run_migration(&admin, CLA_UP, "the CLA records' up migration").await;
    assert_eq!(
        cla_tables(&admin).await,
        (true, true),
        "the up creates both"
    );
    assert_eq!(catalog(&admin).await, before);
    run_migration(&admin, CLA_DOWN, "the CLA records' down migration").await;
    assert_eq!(
        cla_tables(&admin).await,
        (false, false),
        "the down drops both again"
    );
}

/// The name a generated value was stored under before the `job/v1` names: the generated name
/// without its type's `prefix`, in lower case.
fn old_name(generated: &str, prefix: &str) -> String {
    generated
        .strip_prefix(prefix)
        .unwrap_or_else(|| panic!("{generated} starts with {prefix}"))
        .to_lowercase()
}

/// The prefix of the generated names stored in each column [`stored_names`] reads.
fn prefix_of(column: &str) -> &'static str {
    match column {
        "jobs.executor" => "EXECUTOR_",
        "jobs.status" => "JOB_STATUS_",
        "job_blocks.reason" => "BLOCK_REASON_",
        "work_items.kind" => "WORK_ITEM_KIND_",
        other => panic!("no prefix for {other}"),
    }
}

/// Every stored executor, status, block reason and work item kind, as its column, the row's key
/// and the stored name, sorted.
async fn stored_names(admin: &Client) -> Vec<(String, String, String)> {
    admin
        .query(
            "SELECT 'jobs.executor', id::text, executor FROM mintswarm.jobs \
             UNION ALL SELECT 'jobs.status', id::text, status FROM mintswarm.jobs \
             UNION ALL SELECT 'job_blocks.reason', blocked_id || '>' || blocker_id, reason \
             FROM mintswarm.job_blocks \
             UNION ALL SELECT 'work_items.kind', id::text, kind FROM mintswarm.work_items \
             ORDER BY 1, 2",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

/// The executors of the attempt log, sorted.
async fn attempt_executors(admin: &Client) -> Vec<String> {
    admin
        .query(
            "SELECT executor FROM mintswarm.job_attempts ORDER BY executor",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn old_job_names_migrate_to_the_generated_names() {
    let (db, _) = pg::migrated_database(&tree_before(JOB_V1_NAMES))
        .await
        .expect("the test database is migrated up to the job/v1 names");
    let admin = admin(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    let unmigrated = catalog(&admin).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");

    let mut item = None;
    for (issue, kind) in specified::<WorkItemKind>().enumerate() {
        let issue = i64::try_from(issue).expect("a small number");
        let row = admin
            .query_one(
                "INSERT INTO mintswarm.work_items (project_id, issue, kind) \
                 VALUES ($1, $2, $3) RETURNING id",
                &[
                    &PROJECT,
                    &issue,
                    &old_name(kind.as_str_name(), "WORK_ITEM_KIND_"),
                ],
            )
            .await
            .expect("an old work item kind is stored");
        if kind == WorkItemKind::Implementation {
            item = Some(row.get::<_, i64>(0));
        }
    }
    let item = item.expect("an implementation work item");
    let lapsed = SystemTime::now() - Duration::from_secs(3600);
    let mut seeded = BTreeMap::new();
    for (executor, status, kind) in [
        (Executor::Plane, JobStatus::Open, JobKind::Implement),
        (Executor::Plane, JobStatus::Leased, JobKind::Implement),
        (Executor::Runner, JobStatus::Failed, JobKind::Gates),
        (
            Executor::Interactive,
            JobStatus::Cancelled,
            JobKind::Implement,
        ),
        (Executor::External, JobStatus::Open, JobKind::AwaitClosed),
    ] {
        let leased = status == JobStatus::Leased;
        let row = admin
            .query_one(
                "INSERT INTO mintswarm.jobs (work_item_id, kind, executor, status, attempts, \
                 lease_holder, lease_attempt, lease_granted_at, lease_expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) RETURNING id",
                &[
                    &item,
                    &old_name(kind.as_str_name(), "JOB_KIND_"),
                    &old_name(executor.as_str_name(), "EXECUTOR_"),
                    &old_name(status.as_str_name(), "JOB_STATUS_"),
                    &i32::from(status == JobStatus::Failed),
                    &leased.then_some("plane:i-0"),
                    &leased.then_some("lapsed"),
                    &leased.then_some(lapsed - LEASE),
                    &leased.then_some(lapsed),
                ],
            )
            .await
            .expect("an old executor and status are stored");
        seeded.insert((executor, status), row.get::<_, i64>(0));
    }
    let job = |executor, status| seeded[&(executor, status)];
    let open = job(Executor::Plane, JobStatus::Open);
    let leased = job(Executor::Plane, JobStatus::Leased);
    let failed = job(Executor::Runner, JobStatus::Failed);
    let cancelled = job(Executor::Interactive, JobStatus::Cancelled);
    let external = job(Executor::External, JobStatus::Open);
    let pairs = [
        (cancelled, open),
        (cancelled, failed),
        (cancelled, external),
        (external, open),
        (external, failed),
        (leased, open),
    ];
    let reasons: Vec<BlockReason> = specified::<BlockReason>().collect();
    assert_eq!(reasons.len(), pairs.len(), "an edge of each reason");
    for ((blocked, blocker), reason) in pairs.into_iter().zip(&reasons) {
        admin
            .execute(
                "INSERT INTO mintswarm.job_blocks (blocked_id, blocker_id, reason) \
                 VALUES ($1, $2, $3)",
                &[
                    &blocked,
                    &blocker,
                    &old_name(reason.as_str_name(), "BLOCK_REASON_"),
                ],
            )
            .await
            .expect("an old block reason is stored");
    }
    admin
        .batch_execute(
            "INSERT INTO mintswarm.job_attempts (job_id, project_id, issue, kind, attempt, \
             lease_epoch, executor, started_at, ended_at, outcome) VALUES \
             (1, 'p', 1, 'gates', 'a1', 1, 'r1', now(), now(), 'succeeded'), \
             (2, 'p', 1, 'implement', 'a2', 1, 'plane:x', now(), now(), 'succeeded');",
        )
        .await
        .expect("the attempt log is stored");
    let old = stored_names(&admin).await;

    migrations::apply(
        db.config(),
        &tree_through(JOB_V1_NAMES),
        &unscripted_floors(),
    )
    .await
    .expect("the job/v1 names migration applies");
    let migrated = catalog(&admin).await;
    let renamed = stored_names(&admin).await;
    assert_eq!(renamed.len(), old.len());
    for ((column, key, before), (column_after, key_after, after)) in old.iter().zip(&renamed) {
        assert_eq!((column, key), (column_after, key_after));
        let prefix = prefix_of(column);
        assert_eq!(&old_name(after, prefix), before, "{column} {key}");
        let parsed = match prefix {
            "EXECUTOR_" => Executor::from_str_name(after).map(|v| v.as_str_name()),
            "JOB_STATUS_" => JobStatus::from_str_name(after).map(|v| v.as_str_name()),
            "BLOCK_REASON_" => BlockReason::from_str_name(after).map(|v| v.as_str_name()),
            _ => WorkItemKind::from_str_name(after).map(|v| v.as_str_name()),
        };
        assert_eq!(parsed, Some(after.as_str()), "{column} {key}");
        assert!(!after.ends_with("_UNSPECIFIED"), "{column} {key}");
    }
    assert_eq!(attempt_executors(&admin).await, ["plane:x", "r1"]);

    let generated = stored_names(&admin).await;
    run_migration(&admin, JOB_V1_DOWN, "the job/v1 names' down migration").await;
    let reverted = stored_names(&admin).await;
    assert_eq!(reverted.len(), generated.len());
    for ((column, key, name), (_, _, back)) in generated.iter().zip(&reverted) {
        assert_eq!(back, &old_name(name, prefix_of(column)), "{column} {key}");
    }
    assert_eq!(catalog(&admin).await, unmigrated);
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, JOB_V1_UP, "the job/v1 names' up migration").await;
    assert_eq!(catalog(&admin).await, migrated);

    migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .expect("the later migrations apply");
    queue.schema_ready().await.expect("the schema is ready");

    let taken = take(&queue, 10, LEASE).await;
    assert_eq!(ids(&taken), [JobId(open.to_string())]);
    let expired = queue.expire(settings()).await.expect("the queue answers");
    assert_eq!(
        expired.iter().map(|e| e.job.clone()).collect::<Vec<_>>(),
        [JobId(leased.to_string())]
    );
    let candidates = queue
        .assign_candidates(&AssignSettings {
            assignment_timeout: Duration::from_secs(600),
            liveness: LEASE,
            retries: settings(),
            affinity_grace: AffinityGraces::default(),
        })
        .await
        .expect("the queue answers");
    assert_eq!(
        candidates
            .into_iter()
            .map(|(job, _)| job)
            .collect::<Vec<_>>(),
        [JobId(failed.to_string())]
    );
}

/// The attempt log's outcomes by row id, in id order.
async fn attempt_outcomes(admin: &Client) -> Vec<(i64, String)> {
    admin
        .query(
            "SELECT id, outcome FROM mintswarm.job_attempts ORDER BY id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

#[tokio::test]
async fn old_attempt_outcomes_migrate_to_the_generated_names() {
    let (db, _) = pg::migrated_database(&tree_before(ATTEMPT_OUTCOME_NAMES))
        .await
        .expect("the test database is migrated up to the attempt outcome names");
    let admin = admin(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));

    let own = [
        LoggedOutcome::Suspended,
        LoggedOutcome::Reassigned,
        LoggedOutcome::Dropped,
        LoggedOutcome::Rejected,
        LoggedOutcome::Unread,
    ];
    let mut expected = Vec::new();
    for kind in specified::<AttemptOutcomeKind>() {
        let old = old_name(kind.as_str_name(), "ATTEMPT_OUTCOME_KIND_");
        expected.push((old, LoggedOutcome::Attempt(kind)));
    }
    for outcome in own {
        expected.push((outcome.as_str().to_owned(), outcome));
    }
    for (index, (old, _)) in expected.iter().enumerate() {
        let attempt = format!("a{index}");
        admin
            .execute(
                "INSERT INTO mintswarm.job_attempts (job_id, project_id, issue, kind, attempt, \
                 lease_epoch, executor, started_at, ended_at, outcome) \
                 VALUES (1, 'p', 1, 'implement', $1, 1, 'r1', now(), now(), $2)",
                &[&attempt, old],
            )
            .await
            .expect("an old outcome is stored");
    }
    let seeded = attempt_outcomes(&admin).await;
    assert_eq!(seeded.len(), expected.len());

    migrations::apply(
        db.config(),
        &tree_through(ATTEMPT_OUTCOME_NAMES),
        &unscripted_floors(),
    )
    .await
    .expect("the attempt outcome names migration applies");
    let migrated = attempt_outcomes(&admin).await;
    assert_eq!(migrated.len(), expected.len());
    for ((id, stored), (old, outcome)) in migrated.iter().zip(&expected) {
        assert_eq!(
            LoggedOutcome::from_str_name(stored),
            Some(*outcome),
            "row {id}: {stored}"
        );
        match outcome {
            LoggedOutcome::Attempt(_) => {
                assert!(
                    stored.starts_with("ATTEMPT_OUTCOME_KIND_"),
                    "row {id}: {stored}"
                );
            }
            _ => assert_eq!(stored, old, "row {id}"),
        }
    }

    run_migration(
        &admin,
        ATTEMPT_OUTCOME_DOWN,
        "the attempt outcome names' down migration",
    )
    .await;
    assert_eq!(attempt_outcomes(&admin).await, seeded);
    run_migration(
        &admin,
        ATTEMPT_OUTCOME_UP,
        "the attempt outcome names' up migration",
    )
    .await;
    assert_eq!(attempt_outcomes(&admin).await, migrated);

    migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .expect("the later migrations apply");
    queue.schema_ready().await.expect("the schema is ready");
}

#[tokio::test]
async fn schema_ready_reads_the_ledger_row() {
    let db = pg::database().await.expect("a test database");
    let admin = admin(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    admin
        .batch_execute("CREATE SCHEMA mintswarm")
        .await
        .expect("the schema is created");
    for (path, bytes) in migrations::embedded() {
        if !path.ends_with(".up.sql") {
            continue;
        }
        let sql = std::str::from_utf8(bytes).expect("a migration is text");
        run_migration(&admin, sql, path).await;
    }
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));

    admin
        .batch_execute(
            "CREATE SCHEMA mintswarm_migrations; \
             CREATE TABLE mintswarm_migrations.ledger (schema text, version text);",
        )
        .await
        .expect("the ledger is created");
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));

    admin
        .execute(
            "INSERT INTO mintswarm_migrations.ledger (schema, version) VALUES ('mintswarm', $1)",
            &[&&ATTEMPT_OUTCOME_NAMES[..14]],
        )
        .await
        .expect("the ledger row is stored");
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));

    admin
        .execute(
            "INSERT INTO mintswarm_migrations.ledger (schema, version) VALUES ('mintswarm', $1)",
            &[&&ASSIGN_REASON_NAMES[..14]],
        )
        .await
        .expect("the ledger row is stored");
    queue.schema_ready().await.expect("the schema is ready");
}

#[tokio::test]
async fn job_names_constraints_refuse_old_names() {
    let (_db, _queue, admin) = setup().await;
    let definition = |name: &'static str| {
        let admin = &admin;
        async move {
            admin
                .query_one(
                    "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
                     WHERE conname = $1 AND conrelid = to_regclass('mintswarm.jobs')",
                    &[&name],
                )
                .await
                .unwrap_or_else(|error| panic!("{name} is there: {error:?}"))
                .get::<_, String>(0)
        }
    };
    let quoted = |name: &str| format!("'{name}'");
    let executors = definition("jobs_executor_check").await;
    for value in specified::<Executor>() {
        let name = value.as_str_name();
        assert!(executors.contains(&quoted(name)), "{executors}");
        assert!(
            !executors.contains(&quoted(&old_name(name, "EXECUTOR_"))),
            "{executors}"
        );
    }
    let statuses = definition("jobs_status_check").await;
    for value in specified::<JobStatus>() {
        let name = value.as_str_name();
        assert!(statuses.contains(&quoted(name)), "{statuses}");
        assert!(
            !statuses.contains(&quoted(&old_name(name, "JOB_STATUS_"))),
            "{statuses}"
        );
    }
    let leased = JobStatus::Leased.as_str_name();
    let open = JobStatus::Open.as_str_name();
    let failed = JobStatus::Failed.as_str_name();
    let lease = definition("jobs_lease").await;
    assert!(lease.contains(&quoted(leased)), "{lease}");
    assert!(!lease.contains("'leased'"), "{lease}");

    let default: String = admin
        .query_one(
            "SELECT pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d \
             JOIN pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum \
             WHERE d.adrelid = to_regclass('mintswarm.jobs') AND a.attname = 'status'",
            &[],
        )
        .await
        .expect("the status has a default")
        .get(0);
    assert!(default.contains(&quoted(open)), "{default}");
    for (index, names) in [
        ("jobs_open", vec![open, failed]),
        ("jobs_leased", vec![leased]),
    ] {
        let definition: String = admin
            .query_one(
                "SELECT indexdef FROM pg_indexes \
                 WHERE schemaname = 'mintswarm' AND indexname = $1",
                &[&index],
            )
            .await
            .unwrap_or_else(|error| panic!("{index} is there: {error:?}"))
            .get(0);
        for name in names {
            assert!(definition.contains(&quoted(name)), "{definition}");
            assert!(
                !definition.contains(&quoted(&old_name(name, "JOB_STATUS_"))),
                "{definition}"
            );
        }
    }

    let item: i64 = admin
        .query_one(
            "INSERT INTO mintswarm.work_items (project_id, issue, kind) \
             VALUES ($1, 1, $2) RETURNING id",
            &[&PROJECT, &WorkItemKind::Implementation.as_str_name()],
        )
        .await
        .expect("a work item is stored")
        .get(0);
    let insert = "INSERT INTO mintswarm.jobs (work_item_id, kind, executor, status) \
                  VALUES ($1, 'JOB_KIND_IMPLEMENT', $2, $3)";
    let plane = Executor::Plane.as_str_name();
    admin
        .execute(insert, &[&item, &plane, &open])
        .await
        .expect("the generated names are stored");
    for (executor, status) in [(plane, "open"), ("plane", open)] {
        let refused = admin
            .execute(insert, &[&item, &executor, &status])
            .await
            .expect_err("an old name is refused");
        assert_eq!(
            refused.code(),
            Some(&SqlState::CHECK_VIOLATION),
            "{executor} {status}"
        );
    }

    let services = definition("jobs_service_kind").await;
    let scope = definition("jobs_scope").await;
    for kind in specified::<JobKind>() {
        let name = kind.as_str_name();
        let old = quoted(&old_name(name, "JOB_KIND_"));
        let kind = Kind::Job(kind);
        assert_eq!(
            services.contains(&quoted(name)),
            kind.may_lack_work_item(),
            "{services}"
        );
        assert_eq!(scope.contains(&quoted(name)), kind.plane_wide(), "{scope}");
        assert!(!services.contains(&old), "{services}");
        assert!(!scope.contains(&old), "{scope}");
    }
    for kind in specified::<InteractionKind>() {
        let name = kind.as_str_name();
        assert_eq!(
            services.contains(&quoted(name)),
            Kind::Interaction(kind).may_lack_work_item(),
            "{services}"
        );
    }
    let service = "INSERT INTO mintswarm.jobs (project_id, issue, kind, executor) \
                   VALUES ($1, 1, $2, $3)";
    let refused = admin
        .execute(service, &[&PROJECT, &"evaluate", &plane])
        .await
        .expect_err("an old service kind is refused");
    assert_eq!(refused.code(), Some(&SqlState::CHECK_VIOLATION));
    assert_eq!(
        refused.as_db_error().and_then(DbError::constraint),
        Some("jobs_service_kind")
    );
    admin
        .execute(
            service,
            &[&PROJECT, &JobKind::Evaluate.as_str_name(), &plane],
        )
        .await
        .expect("a generated service kind is stored");
}

/// Every stored job and attempt kind, escalation payload and work item counters, as its
/// table, the row's id and the stored text, sorted.
async fn stored_kinds(admin: &Client) -> Vec<(String, i64, String)> {
    admin
        .query(
            "SELECT 'jobs.kind', id, kind FROM mintswarm.jobs \
             UNION ALL SELECT 'jobs.payload', id, payload::text FROM mintswarm.jobs \
             UNION ALL SELECT 'job_attempts.kind', id, kind FROM mintswarm.job_attempts \
             UNION ALL SELECT 'work_items.counters', id, counters::text FROM mintswarm.work_items \
             ORDER BY 1, 2",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

/// The stored text of `column` (`kind`, `payload` or `counters`) of `table`'s row `id`.
async fn stored(admin: &Client, table: &str, column: &str, id: i64) -> String {
    admin
        .query_one(
            &format!("SELECT {column}::text FROM mintswarm.{table} WHERE id = $1"),
            &[&id],
        )
        .await
        .unwrap_or_else(|error| panic!("{table} {id} is there: {error:?}"))
        .get(0)
}

#[tokio::test]
async fn old_kinds_counters_and_escalations_migrate_to_the_generated_names() {
    let (db, _) = pg::migrated_database(&tree_before(JOB_KIND_NAMES))
        .await
        .expect("the test database is migrated up to the job kind names");
    let admin = admin(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    let unmigrated = catalog(&admin).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");

    // `ItemCounters`' old output: the step and the resume kind by their snake_case names.
    let old_counters = json!({"step": "address", "resume": "plan"});
    let item: i64 = admin
        .query_one(
            "INSERT INTO mintswarm.work_items (project_id, issue, kind, counters) \
             VALUES ($1, 1, $2, $3::text::jsonb) RETURNING id",
            &[
                &PROJECT,
                &WorkItemKind::Implementation.as_str_name(),
                &old_counters.to_string(),
            ],
        )
        .await
        .expect("old counters are stored")
        .get(0);

    let insert_job = "INSERT INTO mintswarm.jobs (work_item_id, kind, executor, payload) \
                      VALUES ($1, $2, $3, $4::text::jsonb) RETURNING id";
    let insert_attempt = "INSERT INTO mintswarm.job_attempts (job_id, project_id, issue, kind, \
                          attempt, lease_epoch, executor, started_at, ended_at, outcome) \
                          VALUES ($1, $2, 1, $3, 'a', 1, 'plane:x', now(), now(), \
                          'ATTEMPT_OUTCOME_KIND_SUCCEEDED') RETURNING id";
    // The job kinds `reconcile_pull`, `priority_read`, `agent_call`, `command_call`,
    // `builtin_call`, `cancel_path`, `event_wait` and `interaction_deadline` and the interaction kinds `permission`,
    // `human_call`, `assumption`, `review_request` and `notice` postdate the job kind names
    // migration, which has no old name for them.
    let kinds: Vec<Kind> = specified::<JobKind>()
        .filter(|kind| {
            !matches!(
                kind,
                JobKind::ReconcilePull
                    | JobKind::PriorityRead
                    | JobKind::AgentCall
                    | JobKind::CommandCall
                    | JobKind::BuiltinCall
                    | JobKind::CancelPath
                    | JobKind::EventWait
                    | JobKind::InteractionDeadline
            )
        })
        .map(Kind::Job)
        .chain(
            specified::<InteractionKind>()
                .filter(|kind| {
                    !matches!(
                        kind,
                        InteractionKind::Permission
                            | InteractionKind::HumanCall
                            | InteractionKind::Assumption
                            | InteractionKind::ReviewRequest
                            | InteractionKind::Notice
                    )
                })
                .map(Kind::Interaction),
        )
        .collect();
    let mut jobs = Vec::new();
    let mut attempts = Vec::new();
    for kind in &kinds {
        let old = match kind {
            Kind::Job(_) => old_name(kind.as_str_name(), "JOB_KIND_"),
            Kind::Interaction(_) => old_name(kind.as_str_name(), "INTERACTION_KIND_"),
        };
        // Every old CHECK holds: a plane-wide kind has neither a work item nor a project, and
        // every other kind has the work item.
        let work_item = (!kind.plane_wide()).then_some(item);
        let id: i64 = admin
            .query_one(
                insert_job,
                &[&work_item, &old, &Executor::Plane.as_str_name(), &"{}"],
            )
            .await
            .unwrap_or_else(|error| panic!("an old {old} job is stored: {error:?}"))
            .get(0);
        jobs.push((id, *kind));
        let attempt: i64 = admin
            .query_one(insert_attempt, &[&id, &PROJECT, &old])
            .await
            .unwrap_or_else(|error| panic!("an old {old} attempt is stored: {error:?}"))
            .get(0);
        attempts.push((attempt, *kind));
    }
    let outside: i64 = admin
        .query_one(insert_attempt, &[&0i64, &PROJECT, &"no_such_kind"])
        .await
        .expect("an attempt of an unlisted kind is stored")
        .get(0);

    // `EscalationPayload::to_value`'s old output: the cause and the resume kind by their
    // snake_case names, for every cause, and once with an interaction kind to resume.
    let mut escalations = Vec::new();
    let resumes = specified::<EscalationCause>()
        .map(|cause| (cause, Kind::Job(JobKind::Address)))
        .chain([(
            EscalationCause::MergeRefused,
            Kind::Interaction(InteractionKind::ReviewPr),
        )]);
    for (cause, resume) in resumes {
        let old_resume = match resume {
            Kind::Job(_) => old_name(resume.as_str_name(), "JOB_KIND_"),
            Kind::Interaction(_) => old_name(resume.as_str_name(), "INTERACTION_KIND_"),
        };
        let payload = json!({
            "cause": old_name(cause.as_str_name(), "ESCALATION_CAUSE_"),
            "resume": old_resume,
        });
        let id: i64 = admin
            .query_one(
                insert_job,
                &[
                    &item,
                    &"escalation",
                    &Executor::Interactive.as_str_name(),
                    &payload.to_string(),
                ],
            )
            .await
            .expect("an old escalation is stored")
            .get(0);
        escalations.push((id, EscalationPayload { cause, resume }));
    }
    let old = stored_kinds(&admin).await;

    migrations::apply(
        db.config(),
        &tree_through(JOB_KIND_NAMES),
        &unscripted_floors(),
    )
    .await
    .expect("the job kind names migration applies");
    let migrated = catalog(&admin).await;
    for (table, rows) in [("jobs", &jobs), ("job_attempts", &attempts)] {
        for (id, kind) in rows {
            let name = stored(&admin, table, "kind", *id).await;
            assert_eq!(Kind::from_str_name(&name), Some(*kind), "{table} {id}");
            assert_eq!(name, kind.as_str_name(), "{table} {id}");
        }
    }
    assert_eq!(
        stored(&admin, "job_attempts", "kind", outside).await,
        "no_such_kind"
    );
    let counters: Value =
        serde_json::from_str(&stored(&admin, "work_items", "counters", item).await)
            .expect("the counters are JSON");
    assert_eq!(counters["step"], "address");
    let read: ItemCounters =
        serde_json::from_value(counters).expect("the migrated counters read back");
    assert_eq!(read.resume, Some(JobKind::Plan));
    for (id, payload) in &escalations {
        assert_eq!(
            stored(&admin, "jobs", "kind", *id).await,
            InteractionKind::Escalation.as_str_name()
        );
        let value: Value = serde_json::from_str(&stored(&admin, "jobs", "payload", *id).await)
            .expect("the payload is JSON");
        assert_eq!(
            EscalationPayload::from_parts(&value, &value),
            Some(*payload),
            "{id}"
        );
    }

    run_migration(&admin, JOB_KIND_DOWN, "the job kind names' down migration").await;
    assert_eq!(stored_kinds(&admin).await, old);
    assert_eq!(catalog(&admin).await, unmigrated);
    run_migration(&admin, JOB_KIND_UP, "the job kind names' up migration").await;
    assert_eq!(catalog(&admin).await, migrated);

    migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .expect("the later migrations apply");
    queue.schema_ready().await.expect("the schema is ready");
}

/// The `assign` effect payload `planner::plan` gives for one row that assigns for `reason`: the
/// finished job's kind, the event and the facts under which that row's guard holds.
fn planned_assign(reason: AssignReason) -> Value {
    let (kind, event, item_kind) = match reason {
        AssignReason::Unspecified => panic!("no row assigns for an unspecified reason"),
        AssignReason::NeedsInput => (
            JobKind::Analyse,
            v1::Event::StageNeedsInput,
            WorkItemKind::Implementation,
        ),
        AssignReason::Design => (
            JobKind::Design,
            v1::Event::StageComplete,
            WorkItemKind::Design,
        ),
        AssignReason::Decomposition => (
            JobKind::Decompose,
            v1::Event::StageComplete,
            WorkItemKind::Plan,
        ),
        AssignReason::PlanApproval => (
            JobKind::DecidePlan,
            v1::Event::Decided,
            WorkItemKind::Implementation,
        ),
        AssignReason::Review => (
            JobKind::DecideLanding,
            v1::Event::Decided,
            WorkItemKind::Implementation,
        ),
        AssignReason::ExternalSteps => (
            JobKind::Release,
            v1::Event::Released,
            WorkItemKind::Implementation,
        ),
        AssignReason::Escalation => (
            JobKind::Analyse,
            v1::Event::ModelUnavailable,
            WorkItemKind::Implementation,
        ),
    };
    // Every flag is false, so the plan decision is human; the release has external steps.
    let review_caps = ReviewCaps {
        plan: 3,
        design: 3,
        decomposition: 3,
        code: 3,
    };
    let mut facts = Facts::new(review_caps, ReviewClear::Major, Mode::Shadow, Mode::Shadow);
    facts.external_steps = reason == AssignReason::ExternalSteps;
    let planned = plan(&PlanInput {
        kind: Kind::Job(kind),
        running: true,
        event,
        item: WorkItem::new(item_kind),
        job: JobCounters::default(),
        retries: RETRIES,
        escalation: None,
        blocked: None,
        admitted: true,
        facts: &facts,
        children: &[],
    })
    .unwrap_or_else(|error| panic!("{kind} on {event} is planned: {error:?}"));
    let assigns: Vec<_> = planned
        .effects
        .iter()
        .filter(|effect| effect.payload["action"] == "assign")
        .collect();
    assert_eq!(assigns.len(), 1, "{kind} on {event}: {:?}", planned.effects);
    assert_eq!(assigns[0].kind, Kind::Job(JobKind::Effect));
    assigns[0].payload.clone()
}

/// Every stored job payload, as the row's id and the stored text, sorted.
async fn stored_payloads(admin: &Client) -> Vec<(i64, String)> {
    admin
        .query(
            "SELECT id, payload::text FROM mintswarm.jobs ORDER BY id",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

#[tokio::test]
async fn old_assign_reasons_migrate_to_the_generated_names() {
    let (db, _) = pg::migrated_database(&tree_before(ASSIGN_REASON_NAMES))
        .await
        .expect("the test database is migrated up to the assign reason names");
    let admin = admin(&db).await;
    let queue = PgJobQueue::new(pool_on(&db));
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let item: i64 = admin
        .query_one(
            "INSERT INTO mintswarm.work_items (project_id, issue, kind) \
             VALUES ($1, 1, $2) RETURNING id",
            &[&PROJECT, &WorkItemKind::Implementation.as_str_name()],
        )
        .await
        .expect("a work item is stored")
        .get(0);
    let insert_job = "INSERT INTO mintswarm.jobs (work_item_id, kind, executor, payload) \
                      VALUES ($1, $2, $3, $4::text::jsonb) RETURNING id";
    let insert = async |kind: &str, payload: &Value| -> i64 {
        admin
            .query_one(
                insert_job,
                &[
                    &item,
                    &kind,
                    &Executor::Plane.as_str_name(),
                    &payload.to_string(),
                ],
            )
            .await
            .unwrap_or_else(|error| panic!("{payload} is stored: {error:?}"))
            .get(0)
    };

    // `effect_job`'s old output, wrapping `effect_args`' old output: the assign reason by its
    // snake_case name, for every reason.
    let effect = JobKind::Effect.as_str_name();
    let mut assigns = Vec::new();
    for reason in specified::<AssignReason>() {
        let payload = json!({
            "action": "assign",
            "args": {"reason": old_name(reason.as_str_name(), "ASSIGN_REASON_")},
        });
        assigns.push((insert(effect, &payload).await, reason));
    }
    // Left as they are: an effect that is not an assign, an effect whose reason is no listed old
    // name, and a job of another kind whose payload holds an old reason.
    let controls = [
        insert(effect, &json!({"action": "mark_pr_ready", "args": {}})).await,
        insert(
            effect,
            &json!({"action": "assign", "args": {"reason": "no_such_reason"}}),
        )
        .await,
        insert(
            JobKind::Analyse.as_str_name(),
            &json!({"args": {"reason": "review"}}),
        )
        .await,
    ];
    let old = stored_payloads(&admin).await;

    migrations::apply(
        db.config(),
        &tree_through(ASSIGN_REASON_NAMES),
        &unscripted_floors(),
    )
    .await
    .expect("the assign reason names migration applies");
    for (id, reason) in &assigns {
        let value: Value = serde_json::from_str(&stored(&admin, "jobs", "payload", *id).await)
            .expect("the payload is JSON");
        let name = value["args"]["reason"].as_str().expect("a reason name");
        assert_eq!(AssignReason::from_str_name(name), Some(*reason), "{id}");
        assert_eq!(value, planned_assign(*reason), "{id}");
    }
    let migrated = stored_payloads(&admin).await;
    for id in controls {
        let before = old.iter().find(|(row, _)| *row == id).expect("seeded");
        assert_eq!(
            stored(&admin, "jobs", "payload", id).await,
            before.1,
            "{id}"
        );
    }

    run_migration(
        &admin,
        ASSIGN_REASON_DOWN,
        "the assign reason names' down migration",
    )
    .await;
    assert_eq!(stored_payloads(&admin).await, old);
    run_migration(
        &admin,
        ASSIGN_REASON_UP,
        "the assign reason names' up migration",
    )
    .await;
    assert_eq!(stored_payloads(&admin).await, migrated);

    migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .expect("the later migrations apply");
    queue.schema_ready().await.expect("the schema is ready");
}

/// Job `id`'s status, attempts and `refused_at`.
async fn refusal(admin: &Client, id: &JobId) -> (String, i32, Option<SystemTime>) {
    let row = admin
        .query_one(
            "SELECT status, attempts, refused_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(id)],
        )
        .await
        .expect("the test database answers");
    (row.get(0), row.get(1), row.get(2))
}

/// Takes the one ready plane job and fails it with the never-retry class under `retries`.
async fn refuse_next(queue: &PgJobQueue, retries: Retries) -> JobId {
    let taken = take(queue, 1, LEASE).await.remove(0);
    let decision = queue
        .fail(
            taken.fence,
            AttemptFailure::refused(AttemptOutcomeKind::Failed),
            Value::Null,
            retries,
        )
        .await
        .expect("the queue answers");
    assert_eq!(decision, Fenced::Accepted(RetryDecision::Refuse));
    taken.job.id
}

#[tokio::test]
async fn a_never_retry_failure_refuses_the_job_after_one_attempt() {
    let (_db, queue, admin) = setup().await;
    let five = Retries {
        max_attempts: 5,
        ..RETRIES
    };
    let id = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    let before = not_before(&admin, &id).await;
    assert_eq!(refuse_next(&queue, five).await, id);
    let (status, attempts, refused_at) = refusal(&admin, &id).await;
    assert_eq!(status, JobStatus::Failed.as_str_name());
    assert_eq!(attempts, 1);
    assert!(refused_at.is_some());
    assert_eq!(not_before(&admin, &id).await, before, "no backoff is set");
    let outcomes: Vec<String> = admin
        .query(
            "SELECT outcome FROM mintswarm.job_attempts WHERE job_id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(outcomes, [AttemptOutcomeKind::Failed.as_str_name()]);
    let lease_holder: Option<String> = admin
        .query_one(
            "SELECT lease_holder FROM mintswarm.jobs WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(lease_holder, None);
}

#[tokio::test]
async fn a_refused_job_is_never_taken() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .insert(vec![plane_job(1, JobKind::Implement)], vec![])
        .await
        .unwrap()
        .remove(0);
    refuse_next(&queue, RETRIES).await;
    admin
        .execute(
            "UPDATE mintswarm.jobs SET not_before = now() - interval '1 hour' WHERE id = $1",
            &[&key(&id)],
        )
        .await
        .unwrap();
    let (_, attempts, _) = refusal(&admin, &id).await;
    assert!((attempts as u32) < RETRIES.max_attempts, "retries are left");
    assert!(take(&queue, 10, LEASE).await.is_empty());
    assert!(
        take(&queue, 10, LEASE).await.is_empty(),
        "nor on a later pass"
    );
    assert_eq!(status(&admin, &id).await, JobStatus::Failed.as_str_name());
}

#[tokio::test]
async fn coalescing_onto_a_refused_job_leaves_it_refused() {
    let (_db, queue, admin) = setup().await;
    let id = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"a": 1})))
        .await
        .unwrap()
        .job()
        .clone();
    refuse_next(&queue, RETRIES).await;
    let before = refusal(&admin, &id).await;
    let coalesced = queue
        .coalesce(keyed(1, JobKind::Evaluate, "evaluate:p:1", json!({"a": 2})))
        .await
        .unwrap();
    assert_eq!(coalesced, Coalesced::Unchanged(id.clone()));
    assert_eq!(refusal(&admin, &id).await, before);
    assert_eq!(before.0, JobStatus::Failed.as_str_name());
    assert_eq!(before.1, 1);
    assert!(before.2.is_some());
    assert_eq!(payload(&admin, &id).await, (json!({"a": 1}), false));
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM mintswarm.jobs WHERE coalesce_key = 'evaluate:p:1'",
            &[],
        )
        .await,
        1
    );
    assert!(take(&queue, 10, LEASE).await.is_empty());
}

#[tokio::test]
async fn a_refused_job_is_never_reopened() {
    let (_db, queue, admin) = setup().await;
    let twice = Retries {
        max_attempts: 2,
        ..RETRIES
    };
    let after = Duration::from_secs(3600);
    let evaluate = Kind::Job(JobKind::Evaluate);
    let keys = ["evaluate:p:1", "evaluate:p:2", "evaluate:p:3"];
    let mut jobs = Vec::new();
    for (number, key) in (1..).zip(keys) {
        jobs.push(
            queue
                .insert(
                    vec![service(
                        JobKind::Evaluate,
                        Some(number),
                        Some(key),
                        json!({}),
                    )],
                    vec![],
                )
                .await
                .unwrap()
                .remove(0),
        );
    }
    // 0 is refused below the maximum, 1 on its last attempt; 2 is a plain exhausted control.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET attempts = 1 WHERE id = ANY($1)",
            &[&vec![key(&jobs[1]), key(&jobs[2])]],
        )
        .await
        .unwrap();
    admin
        .execute(
            "UPDATE mintswarm.jobs SET priority = 10 - id WHERE id = ANY($1)",
            &[&jobs.iter().map(key).collect::<Vec<_>>()],
        )
        .await
        .unwrap();
    assert_eq!(refuse_next(&queue, twice).await, jobs[0]);
    assert_eq!(refuse_next(&queue, twice).await, jobs[1]);
    let control = take(&queue, 1, LEASE).await.remove(0);
    assert_eq!(control.job.id, jobs[2]);
    let decision = queue
        .fail(
            control.fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            twice,
        )
        .await
        .unwrap();
    assert_eq!(decision, Fenced::Accepted(RetryDecision::Escalate));
    let refused = [
        refusal(&admin, &jobs[0]).await,
        refusal(&admin, &jobs[1]).await,
    ];
    assert_eq!(refused[0].1, 1);
    assert_eq!(refused[1].1, 2, "refused on its last attempt");

    for key in &keys[..2] {
        assert_eq!(
            queue.repeat_exhausted(key, twice, after).await.unwrap(),
            None
        );
    }
    let reopened = queue
        .repeat_exhausted_kind(evaluate, twice, after)
        .await
        .unwrap();
    assert_eq!(reopened, [jobs[2].clone()], "the control is reopened");
    assert_eq!(
        refusal(&admin, &jobs[2]).await.0,
        JobStatus::Open.as_str_name()
    );

    // A later pass, with the control exhausted again.
    admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_FAILED', attempts = 2 WHERE id = $1",
            &[&key(&jobs[2])],
        )
        .await
        .unwrap();
    let reopened = queue
        .repeat_exhausted_kind(evaluate, twice, after)
        .await
        .unwrap();
    assert_eq!(reopened, [jobs[2].clone()]);
    assert_eq!(
        queue.repeat_exhausted(keys[2], twice, after).await.unwrap(),
        None,
        "the control is no longer exhausted"
    );
    for (job, before) in jobs.iter().zip(&refused) {
        assert_eq!(&refusal(&admin, job).await, before);
    }
    assert_eq!(attempt_rows(&admin, &jobs[0]).await, 1);
    assert_eq!(attempt_rows(&admin, &jobs[1]).await, 1);
}

const REFUSED_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261203193837_refused_jobs.up.sql");
const REFUSED_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261203193837_refused_jobs.down.sql");

/// How many live `refused_at` columns `mintswarm.jobs` has.
async fn refused_columns(admin: &Client) -> i64 {
    count(
        admin,
        "SELECT count(*) FROM pg_attribute \
         WHERE attrelid = to_regclass('mintswarm.jobs') AND attname = 'refused_at' \
         AND NOT attisdropped",
        &[],
    )
    .await
}

#[tokio::test]
async fn the_refused_jobs_migration_reverts_and_applies_again() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    let jobs = queue
        .insert(
            vec![
                plane_job(1, JobKind::Implement),
                plane_job(2, JobKind::Implement),
            ],
            vec![],
        )
        .await
        .unwrap();
    let taken = take(&queue, 1, LEASE).await.remove(0);
    queue
        .fail(
            taken.fence,
            AttemptOutcomeKind::Failed,
            Value::Null,
            RETRIES,
        )
        .await
        .unwrap();
    let statuses = [
        status(&admin, &jobs[0]).await,
        status(&admin, &jobs[1]).await,
    ];
    let mut sorted = statuses.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        [
            JobStatus::Failed.as_str_name(),
            JobStatus::Open.as_str_name()
        ]
    );

    for round in 0..2 {
        admin
            .batch_execute(&format!(
                "SET search_path TO mintswarm; BEGIN; {REFUSED_DOWN} COMMIT;"
            ))
            .await
            .expect("the down migration applies");
        assert_eq!(refused_columns(&admin).await, 0, "round {round}");
        for (id, status_before) in jobs.iter().zip(&statuses) {
            assert_eq!(&status(&admin, id).await, status_before);
        }
        assert!(matches!(
            queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        admin
            .batch_execute(&format!(
                "SET search_path TO mintswarm; BEGIN; {REFUSED_UP} COMMIT;"
            ))
            .await
            .expect("the up migration applies");
        assert_eq!(refused_columns(&admin).await, 1, "round {round}");
        for id in &jobs {
            assert_eq!(refusal(&admin, id).await.2, None);
        }
        queue.schema_ready().await.expect("the schema is ready");
    }
}

/// [`catalog`] without column positions, which a column dropped and added again changes.
async fn catalog_by_name(admin: &Client) -> Vec<String> {
    let mut lines: Vec<String> = catalog(admin)
        .await
        .into_iter()
        .map(|line| {
            if line.starts_with("column ") {
                let mut words: Vec<&str> = line.splitn(4, ' ').collect();
                words.remove(2);
                words.join(" ")
            } else {
                line
            }
        })
        .collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn the_runner_registry_migration_reverts_and_applies_again() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    admin
        .batch_execute(
            "INSERT INTO mintswarm.runners (runner_id, state, project_id, public_key) \
             VALUES ('r', 'online', 'p', decode(repeat('ab', 32), 'hex')); \
             INSERT INTO mintswarm.runner_capabilities (runner_id, hello_sha256, capabilities) \
             VALUES ('r', repeat('0', 64), '{}'); \
             INSERT INTO mintswarm.registration_tokens \
             (project_id, token_sha256, expires_at, max_uses) \
             VALUES ('p', repeat('1', 64), statement_timestamp() + interval '1 hour', 1); \
             INSERT INTO mintswarm.job_log (item_seq, job_id, kind) \
             VALUES (gen_random_uuid(), 1, 'job event'); \
             INSERT INTO mintswarm.job_log (item_seq, runner_id, kind) \
             VALUES (gen_random_uuid(), 'r', 'runner event'); \
             INSERT INTO mintswarm.job_log (item_seq, job_id, runner_id, kind) \
             VALUES (gen_random_uuid(), 2, 'r', 'plane event about a job and a runner'); \
             INSERT INTO mintswarm.job_log \
             (item_seq, job_id, runner_id, outbox_epoch, runner_seq, kind) \
             VALUES (gen_random_uuid(), 3, 'r', 'e', 1, 'outbox event');",
        )
        .await
        .expect("the registry rows are stored");
    let before = catalog_by_name(&admin).await;
    for round in 0..2 {
        // The later migrations are reverted first and applied again last, in version order: the
        // job kind names' re-adds the CHECKs the registry's adds, over the generated names, and
        // the pull request reconcile kind's, the priority reads', the effect service kind's, the
        // review request service kind's, the notice kind's, the pull request escalations' and the
        // interaction deadline kind's re-add `jobs_service_kind` with their kinds.
        run_migration(
            &admin,
            INTERACTION_DEADLINE_DOWN,
            "the interaction deadline kind's down migration",
        )
        .await;
        run_migration(
            &admin,
            PULL_ESCALATIONS_DOWN,
            "the pull request escalations' down migration",
        )
        .await;
        run_migration(&admin, NOTICE_KIND_DOWN, "the notice kind's down migration").await;
        run_migration(
            &admin,
            REVIEW_REQUEST_KIND_DOWN,
            "the review request service kind's down migration",
        )
        .await;
        run_migration(
            &admin,
            EFFECT_KIND_DOWN,
            "the effect service kind's down migration",
        )
        .await;
        run_migration(
            &admin,
            PRIORITY_READS_DOWN,
            "the priority reads' down migration",
        )
        .await;
        run_migration(
            &admin,
            RECONCILE_PULL_DOWN,
            "the pull request reconcile kind's down migration",
        )
        .await;
        run_migration(&admin, JOB_KIND_DOWN, "the job kind names' down migration").await;
        run_migration(
            &admin,
            ATTEMPT_OUTCOME_DOWN,
            "the attempt outcome names' down migration",
        )
        .await;
        run_migration(&admin, REGISTRY_DOWN, "the registry's down migration").await;
        assert!(
            matches!(
                queue.schema_ready().await,
                Err(PgJobQueueError::NotMigrated)
            ),
            "round {round}"
        );
        let log: Vec<(Option<i64>, Option<String>)> = admin
            .query(
                "SELECT job_id, runner_id FROM mintswarm.job_log ORDER BY job_id",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        if round == 0 {
            assert_eq!(
                log,
                [
                    (Some(1), None),
                    (Some(2), None),
                    (Some(3), Some("r".to_owned()))
                ],
                "the runner-only row goes and a plane row loses its runner"
            );
        }
        run_migration(&admin, REGISTRY_UP, "the registry's up migration").await;
        run_migration(
            &admin,
            ATTEMPT_OUTCOME_UP,
            "the attempt outcome names' up migration",
        )
        .await;
        run_migration(&admin, JOB_KIND_UP, "the job kind names' up migration").await;
        run_migration(
            &admin,
            RECONCILE_PULL_UP,
            "the pull request reconcile kind's up migration",
        )
        .await;
        run_migration(
            &admin,
            PRIORITY_READS_UP,
            "the priority reads' up migration",
        )
        .await;
        run_migration(
            &admin,
            EFFECT_KIND_UP,
            "the effect service kind's up migration",
        )
        .await;
        run_migration(
            &admin,
            REVIEW_REQUEST_KIND_UP,
            "the review request service kind's up migration",
        )
        .await;
        run_migration(&admin, NOTICE_KIND_UP, "the notice kind's up migration").await;
        run_migration(
            &admin,
            PULL_ESCALATIONS_UP,
            "the pull request escalations' up migration",
        )
        .await;
        run_migration(
            &admin,
            INTERACTION_DEADLINE_UP,
            "the interaction deadline kind's up migration",
        )
        .await;
        assert_eq!(catalog_by_name(&admin).await, before, "round {round}");
        queue.schema_ready().await.expect("the schema is ready");
        let runners: i64 = admin
            .query_one("SELECT count(*) FROM mintswarm.runners", &[])
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(runners, 0, "the up migration empties runners");
    }
}

/// The account nickname's migration on its own: the queue's schema is not ready without the
/// column, and the column refuses empty text, so "no nickname" is stored one way only.
#[tokio::test]
async fn the_account_nickname_migration_reverts_and_applies_again() {
    let (_db, queue, admin) = setup().await;
    queue.schema_ready().await.expect("the schema is ready");
    let project = ProjectId(PROJECT.into());
    register_runner(queue.pool(), &project, &RunnerId("r".into()))
        .await
        .expect("the runner registers");
    let before = catalog_by_name(&admin).await;
    run_migration(
        &admin,
        ACCOUNT_NICKNAME_DOWN,
        "the account nickname's down migration",
    )
    .await;
    assert!(
        columns(&admin, "runners")
            .await
            .iter()
            .all(|column| !column.starts_with("account_nickname ")),
        "the down migration drops the column"
    );
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(
        &admin,
        ACCOUNT_NICKNAME_UP,
        "the account nickname's up migration",
    )
    .await;
    assert_eq!(catalog_by_name(&admin).await, before);
    queue.schema_ready().await.expect("the schema is ready");
    assert_check_violation(
        admin
            .execute(
                "UPDATE mintswarm.runners SET account_nickname = '' WHERE runner_id = 'r'",
                &[],
            )
            .await,
        "runners_account_nickname_check",
        "an empty nickname",
    );
}
