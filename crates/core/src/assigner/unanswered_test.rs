//! An assigner pass whose lock-free probe got no answer fails, and a later pass of the same loop
//! raises the `capacity` interaction of a waiting runner job.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::queue::DEFAULT_ASSIGNMENT_TIMEOUT;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::NoTls;

use super::{Assigner, AssignerReport};
use crate::migrations;
use crate::queue::{PgJobQueue, PgJobQueueError};
use crate::testing::pg;
use crate::testing::pg::silent::{Last, Relay, bounded, pool};

const PROJECT: &str = "p";

/// What the startup message of every connection holds, which arms the relay at once.
const STARTUP: &str = "user";

/// What only the assigner's lock-free probe holds.
const ASSIGN_PROBE: &str = "SELECT EXISTS (WITH overrides";

/// A runner implement job on the work item of issue 7, which no runner can take.
fn runner_job() -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(7),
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
    }
}

#[tokio::test]
async fn a_pass_whose_probe_got_no_answer_fails_and_a_later_one_raises_capacity() {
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
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default');"
        ))
        .await
        .expect("the test database answers");
    PgJobQueue::new(pool(db.config()))
        .insert(vec![runner_job()], Vec::new())
        .await
        .expect("the job is planned");
    let relay = Relay::start(db.config(), STARTUP, ASSIGN_PROBE, Last::Passed).await;
    let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reports);
    let settings = AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: Duration::from_secs(60),
        retries: RetrySettings::default(),
        affinity_grace: AffinityGraces::default(),
    };
    let _assigner = Assigner::start(
        queue,
        db.config().clone(),
        settings,
        Duration::from_millis(100),
        None,
        move |report: &AssignerReport<'_>| {
            let text = match report {
                AssignerReport::QueueFailed(PgJobQueueError::Unanswered(missing))
                    if !missing.may_have_committed() =>
                {
                    "unanswered".to_owned()
                }
                AssignerReport::Assigned(assigned) if !assigned.capacity_raised.is_empty() => {
                    "raised".to_owned()
                }
                other => format!("{other:?}"),
            };
            sink.lock().expect("unpoisoned").push(text);
        },
    );
    bounded(async {
        while !reports
            .lock()
            .expect("unpoisoned")
            .iter()
            .any(|report| report == "raised")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let reports = reports.lock().expect("unpoisoned").clone();
    assert_eq!(reports, vec!["unanswered", "raised"]);
}
