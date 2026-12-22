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
use crate::job_log::PgJobLog;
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
