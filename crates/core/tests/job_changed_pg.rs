//! `plane.job_changed` over Postgres: the job-log follower's passes and its loop append one
//! event for each job-log row that names a plane job, with its envelope for a live job, a job
//! already deleted and one found nowhere; a row kind that fails the form check is left out, a
//! row with no plane job gives no event, and a restart, a second follower or a checkpoint set
//! back neither loses nor doubles an event.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::job_log::{NewEvent, PgJobLog, Source};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{
    Filter, JOB_CHANGED_KIND, JOB_LOG_BATCH, JobLogFollower, JobLogReport, PgWatchLog, Retention,
    WatchLog,
};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::queue::Retries;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Fenced, Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem, RetrySettings,
    ServiceScope, Successors, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use mintswarm_proto::watch::v1;
use prost::Message;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const PROJECT: &str = "p";

/// A job id no job and no attempt has.
const UNKNOWN_JOB: i64 = 987_654;

/// The tick of a follower under test, short so that no test waits for a lost notification.
const TICK: Duration = Duration::from_millis(200);

/// How long a test waits for the loop to do what it should.
const WAIT: Duration = Duration::from_secs(30);

const FOLLOWER_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261216104722_job_log_follower.up.sql");
const FOLLOWER_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261216104722_job_log_follower.down.sql");

/// A migrated database holding [`PROJECT`], whose decision tracker is `O/R`.
struct Setup {
    db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    jobs: PgJobLog,
    log: PgWatchLog,
}

fn pool(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A watch log on a pool of its own, as another instance has.
async fn watch_log(db: &TestDatabase) -> PgWatchLog {
    PgWatchLog::new(pool(db)).await.expect("the log opens")
}

async fn setup() -> Setup {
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
        .expect("the project is stored");
    let shared = pool(&db);
    Setup {
        queue: PgJobQueue::new(shared.clone()),
        jobs: PgJobLog::new(shared),
        log: watch_log(&db).await,
        db,
        admin,
    }
}

fn new_job(scope: NewJobScope, kind: JobKind) -> NewJob {
    NewJob {
        scope,
        kind: Kind::Job(kind),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// Inserts a plane job of the work item of `issue`, and gives its id.
async fn item_job(queue: &PgJobQueue, issue: u64) -> i64 {
    let scope = NewJobScope::Item(NewWorkItem {
        project: ProjectId(PROJECT.to_owned()),
        issue: IssueNumber(issue),
        kind: WorkItemKind::Implementation,
        parent: None,
    });
    insert(queue, new_job(scope, JobKind::Effect)).await
}

/// Inserts a service job of `kind` with the number `issue`, and gives its id.
async fn service_job(queue: &PgJobQueue, kind: JobKind, issue: Option<u64>) -> i64 {
    let scope = NewJobScope::Service(ServiceScope {
        project: ProjectId(PROJECT.to_owned()),
        issue: issue.map(IssueNumber),
    });
    insert(queue, new_job(scope, kind)).await
}

async fn insert(queue: &PgJobQueue, job: NewJob) -> i64 {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the queue answers")
        .remove(0)
        .0
        .parse()
        .expect("a decimal id")
}

/// Takes the one ready job of `kind` and completes it, so it is deleted and only its attempt is
/// left.
async fn finish(setup: &Setup, kind: JobKind, job: i64) {
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(kind)]),
        limit: 1,
        retries: RetrySettings {
            default: Retries {
                max_attempts: 3,
                backoff_seconds: 30,
            },
            by_kind: BTreeMap::new(),
        },
    };
    let taken = setup
        .queue
        .take(
            filter,
            Holder::Plane("i-1".to_owned()),
            Duration::from_secs(60),
        )
        .await
        .expect("the queue answers")
        .remove(0);
    assert_eq!(taken.job.id, JobId(job.to_string()));
    let done = setup
        .queue
        .complete(
            taken.fence,
            LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
            Value::Null,
            Successors::default(),
            None,
        )
        .await
        .expect("the queue answers");
    assert!(matches!(done, Fenced::Accepted(_)), "{done:?}");
    let left: i64 = setup
        .admin
        .query_one("SELECT count(*) FROM mintswarm.jobs WHERE id = $1", &[&job])
        .await
        .expect("the jobs read")
        .get(0);
    assert_eq!(left, 0, "the finished job is deleted");
}

/// A plane event about `job` of the row kind `kind`.
fn row(job: i64, kind: &str) -> NewEvent {
    NewEvent {
        job_id: Some(job),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: kind.to_owned(),
        body: Vec::new(),
        runner_job: None,
    }
}

/// Appends `event` in a transaction of its own, and gives its `item_seq`.
async fn append(jobs: &PgJobLog, event: NewEvent) -> Uuid {
    jobs.append(event)
        .await
        .expect("the job log answers")
        .item_seq()
}

/// Every stored `plane.job_changed` event, in log order.
async fn stored(log: &PgWatchLog) -> Vec<v1::WatchEvent> {
    let filter = Filter::new(v1::WatchFilter {
        kinds: vec![JOB_CHANGED_KIND.to_owned()],
        ..v1::WatchFilter::default()
    })
    .expect("a valid filter");
    log.read_after(None, &filter, 1000, false)
        .await
        .expect("the log answers")
        .events
}

fn body(event: &v1::WatchEvent) -> &v1::PlaneJobChanged {
    match &event.body {
        Some(v1::watch_event::Body::PlaneJobChanged(body)) => body,
        other => panic!("a job change, not {other:?}"),
    }
}

/// The `item_seq`s the stored events carry, in log order.
async fn stored_seqs(log: &PgWatchLog) -> Vec<String> {
    stored(log)
        .await
        .iter()
        .map(|event| body(event).item_seq.clone())
        .collect()
}

fn texts(seqs: &[Uuid]) -> Vec<String> {
    seqs.iter().map(Uuid::to_string).collect()
}

async fn checkpoint(admin: &Client) -> Option<Uuid> {
    admin
        .query_one("SELECT item_seq FROM mintswarm.job_log_follower", &[])
        .await
        .expect("the checkpoint reads")
        .get(0)
}

/// Waits until the checkpoint is `seq`.
async fn passed(admin: &Client, seq: Uuid) {
    tokio::time::timeout(WAIT, async {
        while checkpoint(admin).await != Some(seq) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the follower passes the row within the wait");
}

/// Runs passes until one reads nothing.
async fn follow(log: &PgWatchLog) {
    while log
        .follow_job_log(&GitHost::default(), JOB_LOG_BATCH)
        .await
        .expect("the pass commits")
        > 0
    {}
}

/// The loop over `log`, which fails the test on a failed pass.
fn start(db: &TestDatabase, log: PgWatchLog) -> JobLogFollower {
    JobLogFollower::start(
        std::future::ready(log),
        db.config().clone(),
        GitHost::default(),
        TICK,
        |report: &JobLogReport<'_>| {
            if let JobLogReport::PassFailed(error) = report {
                panic!("a pass failed: {error:?}");
            }
        },
    )
}

fn attributes(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[tokio::test]
async fn a_stored_row_of_a_live_job_gives_one_event() {
    let setup = setup().await;
    let _follower = start(&setup.db, setup.log.clone());
    let job = item_job(&setup.queue, 7).await;
    let seq = append(&setup.jobs, row(job, "priority_changed")).await;
    passed(&setup.admin, seq).await;

    let events = stored(&setup.log).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        body(&events[0]),
        &v1::PlaneJobChanged {
            job_id: job.to_string(),
            item_seq: seq.to_string(),
            log_kind: Some("priority_changed".to_owned()),
        }
    );
    let actor = events[0].actor.as_ref().expect("an actor");
    assert_eq!(actor.r#type(), v1::ActorType::Plane);
    assert_eq!(actor.class(), v1::ActorClass::Plane);
    assert_eq!(actor.login, "");
}

#[tokio::test]
async fn each_form_of_job_gives_its_subject_attributes_and_summary() {
    let setup = setup().await;
    let finished = item_job(&setup.queue, 8).await;
    append(&setup.jobs, row(finished, "pin_failed")).await;
    finish(&setup, JobKind::Effect, finished).await;
    let reconciled = service_job(&setup.queue, JobKind::Reconcile, Some(9)).await;
    append(&setup.jobs, row(reconciled, "pin_failed")).await;
    finish(&setup, JobKind::Reconcile, reconciled).await;
    let live = item_job(&setup.queue, 7).await;
    append(&setup.jobs, row(live, "priority_changed")).await;
    let sweep = service_job(&setup.queue, JobKind::Sweep, None).await;
    append(&setup.jobs, row(sweep, "field_map_drift")).await;
    append(&setup.jobs, row(UNKNOWN_JOB, "priority_changed")).await;
    follow(&setup.log).await;

    let item = |job: i64, number: u64| v1::Subject {
        repository: "o/r".to_owned(),
        item_kind: v1::ItemKind::Issue.into(),
        number,
        url: format!("https://github.com/o/r/issues/{number}"),
        job_id: job.to_string(),
        ..v1::Subject::default()
    };
    let alone = |job: i64| v1::Subject {
        item_kind: v1::ItemKind::None.into(),
        job_id: job.to_string(),
        ..v1::Subject::default()
    };
    let expected = [
        (
            item(finished, 8),
            attributes(&[("job_kind", "JOB_KIND_EFFECT"), ("log_kind", "pin_failed")]),
            "plane.job_changed o/r#8 JOB_KIND_EFFECT pin_failed".to_owned(),
        ),
        (
            alone(reconciled),
            attributes(&[
                ("job_kind", "JOB_KIND_RECONCILE"),
                ("log_kind", "pin_failed"),
            ]),
            format!("plane.job_changed {reconciled} JOB_KIND_RECONCILE pin_failed"),
        ),
        (
            item(live, 7),
            attributes(&[
                ("job_kind", "JOB_KIND_EFFECT"),
                ("log_kind", "priority_changed"),
            ]),
            "plane.job_changed o/r#7 JOB_KIND_EFFECT priority_changed".to_owned(),
        ),
        (
            alone(sweep),
            attributes(&[
                ("job_kind", "JOB_KIND_SWEEP"),
                ("log_kind", "field_map_drift"),
            ]),
            format!("plane.job_changed {sweep} JOB_KIND_SWEEP field_map_drift"),
        ),
        (
            alone(UNKNOWN_JOB),
            attributes(&[("log_kind", "priority_changed")]),
            format!("plane.job_changed {UNKNOWN_JOB} priority_changed"),
        ),
    ];
    let got: Vec<_> = stored(&setup.log)
        .await
        .into_iter()
        .map(|event| {
            (
                event.subject.expect("a subject"),
                event.attributes,
                event.summary,
            )
        })
        .collect();
    assert_eq!(got, expected);
}

#[tokio::test]
async fn a_job_of_an_unknown_kind_names_its_item_only_while_it_is_live() {
    let setup = setup().await;
    let finished = item_job(&setup.queue, 8).await;
    append(&setup.jobs, row(finished, "pin_failed")).await;
    finish(&setup, JobKind::Effect, finished).await;
    let live = item_job(&setup.queue, 7).await;
    append(&setup.jobs, row(live, "priority_changed")).await;
    for (table, column, job) in [("job_attempts", "job_id", finished), ("jobs", "id", live)] {
        let renamed = setup
            .admin
            .execute(
                &format!(
                    "UPDATE mintswarm.{table} SET kind = 'JOB_KIND_OF_A_NEWER_PLANE' \
                     WHERE {column} = $1"
                ),
                &[&job],
            )
            .await
            .expect("the kind is renamed");
        assert_eq!(renamed, 1, "{table}");
    }
    follow(&setup.log).await;

    let events = stored(&setup.log).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[0].subject,
        Some(v1::Subject {
            item_kind: v1::ItemKind::None.into(),
            job_id: finished.to_string(),
            ..v1::Subject::default()
        })
    );
    assert_eq!(
        events[0].attributes,
        attributes(&[("log_kind", "pin_failed")])
    );
    assert_eq!(
        events[0].summary,
        format!("plane.job_changed {finished} pin_failed")
    );
    assert_eq!(
        events[1].subject,
        Some(v1::Subject {
            repository: "o/r".to_owned(),
            item_kind: v1::ItemKind::Issue.into(),
            number: 7,
            url: "https://github.com/o/r/issues/7".to_owned(),
            job_id: live.to_string(),
            ..v1::Subject::default()
        })
    );
    assert_eq!(
        events[1].attributes,
        attributes(&[("log_kind", "priority_changed")])
    );
    assert_eq!(
        events[1].summary,
        "plane.job_changed o/r#7 priority_changed"
    );
}

#[tokio::test]
async fn a_row_kind_that_fails_the_form_check_is_nowhere_in_its_event() {
    let setup = setup().await;
    let job = item_job(&setup.queue, 7).await;
    append(&setup.jobs, row(job, "Bad Kind")).await;
    follow(&setup.log).await;

    let events = stored(&setup.log).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(body(event).log_kind, None);
    assert_eq!(
        event.attributes,
        attributes(&[("job_kind", "JOB_KIND_EFFECT")])
    );
    assert_eq!(event.summary, "plane.job_changed o/r#7 JOB_KIND_EFFECT");
    let bytes = event.encode_to_vec();
    assert!(
        !bytes
            .windows(b"Bad Kind".len())
            .any(|part| part == b"Bad Kind"),
        "{event:?}"
    );
}

#[tokio::test]
async fn rows_with_no_plane_job_give_no_event_and_are_passed() {
    let setup = setup().await;
    let job = item_job(&setup.queue, 7).await;
    let runner = || Source::Plane {
        runner: Some(RunnerId("r1".to_owned())),
    };
    let first = append(&setup.jobs, row(job, "priority_changed")).await;
    let runner_level = NewEvent {
        job_id: None,
        source: runner(),
        ..row(job, "runner_registered")
    };
    append(&setup.jobs, runner_level.clone()).await;
    append(
        &setup.jobs,
        NewEvent {
            job_id: None,
            source: runner(),
            runner_job: Some("observed-1".to_owned()),
            ..row(job, "stage_ended")
        },
    )
    .await;
    let second = append(&setup.jobs, row(job, "priority_changed")).await;
    let last = append(&setup.jobs, runner_level).await;
    follow(&setup.log).await;

    assert_eq!(stored_seqs(&setup.log).await, texts(&[first, second]));
    assert_eq!(checkpoint(&setup.admin).await, Some(last));
}

#[tokio::test]
async fn a_restarted_follower_works_off_the_backlog_once() {
    let setup = setup().await;
    let job = item_job(&setup.queue, 7).await;
    let mut seqs = vec![append(&setup.jobs, row(job, "priority_changed")).await];
    let follower = start(&setup.db, setup.log.clone());
    passed(&setup.admin, seqs[0]).await;
    drop(follower);

    for _ in 0..40 {
        seqs.push(append(&setup.jobs, row(job, "priority_changed")).await);
    }
    finish(&setup, JobKind::Effect, job).await;
    setup
        .admin
        .execute(
            "UPDATE mintswarm.job_log SET at = now() - interval '8 days', \
             recorded_at = now() - interval '8 days'",
            &[],
        )
        .await
        .expect("the rows are aged");
    let started = SystemTime::now();
    let _follower = start(&setup.db, watch_log(&setup.db).await);
    passed(&setup.admin, seqs[40]).await;

    assert_eq!(stored_seqs(&setup.log).await, texts(&seqs));
    let events = stored(&setup.log).await;
    for event in &events[1..] {
        let at = SystemTime::try_from(event.at.expect("a time")).expect("a time in range");
        assert!(at >= started, "{event:?}");
        assert_eq!(
            event.subject.as_ref().map(|subject| subject.number),
            Some(7)
        );
    }
    let week = Retention::new(Duration::from_secs(7 * 24 * 3600), 10_000).expect("valid bounds");
    let pruned = setup
        .log
        .prune(&week, SystemTime::now())
        .await
        .expect("the log prunes");
    assert_eq!(pruned.removed, 0);
}

#[tokio::test]
async fn two_followers_append_each_rows_event_once_in_log_order() {
    let setup = setup().await;
    let other = watch_log(&setup.db).await;
    let job = item_job(&setup.queue, 7).await;
    let mut seqs = Vec::new();
    for _ in 0..20 {
        seqs.push(append(&setup.jobs, row(job, "priority_changed")).await);
    }
    tokio::join!(follow(&setup.log), follow(&other));
    assert_eq!(stored_seqs(&setup.log).await, texts(&seqs));

    let _first = start(&setup.db, setup.log.clone());
    let _second = start(&setup.db, other);
    for _ in 0..20 {
        seqs.push(append(&setup.jobs, row(job, "priority_changed")).await);
    }
    passed(&setup.admin, seqs[39]).await;
    assert_eq!(stored_seqs(&setup.log).await, texts(&seqs));
}

#[tokio::test]
async fn a_checkpoint_set_back_adds_nothing() {
    let setup = setup().await;
    let job = item_job(&setup.queue, 7).await;
    let mut seqs = Vec::new();
    for _ in 0..6 {
        seqs.push(append(&setup.jobs, row(job, "priority_changed")).await);
    }
    follow(&setup.log).await;
    setup
        .admin
        .execute("UPDATE mintswarm.job_log_follower SET item_seq = NULL", &[])
        .await
        .expect("the checkpoint is set back");
    follow(&setup.log).await;

    assert_eq!(stored_seqs(&setup.log).await, texts(&seqs));
    assert_eq!(checkpoint(&setup.admin).await, Some(seqs[5]));
}

#[tokio::test]
async fn the_migration_starts_the_follower_after_the_rows_already_stored() {
    let setup = setup().await;
    let migrate = async |sql: &str| {
        setup
            .admin
            .batch_execute(&format!(
                "BEGIN; SET LOCAL search_path TO mintswarm; {sql} COMMIT;"
            ))
            .await
            .expect("the migration applies");
    };
    migrate(FOLLOWER_DOWN).await;
    let job = item_job(&setup.queue, 7).await;
    append(&setup.jobs, row(job, "priority_changed")).await;
    let before = append(&setup.jobs, row(job, "priority_changed")).await;
    migrate(FOLLOWER_UP).await;
    assert_eq!(checkpoint(&setup.admin).await, Some(before));

    follow(&setup.log).await;
    assert!(stored(&setup.log).await.is_empty());
    let after = append(&setup.jobs, row(job, "priority_changed")).await;
    follow(&setup.log).await;
    assert_eq!(stored_seqs(&setup.log).await, texts(&[after]));
}
