//! `PgRuns` against a real database: the pipeline engine's eight state tables and their
//! migration, a write and a read of each, the held resets kept as given, the ownership fence
//! refusing a stale lease epoch and telling it apart from a missing row, the work item's
//! resources, the limit raised only on a grant, and pending events oldest first.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::runs::{
    Counter, FrameId, FrameState, FrameStatus, LimitKey, NewFrame, NewPendingEvent, NewResource,
    NewRevision, NewRun, OwnerKey, PgRuns, PgRunsError, ResourceId, ResourceOwner, RevisionKey,
    RunFence, RunId, SubjectKind, TriggerKind, Validity,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::ids::{IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId};
use serde_json::{Value, json};
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::{NoContext, Timestamp, Uuid};

const PROJECT: &str = "p";
const ISSUE: u64 = 7;
const DIGEST: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const PROGRAM: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const SHA: &str = "3333333333333333333333333333333333333333333333333333333333333333";

const UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261215093645_pipeline_runs.up.sql");
const DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261215093645_pipeline_runs.down.sql");

/// The eight tables of the migration.
const TABLES: [&str; 8] = [
    "pipeline_runs",
    "run_frames",
    "frame_counters",
    "run_revisions",
    "run_resources",
    "run_limits",
    "work_item_owner",
    "pending_events",
];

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

/// A migrated database with project [`PROJECT`], its queue, the runs store and an admin
/// connection.
async fn setup() -> (TestDatabase, PgJobQueue, PgRuns, Client) {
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
    let runs = PgRuns::new(queue.clone());
    (db, queue, runs, admin)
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

/// How many of the eight tables exist.
async fn tables(admin: &Client) -> i64 {
    let names: Vec<String> = TABLES.iter().map(|name| (*name).to_owned()).collect();
    admin
        .query_one(
            "SELECT count(*) FROM pg_class \
             WHERE relnamespace = 'mintswarm'::regnamespace AND relkind = 'r' \
             AND relname = ANY($1::text[])",
            &[&names],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// Every row of the eight tables, each as its table's name and its JSON, sorted.
async fn dump(admin: &Client) -> Vec<String> {
    let mut rows = Vec::new();
    for table in TABLES {
        for row in admin
            .query(
                &format!("SELECT row_to_json(t)::text FROM mintswarm.{table} t"),
                &[],
            )
            .await
            .expect("the test database answers")
        {
            rows.push(format!("{table} {}", row.get::<_, String>(0)));
        }
    }
    rows.sort();
    rows
}

/// The default ownership key of the work item of `issue`.
fn item_key(issue: u64) -> OwnerKey {
    OwnerKey {
        project: ProjectId(PROJECT.into()),
        kind: SubjectKind::WorkItem,
        number: issue,
        group: String::new(),
    }
}

/// A run of pipeline `pipeline` on the work item of `issue`.
fn new_run(issue: u64, pipeline: &str) -> NewRun {
    NewRun {
        project: ProjectId(PROJECT.into()),
        issue: IssueNumber(issue),
        pipeline: pipeline.into(),
        definitions_digest: DIGEST.into(),
        program_sha256: PROGRAM.into(),
        trigger_kind: TriggerKind::Issue,
        trigger_subject: json!({"issue": issue}),
        lineage: Vec::new(),
        origin: None,
        home_runner: None,
    }
}

/// A frame's first state.
fn first_state() -> FrameState {
    FrameState {
        position: 0,
        pass: 1,
        pass_targets: Vec::new(),
        status: FrameStatus::Active,
        held_resets: None,
    }
}

/// A root frame entered at `call_path`.
fn root(call_path: &str) -> NewFrame {
    NewFrame {
        parent: None,
        call_path: call_path.into(),
        state: first_state(),
    }
}

/// Admits a run of `pipeline` on the default key of [`ISSUE`], which must be free.
async fn admitted(runs: &PgRuns, pipeline: &str) -> (RunId, RunFence) {
    runs.admit(&new_run(ISSUE, pipeline), &item_key(ISSUE), None)
        .await
        .expect("the run is admitted")
        .expect("the key is free")
}

/// A revision of `frame` at `call_path`, output `out` and pass 1.
fn revision(frame: FrameId, call_path: &str) -> NewRevision {
    NewRevision {
        key: RevisionKey {
            frame,
            call_path: call_path.into(),
            output: "out".into(),
            pass: 1,
        },
        kind: "plan".into(),
        sha256: SHA.into(),
        validity: Validity::Valid,
    }
}

/// A §8.3-shaped hold: the issuing chain's (guarded call, `from`) counter keys, its call site
/// and the `exceeded` chain invocation they belong to.
fn hold() -> Value {
    json!({
        "resets": [
            {"call": "implement_stage", "from": "review"},
            {"call": "address", "from": "review"}
        ],
        "issued_at": "root/1/review",
        "exceeded": {"chain": "escalate", "invocation": {"call_path": "root/1/guard", "pass": 3}},
        "note": "Привет, мир — ünïcødé ✓",
        "nested": {"empty": {}, "list": [1, 2.5, null, true, "x"]}
    })
}

#[tokio::test]
async fn the_migration_creates_the_eight_tables_and_reverts() {
    let (_db, queue, _runs, admin) = setup().await;
    assert_eq!(tables(&admin).await, 8);
    for _ in 0..2 {
        run_migration(&admin, DOWN, "the pipeline runs' down migration").await;
        assert_eq!(tables(&admin).await, 0);
        run_migration(&admin, UP, "the pipeline runs' up migration").await;
        assert_eq!(tables(&admin).await, 8);
    }
    queue.schema_ready().await.expect("the schema is ready");
}

#[tokio::test]
async fn runs_are_admitted_and_read() {
    let (_db, _queue, runs, _admin) = setup().await;
    let mut run = new_run(ISSUE, "implement");
    run.trigger_kind = TriggerKind::Comment;
    run.lineage = vec![RunId(Uuid::now_v7()), RunId(Uuid::now_v7())];
    run.origin = Some(RunId(Uuid::now_v7()));
    run.home_runner = Some(RunnerId("r-1".into()));
    let (id, fence) = runs
        .admit(&run, &item_key(ISSUE), None)
        .await
        .expect("the run is admitted")
        .expect("the key is free");
    assert_eq!(fence.run, id);
    assert_eq!(fence.epoch, LeaseEpoch(1));
    let stored = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored");
    assert_eq!(stored.id, id);
    assert_eq!(stored.run, run);
    assert_eq!(stored.outcome, None);
    assert_eq!(stored.ended_at, None);

    let home = RunnerId("r-2".into());
    runs.update_run(&fence, Some(&home), None)
        .await
        .expect("the home runner is set");
    let stored = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored");
    assert_eq!(stored.run.home_runner, Some(home.clone()));
    assert_eq!(stored.outcome, None);

    runs.update_run(&fence, Some(&home), Some("done"))
        .await
        .expect("the run ends");
    let stored = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored");
    assert_eq!(stored.outcome.as_deref(), Some("done"));
    let ended = stored.ended_at.expect("an ended run has an end time");
    assert!(ended >= stored.admitted_at);
    assert!(
        runs.run(RunId(Uuid::now_v7()))
            .await
            .expect("the run reads")
            .is_none()
    );
}

#[tokio::test]
async fn frames_are_written_and_read() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (run, fence) = admitted(&runs, "implement").await;
    let root = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the root frame is inserted");
    let child = NewFrame {
        parent: Some(root),
        call_path: "root/2".into(),
        state: first_state(),
    };
    let child_id = runs
        .insert_frame(&fence, &child)
        .await
        .expect("the child frame is inserted");
    let state = FrameState {
        position: 4,
        pass: 3,
        pass_targets: vec![1, 2],
        status: FrameStatus::Left,
        held_resets: None,
    };
    runs.update_frame(&fence, child_id, &state)
        .await
        .expect("the child frame is updated");

    let frames = runs.frames(run).await.expect("the frames read");
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].id, root);
    assert_eq!(frames[0].run, run);
    assert_eq!(frames[0].parent, None);
    assert_eq!(frames[0].call_path, "root");
    assert_eq!(frames[0].state, first_state());
    assert_eq!(frames[1].id, child_id);
    assert_eq!(frames[1].parent, Some(root));
    assert_eq!(frames[1].call_path, "root/2");
    assert_eq!(frames[1].state, state);

    // A run has one root frame.
    assert!(matches!(
        runs.insert_frame(&fence, &self::root("again")).await,
        Err(PgRunsError::Postgres(_))
    ));
}

#[tokio::test]
async fn held_resets_round_trip_unchanged() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (run, fence) = admitted(&runs, "implement").await;
    let mut frame = root("root");
    frame.state.held_resets = Some(hold());
    let id = runs
        .insert_frame(&fence, &frame)
        .await
        .expect("the frame is inserted");
    let frames = runs.frames(run).await.expect("the frames read");
    assert_eq!(frames[0].state.held_resets, Some(hold()));

    let mut state = frame.state.clone();
    state.held_resets = None;
    runs.update_frame(&fence, id, &state)
        .await
        .expect("the hold is cleared");
    assert_eq!(
        runs.frames(run).await.expect("the frames read")[0]
            .state
            .held_resets,
        None
    );

    state.held_resets = Some(hold());
    runs.update_frame(&fence, id, &state)
        .await
        .expect("the hold is set again");
    assert_eq!(
        runs.frames(run).await.expect("the frames read")[0]
            .state
            .held_resets,
        Some(hold())
    );
}

#[tokio::test]
async fn counters_are_set_and_read() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (_run, fence) = admitted(&runs, "implement").await;
    let frame = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the frame is inserted");
    assert!(
        runs.counters(frame)
            .await
            .expect("the counters read")
            .is_empty()
    );
    runs.set_counter(&fence, frame, "review", "implement", 1)
        .await
        .expect("the counter is set");
    runs.set_counter(&fence, frame, "address", "review", 2)
        .await
        .expect("the counter is set");
    runs.set_counter(&fence, frame, "review", "implement", 3)
        .await
        .expect("the counter is set again");
    assert_eq!(
        runs.counters(frame).await.expect("the counters read"),
        vec![
            Counter {
                guarded_call: "address".into(),
                from: "review".into(),
                count: 2
            },
            Counter {
                guarded_call: "review".into(),
                from: "implement".into(),
                count: 3
            },
        ]
    );
}

#[tokio::test]
async fn revisions_are_written_and_read() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (run, fence) = admitted(&runs, "implement").await;
    let frame = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the frame is inserted");
    let first = revision(frame, "root/1");
    let mut second = revision(frame, "root/1");
    second.key.pass = 2;
    runs.insert_revision(&fence, &second)
        .await
        .expect("the revision is recorded");
    runs.insert_revision(&fence, &first)
        .await
        .expect("the revision is recorded");
    runs.set_validity(&fence, &first.key, Validity::Superseded)
        .await
        .expect("the validity is set");

    let stored = runs.revisions(run).await.expect("the revisions read");
    assert_eq!(stored.len(), 2);
    let mut superseded = first.clone();
    superseded.validity = Validity::Superseded;
    assert_eq!(stored[0].revision, superseded);
    assert_eq!(stored[1].revision, second);
}

#[tokio::test]
async fn resources_are_written_moved_and_read() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (run, fence) = admitted(&runs, "implement").await;
    let frame = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the frame is inserted");
    let resource = NewResource {
        effect: "open_pr".into(),
        resource: json!({"repository": "o/r", "number": 12}),
        owner: ResourceOwner::Frame(frame),
    };
    let id = runs
        .insert_resource(&fence, &resource)
        .await
        .expect("the resource is recorded");
    let stored = runs
        .resources(&ProjectId(PROJECT.into()), IssueNumber(ISSUE))
        .await
        .expect("the resources read");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, id);
    assert_eq!(stored[0].project, ProjectId(PROJECT.into()));
    assert_eq!(stored[0].issue, IssueNumber(ISSUE));
    assert_eq!(stored[0].run, run);
    assert_eq!(stored[0].effect, "open_pr");
    assert_eq!(stored[0].resource, resource.resource);
    assert_eq!(stored[0].owner, ResourceOwner::Frame(frame));

    for owner in [
        ResourceOwner::WorkItem,
        ResourceOwner::Frame(frame),
        ResourceOwner::Interaction(JobId("42".into())),
    ] {
        runs.move_resource(&fence, id, &owner)
            .await
            .expect("the resource moves");
        let stored = runs
            .resources(&ProjectId(PROJECT.into()), IssueNumber(ISSUE))
            .await
            .expect("the resources read");
        assert_eq!(stored[0].owner, owner);
    }
    // An interaction's resource is not the run's to move.
    assert!(matches!(
        runs.move_resource(&fence, id, &ResourceOwner::WorkItem)
            .await,
        Err(PgRunsError::NotFound)
    ));
    assert!(
        runs.resources(&ProjectId(PROJECT.into()), IssueNumber(ISSUE + 1))
            .await
            .expect("the resources read")
            .is_empty()
    );
}

#[tokio::test]
async fn a_work_item_resource_of_another_run_is_moved() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (first_run, first) = admitted(&runs, "implement").await;
    let first_frame = runs
        .insert_frame(&first, &root("root"))
        .await
        .expect("the frame is inserted");
    let owned = runs
        .insert_resource(
            &first,
            &NewResource {
                effect: "branch".into(),
                resource: json!({"branch": "b"}),
                owner: ResourceOwner::WorkItem,
            },
        )
        .await
        .expect("the work item's resource is recorded");
    let framed = runs
        .insert_resource(
            &first,
            &NewResource {
                effect: "label".into(),
                resource: json!({"label": "l"}),
                owner: ResourceOwner::Frame(first_frame),
            },
        )
        .await
        .expect("the frame's resource is recorded");
    runs.release(&first).await.expect("the first run releases");

    let (_second_run, second) = admitted(&runs, "recover").await;
    let second_frame = runs
        .insert_frame(&second, &root("root"))
        .await
        .expect("the frame is inserted");
    runs.move_resource(&second, owned, &ResourceOwner::Frame(second_frame))
        .await
        .expect("the work item's resource of the first run moves");
    // A resource another run's frame owns is not this run's to move.
    assert!(matches!(
        runs.move_resource(&second, framed, &ResourceOwner::WorkItem)
            .await,
        Err(PgRunsError::NotFound)
    ));
    // Nor is a frame of another run an owner it can move to.
    assert!(matches!(
        runs.move_resource(&second, owned, &ResourceOwner::Frame(first_frame))
            .await,
        Err(PgRunsError::NotFound)
    ));
    let stored = runs
        .resources(&ProjectId(PROJECT.into()), IssueNumber(ISSUE))
        .await
        .expect("the resources read");
    let moved = stored
        .iter()
        .find(|row| row.id == owned)
        .expect("the resource is stored");
    assert_eq!(moved.run, first_run);
    assert_eq!(moved.owner, ResourceOwner::Frame(second_frame));
}

#[tokio::test]
async fn owner_is_granted_and_released() {
    let (_db, _queue, runs, _admin) = setup().await;
    let key = item_key(ISSUE);
    assert_eq!(runs.owner(&key).await.expect("the owner reads"), None);
    let (first_run, first) = admitted(&runs, "implement").await;
    let owner = runs
        .owner(&key)
        .await
        .expect("the owner reads")
        .expect("the key is granted");
    assert_eq!(owner.run, Some(first_run));
    assert_eq!(owner.epoch, LeaseEpoch(1));

    runs.release(&first).await.expect("the run releases");
    let owner = runs
        .owner(&key)
        .await
        .expect("the owner reads")
        .expect("the row is kept");
    assert_eq!(owner.run, None);
    assert_eq!(owner.epoch, LeaseEpoch(1));

    let (second_run, second) = admitted(&runs, "recover").await;
    assert_eq!(second.epoch, LeaseEpoch(2));
    let owner = runs
        .owner(&key)
        .await
        .expect("the owner reads")
        .expect("the key is granted");
    assert_eq!(owner.run, Some(second_run));
    assert_eq!(owner.epoch, LeaseEpoch(2));

    // Another group of the same subject is a key of its own.
    let mut grouped = item_key(ISSUE);
    grouped.group = "comments".into();
    let (_, third) = runs
        .admit(&new_run(ISSUE, "comment"), &grouped, None)
        .await
        .expect("the run is admitted")
        .expect("the group is free");
    assert_eq!(third.epoch, LeaseEpoch(1));
}

#[tokio::test]
async fn admit_on_an_owned_subject_writes_nothing() {
    let (_db, _queue, runs, admin) = setup().await;
    let limit = LimitKey {
        project: ProjectId(PROJECT.into()),
        kind: SubjectKind::Pr,
        number: 12,
        group: "recovery".into(),
    };
    runs.admit(&new_run(ISSUE, "implement"), &item_key(ISSUE), Some(&limit))
        .await
        .expect("the run is admitted")
        .expect("the key is free");
    let before = dump(&admin).await;
    assert_eq!(
        runs.admit(&new_run(ISSUE, "recover"), &item_key(ISSUE), Some(&limit))
            .await
            .expect("the admission answers"),
        None
    );
    assert_eq!(dump(&admin).await, before);
}

#[tokio::test]
async fn admit_raises_the_limit_only_when_it_grants() {
    let (_db, _queue, runs, _admin) = setup().await;
    let limit = LimitKey {
        project: ProjectId(PROJECT.into()),
        kind: SubjectKind::Pr,
        number: 12,
        group: "recovery".into(),
    };
    assert_eq!(runs.admitted(&limit).await.expect("the limit reads"), 0);
    let (_, first) = runs
        .admit(&new_run(ISSUE, "recover"), &item_key(ISSUE), Some(&limit))
        .await
        .expect("the run is admitted")
        .expect("the key is free");
    assert_eq!(runs.admitted(&limit).await.expect("the limit reads"), 1);
    assert!(
        runs.admit(&new_run(ISSUE, "recover"), &item_key(ISSUE), Some(&limit))
            .await
            .expect("the admission answers")
            .is_none()
    );
    assert_eq!(runs.admitted(&limit).await.expect("the limit reads"), 1);
    runs.release(&first).await.expect("the run releases");
    runs.admit(&new_run(ISSUE, "recover"), &item_key(ISSUE), Some(&limit))
        .await
        .expect("the run is admitted")
        .expect("the key is free again");
    assert_eq!(runs.admitted(&limit).await.expect("the limit reads"), 2);
    let mut other = limit.clone();
    other.group = "other".into();
    assert_eq!(runs.admitted(&other).await.expect("the limit reads"), 0);
    other.group = String::new();
    assert!(matches!(
        runs.admitted(&other).await,
        Err(PgRunsError::OutOfRange(_))
    ));
}

/// Every fenced write under `fence`, each with `frame`, `revision` and `resource` as its
/// targets, each giving its result.
async fn fenced_writes(
    runs: &PgRuns,
    fence: &RunFence,
    frame: FrameId,
    resource: ResourceId,
    call_path: &str,
) -> Vec<(&'static str, Result<(), PgRunsError>)> {
    let revision = revision(frame, call_path);
    let mut state = first_state();
    state.position = 1;
    vec![
        (
            "insert_frame",
            runs.insert_frame(
                fence,
                &NewFrame {
                    parent: Some(frame),
                    call_path: format!("{call_path}/child"),
                    state: first_state(),
                },
            )
            .await
            .map(|_| ()),
        ),
        (
            "update_frame",
            runs.update_frame(fence, frame, &state).await,
        ),
        (
            "set_counter",
            runs.set_counter(fence, frame, "review", "implement", 1)
                .await,
        ),
        (
            "insert_revision",
            runs.insert_revision(fence, &revision).await,
        ),
        (
            "set_validity",
            runs.set_validity(fence, &revision.key, Validity::Invalidated)
                .await,
        ),
        (
            "insert_resource",
            runs.insert_resource(
                fence,
                &NewResource {
                    effect: "label".into(),
                    resource: json!({"label": call_path}),
                    owner: ResourceOwner::Frame(frame),
                },
            )
            .await
            .map(|_| ()),
        ),
        (
            "move_resource",
            runs.move_resource(fence, resource, &ResourceOwner::Frame(frame))
                .await,
        ),
        (
            "update_run",
            runs.update_run(fence, Some(&RunnerId("r".into())), None)
                .await,
        ),
        ("release", runs.release(fence).await),
    ]
}

#[tokio::test]
async fn a_stale_lease_epoch_is_refused() {
    let (_db, _queue, runs, admin) = setup().await;
    let (_, stale) = admitted(&runs, "implement").await;
    let stale_frame = runs
        .insert_frame(&stale, &root("root"))
        .await
        .expect("the frame is inserted");
    let stale_resource = runs
        .insert_resource(
            &stale,
            &NewResource {
                effect: "branch".into(),
                resource: json!({"branch": "b"}),
                owner: ResourceOwner::WorkItem,
            },
        )
        .await
        .expect("the resource is recorded");
    runs.release(&stale).await.expect("the run releases");
    let (current_run, current) = admitted(&runs, "recover").await;
    assert_eq!(stale.epoch, LeaseEpoch(1));
    assert_eq!(current.epoch, LeaseEpoch(2));
    let current_frame = runs
        .insert_frame(&current, &root("root"))
        .await
        .expect("the frame is inserted");

    let before = dump(&admin).await;
    // The released run at its old epoch, and the current run at the old epoch.
    let wrong_epoch = RunFence {
        owner: current.owner.clone(),
        run: current_run,
        epoch: LeaseEpoch(1),
    };
    for (fence, frame) in [(&stale, stale_frame), (&wrong_epoch, current_frame)] {
        for (write, result) in fenced_writes(&runs, fence, frame, stale_resource, "root/1").await {
            assert!(
                matches!(result, Err(PgRunsError::Fenced)),
                "{write} under a stale fence gave {result:?}"
            );
        }
        assert_eq!(dump(&admin).await, before);
    }

    for (write, result) in
        fenced_writes(&runs, &current, current_frame, stale_resource, "root/1").await
    {
        assert!(
            result.is_ok(),
            "{write} under the current fence gave {result:?}"
        );
    }
    assert_ne!(dump(&admin).await, before);
}

#[tokio::test]
async fn a_missing_row_is_not_found_not_fenced() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (_, fence) = admitted(&runs, "implement").await;
    let frame = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the frame is inserted");
    let missing = FrameId(Uuid::now_v7());
    assert!(matches!(
        runs.update_frame(&fence, missing, &first_state()).await,
        Err(PgRunsError::NotFound)
    ));
    assert!(matches!(
        runs.set_counter(&fence, missing, "review", "implement", 1)
            .await,
        Err(PgRunsError::NotFound)
    ));
    assert!(matches!(
        runs.insert_frame(
            &fence,
            &NewFrame {
                parent: Some(missing),
                call_path: "root/1".into(),
                state: first_state(),
            },
        )
        .await,
        Err(PgRunsError::NotFound)
    ));
    assert!(matches!(
        runs.insert_revision(&fence, &revision(missing, "root/1"))
            .await,
        Err(PgRunsError::NotFound)
    ));
    assert!(matches!(
        runs.set_validity(&fence, &revision(frame, "root/1").key, Validity::Superseded)
            .await,
        Err(PgRunsError::NotFound)
    ));
    assert!(matches!(
        runs.move_resource(&fence, ResourceId(Uuid::now_v7()), &ResourceOwner::WorkItem)
            .await,
        Err(PgRunsError::NotFound)
    ));
    assert!(matches!(
        runs.insert_resource(
            &fence,
            &NewResource {
                effect: "label".into(),
                resource: json!({}),
                owner: ResourceOwner::Frame(missing),
            },
        )
        .await,
        Err(PgRunsError::NotFound)
    ));
}

#[tokio::test]
async fn pending_events_are_recorded_and_dropped() {
    let (_db, _queue, runs, _admin) = setup().await;
    let key = item_key(ISSUE);
    let comment = NewPendingEvent {
        pipeline: "comment".into(),
        trigger_kind: TriggerKind::Comment,
        event: json!({"comment": 1, "body": "ünïcødé"}),
    };
    let push = NewPendingEvent {
        pipeline: "recover".into(),
        trigger_kind: TriggerKind::Pr,
        event: json!({"pr": 12, "head": "abc"}),
    };
    let first = runs
        .record_pending(&key, &comment)
        .await
        .expect("the event is recorded");
    let second = runs
        .record_pending(&key, &push)
        .await
        .expect("the event is recorded");
    let pending = runs.pending(&key).await.expect("the events read");
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].id, first);
    assert_eq!(pending[0].event, comment);
    assert_eq!(pending[1].id, second);
    assert_eq!(pending[1].event, push);

    // Another key's ids are not dropped through this one.
    assert_eq!(
        runs.drop_pending(&item_key(ISSUE + 1), &[first])
            .await
            .expect("the drop answers"),
        0
    );
    assert_eq!(
        runs.drop_pending(&key, &[first])
            .await
            .expect("the event is dropped"),
        1
    );
    let pending = runs.pending(&key).await.expect("the events read");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, second);
}

#[tokio::test]
async fn pending_events_come_oldest_first() {
    let (_db, _queue, runs, admin) = setup().await;
    let key = item_key(ISSUE);
    let other = item_key(ISSUE + 1);
    let ahead = SystemTime::now() + Duration::from_secs(3600);
    let since = ahead
        .duration_since(UNIX_EPOCH)
        .expect("the time is after the epoch");
    let stored = Uuid::new_v7(Timestamp::from_unix(
        NoContext,
        since.as_secs(),
        since.subsec_nanos(),
    ));
    admin
        .execute(
            "INSERT INTO mintswarm.pending_events \
             (event_id, project_id, subject_kind, subject_number, group_name, pipeline, \
             trigger_kind, event, recorded_at) \
             VALUES ($1, $2, 'work_item', $3, '', 'comment', 'comment', '{\"n\": 0}', now())",
            &[
                &stored,
                &PROJECT,
                &i64::try_from(ISSUE).expect("the issue fits"),
            ],
        )
        .await
        .expect("the ahead-of-clock event is stored");

    let mut recorded = vec![stored];
    for n in 1..=4 {
        let event = NewPendingEvent {
            pipeline: "comment".into(),
            trigger_kind: TriggerKind::Comment,
            event: json!({"n": n}),
        };
        let id = runs
            .record_pending(&key, &event)
            .await
            .expect("the event is recorded");
        assert!(id > *recorded.last().expect("an id is recorded"));
        recorded.push(id);
        runs.record_pending(&other, &event)
            .await
            .expect("the other key's event is recorded");
    }

    let pending = runs.pending(&key).await.expect("the events read");
    let ids: Vec<Uuid> = pending.iter().map(|event| event.id).collect();
    assert_eq!(ids, recorded);
    let order: Vec<Value> = pending
        .iter()
        .map(|event| event.event.event.clone())
        .collect();
    assert_eq!(order, (0..=4).map(|n| json!({"n": n})).collect::<Vec<_>>());
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(
        runs.pending(&other).await.expect("the events read").len(),
        4
    );
}

#[tokio::test]
async fn admit_refuses_a_key_that_is_not_the_runs() {
    let (_db, _queue, runs, admin) = setup().await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ('q', 'q', 1, 1)",
            &[],
        )
        .await
        .expect("the test database answers");
    let before = dump(&admin).await;
    let mut other_project = item_key(ISSUE);
    other_project.project = ProjectId("q".into());
    let other_issue = item_key(ISSUE + 1);
    for key in [other_project, other_issue] {
        assert!(matches!(
            runs.admit(&new_run(ISSUE, "implement"), &key, None).await,
            Err(PgRunsError::KeyMismatch)
        ));
        assert_eq!(dump(&admin).await, before);
    }
    // A PR key names no issue, so any PR number goes with the run's issue.
    let pr = OwnerKey {
        project: ProjectId(PROJECT.into()),
        kind: SubjectKind::Pr,
        number: 12,
        group: String::new(),
    };
    assert!(
        runs.admit(&new_run(ISSUE, "recover"), &pr, None)
            .await
            .expect("the run is admitted")
            .is_some()
    );
}

#[tokio::test]
async fn an_ended_run_keeps_its_first_outcome() {
    let (_db, _queue, runs, admin) = setup().await;
    let (id, fence) = admitted(&runs, "implement").await;
    runs.update_run(&fence, None, Some("done"))
        .await
        .expect("the run ends");
    let ended = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored");
    let before = dump(&admin).await;
    assert!(matches!(
        runs.update_run(&fence, None, Some("failed")).await,
        Err(PgRunsError::NotFound)
    ));
    assert_eq!(dump(&admin).await, before);
    let stored = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored");
    assert_eq!(stored.outcome.as_deref(), Some("done"));
    assert_eq!(stored.ended_at, ended.ended_at);
    // The home runner of an ended run can still be set.
    let home = RunnerId("r-1".into());
    runs.update_run(&fence, Some(&home), None)
        .await
        .expect("the home runner is set");
    let stored = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored");
    assert_eq!(stored.run.home_runner, Some(home));
    assert_eq!(stored.outcome.as_deref(), Some("done"));
}

/// Asserts that `result` is a refusal by a foreign key, of deleting `what`.
fn assert_foreign_key(result: Result<u64, tokio_postgres::Error>, what: &str) {
    match result {
        Err(error) => assert_eq!(
            error.code(),
            Some(&SqlState::FOREIGN_KEY_VIOLATION),
            "{what} is refused by a foreign key"
        ),
        Ok(_) => panic!("{what} is deleted"),
    }
}

#[tokio::test]
async fn a_project_deletion_removes_every_row() {
    let (_db, _queue, runs, admin) = setup().await;
    let limit = LimitKey {
        project: ProjectId(PROJECT.into()),
        kind: SubjectKind::Pr,
        number: 12,
        group: "recovery".into(),
    };
    let (run, fence) = runs
        .admit(&new_run(ISSUE, "implement"), &item_key(ISSUE), Some(&limit))
        .await
        .expect("the run is admitted")
        .expect("the key is free");
    let frame = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the frame is inserted");
    runs.set_counter(&fence, frame, "review", "implement", 1)
        .await
        .expect("the counter is set");
    runs.insert_revision(&fence, &revision(frame, "root/1"))
        .await
        .expect("the revision is recorded");
    for owner in [ResourceOwner::Frame(frame), ResourceOwner::WorkItem] {
        runs.insert_resource(
            &fence,
            &NewResource {
                effect: "label".into(),
                resource: json!({"label": "l"}),
                owner,
            },
        )
        .await
        .expect("the resource is recorded");
    }
    runs.record_pending(
        &item_key(ISSUE),
        &NewPendingEvent {
            pipeline: "comment".into(),
            trigger_kind: TriggerKind::Comment,
            event: json!({"comment": 1}),
        },
    )
    .await
    .expect("the event is recorded");
    let filled = dump(&admin).await;
    for table in TABLES {
        assert!(
            filled
                .iter()
                .any(|row| row.starts_with(&format!("{table} "))),
            "{table} holds a row"
        );
    }

    // The run's frame owns a resource, and the run owns its key: the run is not deleted on its
    // own.
    let refused = admin
        .execute(
            "DELETE FROM mintswarm.pipeline_runs WHERE run_id = $1",
            &[&run.0],
        )
        .await;
    assert_foreign_key(refused, "the run");
    // Nor is the frame, with the owner key released.
    runs.release(&fence).await.expect("the run releases");
    let refused = admin
        .execute(
            "DELETE FROM mintswarm.run_frames WHERE frame_id = $1",
            &[&frame.0],
        )
        .await;
    assert_foreign_key(refused, "the frame");
    let refused = admin
        .execute(
            "DELETE FROM mintswarm.pipeline_runs WHERE run_id = $1",
            &[&run.0],
        )
        .await;
    assert_foreign_key(refused, "the run");

    admin
        .execute(
            "DELETE FROM mintswarm.projects WHERE project_id = $1",
            &[&PROJECT],
        )
        .await
        .expect("the project is deleted");
    assert_eq!(dump(&admin).await, Vec::<String>::new());
}
