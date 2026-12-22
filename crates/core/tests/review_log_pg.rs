//! `ObserveService.ListReviewLog` against a real database (design #1893, §4.4 to §6): rows written
//! with `PgRuns`, documents with `PgBlobs`, read through the service over `PgJobQueue`. Which
//! revisions are entries, the round through passes, re-entered frames and cap decisions, the
//! latest answer, each filter alone and together, projects kept apart, the order and paging, an
//! entry recorded between two pages, and a summary that does not read.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::{BlobStore, PgBlobs};
use mintswarm_core::item_dag::MemoryItemDag;
use mintswarm_core::migrations;
use mintswarm_core::observe::{ERROR_DOMAIN, ObserveService};
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::runs::{
    DocumentFacts, FrameId, FrameState, FrameStatus, Judged, JudgedRevision, NewFrame, NewRevision,
    NewRun, OwnerKey, PgRuns, ProducedFacts, RevisionFacts, RevisionId, RevisionKey, RevisionRef,
    RunFence, RunId, SubjectKind, TriggerKind, Validity,
};
use mintswarm_core::testing::item_dag::project_view;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::ArtefactKind;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{AttemptId, IssueNumber, JobId, ProjectId};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::frontmatter::read_data;
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1 as runner;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

/// The project every run here is of, unless a test names another.
const PROJECT: &str = "p";

/// A full commit id.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A pool on `db`. A checkout waits at most 30 seconds, so a lost permit fails instead of
/// hanging, even on a loaded machine.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(30)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// The database, its stores and the service over them.
struct World {
    _db: TestDatabase,
    admin: Client,
    runs: PgRuns,
    blobs: PgBlobs,
    service: ObserveService<MemoryItemDag, PgJobQueue>,
}

/// A migrated database with projects `p`, `q` and `quiet`.
async fn world() -> World {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    for project in [PROJECT, "q", "quiet"] {
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&project],
            )
            .await
            .expect("the test database answers");
    }
    let pool = pool_on(&db);
    let queue = PgJobQueue::new(pool.clone());
    World {
        _db: db,
        admin,
        runs: PgRuns::new(queue.clone()),
        blobs: PgBlobs::new(pool),
        service: ObserveService::new(
            MemoryItemDag::new().with_project(project_view()),
            queue,
            RetrySettings::default(),
            ProjectAdmission::default(),
            GitHost::default(),
        ),
    }
}

/// A run's fence and its root frame.
struct Run {
    id: RunId,
    fence: RunFence,
    frame: FrameId,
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

/// Admits a run of `pipeline` on issue `issue` of `project`, with a root frame.
async fn admitted(world: &World, project: &str, issue: u64, pipeline: &str) -> Run {
    let run = NewRun {
        project: ProjectId(project.into()),
        issue: IssueNumber(issue),
        pipeline: pipeline.into(),
        definitions_digest: "1".repeat(64),
        program_sha256: "2".repeat(64),
        trigger_kind: TriggerKind::Issue,
        trigger_subject: json!({"issue": issue}),
        lineage: Vec::new(),
        origin: None,
        home_runner: None,
    };
    let owner = OwnerKey {
        project: ProjectId(project.into()),
        kind: SubjectKind::WorkItem,
        number: issue,
        group: String::new(),
    };
    let (id, fence) = world
        .runs
        .admit(&run, &owner, None)
        .await
        .expect("the run is admitted")
        .expect("the key is free");
    let frame = world
        .runs
        .insert_frame(
            &fence,
            &NewFrame {
                parent: None,
                call_path: "root".into(),
                entered_by: None,
                state: first_state(),
            },
        )
        .await
        .expect("the frame is inserted");
    Run { id, fence, frame }
}

/// A revision of `run` in `frame` at `call_path`, output `output` and pass `pass`, of kind `kind`
/// with the document `text`, stored in the blob store, and `facts`. Gives its id and key.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one part of the revision's key or content"
)]
async fn write(
    world: &World,
    run: &Run,
    frame: FrameId,
    call_path: &str,
    output: &str,
    pass: u32,
    kind: &str,
    text: &str,
    facts: RevisionFacts,
) -> (RevisionId, RevisionRef) {
    let sha256: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    world
        .blobs
        .put(&sha256, text.as_bytes())
        .await
        .expect("the document is stored");
    let key = RevisionKey {
        frame,
        call_path: call_path.into(),
        output: output.into(),
        pass,
        place: json!({}),
    };
    let id = world
        .runs
        .insert_revision(
            &run.fence,
            &NewRevision {
                key: key.clone(),
                kind: kind.into(),
                sha256,
                validity: Validity::Valid,
            },
            &facts,
        )
        .await
        .unwrap_or_else(|error| panic!("{call_path} is recorded: {error:?}"));
    (id, RevisionRef { run: run.id, key })
}

/// The facts of a revision job 41's attempt `a-1` produced, with `document`.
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

/// `value` read as data of `kind`.
fn data(kind: ArtefactKind, value: &Value) -> DocumentFacts {
    DocumentFacts::Read(Box::new(
        read_data(kind, value.clone()).expect("the data reads"),
    ))
}

/// A review's data: `pass` with no finding, or one major finding F1 and one minor F2.
fn review_data(pass: bool) -> Value {
    if pass {
        return json!({"verdict": "pass", "findings": []});
    }
    let finding = |id: &str, severity: &str| {
        json!({
            "id": id, "severity": severity, "location": "a.rs", "claim": "A claim.",
            "evidence": "Some evidence.", "suggested_fix": "A fix.",
        })
    };
    json!({
        "verdict": "changes_required",
        "findings": [finding("F1", "major"), finding("F2", "minor")],
    })
}

/// Records a bare review of `run` at `call_path`, pass `pass`, judging `judged`.
async fn review(
    world: &World,
    run: &Run,
    frame: FrameId,
    call_path: &str,
    pass: u32,
    passed: bool,
    judged: (&str, &str),
) -> (RevisionId, RevisionRef) {
    let value = review_data(passed);
    write(
        world,
        run,
        frame,
        call_path,
        "findings",
        pass,
        "review_result",
        &value.to_string(),
        RevisionFacts::Produced(ProducedFacts {
            judged: Judged::Revision(JudgedRevision {
                kind: judged.0.into(),
                revision: judged.1.into(),
            }),
            ..produced(data(ArtefactKind::ReviewResult, &value))
        }),
    )
    .await
}

/// Records a gate round of `run` at `call_path`, pass `pass`, that `passed` or not.
async fn gates(
    world: &World,
    run: &Run,
    call_path: &str,
    pass: u32,
    passed: bool,
) -> (RevisionId, RevisionRef) {
    let value = json!({
        "round": pass, "commit": COMMIT,
        "verdict": if passed { "passed" } else { "failed" },
        "passed": 2, "failed": u32::from(!passed), "skipped": 0,
        "gates": [{"name": "rust-test", "status": "passed", "output": "ok"}],
    });
    write(
        world,
        run,
        run.frame,
        call_path,
        "report",
        pass,
        "gate_report",
        &value.to_string(),
        RevisionFacts::Produced(produced(data(ArtefactKind::GateReport, &value))),
    )
    .await
}

/// Records an approval of `run` at `call_path`, answering `review` at a review cap when `at_cap`.
async fn approval(
    world: &World,
    run: &Run,
    call_path: &str,
    at_cap: bool,
    review: Option<&RevisionRef>,
) -> (RevisionId, RevisionRef) {
    let value = json!({
        "call_path": call_path, "outcome": "accept", "person": "ann", "mode": "human",
        "subject": "3".repeat(64),
    });
    write(
        world,
        run,
        run.frame,
        call_path,
        "record",
        1,
        "approval_record",
        &value.to_string(),
        RevisionFacts::Produced(ProducedFacts {
            attempt: None,
            at_review_cap: at_cap,
            responds_to: review.cloned(),
            ..produced(data(ArtefactKind::ApprovalRecord, &value))
        }),
    )
    .await
}

/// Records an address round of `run` at `call_path`, pass `pass`, with `responses`, answering
/// `review`.
async fn address(
    world: &World,
    run: &Run,
    call_path: &str,
    pass: u32,
    responses: Value,
    review: Option<&RevisionRef>,
) -> (RevisionId, RevisionRef) {
    let value = json!({ "responses": responses });
    write(
        world,
        run,
        run.frame,
        call_path,
        "address",
        pass,
        "address_data",
        &value.to_string(),
        RevisionFacts::Produced(ProducedFacts {
            responds_to: review.cloned(),
            ..produced(data(ArtefactKind::AddressData, &value))
        }),
    )
    .await
}

/// The request of the first page of `project` in `view`.
fn request(project: &str, view: pb::ReviewLogView) -> pb::ListReviewLogRequest {
    pb::ListReviewLogRequest {
        project: project.to_owned(),
        view: view as i32,
        page_size: 200,
        ..pb::ListReviewLogRequest::default()
    }
}

async fn ask(
    world: &World,
    request: pb::ListReviewLogRequest,
) -> Result<pb::ListReviewLogResponse, Status> {
    world
        .service
        .list_review_log(Request::new(request))
        .await
        .map(tonic::Response::into_inner)
}

/// The entries of `request`'s page.
async fn listed(world: &World, request: pb::ListReviewLogRequest) -> Vec<pb::ReviewLogEntry> {
    ask(world, request).await.expect("a page").entries
}

/// The ids of `entries`.
fn ids(entries: &[pb::ReviewLogEntry]) -> Vec<String> {
    entries.iter().map(|entry| entry.entry.clone()).collect()
}

/// `revisions`' ids as served.
fn served(revisions: &[RevisionId]) -> Vec<String> {
    revisions
        .iter()
        .map(|id| id.0.hyphenated().to_string())
        .collect()
}

/// The ids of `request`'s page.
async fn listed_ids(world: &World, request: pb::ListReviewLogRequest) -> Vec<String> {
    ids(&listed(world, request).await)
}

#[tokio::test]
async fn reviews_gate_rounds_and_cap_decisions_are_entries_and_nothing_else() {
    let world = world().await;
    let run = admitted(&world, PROJECT, 7, "implement").await;
    let plan_sha = "4".repeat(64);
    write(
        &world,
        &run,
        run.frame,
        "root/1/plan",
        "plan",
        1,
        "plan",
        "# A plan",
        RevisionFacts::Produced(produced(DocumentFacts::None)),
    )
    .await;
    let (first, first_ref) = review(
        &world,
        &run,
        run.frame,
        "root/2/review",
        1,
        false,
        ("plan", &plan_sha),
    )
    .await;
    address(
        &world,
        &run,
        "root/3/address",
        1,
        json!([{"finding": "F1", "response": "fixed", "detail": "Done."}]),
        Some(&first_ref),
    )
    .await;
    let (gate, _) = gates(&world, &run, "root/4/gates", 1, false).await;
    let (cap, _) = approval(&world, &run, "root/5/cap", true, Some(&first_ref)).await;
    // An approval outside a cap, and a cap answer given no review, are no entries.
    approval(&world, &run, "root/6/approve", false, Some(&first_ref)).await;
    approval(&world, &run, "root/7/cap", true, None).await;
    // A copy of the review has no job.
    write(
        &world,
        &run,
        run.frame,
        "root/8/sequence",
        "findings",
        1,
        "review_result",
        &review_data(false).to_string(),
        RevisionFacts::Copy {
            of: first_ref.clone(),
        },
    )
    .await;
    // A second round, later invalidated, is still an entry.
    let (second, second_ref) = review(
        &world,
        &run,
        run.frame,
        "root/2/review",
        2,
        true,
        ("plan", &plan_sha),
    )
    .await;
    world
        .runs
        .set_validity(&run.fence, &second_ref.key, Validity::Invalidated)
        .await
        .expect("the validity is set");

    let entries = listed(&world, request(PROJECT, pb::ReviewLogView::Basic)).await;
    assert_eq!(ids(&entries), served(&[second, cap, gate, first]));
    let kinds: Vec<&str> = entries
        .iter()
        .map(|entry| match entry.body {
            Some(pb::review_log_entry::Body::Review(_)) => "review",
            Some(pb::review_log_entry::Body::Gates(_)) => "gates",
            Some(pb::review_log_entry::Body::CapDecision(_)) => "cap",
            None => "none",
        })
        .collect();
    assert_eq!(kinds, ["review", "cap", "gates", "review"]);

    let review_entry = &entries[3];
    assert_eq!(review_entry.project, PROJECT);
    assert_eq!(review_entry.item, 7);
    assert_eq!(review_entry.run, run.id.0.hyphenated().to_string());
    assert_eq!(review_entry.pipeline, "implement");
    assert_eq!(review_entry.call_path, "root/2/review");
    assert_eq!(review_entry.round, 1);
    assert_eq!(
        review_entry.judged,
        Some(pb::JudgedRevision {
            kind: "plan".into(),
            revision: plan_sha.clone(),
        })
    );
    assert_eq!(review_entry.job, "41");
    assert_eq!(review_entry.attempt, "a-1");
    assert!(review_entry.recorded_at.is_some());
    assert_eq!(
        review_entry.body,
        Some(pb::review_log_entry::Body::Review(pb::ReviewRound {
            verdict: runner::ReviewVerdict::ChangesRequired as i32,
            counts: Some(pb::FindingCounts {
                blocker: 0,
                major: 1,
                minor: 1,
                nit: 0,
            }),
            findings: Vec::new(),
        }))
    );
    assert_eq!(
        entries[2].body,
        Some(pb::review_log_entry::Body::Gates(pb::GateRound {
            verdict: runner::GateReportVerdict::Failed as i32,
            passed: 2,
            failed: 1,
            skipped: 0,
            gates: Vec::new(),
        }))
    );
    assert_eq!(
        entries[2].judged,
        Some(pb::JudgedRevision {
            kind: "pr_diff".into(),
            revision: COMMIT.into(),
        })
    );
    assert_eq!(entries[1].attempt, "", "a human call has no attempt");
    assert_eq!(
        entries[1].body,
        Some(pb::review_log_entry::Body::CapDecision(pb::CapDecision {
            outcome: "accept".into(),
            person: "ann".into(),
            review_entry: first.0.hyphenated().to_string(),
        }))
    );

    // The full view opens the documents: the review's findings with the answer, and the gates.
    let full = listed(&world, request(PROJECT, pb::ReviewLogView::Full)).await;
    let Some(pb::review_log_entry::Body::Review(round)) = &full[3].body else {
        panic!("a review round");
    };
    let answers: Vec<Option<i32>> = round
        .findings
        .iter()
        .map(|finding| finding.answer.as_ref().map(|answer| answer.response))
        .collect();
    assert_eq!(answers, [Some(runner::ResponseKind::Fixed as i32), None]);
    let Some(pb::review_log_entry::Body::Gates(gate_round)) = &full[2].body else {
        panic!("a gate round");
    };
    assert_eq!(gate_round.gates.len(), 1);
}

#[tokio::test]
async fn a_round_counts_through_passes_and_frames_and_a_cap_decision_has_its_reviews() {
    let world = world().await;
    let run = admitted(&world, PROJECT, 7, "implement").await;
    let judged = ("pr_diff", COMMIT);
    let (one, _) = review(&world, &run, run.frame, "root/2/review", 1, false, judged).await;
    let (two, two_ref) = review(&world, &run, run.frame, "root/2/review", 2, false, judged).await;
    let (other, _) = review(&world, &run, run.frame, "root/9/review", 1, true, judged).await;
    // The stage is entered again in a frame of its own; the count goes on.
    let again = world
        .runs
        .insert_frame(
            &run.fence,
            &NewFrame {
                parent: Some(run.frame),
                call_path: "root/2".into(),
                entered_by: None,
                state: first_state(),
            },
        )
        .await
        .expect("the frame is inserted");
    let (three, _) = review(&world, &run, again, "root/2/review", 1, true, judged).await;
    let (cap, _) = approval(&world, &run, "root/5/cap", true, Some(&two_ref)).await;

    let entries = listed(&world, request(PROJECT, pb::ReviewLogView::Basic)).await;
    let rounds: Vec<(String, u32)> = entries
        .iter()
        .map(|entry| (entry.entry.clone(), entry.round))
        .collect();
    let expected: Vec<(String, u32)> = served(&[cap, three, other, two, one])
        .into_iter()
        .zip([2, 3, 1, 2, 1])
        .collect();
    assert_eq!(rounds, expected);
}

#[tokio::test]
async fn the_latest_answer_with_a_reference_counts() {
    let world = world().await;
    let run = admitted(&world, PROJECT, 7, "implement").await;
    let (_, review_ref) = review(
        &world,
        &run,
        run.frame,
        "root/2/review",
        1,
        false,
        ("plan", COMMIT),
    )
    .await;
    address(
        &world,
        &run,
        "root/3/address",
        1,
        json!([{"finding": "F1", "response": "fixed", "commit": COMMIT, "detail": "Done."}]),
        Some(&review_ref),
    )
    .await;
    address(
        &world,
        &run,
        "root/3/address",
        2,
        json!([
            {"finding": "F1", "response": "disputed", "detail": "It holds."},
            {"finding": "F2", "response": "fixed", "commit": "short", "detail": "Done."},
        ]),
        Some(&review_ref),
    )
    .await;
    // Recorded last, but it refers to no review.
    address(
        &world,
        &run,
        "root/3/address",
        3,
        json!([{"finding": "F1", "response": "left", "detail": "Later."}]),
        None,
    )
    .await;

    let entries = listed(&world, request(PROJECT, pb::ReviewLogView::Full)).await;
    assert_eq!(entries.len(), 1);
    let Some(pb::review_log_entry::Body::Review(round)) = &entries[0].body else {
        panic!("a review round");
    };
    let answers: Vec<(i32, String)> = round
        .findings
        .iter()
        .map(|finding| {
            let answer = finding.answer.as_ref().expect("an answer");
            (answer.response, answer.commit.clone())
        })
        .collect();
    assert_eq!(
        answers,
        [
            (runner::ResponseKind::Disputed as i32, String::new()),
            (runner::ResponseKind::Fixed as i32, String::new()),
        ]
    );
}

/// The entries of the filter test, newest first, with what each is.
struct Filtered {
    /// Issue 7: a passing plan review, a failing code review, a passing and a failing gate round,
    /// and a cap decision.
    plan_pass: RevisionId,
    code_fail: RevisionId,
    gates_pass: RevisionId,
    gates_fail: RevisionId,
    cap: RevisionId,
    /// Issue 8: a failing review of a delta.
    delta_fail: RevisionId,
}

async fn filtered(world: &World) -> Filtered {
    let seven = admitted(world, PROJECT, 7, "implement").await;
    let eight = admitted(world, PROJECT, 8, "implement").await;
    let other = admitted(world, "q", 7, "implement").await;
    let plan = "5".repeat(64);
    let (plan_pass, _) = review(
        world,
        &seven,
        seven.frame,
        "root/1/review",
        1,
        true,
        ("plan", &plan),
    )
    .await;
    let (code_fail, code_ref) = review(
        world,
        &seven,
        seven.frame,
        "root/2/review",
        1,
        false,
        ("pr_diff", COMMIT),
    )
    .await;
    let (gates_pass, _) = gates(world, &seven, "root/3/gates", 1, true).await;
    let (gates_fail, _) = gates(world, &seven, "root/3/gates", 2, false).await;
    let (cap, _) = approval(world, &seven, "root/4/cap", true, Some(&code_ref)).await;
    let (delta_fail, _) = review(
        world,
        &eight,
        eight.frame,
        "root/2/review",
        1,
        false,
        ("pr_delta", COMMIT),
    )
    .await;
    review(
        world,
        &other,
        other.frame,
        "root/2/review",
        1,
        true,
        ("plan", &plan),
    )
    .await;
    Filtered {
        plan_pass,
        code_fail,
        gates_pass,
        gates_fail,
        cap,
        delta_fail,
    }
}

#[tokio::test]
async fn each_filter_alone_and_all_together() {
    let world = world().await;
    let f = filtered(&world).await;
    let basic = || request(PROJECT, pb::ReviewLogView::Basic);
    let every = served(&[
        f.delta_fail,
        f.cap,
        f.gates_fail,
        f.gates_pass,
        f.code_fail,
        f.plan_pass,
    ]);
    assert_eq!(listed_ids(&world, basic()).await, every);

    let item = pb::ListReviewLogRequest { item: 8, ..basic() };
    assert_eq!(listed_ids(&world, item).await, served(&[f.delta_fail]));
    let unknown_item = pb::ListReviewLogRequest { item: 9, ..basic() };
    assert!(listed_ids(&world, unknown_item).await.is_empty());

    let kinds = |kinds: &[pb::ReviewLogEntryKind]| pb::ListReviewLogRequest {
        kinds: kinds.iter().map(|kind| *kind as i32).collect(),
        ..basic()
    };
    assert_eq!(
        listed_ids(&world, kinds(&[pb::ReviewLogEntryKind::Gates])).await,
        served(&[f.gates_fail, f.gates_pass])
    );
    assert_eq!(
        listed_ids(
            &world,
            kinds(&[
                pb::ReviewLogEntryKind::CapDecision,
                pb::ReviewLogEntryKind::Review
            ])
        )
        .await,
        served(&[f.delta_fail, f.cap, f.code_fail, f.plan_pass])
    );

    let judged = |names: &[&str]| pb::ListReviewLogRequest {
        judged_kinds: names.iter().map(|name| (*name).to_owned()).collect(),
        ..basic()
    };
    assert_eq!(
        listed_ids(&world, judged(&["plan"])).await,
        served(&[f.plan_pass])
    );
    assert_eq!(
        listed_ids(&world, judged(&["pr_diff", "pr_delta"])).await,
        served(&[f.delta_fail, f.gates_fail, f.gates_pass, f.code_fail])
    );
    assert!(listed_ids(&world, judged(&["nope"])).await.is_empty());

    let passed = |passed: bool| pb::ListReviewLogRequest {
        passed: Some(passed),
        ..basic()
    };
    assert_eq!(
        listed_ids(&world, passed(true)).await,
        served(&[f.gates_pass, f.plan_pass])
    );
    assert_eq!(
        listed_ids(&world, passed(false)).await,
        served(&[f.delta_fail, f.gates_fail, f.code_fail])
    );

    // After a time: compared with the times served, so a shared microsecond cannot mislead.
    let entries = listed(&world, basic()).await;
    let bound = entries[3].recorded_at.expect("a time");
    let later: Vec<String> = entries
        .iter()
        .filter(|entry| {
            let at = entry.recorded_at.expect("a time");
            (at.seconds, at.nanos) > (bound.seconds, bound.nanos)
        })
        .map(|entry| entry.entry.clone())
        .collect();
    let after = pb::ListReviewLogRequest {
        recorded_after: Some(bound),
        ..basic()
    };
    assert_eq!(listed_ids(&world, after).await, later);
    assert!(!later.contains(&entries[3].entry));

    let together = pb::ListReviewLogRequest {
        item: 7,
        kinds: vec![
            pb::ReviewLogEntryKind::Review as i32,
            pb::ReviewLogEntryKind::Gates as i32,
        ],
        judged_kinds: vec!["pr_diff".into()],
        passed: Some(false),
        recorded_after: Some(Timestamp::from(SystemTime::UNIX_EPOCH)),
        ..basic()
    };
    assert_eq!(
        listed_ids(&world, together).await,
        served(&[f.gates_fail, f.code_fail])
    );
}

#[tokio::test]
async fn projects_are_kept_apart() {
    let world = world().await;
    filtered(&world).await;
    let other = listed(&world, request("q", pb::ReviewLogView::Basic)).await;
    assert_eq!(other.len(), 1);
    assert!(other.iter().all(|entry| entry.project == "q"));
    assert!(
        listed(&world, request("quiet", pb::ReviewLogView::Basic))
            .await
            .is_empty(),
        "a project with no revisions has an empty log"
    );
    let status = ask(&world, request("nope", pb::ReviewLogView::Basic))
        .await
        .expect_err("an unknown project");
    assert_eq!(status.code(), Code::NotFound);
    let details = status.get_error_details();
    let info = details.error_info().expect("an ErrorInfo");
    assert_eq!(
        (info.reason.as_str(), info.domain.as_str()),
        ("PROJECT_NOT_FOUND", ERROR_DOMAIN)
    );
}

#[tokio::test]
async fn pages_follow_the_order_and_an_entry_recorded_meanwhile_stays_ahead_of_the_cursor() {
    let world = world().await;
    let f = filtered(&world).await;
    let every = served(&[
        f.delta_fail,
        f.cap,
        f.gates_fail,
        f.gates_pass,
        f.code_fail,
        f.plan_pass,
    ]);
    let page = |token: String| pb::ListReviewLogRequest {
        page_size: 2,
        page_token: token,
        ..request(PROJECT, pb::ReviewLogView::Basic)
    };
    let first = ask(&world, page(String::new())).await.expect("a page");
    assert_eq!(ids(&first.entries), every[..2]);

    // Recorded between two pages: newer than the cursor, so never behind it.
    let run = admitted(&world, PROJECT, 11, "implement").await;
    let (late, _) = review(
        &world,
        &run,
        run.frame,
        "root/2/review",
        1,
        true,
        ("plan", COMMIT),
    )
    .await;

    let mut seen = ids(&first.entries);
    let mut token = first.next_page_token;
    while !token.is_empty() {
        let next = ask(&world, page(token)).await.expect("a page");
        seen.extend(ids(&next.entries));
        token = next.next_page_token;
    }
    assert_eq!(seen, every);
    let fresh = listed_ids(&world, request(PROJECT, pb::ReviewLogView::Basic)).await;
    assert_eq!(fresh[0], served(&[late])[0], "a new first page shows it");
}

#[tokio::test]
async fn a_summary_that_does_not_read_fails_the_read() {
    for (what, change) in [
        ("lacks a count", "summary - 'major'"),
        (
            "an unknown verdict",
            "jsonb_set(summary, '{verdict}', '\"maybe\"')",
        ),
    ] {
        let world = world().await;
        let run = admitted(&world, PROJECT, 7, "implement").await;
        let (id, _) = review(
            &world,
            &run,
            run.frame,
            "root/2/review",
            1,
            false,
            ("plan", COMMIT),
        )
        .await;
        let changed = world
            .admin
            .execute(
                &format!(
                    "UPDATE mintswarm.run_revisions SET summary = {change} \
                     WHERE revision_id = $1"
                ),
                &[&id.0],
            )
            .await
            .expect("the summary is changed");
        assert_eq!(changed, 1, "{what}");
        let status = ask(&world, request(PROJECT, pb::ReviewLogView::Basic))
            .await
            .expect_err(what);
        assert_eq!(status.code(), Code::Internal, "{what}");
        let details = status.get_error_details();
        let info = details.error_info().expect("an ErrorInfo");
        assert_eq!(info.reason, "DATABASE_FAILED", "{what}");
    }
}
