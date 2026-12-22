//! [`PgPriority`]'s reads, which take no lock: against a server that never answers, the clock and
//! the snapshot each end with [`PgPriorityError::Unanswered`] at the queue's statement limit and
//! close their connection, as does a snapshot dropped while it waits; and on a real database the
//! snapshot reads the jobs and the edges from one committed state.
//!
//! Against the server that never answers, the queue has a lock wait of 100 ms and a margin of
//! 200 ms, so a statement limit of 300 ms, on the real timer.

use std::time::{Duration, Instant};

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::{Client, NoTls};

use super::{PgPriority, PgPriorityError};
use crate::job_log::PgJobLog;
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, PgJobQueue};
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, bounded, pool, silent_server};

/// The queue's lock wait against the server that never answers.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// The project read.
const PROJECT: &str = "p";

/// Its repository, whose edges are read.
const REPOSITORY: &str = "o/a";

/// How long a job counts as read.
const DUE: Duration = Duration::from_secs(60);

/// A store against a server that never answers, with the short limits, and its queue.
fn short_store(config: &tokio_postgres::Config) -> (PgPriority, PgJobQueue) {
    let queue = PgJobQueue::new(pool(config))
        .with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT);
    let store = PgPriority::new(queue.clone(), PgJobLog::new(pool(config)));
    (store, queue)
}

#[tokio::test]
async fn an_unanswered_read_ends_at_the_limit() {
    let project = ProjectId(PROJECT.to_owned());
    for read in ["clock", "snapshot"] {
        let server = silent_server(GREETING).await;
        let (store, queue) = short_store(server.config());
        let sent = Instant::now();
        let ended = bounded(async {
            match read {
                "clock" => store.clock().await.map(drop),
                _ => store.snapshot(&project, REPOSITORY, DUE).await.map(drop),
            }
        })
        .await;
        let took = sent.elapsed();
        let Err(PgPriorityError::Unanswered(error)) = ended else {
            panic!("{read}: {ended:?}");
        };
        assert!(!error.may_have_committed(), "{read}");
        assert!(took >= STATEMENT_LIMIT, "{read}: {took:?}");
        assert!(took <= STATEMENT_LIMIT + SLACK, "{read}: {took:?}");
        assert_eq!(queue.pool().status().size, 0, "{read}");
    }
}

#[tokio::test]
async fn a_snapshot_dropped_while_it_waits_closes_its_connection() {
    let server = silent_server(GREETING).await;
    let (store, queue) = short_store(server.config());
    let project = ProjectId(PROJECT.to_owned());
    let dropped = tokio::time::timeout(
        Duration::from_millis(50),
        store.snapshot(&project, REPOSITORY, DUE),
    )
    .await;
    assert!(dropped.is_err(), "{dropped:?}");
    assert_eq!(queue.pool().status().size, 0);
}

/// A connection to `db` that no relay stands before.
async fn connect(db: &pg::TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

#[tokio::test]
async fn the_jobs_and_the_edges_are_read_from_one_committed_state() {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let mut admin = connect(&db).await;
    let watcher = connect(&db).await;
    admin
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1); \
             INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, row_version) \
             VALUES ('{PROJECT}', '{REPOSITORY}', 1, 'full', 'open', 1), \
                    ('{PROJECT}', '{REPOSITORY}', 2, 'full', 'open', 1)"
        ))
        .await
        .expect("the project and its rows are stored");
    let queue = PgJobQueue::new(pool(db.config()));
    let project = ProjectId(PROJECT.to_owned());
    queue
        .insert(
            vec![NewJob {
                scope: NewJobScope::Item(NewWorkItem {
                    project: project.clone(),
                    issue: IssueNumber(1),
                    kind: WorkItemKind::Implementation,
                    parent: None,
                }),
                kind: Kind::Job(JobKind::Implement),
                executor: Executor::Runner,
                requirements: json!({}),
                payload: json!({}),
                priority: 0,
                delay: Duration::ZERO,
                coalesce_key: None,
            }],
            Vec::new(),
        )
        .await
        .expect("the job is stored");
    let store = PgPriority::new(queue, PgJobLog::new(pool(db.config())));
    bounded(async {
        let held = admin.transaction().await.expect("a transaction begins");
        held.batch_execute("LOCK TABLE mintswarm.item_dag_edges IN ACCESS EXCLUSIVE MODE")
            .await
            .expect("the edges are locked");
        let reading = {
            let store = store.clone();
            let project = project.clone();
            tokio::spawn(async move { store.snapshot(&project, REPOSITORY, DUE).await })
        };
        // The snapshot asks for the edges' lock only once it has read the jobs.
        loop {
            let waiting: bool = watcher
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks \
                     WHERE relation = 'mintswarm.item_dag_edges'::regclass AND NOT granted)",
                    &[],
                )
                .await
                .expect("the test database answers")
                .get(0);
            if waiting {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        held.execute(
            "INSERT INTO mintswarm.item_dag_edges \
             (project_id, kind, src_repository, src_issue, dst_repository, dst_issue) \
             VALUES ($1, 'blocked_by', $2, 1, $2, 2)",
            &[&PROJECT, &REPOSITORY],
        )
        .await
        .expect("the edge is stored");
        held.commit().await.expect("the edge is committed");
        let first = reading
            .await
            .expect("the read does not panic")
            .expect("the snapshot is read");
        assert_eq!(first.jobs.len(), 1);
        assert!(first.links.blocked_by.is_empty(), "{:?}", first.links);
        let second = store
            .snapshot(&project, REPOSITORY, DUE)
            .await
            .expect("the snapshot is read");
        assert_eq!(
            second.links.blocked_by.into_iter().collect::<Vec<_>>(),
            [(IssueNumber(1), IssueNumber(2))]
        );
    })
    .await;
}
