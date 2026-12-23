//! The `_in` forms of [`PgRuns`] and [`PgPins::clear_in`], composed in one locked transaction on a
//! real database: what commits or rolls back together, that a read sees the writes before it, that
//! a refused retire deletes nothing, that a run ended and released in one transaction makes way
//! for the next, that a recorded result commits or rolls back with the run's other writes, that an
//! admission takes the id its caller mints, and the item-scoped move of a work item's resource. Every test takes its transactions from [`PgJobQueue::begin_locked`], ends
//! each with [`LockedTx::finish`], and has a database of its own.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{LocationKind, Pins};
use mintswarm_domain::ids::{
    AttemptId, IssueNumber, JobId, LeaseEpoch, ProjectId, RepoKey, RevId, RunnerId, WorkItemId,
};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::{Client, NoTls};

use super::{
    Counter, DocumentFacts, FrameId, FrameRow, FrameState, FrameStatus, Judged, JudgedRevision,
    LimitKey, NewFrame, NewPendingEvent, NewResource, NewResult, NewRevision, NewRun, OwnerKey,
    OwnerRow, PgRuns, PgRunsError, ProducedFacts, ResourceId, ResourceOwner, ResourceRow,
    RevisionFacts, RevisionKey, RevisionRef, RevisionRow, RunFence, RunId, RunRow, SubjectKind,
    TriggerKind, Validity,
};
use crate::migrations;
use crate::pins::{ConfigRow, ItemPins, PgPins};
use crate::queue::{ChargedJob, LockedTx, PgJobQueue};
use crate::testing::pg::{self, TestDatabase};

const PROJECT: &str = "p";
const ISSUE: u64 = 7;
const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA: &str = "3333333333333333333333333333333333333333333333333333333333333333";

/// A migrated database holding [`PROJECT`], the queue on it, its runs and an admin connection.
async fn setup() -> (TestDatabase, PgJobQueue, PgRuns, Client) {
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
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let queue = PgJobQueue::new(pool);
    let runs = PgRuns::new(queue.clone());
    (db, queue, runs, admin)
}

/// Every row of the engine's nine tables, each as its table's name and its JSON, sorted.
async fn dump(admin: &Client) -> Vec<String> {
    let mut rows = Vec::new();
    for table in [
        "pipeline_runs",
        "run_frames",
        "frame_counters",
        "run_revisions",
        "run_results",
        "run_resources",
        "run_limits",
        "work_item_owner",
        "pending_events",
    ] {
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

/// Runs `body` in one locked transaction, as a caller does: its result goes to `finish`.
async fn run<T>(
    queue: &PgJobQueue,
    body: impl AsyncFnOnce(&LockedTx) -> Result<T, PgRunsError>,
) -> Result<T, PgRunsError> {
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let result = body(&tx).await;
    tx.finish(result).await
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// The default ownership key of the work item of [`ISSUE`].
fn item_key() -> OwnerKey {
    OwnerKey {
        project: project(),
        kind: SubjectKind::WorkItem,
        number: ISSUE,
        group: String::new(),
    }
}

/// A run of [`ISSUE`].
fn new_run() -> NewRun {
    NewRun {
        project: project(),
        issue: IssueNumber(ISSUE),
        pipeline: "implement".to_owned(),
        definitions_digest: SHA.to_owned(),
        program_sha256: SHA.to_owned(),
        trigger_kind: TriggerKind::Issue,
        trigger_subject: json!({ "issue": ISSUE }),
        lineage: Vec::new(),
        origin: None,
        home_runner: None,
    }
}

/// A frame entered at `call_path` under `parent`.
fn new_frame(parent: Option<FrameId>, call_path: &str) -> NewFrame {
    NewFrame {
        parent,
        call_path: call_path.to_owned(),
        entered_by: None,
        state: FrameState {
            position: 0,
            pass: 1,
            pass_targets: Vec::new(),
            status: FrameStatus::Active,
            held_resets: None,
        },
    }
}

/// A `label` resource that `owner` owns.
fn label(owner: ResourceOwner) -> NewResource {
    NewResource {
        effect: "label".to_owned(),
        resource: json!({ "label": "l" }),
        owner,
    }
}

/// A revision of `frame` at `call_path`.
fn revision(frame: FrameId, call_path: &str) -> NewRevision {
    NewRevision {
        key: RevisionKey {
            frame,
            call_path: call_path.to_owned(),
            output: "out".to_owned(),
            pass: 1,
            place: json!({}),
        },
        kind: "plan".to_owned(),
        sha256: SHA.to_owned(),
        validity: Validity::Valid,
    }
}

/// Facts of a revision job 41 produced, which judged `judged` and responds to `responds_to`.
fn produced(judged: Judged, responds_to: Option<RevisionRef>) -> RevisionFacts {
    RevisionFacts::Produced(ProducedFacts {
        job: JobId("41".to_owned()),
        attempt: Some(AttemptId("a-1".to_owned())),
        at_review_cap: false,
        judged,
        responds_to,
        document: DocumentFacts::None,
    })
}

fn pending_event(number: u64) -> NewPendingEvent {
    NewPendingEvent {
        pipeline: "comment".to_owned(),
        trigger_kind: TriggerKind::Comment,
        event: json!({ "comment": number }),
    }
}

/// A run id, minted as an admission's caller mints it.
fn minted() -> RunId {
    RunId(uuid::Uuid::now_v7())
}

/// Admits a run of [`ISSUE`] in `tx`, whose key must be free, with its root frame.
async fn admit_in(tx: &LockedTx) -> Result<(RunFence, FrameId), PgRunsError> {
    let (_, fence) = PgRuns::admit_in(tx, minted(), &new_run(), &item_key(), None)
        .await?
        .expect("the key is free");
    let root = PgRuns::insert_frame_in(tx, &fence, &new_frame(None, "root")).await?;
    Ok((fence, root))
}

/// Ends the run of `fence` and releases its ownership in `tx`.
async fn end_in(tx: &LockedTx, fence: &RunFence) -> Result<(), PgRunsError> {
    PgRuns::update_run_in(tx, fence, None, Some("done")).await?;
    PgRuns::release_in(tx, fence).await
}

/// What the six reads give for a run of [`ISSUE`] and its root frame.
#[derive(Debug, PartialEq)]
struct Stored {
    owner: Option<OwnerRow>,
    run: Option<RunRow>,
    frames: Vec<FrameRow>,
    counters: Vec<Counter>,
    revisions: Vec<RevisionRow>,
    resources: Vec<ResourceRow>,
}

/// The six reads in `tx`.
async fn stored_in(tx: &LockedTx, run: RunId, root: FrameId) -> Result<Stored, PgRunsError> {
    Ok(Stored {
        owner: PgRuns::owner_in(tx, &item_key()).await?,
        run: PgRuns::run_in(tx, run).await?,
        frames: PgRuns::frames_in(tx, run).await?,
        counters: PgRuns::counters_in(tx, root).await?,
        revisions: PgRuns::revisions_in(tx, run).await?,
        resources: PgRuns::resources_in(tx, &project(), &IssueNumber(ISSUE)).await?,
    })
}

/// The same six reads, each in a snapshot of its own.
async fn stored(runs: &PgRuns, run: RunId, root: FrameId) -> Result<Stored, PgRunsError> {
    Ok(Stored {
        owner: runs.owner(&item_key()).await?,
        run: runs.run(run).await?,
        frames: runs.frames(run).await?,
        counters: runs.counters(root).await?,
        revisions: runs.revisions(run).await?,
        resources: runs.resources(&project(), IssueNumber(ISSUE)).await?,
    })
}

/// A whole run in `tx`, by every write form, each read back by the next read form. Gives the run's
/// fence, its root frame and the pending event it left.
async fn whole_run(tx: &LockedTx) -> Result<(RunFence, FrameId, NewPendingEvent), PgRunsError> {
    let limit = LimitKey {
        project: project(),
        kind: SubjectKind::WorkItem,
        number: ISSUE,
        group: "recover".to_owned(),
    };
    let (run, fence) = PgRuns::admit_in(tx, minted(), &new_run(), &item_key(), Some(&limit))
        .await?
        .expect("the key is free");
    let owner = PgRuns::owner_in(tx, &item_key())
        .await?
        .expect("the key is granted");
    assert_eq!((owner.run, &owner.epoch), (Some(run), &fence.epoch));
    // The key is owned now, so a second admission writes nothing.
    assert_eq!(
        PgRuns::admit_in(tx, minted(), &new_run(), &item_key(), Some(&limit)).await?,
        None
    );

    let root = PgRuns::insert_frame_in(tx, &fence, &new_frame(None, "root")).await?;
    let child = PgRuns::insert_frame_in(tx, &fence, &new_frame(Some(root), "root/1")).await?;
    let left = FrameState {
        status: FrameStatus::Left,
        ..new_frame(None, "").state
    };
    PgRuns::update_frame_in(tx, &fence, child, &left).await?;
    let frames = PgRuns::frames_in(tx, run).await?;
    assert_eq!(
        frames.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![root, child]
    );
    assert_eq!(frames[1].parent, Some(root));
    assert_eq!(frames[1].state, left);

    PgRuns::set_counter_in(tx, &fence, root, "review", "implement", 2).await?;
    let counter = Counter {
        guarded_call: "review".to_owned(),
        from: "implement".to_owned(),
        count: 2,
    };
    assert_eq!(PgRuns::counters_in(tx, root).await?, vec![counter]);

    // The second revision refers to the first, which only this transaction sees.
    let judged = JudgedRevision {
        kind: "plan".to_owned(),
        revision: SHA.to_owned(),
    };
    let review = revision(root, "root/1");
    let facts = produced(Judged::Revision(judged.clone()), None);
    let first = PgRuns::insert_revision_in(tx, &fence, &review, &facts).await?;
    let reference = RevisionRef {
        run,
        key: review.key.clone(),
    };
    let facts = produced(Judged::AsReferred, Some(reference));
    let second = PgRuns::insert_revision_in(tx, &fence, &revision(root, "root/2"), &facts).await?;
    PgRuns::set_validity_in(tx, &fence, &review.key, Validity::Superseded).await?;
    let revisions = PgRuns::revisions_in(tx, run).await?;
    assert_eq!(
        revisions.iter().map(|row| row.id).collect::<Vec<_>>(),
        vec![first, second]
    );
    assert_eq!(revisions[0].revision.validity, Validity::Superseded);
    assert_eq!(revisions[1].refers_to, Some(first));
    assert_eq!(revisions[1].judged, Some(judged));

    let moved = PgRuns::insert_resource_in(tx, &fence, &label(ResourceOwner::Frame(root))).await?;
    let retired = PgRuns::insert_resource_in(tx, &fence, &label(ResourceOwner::WorkItem)).await?;
    PgRuns::move_resource_in(tx, &fence, moved, &ResourceOwner::WorkItem).await?;
    PgRuns::retire_resource_in(tx, &fence, retired).await?;
    let resources = PgRuns::resources_in(tx, &project(), &IssueNumber(ISSUE)).await?;
    assert_eq!(
        resources
            .iter()
            .filter(|row| row.run == run)
            .map(|row| (row.id, row.owner.clone()))
            .collect::<Vec<_>>(),
        vec![(moved, ResourceOwner::WorkItem)]
    );

    let kept = pending_event(2);
    let dropped = PgRuns::record_pending_in(tx, &item_key(), &pending_event(1)).await?;
    PgRuns::record_pending_in(tx, &item_key(), &kept).await?;
    assert_eq!(
        PgRuns::drop_pending_in(tx, &item_key(), &[dropped]).await?,
        1
    );

    end_in(tx, &fence).await?;
    let ended = PgRuns::run_in(tx, run).await?.expect("the run is stored");
    assert_eq!(ended.outcome.as_deref(), Some("done"));
    let owner = PgRuns::owner_in(tx, &item_key())
        .await?
        .expect("the row is kept");
    assert_eq!((owner.run, &owner.epoch), (None, &fence.epoch));
    Ok((fence, root, kept))
}

#[tokio::test]
async fn a_whole_run_commits_together() {
    let (_db, queue, runs, admin) = setup().await;
    let (fence, root, kept, seen) = run(&queue, async |tx| {
        let (fence, root, kept) = whole_run(tx).await?;
        let seen = stored_in(tx, fence.run, root).await?;
        // Outside the transaction there is nothing yet.
        let nothing = Stored {
            owner: None,
            run: None,
            frames: Vec::new(),
            counters: Vec::new(),
            revisions: Vec::new(),
            resources: Vec::new(),
        };
        assert_eq!(stored(&runs, fence.run, root).await?, nothing);
        assert!(dump(&admin).await.is_empty());
        Ok((fence, root, kept, seen))
    })
    .await
    .expect("the whole run commits");

    let after = stored(&runs, fence.run, root).await;
    assert_eq!(after.expect("the run reads"), seen);
    let pending = runs.pending(&item_key()).await.expect("the events read");
    assert_eq!(
        pending.into_iter().map(|row| row.event).collect::<Vec<_>>(),
        vec![kept]
    );
    let limit = LimitKey {
        project: project(),
        kind: SubjectKind::WorkItem,
        number: ISSUE,
        group: "recover".to_owned(),
    };
    assert_eq!(runs.admitted(&limit).await.expect("the limit reads"), 1);
}

#[tokio::test]
async fn a_refused_write_rolls_the_whole_run_back() {
    let (_db, queue, _runs, admin) = setup().await;
    // An earlier run, so that the tables and the owner row are not empty.
    run(&queue, async |tx| whole_run(tx).await)
        .await
        .expect("the earlier run commits");
    let before = dump(&admin).await;
    let refused = run(&queue, async |tx| {
        let (fence, root, _) = whole_run(tx).await?;
        // The run has released its ownership, so its fence is stale.
        PgRuns::set_counter_in(tx, &fence, root, "review", "implement", 3).await
    })
    .await;
    assert!(matches!(refused, Err(PgRunsError::Fenced)), "{refused:?}");
    assert_eq!(dump(&admin).await, before);
}

#[tokio::test]
async fn a_refused_retire_deletes_nothing_before_the_rollback() {
    let (_db, queue, _runs, admin) = setup().await;
    let others = run(&queue, async |tx| {
        let (fence, root) = admit_in(tx).await?;
        let others =
            PgRuns::insert_resource_in(tx, &fence, &label(ResourceOwner::Frame(root))).await?;
        end_in(tx, &fence).await?;
        Ok(others)
    })
    .await
    .expect("the first run commits");
    let (fence, given, own) = run(&queue, async |tx| {
        let (fence, root) = admit_in(tx).await?;
        let interaction = ResourceOwner::Interaction(JobId("42".to_owned()));
        let given = PgRuns::insert_resource_in(tx, &fence, &label(interaction)).await?;
        let own =
            PgRuns::insert_resource_in(tx, &fence, &label(ResourceOwner::Frame(root))).await?;
        Ok((fence, given, own))
    })
    .await
    .expect("the second run commits");
    // The current run at an earlier epoch: the resource is its own, and only the owner refuses.
    let stale = RunFence {
        epoch: LeaseEpoch(1),
        ..fence.clone()
    };

    let before = dump(&admin).await;
    for (what, fence, resource, fenced) in [
        ("an interaction's resource", &fence, given, false),
        ("another run's resource", &fence, others, false),
        ("a stale fence", &stale, own, true),
    ] {
        let refused = run(&queue, async |tx| {
            let issue = IssueNumber(ISSUE);
            let rows = PgRuns::resources_in(tx, &project(), &issue).await?;
            assert!(rows.iter().any(|row| row.id == resource), "{what}");
            let result = PgRuns::retire_resource_in(tx, fence, resource).await;
            // Still inside the transaction, before any rollback.
            let left = PgRuns::resources_in(tx, &project(), &issue).await?;
            assert_eq!(left, rows, "{what}");
            result
        })
        .await;
        let expected = if fenced {
            matches!(refused, Err(PgRunsError::Fenced))
        } else {
            matches!(refused, Err(PgRunsError::NotFound))
        };
        assert!(expected, "{what} gave {refused:?}");
        assert_eq!(dump(&admin).await, before, "{what}");
    }
}

#[tokio::test]
async fn an_ended_and_released_run_makes_way_for_the_next() {
    let (_db, queue, runs, _admin) = setup().await;
    let (first, root) = run(&queue, admit_in).await.expect("the first run commits");
    assert_eq!(first.epoch, LeaseEpoch(1));
    run(&queue, async |tx| end_in(tx, &first).await)
        .await
        .expect("the first run ends and releases");

    let (next, _) = run(&queue, admit_in).await.expect("the next run commits");
    assert_ne!(next.run, first.run);
    assert_eq!(next.epoch, LeaseEpoch(2));
    let owner = runs
        .owner(&item_key())
        .await
        .expect("the owner reads")
        .expect("the key is granted");
    assert_eq!((owner.run, owner.epoch), (Some(next.run), LeaseEpoch(2)));

    let stale = run(&queue, async |tx| {
        PgRuns::set_counter_in(tx, &first, root, "review", "implement", 1).await
    })
    .await;
    assert!(matches!(stale, Err(PgRunsError::Fenced)), "{stale:?}");
}

/// Stores the work item of [`ISSUE`], with one `pin` job.
async fn work_item(queue: &PgJobQueue, admin: &Client) -> WorkItemId {
    let job = NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: IssueNumber(ISSUE),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind: Kind::Job(JobKind::Pin),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    };
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the job is inserted");
    let id: i64 = admin
        .query_one("SELECT id FROM mintswarm.work_items", &[])
        .await
        .expect("the work item is stored")
        .get(0);
    WorkItemId(id.to_string())
}

/// Pins at [`COMMIT`], with one base and one row.
fn item_pins() -> ItemPins {
    let commit = RevId(COMMIT.to_owned());
    ItemPins {
        bases: BTreeMap::from([(
            RepoKey::new("o--a".to_owned()).expect("a repo key"),
            commit.clone(),
        )]),
        pins: Pins {
            definitions: commit.clone(),
            settings: commit.clone(),
        },
        rows: vec![ConfigRow {
            location: LocationKind::Settings,
            document: "settings".to_owned(),
            path: RepoPath(b"settings.yaml".to_vec()),
            commit,
            sha256: Some(SHA.to_owned()),
        }],
        program: None,
        policy: None,
    }
}

#[tokio::test]
async fn clearing_pins_commits_or_rolls_back_with_the_runs_end() {
    let (_db, queue, runs, admin) = setup().await;
    let item = work_item(&queue, &admin).await;
    let pins = PgPins::new(queue.clone());
    let pinned = item_pins();
    assert!(pins.insert(&item, &pinned).await.expect("the pins insert"));
    let (fence, _) = run(&queue, admit_in).await.expect("the run commits");
    let before = dump(&admin).await;

    let refused = run(&queue, async |tx| {
        end_in(tx, &fence).await?;
        let cleared = PgPins::clear_in(tx, &item)
            .await
            .expect("the clear answers");
        assert!(cleared);
        PgRuns::update_run_in(tx, &fence, Some(&RunnerId("r".to_owned())), None).await
    })
    .await;
    assert!(matches!(refused, Err(PgRunsError::Fenced)), "{refused:?}");
    assert_eq!(pins.get(&item).await.expect("the pins read"), Some(pinned));
    assert_eq!(dump(&admin).await, before);

    run(&queue, async |tx| {
        end_in(tx, &fence).await?;
        let cleared = PgPins::clear_in(tx, &item)
            .await
            .expect("the clear answers");
        assert!(cleared);
        Ok(())
    })
    .await
    .expect("the run ends with its pins cleared");
    assert_eq!(pins.get(&item).await.expect("the pins read"), None);
    let ended = runs.run(fence.run).await.expect("the run reads");
    assert!(ended.expect("it is stored").ended_at.is_some());
    let owner = runs.owner(&item_key()).await.expect("the owner reads");
    assert_eq!(owner.expect("the row is kept").run, None);
}

#[tokio::test]
async fn a_result_commits_or_rolls_back_with_the_runs_writes() {
    let (_db, queue, runs, admin) = setup().await;
    let (fence, root) = run(&queue, admit_in).await.expect("the run commits");
    let result_of = |read| NewResult {
        frame: root,
        call_path: "root/1".to_owned(),
        pass: 1,
        place: json!({ "call_path": "root/1" }),
        job: Some(JobId("41".to_owned())),
        attempt: Some(AttemptId("a-1".to_owned())),
        status: "ok".to_owned(),
        outcome: Some("done".to_owned()),
        cause: None,
        read,
        produced: Vec::new(),
        made: Vec::new(),
        facts: json!({ "merged": COMMIT }),
        late: false,
    };
    let project = project();
    let issue = IssueNumber(ISSUE);

    let before = dump(&admin).await;
    let refused = run(&queue, async |tx| {
        let revision = PgRuns::insert_revision_in(
            tx,
            &fence,
            &revision(root, "root/1"),
            &RevisionFacts::default(),
        )
        .await?;
        let id = PgRuns::insert_result_in(tx, &fence, &result_of(vec![revision])).await?;
        let seen = PgRuns::results_in(tx, fence.run).await?;
        assert_eq!(seen.iter().map(|row| row.id).collect::<Vec<_>>(), vec![id]);
        let found = PgRuns::latest_reader_in(tx, &project, &issue, SHA).await?;
        assert_eq!(found.map(|row| row.id), Some(id));
        // Outside the transaction there is nothing yet.
        assert!(runs.results(fence.run).await?.is_empty());
        assert_eq!(
            runs.latest_reader(&project, issue.clone(), SHA).await?,
            None
        );
        // The run releases, so its next write is under a stale fence.
        PgRuns::set_closing_in(tx, &fence, Some(&json!({ "exit": "done" }))).await?;
        PgRuns::release_in(tx, &fence).await?;
        PgRuns::insert_result_in(tx, &fence, &result_of(Vec::new())).await
    })
    .await;
    assert!(matches!(refused, Err(PgRunsError::Fenced)), "{refused:?}");
    assert_eq!(dump(&admin).await, before);

    let (id, revision) = run(&queue, async |tx| {
        let revision = PgRuns::insert_revision_in(
            tx,
            &fence,
            &revision(root, "root/1"),
            &RevisionFacts::default(),
        )
        .await?;
        let id = PgRuns::insert_result_in(tx, &fence, &result_of(vec![revision])).await?;
        PgRuns::set_closing_in(tx, &fence, Some(&json!({ "exit": "done" }))).await?;
        Ok((id, revision))
    })
    .await
    .expect("the result commits");
    let stored = runs.results(fence.run).await.expect("the results read");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, id);
    assert_eq!(stored[0].result, result_of(vec![revision]));
    let found = runs
        .latest_reader(&project, issue, SHA)
        .await
        .expect("the lookup answers");
    assert_eq!(found, Some(stored[0].clone()));
    let closing = runs
        .run(fence.run)
        .await
        .expect("the run reads")
        .expect("it is stored")
        .closing;
    assert_eq!(closing, Some(json!({ "exit": "done" })));
}

#[tokio::test]
async fn an_admission_stores_the_run_under_the_id_its_caller_mints() {
    let (_db, queue, runs, _admin) = setup().await;
    let id = minted();
    let (admitted, fence) = run(&queue, async |tx| {
        Ok(PgRuns::admit_in(tx, id, &new_run(), &item_key(), None)
            .await?
            .expect("the key is free"))
    })
    .await
    .expect("the run commits");
    assert_eq!(admitted, id);
    assert_eq!(fence.run, id);
    let row = runs
        .run(id)
        .await
        .expect("the run reads")
        .expect("it is stored under the given id");
    assert_eq!(row.id, id);
    let owner = runs
        .owner(&item_key())
        .await
        .expect("the owner reads")
        .expect("the key is granted");
    assert_eq!(owner.run, Some(id));
}

/// Inserts an escalation, with its record, on the work item of `issue`.
async fn escalation(queue: &PgJobQueue, issue: u64) -> JobId {
    let job = RecordedJob {
        job: NewJob {
            scope: NewJobScope::Item(NewWorkItem {
                project: project(),
                issue: IssueNumber(issue),
                kind: WorkItemKind::Implementation,
                parent: None,
            }),
            kind: Kind::Interaction(InteractionKind::Escalation),
            executor: Executor::Interactive,
            requirements: json!({}),
            payload: json!({}),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        },
        record: Some(NewInteraction {
            subject: json!({}),
            ..NewInteraction::default()
        }),
    };
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let inserted = PgJobQueue::insert_in(&tx, vec![ChargedJob::from(job)], Vec::new()).await;
    tx.finish(inserted)
        .await
        .expect("the escalation is inserted")
        .remove(0)
}

/// The owner of `resource`, as stored.
async fn owner_of(runs: &PgRuns, resource: ResourceId) -> ResourceOwner {
    runs.resources(&project(), IssueNumber(ISSUE))
        .await
        .expect("the resources read")
        .into_iter()
        .find(|row| row.id == resource)
        .expect("the resource is stored")
        .owner
}

#[tokio::test]
async fn the_item_scoped_move_waits_for_no_run_to_own_the_items_key() {
    let (_db, queue, runs, admin) = setup().await;
    work_item(&queue, &admin).await;
    let ours = escalation(&queue, ISSUE).await;
    let theirs = escalation(&queue, ISSUE + 1).await;
    let (fence, item_owned, frame_owned) = run(&queue, async |tx| {
        let (fence, root) = admit_in(tx).await?;
        let item_owned =
            PgRuns::insert_resource_in(tx, &fence, &label(ResourceOwner::WorkItem)).await?;
        let frame_owned =
            PgRuns::insert_resource_in(tx, &fence, &label(ResourceOwner::Frame(root))).await?;
        Ok((fence, item_owned, frame_owned))
    })
    .await
    .expect("the run commits");
    let issue = IssueNumber(ISSUE);
    let move_to = async |resource: ResourceId, job: &JobId| {
        run(&queue, async |tx| {
            PgRuns::move_item_resource_in(tx, &project(), &issue, resource, job).await
        })
        .await
    };

    let before = dump(&admin).await;
    let owned = move_to(item_owned, &ours).await;
    assert!(matches!(owned, Err(PgRunsError::ItemOwned)), "{owned:?}");
    assert_eq!(owner_of(&runs, item_owned).await, ResourceOwner::WorkItem);
    assert_eq!(dump(&admin).await, before);

    run(&queue, async |tx| end_in(tx, &fence).await)
        .await
        .expect("the run ends and releases");
    let before = dump(&admin).await;
    let frame = move_to(frame_owned, &ours).await;
    assert!(matches!(frame, Err(PgRunsError::NotFound)), "{frame:?}");
    let other = move_to(item_owned, &theirs).await;
    assert!(matches!(other, Err(PgRunsError::NotFound)), "{other:?}");
    assert_eq!(dump(&admin).await, before, "a refused move writes nothing");

    move_to(item_owned, &ours)
        .await
        .expect("the move is made once no run owns the key");
    assert_eq!(
        owner_of(&runs, item_owned).await,
        ResourceOwner::Interaction(ours)
    );
}
