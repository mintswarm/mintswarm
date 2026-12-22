//! [`PgPriority::apply`] when its commit gets no answer: the levels are written, the error says
//! that they may be, and the next call finds nothing to change.

use std::collections::BTreeMap;
use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::NoTls;

use super::super::{ItemReading, PRIORITY_CHANGED, Pass, Reading, sql};
use super::{PgPriority, PgPriorityError};
use crate::job_log::{PgJobLog, PgJobLogError};
use crate::migrations;
use crate::queue::PgJobQueue;
use crate::testing::pg;
use crate::testing::pg::silent::{Last, Relay, bounded, pool};

#[tokio::test]
async fn an_unanswered_commit_keeps_the_levels_and_the_next_call_changes_nothing() {
    let project = ProjectId("p".to_owned());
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
        .batch_execute(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('p', 'p', 1, 1)",
        )
        .await
        .expect("the project is stored");
    let log = PgJobLog::new(pool(db.config()));
    let relay = Relay::start(db.config(), sql::WRITE, "COMMIT", Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let job: i64 = queue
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
        .expect("the relay still answers")[0]
        .0
        .parse()
        .expect("a decimal id");
    let store = PgPriority::new(queue, log.clone());
    let readings = BTreeMap::from([(
        IssueNumber(1),
        Reading {
            at: store.clock().await.expect("the relay still answers"),
            reading: ItemReading::Off,
        },
    )]);
    let parents = BTreeMap::new();
    let pass = Pass {
        map: None,
        reresolve: false,
        readings: &readings,
        parents: &parents,
    };
    bounded(async {
        let applied = store.apply(&project, "o/a", &pass).await;
        assert!(
            matches!(&applied, Err(PgPriorityError::Unanswered(error)) if error.may_have_committed()),
            "{applied:?}"
        );
        // The second call waits for the queue's lock, so it runs after the first has ended.
        let repeated = store
            .apply(&project, "o/a", &pass)
            .await
            .expect("the relay answers again");
        assert_eq!(repeated.written, 0);
        assert!(repeated.events.is_empty());
        let row = admin
            .query_one(
                "SELECT priority_own, priority_source FROM mintswarm.jobs WHERE id = $1",
                &[&job],
            )
            .await
            .expect("the test database answers");
        assert_eq!(row.get::<_, Option<&str>>(0), Some("medium"));
        assert_eq!(row.get::<_, Option<&str>>(1), Some("off"));
        let events = log
            .events(job, PRIORITY_CHANGED)
            .await
            .expect("the test database answers");
        assert!(events.is_empty(), "the events are the documented loss");
    })
    .await;
}

/// A migrated database with project `p` and two jobs of its issues 1 and 2, and a connection to
/// it that no relay stands before; gives the jobs' ids too.
async fn two_jobs() -> (pg::TestDatabase, tokio_postgres::Client, [i64; 2]) {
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
        .batch_execute(
            "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('p', 'p', 1, 1)",
        )
        .await
        .expect("the project is stored");
    let queue = PgJobQueue::new(pool(db.config()));
    let new_job = |issue| NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId("p".to_owned()),
            issue: IssueNumber(issue),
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
    };
    let ids = queue
        .insert(vec![new_job(1), new_job(2)], Vec::new())
        .await
        .expect("the jobs are inserted");
    let id = |at: usize| -> i64 { ids[at].0.parse().expect("a decimal id") };
    (db, admin, [id(0), id(1)])
}

/// Applies a pass that changes both jobs of [`two_jobs`], appending through `log`.
async fn apply_both(db: &pg::TestDatabase, log: PgJobLog) -> super::Applied {
    let project = ProjectId("p".to_owned());
    let store = PgPriority::new(PgJobQueue::new(pool(db.config())), log);
    let at = store.clock().await.expect("the database answers");
    let readings = BTreeMap::from([
        (
            IssueNumber(1),
            Reading {
                at,
                reading: ItemReading::Off,
            },
        ),
        (
            IssueNumber(2),
            Reading {
                at,
                reading: ItemReading::Off,
            },
        ),
    ]);
    let parents = BTreeMap::new();
    let pass = Pass {
        map: None,
        reresolve: false,
        readings: &readings,
        parents: &parents,
    };
    let applied = bounded(store.apply(&project, "o/a", &pass))
        .await
        .expect("the pass commits");
    assert_eq!(applied.written, 2);
    applied
}

/// How many `priority_changed` events job `job` has.
async fn changed(db: &pg::TestDatabase, job: i64) -> usize {
    PgJobLog::new(pool(db.config()))
        .events(job, PRIORITY_CHANGED)
        .await
        .expect("the test database answers")
        .len()
}

#[tokio::test]
async fn a_pass_appends_no_more_events_after_an_append_with_no_answer() {
    let (db, _admin, [first, second]) = two_jobs().await;
    let relay = Relay::start(db.config(), "job_log_head", "COMMIT", Last::Passed).await;
    let log = PgJobLog::new(pool(relay.config())).with_bounds(
        crate::queue::LockBounds::new(crate::job_log::DEFAULT_LOCK_WAIT, Duration::from_secs(5))
            .with_silence(relay.silence()),
    );
    let applied = apply_both(&db, log).await;
    assert!(applied.events.is_empty(), "{:?}", applied.events);
    // The first append's commit was passed on, so its event is stored; the second never went.
    assert_eq!(changed(&db, first).await, 1);
    assert_eq!(changed(&db, second).await, 0);
}

#[tokio::test]
async fn a_pass_goes_on_after_an_append_that_failed_before_its_commit() {
    // The relay closes the connection on the first append's insert, before its commit: the
    // append fails as a failed connection, not as a missing answer.
    let (db, _admin, _) = two_jobs().await;
    let relay = Relay::start(
        db.config(),
        "job_log_head",
        "INSERT INTO mintswarm.job_log",
        Last::Closed,
    )
    .await;
    let alone = PgJobLog::new(pool(relay.config()));
    let event = super::super::PriorityChanged {
        job: 1,
        from: None,
        to: mintswarm_domain::priority::Priority::Medium,
        source: mintswarm_domain::priority::PrioritySource::Off,
    }
    .event(
        ProjectId("p".into()),
        IssueNumber(1),
        std::time::SystemTime::now(),
    );
    let appended = bounded(alone.append(event)).await;
    let Err(PgJobLogError::Query(error)) = &appended else {
        panic!("{appended:?}");
    };
    assert_eq!(error.code(), None, "{error:?}");

    let (db, _admin, [first, second]) = two_jobs().await;
    let relay = Relay::start(
        db.config(),
        "job_log_head",
        "INSERT INTO mintswarm.job_log",
        Last::Closed,
    )
    .await;
    let applied = apply_both(&db, PgJobLog::new(pool(relay.config()))).await;
    assert_eq!(applied.events.len(), 1, "{:?}", applied.events);
    assert_eq!(applied.events[0].job, second);
    assert_eq!(changed(&db, first).await, 0);
    assert_eq!(changed(&db, second).await, 1);
}
