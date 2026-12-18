//! `PgRuns` against a real database: the pipeline engine's eight state tables and their
//! migration, a write and a read of each, the held resets kept as given, the ownership fence
//! refusing a stale lease epoch and telling it apart from a missing row, a revision's facts, its
//! links and its ids in commit order, the work item's resources, the limit raised only on a grant,
//! and pending events oldest first.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::{PgJobQueue, PgJobQueueError};
use mintswarm_core::runs::{
    Counter, DocumentFacts, FrameId, FrameState, FrameStatus, Judged, JudgedRevision, LimitKey,
    NewFrame, NewPendingEvent, NewResource, NewRevision, NewRun, OwnerKey, PgRuns, PgRunsError,
    ProducedFacts, ResourceId, ResourceOwner, RevisionFacts, RevisionId, RevisionKey, RevisionRef,
    RevisionRow, RunFence, RunId, SubjectKind, TriggerKind, Validity,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId};
use mintswarm_domain::{ArtefactKind, read_data};
use serde_json::{Value, json};
use tokio_postgres::error::{DbError, SqlState};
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
/// The migration that adds the facts of a revision, which the review log reads.
const FACTS_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261216152253_run_revision_facts.up.sql");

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

/// A UUIDv7 minted one hour ahead of the clock.
fn an_hour_ahead() -> Uuid {
    let ahead = SystemTime::now() + Duration::from_secs(3600);
    let since = ahead
        .duration_since(UNIX_EPOCH)
        .expect("the time is after the epoch");
    Uuid::new_v7(Timestamp::from_unix(
        NoContext,
        since.as_secs(),
        since.subsec_nanos(),
    ))
}

/// The reference to `revision` of `run`.
fn reference(run: RunId, revision: &NewRevision) -> RevisionRef {
    RevisionRef {
        run,
        key: revision.key.clone(),
    }
}

/// The facts of a copy of `revision` of `run`.
fn copy_of(run: RunId, revision: &NewRevision) -> RevisionFacts {
    RevisionFacts::Copy {
        of: reference(run, revision),
    }
}

/// The facts of a revision attempt `a-1` of job 41 produced, with document `document` and nothing
/// else.
fn produced(document: DocumentFacts) -> ProducedFacts {
    ProducedFacts {
        job: JobId("41".into()),
        attempt: Some(AttemptId("a-1".into())),
        at_review_cap: false,
        judged: Judged::Nothing,
        responds_to: None,
        document,
    }
}

/// The document of data kind `kind` that holds `value`.
fn document(kind: ArtefactKind, value: Value) -> DocumentFacts {
    DocumentFacts::Read(Box::new(read_data(kind, value).expect("the data reads")))
}

/// A `review_result` with one finding of each severity in `severities`.
fn review_result(severities: &[&str]) -> DocumentFacts {
    let findings: Vec<Value> = severities
        .iter()
        .enumerate()
        .map(|(n, severity)| {
            json!({
                "id": format!("F{n}"), "severity": severity, "location": "a.rs",
                "claim": "A claim.", "evidence": "Some evidence.", "suggested_fix": "A fix.",
            })
        })
        .collect();
    let verdict = if severities.is_empty() {
        "pass"
    } else {
        "changes_required"
    };
    document(
        ArtefactKind::ReviewResult,
        json!({ "verdict": verdict, "findings": findings }),
    )
}

/// A `gate_report` at `commit`.
fn gate_report(commit: &str) -> DocumentFacts {
    document(
        ArtefactKind::GateReport,
        json!({
            "round": 1, "commit": commit, "verdict": "failed",
            "passed": 5, "failed": 2, "skipped": 1, "gates": [],
        }),
    )
}

/// An `approval_record` that accepts.
fn approval_record() -> DocumentFacts {
    document(
        ArtefactKind::ApprovalRecord,
        json!({
            "call_path": "root/1/cap", "outcome": "accept", "person": "ann",
            "mode": "human", "subject": SHA,
        }),
    )
}

/// The judged revision of kind `kind`.
fn judged(kind: &str, revision: &str) -> JudgedRevision {
    JudgedRevision {
        kind: kind.into(),
        revision: revision.into(),
    }
}

/// A run with its fence and its root frame.
async fn run_with_frame(runs: &PgRuns) -> (RunId, RunFence, FrameId) {
    let (run, fence) = admitted(runs, "implement").await;
    let frame = runs
        .insert_frame(&fence, &root("root"))
        .await
        .expect("the frame is inserted");
    (run, fence, frame)
}

/// Records a revision of `frame` at `call_path` with `facts`, and gives it as recorded and as
/// read back.
async fn recorded(
    runs: &PgRuns,
    fence: &RunFence,
    frame: FrameId,
    call_path: &str,
    facts: &RevisionFacts,
) -> (NewRevision, RevisionRow) {
    let revision = revision(frame, call_path);
    let id = runs
        .insert_revision(fence, &revision, facts)
        .await
        .unwrap_or_else(|error| panic!("{call_path} is recorded: {error:?}"));
    let row = runs
        .revisions(fence.run)
        .await
        .expect("the revisions read")
        .into_iter()
        .find(|row| row.id == id)
        .expect("the returned id is the stored one");
    assert_eq!(row.revision, revision);
    (revision, row)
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
    // The tables are back, but without the facts the review log reads.
    assert!(matches!(
        queue.schema_ready().await,
        Err(PgJobQueueError::NotMigrated)
    ));
    run_migration(&admin, FACTS_UP, "the revision facts' up migration").await;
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
    runs.insert_revision(&fence, &second, &RevisionFacts::default())
        .await
        .expect("the revision is recorded");
    runs.insert_revision(&fence, &first, &RevisionFacts::default())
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
async fn a_revisions_facts_are_read_back() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (run, fence, frame) = run_with_frame(&runs).await;

    let (review, bare) =
        recorded(&runs, &fence, frame, "root/bare", &RevisionFacts::default()).await;
    assert_eq!(
        bare,
        RevisionRow {
            id: bare.id,
            revision: review.clone(),
            data_kind: None,
            job: None,
            attempt: None,
            at_review_cap: false,
            judged: None,
            refers_to: None,
            summary: None,
            recorded_at: bare.recorded_at,
        }
    );

    let facts = RevisionFacts::Produced(ProducedFacts {
        job: JobId("9007199254740993".into()),
        attempt: Some(AttemptId("a-7".into())),
        at_review_cap: true,
        judged: Judged::Revision(judged("plan", SHA)),
        responds_to: Some(reference(run, &review)),
        document: approval_record(),
    });
    let (full, row) = recorded(&runs, &fence, frame, "root/full", &facts).await;
    assert_eq!(
        row,
        RevisionRow {
            id: row.id,
            revision: full,
            data_kind: Some(ArtefactKind::ApprovalRecord),
            job: Some(JobId("9007199254740993".into())),
            attempt: Some(AttemptId("a-7".into())),
            at_review_cap: true,
            judged: Some(judged("plan", SHA)),
            refers_to: Some(bare.id),
            summary: Some(json!({ "outcome": "accept", "person": "ann" })),
            recorded_at: row.recorded_at,
        }
    );

    // A human call has no attempt.
    let human = RevisionFacts::Produced(ProducedFacts {
        attempt: None,
        ..produced(DocumentFacts::None)
    });
    let (_, row) = recorded(&runs, &fence, frame, "root/human", &human).await;
    assert_eq!(row.job, Some(JobId("41".into())));
    assert_eq!(row.attempt, None);
    assert_eq!(row.data_kind, None);
}

#[tokio::test]
async fn a_gate_report_judged_the_diff_at_its_full_commit() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (_, fence, frame) = run_with_frame(&runs).await;
    let sha1 = "a1".repeat(20);
    let sha256 = "b2".repeat(32);
    for (commit, full) in [
        (sha1.as_str(), true),
        (sha256.as_str(), true),
        ("abc1234", false),
        (&sha1.to_uppercase(), false),
        (&"g".repeat(40), false),
    ] {
        // What the caller says was judged is not read for a gate report.
        let facts = RevisionFacts::Produced(ProducedFacts {
            judged: Judged::Revision(judged("plan", SHA)),
            ..produced(gate_report(commit))
        });
        let (_, row) = recorded(&runs, &fence, frame, &format!("root/{commit}"), &facts).await;
        assert_eq!(
            row.judged,
            full.then(|| judged("pr_diff", commit)),
            "{commit}"
        );
    }
}

#[tokio::test]
async fn revision_ids_sort_in_commit_order_when_the_clock_steps_back() {
    let (_db, _queue, runs, admin) = setup().await;
    let (first_run, first, first_frame) = run_with_frame(&runs).await;
    runs.release(&first).await.expect("the run releases");
    let (second_run, second, second_frame) = run_with_frame(&runs).await;
    let stored = an_hour_ahead();
    admin
        .execute(
            "INSERT INTO mintswarm.run_revisions \
             (run_id, frame_id, call_path, output, pass, kind, sha256, validity, recorded_at, \
             revision_id) \
             VALUES ($1, $2, 'root/ahead', 'out', 1, 'plan', $3, 'valid', now(), $4)",
            &[&first_run.0, &first_frame.0, &SHA, &stored],
        )
        .await
        .expect("the ahead-of-clock revision is stored");

    // The runs take turns: each owns the key while it records.
    runs.release(&second).await.expect("the run releases");
    let mut newest = RevisionId(stored);
    for turn in 0..4 {
        let (run, frame) = if turn % 2 == 0 {
            (first_run, first_frame)
        } else {
            (second_run, second_frame)
        };
        let epoch: i64 = admin
            .query_one(
                "UPDATE mintswarm.work_item_owner SET run_id = $1, lease_epoch = lease_epoch + 1 \
                 RETURNING lease_epoch",
                &[&run.0],
            )
            .await
            .expect("the key is granted")
            .get(0);
        let fence = RunFence {
            owner: item_key(ISSUE),
            run,
            epoch: LeaseEpoch(u64::try_from(epoch).expect("the epoch fits")),
        };
        let (_, row) = recorded(
            &runs,
            &fence,
            frame,
            &format!("root/{turn}"),
            &RevisionFacts::default(),
        )
        .await;
        assert!(row.id > newest, "{:?} follows {newest:?}", row.id);
        newest = row.id;
    }
}

#[tokio::test]
async fn a_reference_ends_at_the_original_and_a_copy_takes_its_document() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (run, fence, frame) = run_with_frame(&runs).await;
    let review = RevisionFacts::Produced(ProducedFacts {
        judged: Judged::Revision(judged("plan", SHA)),
        ..produced(review_result(&["major"]))
    });
    let (review, original) = recorded(&runs, &fence, frame, "root/1/review", &review).await;
    let (first, first_copy) =
        recorded(&runs, &fence, frame, "root/1", &copy_of(run, &review)).await;
    let (second, second_copy) = recorded(&runs, &fence, frame, "root", &copy_of(run, &first)).await;
    for copy in [&first_copy, &second_copy] {
        assert_eq!(copy.refers_to, Some(original.id));
        assert_eq!(copy.data_kind, Some(ArtefactKind::ReviewResult));
        assert!(copy.summary.is_some());
        assert_eq!(copy.summary, original.summary);
        assert_eq!(copy.job, None);
        assert_eq!(copy.attempt, None);
        assert_eq!(copy.judged, None);
        assert!(!copy.at_review_cap);
    }

    for (n, answered) in [&review, &first, &second].into_iter().enumerate() {
        let facts = RevisionFacts::Produced(ProducedFacts {
            judged: Judged::AsReferred,
            responds_to: Some(reference(run, answered)),
            ..produced(DocumentFacts::Kind(ArtefactKind::AddressData))
        });
        let (_, response) =
            recorded(&runs, &fence, frame, &format!("root/address/{n}"), &facts).await;
        assert_eq!(response.refers_to, Some(original.id));
        assert_eq!(response.judged, original.judged);
        assert_eq!(response.data_kind, Some(ArtefactKind::AddressData));
        assert_eq!(response.summary, None);
    }

    // A response is no copy, so a reference to one ends there although it refers to a review.
    let response = revision(frame, "root/address/0");
    let (_, next) = recorded(&runs, &fence, frame, "root/2", &copy_of(run, &response)).await;
    assert_ne!(next.refers_to, Some(original.id));
    assert_eq!(next.data_kind, Some(ArtefactKind::AddressData));

    // With nothing to refer to, as for a late job, there is nothing to take over.
    let late = RevisionFacts::Produced(ProducedFacts {
        judged: Judged::AsReferred,
        ..produced(DocumentFacts::None)
    });
    let (_, late) = recorded(&runs, &fence, frame, "root/late", &late).await;
    assert_eq!(late.judged, None);
    assert_eq!(late.refers_to, None);
}

#[tokio::test]
async fn a_reference_to_no_revision_writes_nothing() {
    let (_db, _queue, runs, admin) = setup().await;
    let (run, fence, frame) = run_with_frame(&runs).await;
    let (there, _) = recorded(
        &runs,
        &fence,
        frame,
        "root/there",
        &RevisionFacts::default(),
    )
    .await;
    let before = dump(&admin).await;
    let stale = RunFence {
        epoch: LeaseEpoch(fence.epoch.0 + 1),
        ..fence.clone()
    };
    // One field of the key is another's each time.
    let mut missing: Vec<RevisionRef> = vec![reference(RunId(Uuid::now_v7()), &there)];
    let changes: [fn(&mut RevisionKey); 4] = [
        |key| key.frame = FrameId(Uuid::now_v7()),
        |key| key.call_path = "root/elsewhere".into(),
        |key| key.output = "other".into(),
        |key| key.pass = 2,
    ];
    for change in changes {
        let mut other = reference(run, &there);
        change(&mut other.key);
        missing.push(other);
    }
    let new = revision(frame, "root/new");
    for of in missing {
        let copy = RevisionFacts::Copy { of: of.clone() };
        let response = RevisionFacts::Produced(ProducedFacts {
            responds_to: Some(of),
            ..produced(DocumentFacts::None)
        });
        for facts in [copy, response] {
            let refused = runs.insert_revision(&fence, &new, &facts).await;
            assert!(
                matches!(refused, Err(PgRunsError::NotFound)),
                "{facts:?} gave {refused:?}"
            );
            let refused = runs.insert_revision(&stale, &new, &facts).await;
            assert!(
                matches!(refused, Err(PgRunsError::Fenced)),
                "{facts:?} under a stale fence gave {refused:?}"
            );
            assert_eq!(dump(&admin).await, before);
        }
    }
}

#[tokio::test]
async fn the_summary_is_stored_for_exactly_three_data_kinds() {
    let (_db, _queue, runs, _admin) = setup().await;
    let (_, fence, frame) = run_with_frame(&runs).await;
    let severities = [
        "blocker", "major", "major", "minor", "minor", "minor", "nit", "nit", "nit", "nit",
    ];
    for (name, document, expected) in [
        (
            "review",
            review_result(&severities),
            json!({
                "verdict": "changes_required", "blocker": 1, "major": 2, "minor": 3, "nit": 4,
            }),
        ),
        (
            "clean",
            review_result(&[]),
            json!({ "verdict": "pass", "blocker": 0, "major": 0, "minor": 0, "nit": 0 }),
        ),
        (
            "gates",
            gate_report("abc"),
            json!({ "verdict": "failed", "passed": 5, "failed": 2, "skipped": 1 }),
        ),
        (
            "cap",
            approval_record(),
            json!({ "outcome": "accept", "person": "ann" }),
        ),
    ] {
        let facts = RevisionFacts::Produced(produced(document));
        let (_, row) = recorded(&runs, &fence, frame, name, &facts).await;
        assert_eq!(row.summary, Some(expected), "{name}");
    }

    let address = json!({ "responses": [] });
    for (name, document) in [
        ("kind", DocumentFacts::Kind(ArtefactKind::PlanData)),
        ("read", document(ArtefactKind::AddressData, address)),
        ("none", DocumentFacts::None),
    ] {
        let facts = RevisionFacts::Produced(produced(document));
        let (_, row) = recorded(&runs, &fence, frame, name, &facts).await;
        assert_eq!(row.summary, None, "{name}");
    }
}

#[tokio::test]
async fn facts_that_cannot_be_stored_are_out_of_range() {
    let (_db, _queue, runs, admin) = setup().await;
    let (_, fence, frame) = run_with_frame(&runs).await;
    let before = dump(&admin).await;
    let mut refused: Vec<ProducedFacts> = [
        // A kind with a summary needs its data, and `plan` is not data-only.
        ArtefactKind::ReviewResult,
        ArtefactKind::GateReport,
        ArtefactKind::ApprovalRecord,
        ArtefactKind::Plan,
    ]
    .map(|kind| produced(DocumentFacts::Kind(kind)))
    .into();
    refused.push(ProducedFacts {
        job: JobId("not-a-number".into()),
        ..produced(DocumentFacts::None)
    });
    for facts in refused {
        let facts = RevisionFacts::Produced(facts);
        let result = runs
            .insert_revision(&fence, &revision(frame, "root/1"), &facts)
            .await;
        assert!(
            matches!(result, Err(PgRunsError::OutOfRange(_))),
            "{facts:?} gave {result:?}"
        );
    }
    assert_eq!(dump(&admin).await, before);
}

#[tokio::test]
async fn the_checks_refuse_facts_that_do_not_go_together() {
    let (_db, _queue, runs, admin) = setup().await;
    let (_, fence, frame) = run_with_frame(&runs).await;
    recorded(&runs, &fence, frame, "root/1", &RevisionFacts::default()).await;
    for (set, constraint) in [
        ("summary = '{}'", "run_revisions_summary"),
        ("data_kind = 'review_result'", "run_revisions_summary"),
        (
            "data_kind = 'plan_data', summary = '{}'",
            "run_revisions_summary",
        ),
        (
            "data_kind = 'review_result', summary = 'null'",
            "run_revisions_summary_object",
        ),
        ("judged_kind = 'plan'", "run_revisions_judged"),
        ("judged_revision = 'abc'", "run_revisions_judged"),
    ] {
        let error = admin
            .execute(&format!("UPDATE mintswarm.run_revisions SET {set}"), &[])
            .await
            .expect_err(set);
        assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION), "{set}");
        assert_eq!(
            error.as_db_error().and_then(DbError::constraint),
            Some(constraint),
            "{set}"
        );
    }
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

/// The stored resources of [`ISSUE`].
async fn resources(runs: &PgRuns) -> Vec<mintswarm_core::runs::ResourceRow> {
    runs.resources(&ProjectId(PROJECT.into()), IssueNumber(ISSUE))
        .await
        .expect("the resources read")
}

/// Records a `label` resource that `owner` owns.
async fn labelled(runs: &PgRuns, fence: &RunFence, owner: ResourceOwner) -> ResourceId {
    runs.insert_resource(
        fence,
        &NewResource {
            effect: "label".into(),
            resource: json!({"label": "l"}),
            owner,
        },
    )
    .await
    .expect("the resource is recorded")
}

/// Covers `retire_resource` under a stale fence too, which `fenced_writes` leaves out.
#[tokio::test]
async fn a_retired_resource_is_gone() {
    let (_db, _queue, runs, admin) = setup().await;
    let (_, first) = admitted(&runs, "implement").await;
    let inherited = labelled(&runs, &first, ResourceOwner::WorkItem).await;
    runs.release(&first).await.expect("the first run releases");

    let (_, fence, frame) = run_with_frame(&runs).await;
    let framed = labelled(&runs, &fence, ResourceOwner::Frame(frame)).await;
    let items = labelled(&runs, &fence, ResourceOwner::WorkItem).await;
    let kept = labelled(&runs, &fence, ResourceOwner::Frame(frame)).await;

    let wrong_epoch = RunFence {
        epoch: LeaseEpoch(1),
        ..fence.clone()
    };
    let before = dump(&admin).await;
    for stale in [&first, &wrong_epoch] {
        for resource in [inherited, framed, items] {
            let result = runs.retire_resource(stale, resource).await;
            assert!(matches!(result, Err(PgRunsError::Fenced)), "{result:?}");
        }
    }
    assert_eq!(dump(&admin).await, before);

    // A frame's resource goes, and a work item's, whichever run created it.
    for resource in [framed, items, inherited] {
        runs.retire_resource(&fence, resource)
            .await
            .expect("the resource is retired");
        assert!(resources(&runs).await.iter().all(|row| row.id != resource));

        let before = dump(&admin).await;
        let again = runs.retire_resource(&fence, resource).await;
        assert!(matches!(again, Err(PgRunsError::NotFound)), "{again:?}");
        let stale = runs.retire_resource(&wrong_epoch, resource).await;
        assert!(matches!(stale, Err(PgRunsError::Fenced)), "{stale:?}");
        assert_eq!(dump(&admin).await, before);
    }
    let left: Vec<ResourceId> = resources(&runs).await.iter().map(|row| row.id).collect();
    assert_eq!(left, vec![kept]);
}

#[tokio::test]
async fn a_run_takes_back_the_resource_it_gave_an_interaction() {
    let (_db, _queue, runs, admin) = setup().await;
    let interaction = ResourceOwner::Interaction(JobId("42".into()));
    let (_, first, first_frame) = run_with_frame(&runs).await;
    let other = labelled(&runs, &first, ResourceOwner::Frame(first_frame)).await;
    runs.move_resource(&first, other, &interaction)
        .await
        .expect("the first run gives its resource to the interaction");
    runs.release(&first).await.expect("the first run releases");

    let (_, fence, frame) = run_with_frame(&runs).await;
    let child = NewFrame {
        parent: Some(frame),
        ..root("root/1")
    };
    let child = runs
        .insert_frame(&fence, &child)
        .await
        .expect("the frame is inserted");
    let own = labelled(&runs, &fence, ResourceOwner::Frame(frame)).await;
    let mut expected = resources(&runs)
        .await
        .into_iter()
        .find(|row| row.id == own)
        .expect("the resource is stored");
    runs.move_resource(&fence, own, &interaction)
        .await
        .expect("the run gives its resource to the interaction");

    let before = dump(&admin).await;
    // The creating run takes it back to a frame of its own only.
    for owner in [
        ResourceOwner::Frame(first_frame),
        ResourceOwner::WorkItem,
        ResourceOwner::Interaction(JobId("43".into())),
    ] {
        let result = runs.move_resource(&fence, own, &owner).await;
        assert!(
            matches!(result, Err(PgRunsError::NotFound)),
            "to {owner:?} gave {result:?}"
        );
    }
    // What another run created and gave is not this run's to take, nor the released run's.
    let result = runs
        .move_resource(&fence, other, &ResourceOwner::Frame(frame))
        .await;
    assert!(matches!(result, Err(PgRunsError::NotFound)), "{result:?}");
    let result = runs
        .move_resource(&first, other, &ResourceOwner::Frame(first_frame))
        .await;
    assert!(matches!(result, Err(PgRunsError::Fenced)), "{result:?}");
    assert_eq!(dump(&admin).await, before);

    expected.owner = ResourceOwner::Frame(child);
    runs.move_resource(&fence, own, &expected.owner)
        .await
        .expect("the run takes its resource back");
    let back = resources(&runs)
        .await
        .into_iter()
        .find(|row| row.id == own)
        .expect("the resource is stored");
    assert_eq!(back, expected);
}

#[tokio::test]
async fn another_work_items_resource_is_neither_retired_nor_moved() {
    const OTHER_PROJECT: &str = "q";
    let (_db, _queue, runs, admin) = setup().await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&OTHER_PROJECT],
        )
        .await
        .expect("the test database answers");
    let (_, fence, frame) = run_with_frame(&runs).await;

    // Another issue of the same project, and the same issue of another project.
    let mut others = Vec::new();
    for (project, issue) in [(PROJECT, ISSUE + 1), (OTHER_PROJECT, ISSUE)] {
        let project = ProjectId(project.into());
        let run = NewRun {
            project: project.clone(),
            ..new_run(issue, "implement")
        };
        let key = OwnerKey {
            project,
            ..item_key(issue)
        };
        let (_, other) = runs
            .admit(&run, &key, None)
            .await
            .expect("the run is admitted")
            .expect("the key is free");
        others.push(labelled(&runs, &other, ResourceOwner::WorkItem).await);
    }

    let before = dump(&admin).await;
    for (what, resource) in ["another issue", "another project"].into_iter().zip(others) {
        let retired = runs.retire_resource(&fence, resource).await;
        assert!(
            matches!(retired, Err(PgRunsError::NotFound)),
            "retiring from {what} gave {retired:?}"
        );
        let moved = runs
            .move_resource(&fence, resource, &ResourceOwner::Frame(frame))
            .await;
        assert!(
            matches!(moved, Err(PgRunsError::NotFound)),
            "moving from {what} gave {moved:?}"
        );
        assert_eq!(dump(&admin).await, before, "{what}");
    }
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
            runs.insert_revision(fence, &revision, &RevisionFacts::default())
                .await
                .map(|_| ()),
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
        runs.insert_revision(
            &fence,
            &revision(missing, "root/1"),
            &RevisionFacts::default()
        )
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
    let stored = an_hour_ahead();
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
    let original = revision(frame, "root/1");
    runs.insert_revision(&fence, &original, &RevisionFacts::default())
        .await
        .expect("the revision is recorded");
    runs.insert_revision(&fence, &revision(frame, "root"), &copy_of(run, &original))
        .await
        .expect("the copy is recorded");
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
