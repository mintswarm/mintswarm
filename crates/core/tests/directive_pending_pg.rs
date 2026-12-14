//! `plane.directive_pending` over `PgJobQueue` on one real database: the events
//! [`pending_events`] gives for the jobs an assigner pass with no runner raised `capacity` for,
//! with their envelope; the jobs the offer rule leaves out and a pass that raises nothing give
//! none; and the [`Assigner`] loop appends the events to a watch log after its passes, once per
//! raised `capacity` job.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::assigner::{Assigner, AssignerReport, DirectiveEvents};
use mintswarm_core::migrations;
use mintswarm_core::queue::{DirectiveQuery, JobReads, PgJobQueue};
use mintswarm_core::registry::RegistryError;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::watch::{
    AppendOutcome, DIRECTIVE_PENDING_KIND, Filter, MemoryWatchLog, PlaneEvent, WatchLog, appender,
    pending_events,
};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::plane::{
    HarnessInfo, Heartbeat, ProbeSummary, RunnerInfo, RunnerMode, RunnerState,
};
use mintswarm_domain::queue::{DEFAULT_ASSIGNMENT_TIMEOUT, Retries};
use mintswarm_domain::work::StepKind;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AssignSettings, Assigned, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::watch::v1;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 3,
    backoff_seconds: 30,
};

/// How long a test waits for the loop to do what it should.
const WAIT: Duration = Duration::from_secs(30);

fn retries() -> RetrySettings {
    RetrySettings {
        default: RETRIES,
        by_kind: BTreeMap::new(),
    }
}

fn settings() -> AssignSettings {
    AssignSettings {
        assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
        liveness: LEASE,
        retries: retries(),
    }
}

/// A migrated database holding [`PROJECT`], whose decision tracker is `O/R`, the queue on it,
/// and an admin connection.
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
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default');"
        ))
        .await
        .expect("the test database answers");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    (db, PgJobQueue::new(pool), admin)
}

/// A runner implement job on the work item of `issue`, with `requirements`.
fn runner_job(issue: u64, requirements: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: ProjectId(PROJECT.to_owned()),
            issue: IssueNumber(issue),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Implement),
        executor: Executor::Runner,
        requirements,
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> JobId {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
}

/// Runs an assigner pass with no runner registered, so every candidate gets a `capacity` job.
async fn assign(queue: &PgJobQueue) -> Assigned {
    queue.assign(settings()).await.expect("the queue answers")
}

async fn events(queue: &PgJobQueue, raised: &[JobId]) -> Vec<PlaneEvent> {
    pending_events(queue, &GitHost::default(), raised, &retries())
        .await
        .expect("the queue answers")
}

/// The `capacity` job that blocks `job`.
async fn capacity_of(queue: &PgJobQueue, job: &JobId) -> JobId {
    queue
        .directives(&DirectiveQuery {
            project: ProjectId(PROJECT.to_owned()),
            holder: None,
        })
        .await
        .expect("the queue answers")
        .rows
        .into_iter()
        .find(|row| &row.listed.job.id == job)
        .and_then(|row| row.capacity)
        .expect("the job has a capacity blocker")
}

fn attribute<'a>(event: &'a v1::WatchEvent, name: &str) -> Option<&'a str> {
    event.attributes.get(name).map(String::as_str)
}

#[tokio::test]
async fn an_offered_raised_job_gives_one_event_with_its_envelope() {
    let (_db, queue, _admin) = setup().await;
    let job = insert(&queue, runner_job(7, json!({}))).await;
    let assigned = assign(&queue).await;
    assert_eq!(assigned.capacity_raised, std::slice::from_ref(&job));
    let capacity = capacity_of(&queue, &job).await;

    let got = events(&queue, &assigned.capacity_raised).await;
    assert_eq!(got.len(), 1, "{got:?}");
    let PlaneEvent { event, delivery } = &got[0];
    assert_eq!(
        delivery,
        &format!("{DIRECTIVE_PENDING_KIND}:{}:{}", job.0, capacity.0)
    );
    assert_eq!(event.kind, DIRECTIVE_PENDING_KIND);
    assert_eq!(
        event.subject,
        Some(v1::Subject {
            repository: "o/r".to_owned(),
            item_kind: v1::ItemKind::Issue.into(),
            number: 7,
            url: "https://github.com/o/r/issues/7".to_owned(),
            job_id: job.0.clone(),
            ..v1::Subject::default()
        })
    );
    let actor = event.actor.as_ref().expect("an actor");
    assert_eq!(actor.r#type(), v1::ActorType::Plane);
    assert_eq!(actor.class(), v1::ActorClass::Plane);
    assert_eq!(actor.login, "");
    assert_eq!(event.attributes.len(), 2, "{:?}", event.attributes);
    assert_eq!(attribute(event, "job_kind"), Some("JOB_KIND_IMPLEMENT"));
    assert_eq!(attribute(event, "attempt"), Some("1"));
    assert_eq!(
        event.summary,
        "plane.directive_pending o/r#7 JOB_KIND_IMPLEMENT attempt 1"
    );
    assert_eq!(
        event.body,
        Some(v1::watch_event::Body::DirectivePending(
            v1::DirectivePending {}
        ))
    );
}

#[tokio::test]
async fn a_job_with_a_failed_attempt_names_the_next_attempt() {
    let (_db, queue, admin) = setup().await;
    let job = insert(&queue, runner_job(8, json!({}))).await;
    let key: i64 = job.0.parse().expect("a decimal id");
    admin
        .execute(
            "UPDATE mintswarm.jobs SET attempts = 1 WHERE id = $1",
            &[&key],
        )
        .await
        .expect("the attempts are written");
    let assigned = assign(&queue).await;
    assert_eq!(assigned.capacity_raised, [job]);

    let got = events(&queue, &assigned.capacity_raised).await;
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(attribute(&got[0].event, "attempt"), Some("2"));
    assert!(got[0].event.summary.ends_with(" attempt 2"), "{got:?}");
}

#[tokio::test]
async fn raised_jobs_the_offer_rule_leaves_out_give_no_event() {
    let (_db, queue, _admin) = setup().await;
    let gpu = insert(&queue, runner_job(1, json!({ "probes": ["gpu"] }))).await;
    let codex = insert(&queue, runner_job(2, json!({ "harness": "codex" }))).await;
    let offered = insert(&queue, runner_job(3, json!({}))).await;
    let assigned = assign(&queue).await;
    for job in [&gpu, &codex, &offered] {
        assert!(
            assigned.capacity_raised.contains(job),
            "the pass blocked {job:?} with capacity"
        );
    }

    let got = events(&queue, &assigned.capacity_raised).await;
    let jobs: Vec<&str> = got
        .iter()
        .filter_map(|event| event.event.subject.as_ref())
        .map(|subject| subject.job_id.as_str())
        .collect();
    assert_eq!(jobs, [offered.0.as_str()]);
}

#[tokio::test]
async fn a_pass_that_raises_nothing_gives_no_event() {
    let (_db, queue, _admin) = setup().await;
    insert(&queue, runner_job(1, json!({}))).await;
    let first = assign(&queue).await;
    assert_eq!(first.capacity_raised.len(), 1);

    let second = assign(&queue).await;
    assert!(second.capacity_raised.is_empty(), "{second:?}");
    assert!(events(&queue, &second.capacity_raised).await.is_empty());
}

/// A worker runner with harness `claude` and the passed probe `git`, so it fits the offered
/// job and not one requiring `gpu`.
fn info(runner: &str) -> RunnerInfo {
    RunnerInfo {
        runner: RunnerId(runner.into()),
        version: "0.1.0".into(),
        host: "host".into(),
        harnesses: vec![HarnessInfo {
            id: "claude".into(),
            version: "2.0".into(),
            models: vec!["opus".into()],
        }],
        probes: vec![ProbeSummary {
            id: "git".into(),
            passed: true,
        }],
        account: None,
        workers: 1,
        repository: "o/r".into(),
        mode: RunnerMode::Worker,
        features: vec![],
        step_kinds: vec![StepKind::Gates],
        protocol_minor: 0,
        held_attempts: vec![],
    }
}

fn heartbeat(runner: &str) -> Heartbeat {
    Heartbeat {
        runner: RunnerId(runner.into()),
        state: RunnerState::Online,
        workers_free: 1,
        workers_total: 1,
        load: 0.0,
        throttled_until: None,
        held: vec![],
        suspended_kept: vec![],
        budget: vec![],
    }
}

async fn join(queue: &PgJobQueue, runner: &str) {
    match register_runner(
        queue.pool(),
        &ProjectId(PROJECT.into()),
        &RunnerId(runner.into()),
    )
    .await
    {
        Ok(_) | Err(RegistryError::RunnerExists(_)) => {}
        Err(error) => panic!("the runner registers: {error:?}"),
    }
    let written = queue
        .hello_presence(&info(runner), "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner is registered");
    let written = queue
        .heartbeat_presence(&heartbeat(runner), "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the runner said hello");
}

/// The `plane.directive_pending` events `log` holds.
async fn pending_in(log: &MemoryWatchLog) -> Vec<v1::WatchEvent> {
    let filter = Filter::new(v1::WatchFilter {
        kinds: vec![DIRECTIVE_PENDING_KIND.to_owned()],
        ..v1::WatchFilter::default()
    })
    .expect("a valid filter");
    log.read_after(None, &filter, 100, false)
        .await
        .expect("the log answers")
        .events
}

/// The next `Assigned` report on `reports`, within [`WAIT`].
async fn next_assigned(reports: &mut mpsc::UnboundedReceiver<Assigned>) -> Assigned {
    tokio::time::timeout(WAIT, reports.recv())
        .await
        .expect("a pass reports within the wait")
        .expect("the assigner reports")
}

#[tokio::test]
async fn the_loop_appends_one_event_per_raised_capacity_job_after_its_pass() {
    let (db, queue, _admin) = setup().await;
    let log = Arc::new(MemoryWatchLog::new());
    let (sender, mut reports) = mpsc::unbounded_channel();
    let offered_and_gpu = queue
        .insert(
            vec![
                runner_job(1, json!({})),
                runner_job(2, json!({ "probes": ["gpu"] })),
            ],
            Vec::new(),
        )
        .await
        .expect("the queue answers");
    let (offered, gpu) = (offered_and_gpu[0].clone(), offered_and_gpu[1].clone());
    let _assigner = Assigner::start(
        queue.clone(),
        db.config().clone(),
        settings(),
        Duration::from_millis(100),
        Some(DirectiveEvents {
            open: Box::pin(std::future::ready(appender(Arc::clone(&log)))),
            git: GitHost::default(),
        }),
        move |report: &AssignerReport<'_>| match report {
            AssignerReport::Assigned(assigned) => {
                let _ = sender.send((*assigned).clone());
            }
            AssignerReport::DirectiveEventFailed { delivery, error } => {
                panic!("a directive event failed: {delivery:?}: {error}")
            }
            AssignerReport::QueueFailed(_) | AssignerReport::ListenFailed(_) => {}
        },
    );

    let mut raised = Vec::new();
    while !(raised.contains(&offered) && raised.contains(&gpu)) {
        raised.extend(next_assigned(&mut reports).await.capacity_raised);
    }
    tokio::time::timeout(WAIT, async {
        while pending_in(&log).await.is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the event is appended within the wait");
    let stored = pending_in(&log).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    let subject = stored[0].subject.as_ref().expect("a subject");
    assert_eq!(subject.job_id, offered.0);
    let offered_capacity = capacity_of(&queue, &offered).await;
    let gpu_capacity = capacity_of(&queue, &gpu).await;

    join(&queue, "r1").await;
    let next = loop {
        let next = next_assigned(&mut reports).await;
        assert!(next.capacity_raised.is_empty(), "{next:?}");
        if !next.capacity_deleted.is_empty() {
            break next;
        }
    };
    assert_eq!(
        next.capacity_deleted,
        std::slice::from_ref(&offered_capacity)
    );
    assert_eq!(capacity_of(&queue, &gpu).await, gpu_capacity);
    assert_eq!(pending_in(&log).await.len(), 1);

    let repeat = appender(Arc::clone(&log))(PlaneEvent {
        event: stored[0].clone(),
        delivery: format!(
            "{DIRECTIVE_PENDING_KIND}:{}:{}",
            offered.0, offered_capacity.0
        ),
    })
    .await
    .expect("the log answers");
    assert!(matches!(repeat, AppendOutcome::Duplicate), "{repeat:?}");
}
