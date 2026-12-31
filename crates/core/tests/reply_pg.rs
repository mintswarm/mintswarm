//! One reply per item, end to end: question sets opened through the runner link and settled by
//! `PgReplies::respond`, with the message it carries, the run that message is for, the sender's
//! draft, the late refusals and the replay of a request id.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::{BlobStore, PgBlobs};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::reply::{
    ActionRecord, DraftSaved, LateSet, PgReplies, ReplyTarget, Respond, RespondOutcome,
    RespondRefusal, Responded, SetOutcome, StoredDraft,
};
use mintswarm_core::runner_link::{ClaimAnswer, LinkSettings, RunnerLink};
use mintswarm_core::runs::{
    FrameState, FrameStatus, NewFrame, NewRun, OwnerKey, PgRuns, RunFence, RunId, SubjectKind,
    TriggerKind,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::policy::{pin_policy, policy};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{
    AttemptId, Fence, IdentityId, IssueNumber, JobId, LeaseEpoch, PrNumber, ProjectId, RunnerId,
};
use mintswarm_domain::interaction::reply::{
    FaultKind, Reference, Reply, ReplyEntry, ReplyFault, Source,
};
use mintswarm_domain::interaction::{
    AnswerRefusal, Answerer, EndingRule, Extent, InteractionEnding,
};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::pipeline::load::{
    CompiledProgram, DocumentSet, LoadContext, LoadInput, compile,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Edge, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    Harness, Heartbeat, Hello, Question, QuestionKind, QuestionOption, QuestionRecommendation,
    QuestionSetRequest, QuestionShape, RunnerMode, RunnerState, StageJob,
    question_set_acknowledgement,
};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const LEASE: Duration = Duration::from_secs(60);
const PLAN: &str = "plan";
const OWNER: &str = "ann";
const RPC: &str = "mintswarm.control.v1.AttentionService/Respond";

struct Plane {
    /// Kept so the database outlives the plane's connections.
    _db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
    link: RunnerLink,
    replies: PgReplies<PgBlobs>,
    blobs: PgBlobs,
    runs: PgRuns,
}

fn project_id() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn runner() -> RunnerId {
    RunnerId(RUNNER.to_owned())
}

fn key(job: &JobId) -> i64 {
    job.0.parse().expect("a stored id is a decimal")
}

fn ann() -> Answerer {
    Answerer::Linked {
        identity: IdentityId("identity-ann".to_owned()),
        login: OWNER.to_owned(),
        client: PersonClient::ConsoleMcp,
    }
}

fn bob() -> Answerer {
    Answerer::Linked {
        identity: IdentityId("identity-bob".to_owned()),
        login: "bob".to_owned(),
        client: PersonClient::Cli,
    }
}

fn identity(answerer: &Answerer) -> IdentityId {
    answerer
        .clone()
        .into_parts()
        .0
        .expect("the answerer has an identity")
}

/// A migrated database holding [`PROJECT`], tracked in `O/R`, whose issue 1 [`OWNER`] owns, with
/// [`RUNNER`] connected.
async fn setup() -> Plane {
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
             VALUES ('{PROJECT}', 'issues', 'github', 'O/R', 'tracking', 'default'); \
             INSERT INTO mintswarm.item_dag_nodes \
             (project_id, repository, issue, depth, state, owner, row_version) \
             VALUES ('{PROJECT}', 'o/r', 1, 'full', 'open', '{OWNER}', 1);"
        ))
        .await
        .expect("the test database answers");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let queue = PgJobQueue::new(pool.clone());
    register_runner(queue.pool(), &project_id(), &runner())
        .await
        .expect("the runner registers");
    let hello = Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        workers_total: 4,
        mode: RunnerMode::Worker.into(),
        harnesses: vec![Harness {
            id: "claude".into(),
            version: "2.1.0".into(),
            ..Harness::default()
        }],
        ..Hello::default()
    };
    let heartbeat = Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 4,
        workers_total: 4,
        ..Heartbeat::default()
    };
    queue
        .hello_presence(&runner(), &hello, "i-1", LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner is registered");
    queue
        .heartbeat_presence(&runner(), &heartbeat, "i-1", LEASE)
        .await
        .expect("the queue answers");
    let link = RunnerLink::start(
        queue.clone(),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: Duration::from_millis(100),
            poll: Duration::from_millis(50),
        },
        RetrySettings::default(),
        |_: &mintswarm_core::runner_link::LinkReport<'_>| {},
    )
    .with_sources(
        [(ProjectId(PROJECT.into()), Ok(ResolvedSources::default()))]
            .into_iter()
            .collect(),
    );
    let blobs = PgBlobs::new(pool);
    Plane {
        _db: db,
        replies: PgReplies::new(queue.clone(), blobs.clone()),
        runs: PgRuns::new(queue.clone()),
        queue,
        admin,
        link,
        blobs,
    }
}

fn item(issue: u64) -> NewWorkItem {
    NewWorkItem {
        project: project_id(),
        issue: IssueNumber(issue),
        kind: WorkItemKind::Implementation,
        parent: None,
    }
}

/// A plane job of `kind` in issue `issue`.
fn plane_job(issue: u64, kind: JobKind) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(item(issue)),
        kind: Kind::Job(kind),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: json!({}),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// The plane with a leased plan job on issue 1, its item pinned, and the item's live `release`.
struct Asking {
    plane: Plane,
    stage: StageJob,
}

impl Asking {
    async fn new() -> Self {
        let plane = setup().await;
        let work = json!({"kind": "stage", "job": {
            "job": "x",
            "attempt": "y",
            "issue": 1,
            "components": ["core"],
            "stage": PLAN,
            "harness": "claude",
            "model": "opus",
            "effort": null,
            "base": "a".repeat(40),
            "instructions": "b".repeat(40),
            "artefact": "plan",
            "round": 1,
            "inputs": [],
        }});
        let stage_job = NewJob {
            scope: NewJobScope::Item(item(1)),
            kind: Kind::Job(JobKind::Plan),
            executor: Executor::Runner,
            requirements: json!({"work": {"kind": "stage", "stage": PLAN}}),
            payload: json!({ "work": work }),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let ids = plane
            .queue
            .insert(vec![stage_job, plane_job(1, JobKind::Release)], vec![])
            .await
            .expect("the queue answers");
        let row = plane
            .admin
            .query_one(
                "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() \
                 WHERE id = $1 RETURNING work_item_id",
                &[&key(&ids[0]), &RUNNER],
            )
            .await
            .expect("the test database answers");
        pin_policy(&plane.admin, row.get(0), &policy(&[PLAN], &[])).await;
        let stage = match plane
            .link
            .claim(&runner(), 8)
            .await
            .expect("the claim is answered")
        {
            ClaimAnswer::Assignments(mut assignments) => {
                assert_eq!(assignments.len(), 1, "{assignments:?}");
                match assignments.remove(0).work {
                    Some(Work::Stage(stage)) => stage,
                    work => panic!("a stage job: {work:?}"),
                }
            }
            answer => panic!("the runner has an assignment: {answer:?}"),
        };
        Self { plane, stage }
    }

    fn job(&self) -> JobId {
        JobId(self.stage.job_id.clone())
    }

    /// Opens a set of `questions`, and gives its reference.
    async fn opens(&self, questions: Vec<Question>) -> String {
        let request = QuestionSetRequest {
            request_id: Uuid::now_v7().to_string(),
            job_id: self.stage.job_id.clone(),
            attempt_id: self.stage.attempt_id.clone(),
            lease_epoch: 1,
            agent: PLAN.to_owned(),
            questions,
        };
        let acknowledgement = self
            .plane
            .link
            .question_set_request(&runner(), &request)
            .await
            .expect("the request is answered");
        match acknowledgement.result {
            Some(question_set_acknowledgement::Result::Opened(opened)) => opened.reference,
            result => panic!("an opened set: {result:?}"),
        }
    }

    /// Reports the asking attempt's suspension, so it holds no lease.
    async fn suspend(&self) {
        let fence = Fence {
            attempt: AttemptId(self.stage.attempt_id.clone()),
            lease_epoch: LeaseEpoch(1),
        };
        self.plane
            .queue
            .suspend(fence, json!({}), None)
            .await
            .expect("the queue answers");
    }

    /// The `answer` interaction and job of each set, in set order.
    async fn answers(&self) -> Vec<(Uuid, JobId)> {
        self.plane
            .admin
            .query(
                "SELECT i.interaction_id, i.job_id FROM mintswarm.interactions i \
                 JOIN mintswarm.asks a ON a.ask_id = i.ask_id \
                 WHERE i.kind = 'INTERACTION_KIND_ANSWER' ORDER BY a.ask_id",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| (row.get(0), JobId(row.get::<_, i64>(1).to_string())))
            .collect()
    }

    /// Sends `reply` from `answerer` on issue 1 under a fresh request id.
    async fn respond(&self, answerer: &Answerer, reply: Reply) -> RespondOutcome {
        self.respond_as(answerer, reply, &Uuid::now_v7().to_string())
            .await
    }

    async fn respond_as(
        &self,
        answerer: &Answerer,
        reply: Reply,
        request_id: &str,
    ) -> RespondOutcome {
        self.respond_on(
            answerer,
            ReplyTarget::Issue(IssueNumber(1)),
            reply,
            request_id,
        )
        .await
    }

    async fn respond_on(
        &self,
        answerer: &Answerer,
        target: ReplyTarget,
        reply: Reply,
        request_id: &str,
    ) -> RespondOutcome {
        let request = Respond {
            project: project_id(),
            target,
            reply,
            answerer: answerer.clone(),
            source_url: None,
            action: ActionRecord {
                identity: format!("session:{}", identity(answerer).0),
                rpc: RPC.to_owned(),
                target: "projects/p/items/1".to_owned(),
                request_id: request_id.to_owned(),
            },
        };
        self.plane
            .replies
            .respond(&request, encode)
            .await
            .expect("the store answers")
    }

    /// Sends `reply` and expects it accepted.
    async fn accepted(&self, answerer: &Answerer, reply: Reply) -> Responded {
        match self.respond(answerer, reply).await {
            RespondOutcome::Accepted { answer, .. } => answer,
            outcome => panic!("an accepted reply: {outcome:?}"),
        }
    }

    /// Sends `reply` and expects it refused.
    async fn refused(&self, answerer: &Answerer, reply: Reply) -> RespondRefusal {
        match self.respond(answerer, reply).await {
            RespondOutcome::Refused(refusal) => refusal,
            outcome => panic!("a refused reply: {outcome:?}"),
        }
    }

    /// The ending, outcome and answer of the interaction `interaction`; `None` while it is open.
    async fn outcome(&self, interaction: Uuid) -> Option<(String, Option<String>, Value)> {
        self.plane
            .admin
            .query_opt(
                "SELECT ending, outcome, answer::text FROM mintswarm.interaction_outcomes \
                 WHERE interaction_id = $1",
                &[&interaction],
            )
            .await
            .expect("the test database answers")
            .map(|row| {
                let answer: String = row.get(2);
                let answer = serde_json::from_str(&answer).expect("a stored answer is JSON");
                (row.get(0), row.get(1), answer)
            })
    }

    /// Whether `job` is live.
    async fn live(&self, job: &JobId) -> bool {
        self.plane
            .admin
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM mintswarm.jobs WHERE id = $1)",
                &[&key(job)],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// The blockers of `job`.
    async fn blockers(&self, job: &JobId) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM mintswarm.job_blocks WHERE blocked_id = {}",
            key(job)
        ))
        .await
    }

    async fn count(&self, sql: &str) -> i64 {
        self.plane
            .admin
            .query_one(sql, &[])
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// How many rows `interaction_outcomes`, `steer_messages`, `actions` and `item_drafts` hold.
    async fn rows(&self) -> [i64; 4] {
        let mut rows = [0; 4];
        for (at, table) in [
            "interaction_outcomes",
            "steer_messages",
            "actions",
            "item_drafts",
        ]
        .into_iter()
        .enumerate()
        {
            rows[at] = self
                .count(&format!("SELECT count(*) FROM mintswarm.{table}"))
                .await;
        }
        rows
    }

    /// The stored draft of `answerer` for issue 1, with its revision.
    async fn stored_draft(&self, answerer: &Answerer) -> Option<StoredDraft> {
        self.plane
            .replies
            .drafts(&project_id(), &identity(answerer))
            .await
            .expect("the store answers")
            .into_iter()
            .find(|draft| draft.issue == IssueNumber(1))
    }

    /// The stored draft of `answerer` for issue 1.
    async fn draft(&self, answerer: &Answerer) -> Option<Reply> {
        self.stored_draft(answerer).await.map(|draft| draft.reply)
    }

    /// Saves `reply` as the draft of `answerer` for issue 1 with `etag`.
    async fn save_draft_with(
        &self,
        answerer: &Answerer,
        etag: Option<&str>,
        reply: &Reply,
    ) -> DraftSaved {
        self.plane
            .replies
            .save_draft(
                &project_id(),
                &IssueNumber(1),
                &identity(answerer),
                etag,
                reply,
            )
            .await
            .expect("the store answers")
    }

    /// Saves `reply` as the draft of `answerer` for issue 1, in place of the one stored, with
    /// its etag.
    async fn save_draft(&self, answerer: &Answerer, reply: &Reply) -> StoredDraft {
        let etag = self.stored_draft(answerer).await.map(|draft| draft.etag());
        match self.save_draft_with(answerer, etag.as_deref(), reply).await {
            DraftSaved::Saved(stored) => stored,
            refused => panic!("the draft is saved: {refused:?}"),
        }
    }

    /// The highest draft revision issued.
    async fn latest_revision(&self) -> Option<Uuid> {
        self.plane
            .admin
            .query_one("SELECT latest FROM mintswarm.item_draft_revision", &[])
            .await
            .expect("the high-water row reads")
            .get(0)
    }

    /// Admits a run of issue 1 under ownership group `group`, running `program`.
    async fn admit(&self, group: &str, program: &CompiledProgram) -> (RunId, RunFence) {
        let bytes = program.canonical_bytes();
        let sha256 = sha256_hex(&bytes);
        self.plane
            .blobs
            .put(&sha256, &bytes)
            .await
            .expect("the blob store takes the program");
        let run = NewRun {
            project: project_id(),
            issue: IssueNumber(1),
            pipeline: "p".to_owned(),
            definitions_digest: "d".repeat(64),
            program_sha256: sha256,
            trigger_kind: TriggerKind::Issue,
            trigger_subject: json!({ "issue": 1 }),
            lineage: Vec::new(),
            origin: None,
            home_runner: None,
        };
        let owner = OwnerKey {
            project: project_id(),
            kind: SubjectKind::WorkItem,
            number: 1,
            group: group.to_owned(),
        };
        self.plane
            .runs
            .admit(&run, &owner, None)
            .await
            .expect("the runs answer")
            .expect("the key is free")
    }

    /// Inserts the fenced run's active root frame `p` at `position`.
    async fn frame(&self, fence: &RunFence, position: u32) {
        let frame = NewFrame {
            parent: None,
            call_path: "p".to_owned(),
            entered_by: None,
            state: FrameState {
                position,
                pass: 1,
                pass_targets: Vec::new(),
                status: FrameStatus::Active,
                held_resets: None,
            },
        };
        self.plane
            .runs
            .insert_frame(fence, &frame)
            .await
            .expect("the frame is inserted");
    }

    /// Binds the asking job to `run`.
    async fn bind(&self, run: RunId) {
        self.plane
            .admin
            .execute(
                "UPDATE mintswarm.jobs SET bound_run = $2 WHERE id = $1",
                &[&key(&self.job()), &run.0],
            )
            .await
            .expect("the test database answers");
    }
}

/// The stand-in encoder of an answer: its debug text.
fn encode(answer: &Responded) -> Vec<u8> {
    format!("{answer:?}").into_bytes()
}

fn option(id: &str, recommended: Option<u32>, selected: bool) -> QuestionOption {
    QuestionOption {
        id: id.to_owned(),
        label: format!("Option {id}"),
        consequence: "It follows.".to_owned(),
        trade_off: None,
        recommended,
        selected: selected.then_some(true),
    }
}

/// A recommended question `id`, rated and selecting `a`.
fn rated(id: &str) -> Question {
    Question {
        id: id.to_owned(),
        kind: QuestionKind::Recommended.into(),
        question: "Which?".to_owned(),
        why: "It matters.".to_owned(),
        shape: QuestionShape::One.into(),
        options: vec![option("a", Some(80), true), option("b", Some(20), false)],
        recommendation: Some(QuestionRecommendation {
            answer: None,
            reason: "It fits.".to_owned(),
            confidence: None,
        }),
        references: Vec::new(),
    }
}

fn must_decide(id: &str) -> Question {
    Question {
        kind: QuestionKind::MustDecide.into(),
        options: vec![option("a", None, false), option("b", None, false)],
        recommendation: None,
        ..rated(id)
    }
}

fn answer(set: u64, question: &str, labels: &[&str], text: Option<&str>) -> ReplyEntry {
    ReplyEntry::Answer {
        set,
        question: question.to_owned(),
        labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        text: text.map(str::to_owned),
    }
}

fn entries(entries: Vec<ReplyEntry>) -> Reply {
    Reply {
        entries,
        ..Reply::default()
    }
}

fn message(body: &str) -> Reply {
    Reply {
        message: Some(body.to_owned()),
        ..Reply::default()
    }
}

/// The outcome answer of a set whose questions are `questions`, each its id, option ids, text
/// and source.
fn questions(questions: &[(&str, &[&str], Option<&str>, &str)]) -> Value {
    let questions: Vec<Value> = questions
        .iter()
        .map(|(id, options, text, source)| {
            json!({ "id": id, "options": options, "text": text, "source": source })
        })
        .collect();
    json!({ "questions": questions })
}

fn answered(answer: Value) -> Option<(String, Option<String>, Value)> {
    Some(("answered".to_owned(), Some("answered".to_owned()), answer))
}

/// A program of one pipeline `p` running `calls`, with the agent action `work`, the human action
/// `ask` and the command action `check`.
fn program(calls: Value) -> CompiledProgram {
    const FILE: &str = "pipelines/a.yaml";
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": {
            "work": { "impl": { "kind": "agent", "agent": "g" } },
            "ask": {
                "impl": { "kind": "human", "who": { "action": "approve_plan" }, "prompt": "Look" },
                "outcomes": ["done"],
            },
            "check": {
                "impl": { "kind": "command", "argv": ["true"], "exit_codes": { "0": "done" } },
            },
        },
        "pipelines": {
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "state": "implementing",
                "calls": calls,
            },
        },
    });
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![(FILE.to_owned(), document)],
            listing: [(FILE.to_owned(), sha256_hex(FILE.as_bytes()))].into(),
            contents: Default::default(),
        },
        packs: vec![],
    };
    let context = LoadContext::default().with_tracker_actions(["approve_plan"]);
    compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

#[tokio::test]
async fn a_reply_by_label_settles_a_set_and_unblocks_the_asking_job() {
    let asking = Asking::new().await;
    assert_eq!(asking.opens(vec![rated("q1"), rated("q2")]).await, "s1");
    asking.suspend().await;
    let [(interaction, job)] = asking.answers().await.try_into().expect("one set");
    assert_eq!(asking.blockers(&asking.job()).await, 1);

    let answer = asking
        .accepted(
            &ann(),
            entries(vec![
                answer(1, "q1", &["option B"], None),
                answer(1, "q2", &["Option a"], None),
            ]),
        )
        .await;
    assert_eq!(answer.sets.len(), 1);
    assert_eq!(answer.sets[0].reference, Reference::Set(1));
    assert_eq!(answer.sets[0].outcome, SetOutcome::Answered);
    assert_eq!(answer.message, None);

    assert!(!asking.live(&job).await, "the set's job is gone");
    assert_eq!(
        asking.outcome(interaction).await,
        answered(questions(&[
            ("q1", &["b"], None, "person"),
            ("q2", &["a"], None, "person"),
        ]))
    );
    assert_eq!(asking.blockers(&asking.job()).await, 0);
    let status: String = asking
        .plane
        .admin
        .query_one(
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&key(&asking.job())],
        )
        .await
        .expect("the asking job is live")
        .get(0);
    assert_eq!(status, "JOB_STATUS_OPEN");
    assert_eq!(
        asking
            .count(
                "SELECT count(*) FROM mintswarm.jobs \
                 WHERE coalesce_key = 'effect:sync_assignment:p:1'"
            )
            .await,
        1,
        "the assignment job is planned"
    );
}

#[tokio::test]
async fn a_left_out_question_takes_its_recommendation() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1"), rated("q2")]).await;
    let [(interaction, _)] = asking.answers().await.try_into().expect("one set");
    let answer = asking
        .accepted(
            &ann(),
            entries(vec![answer(1, "q1", &["Option b"], Some("Smaller."))]),
        )
        .await;
    assert_eq!(
        answer.sets[0].sources,
        [
            ("q1".to_owned(), Source::Person),
            ("q2".to_owned(), Source::Recommendation)
        ]
    );
    assert_eq!(
        asking.outcome(interaction).await,
        answered(questions(&[
            ("q1", &["b"], Some("Smaller."), "person"),
            ("q2", &["a"], None, "recommendation"),
        ]))
    );
}

#[tokio::test]
async fn an_unknown_label_or_two_options_on_one_refuse_the_reply_whole() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    asking.opens(vec![rated("q1")]).await;
    let sets = asking.answers().await;
    let rows = asking.rows().await;
    for (labels, kind) in [
        (vec!["Option z"], FaultKind::UnknownLabel),
        (vec!["Option a", "Option b"], FaultKind::TooManyOptions),
    ] {
        let refusal = asking
            .refused(
                &ann(),
                entries(vec![
                    answer(1, "q1", &labels, None),
                    answer(2, "q1", &["Option a"], None),
                ]),
            )
            .await;
        assert_eq!(refusal.name(), "REPLY_INVALID");
        assert_eq!(
            refusal,
            RespondRefusal::Invalid(vec![ReplyFault::at(
                Reference::Question(1, "q1".to_owned()),
                kind
            )])
        );
        for (interaction, job) in &sets {
            assert_eq!(asking.outcome(*interaction).await, None);
            assert!(asking.live(job).await);
        }
        assert_eq!(asking.rows().await, rows);
    }
}

#[tokio::test]
async fn a_late_reply_is_refused_and_keeps_the_draft() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    asking
        .accepted(&ann(), entries(vec![answer(1, "q1", &["Option a"], None)]))
        .await;
    let draft = Reply {
        entries: vec![answer(1, "q1", &["Option b"], None)],
        message: Some("Late.".to_owned()),
        run: None,
    };
    asking.save_draft(&bob(), &draft).await;
    let rows = asking.rows().await;
    let refusal = asking.refused(&bob(), draft.clone()).await;
    assert_eq!(refusal.name(), "ALREADY_RESOLVED");
    let RespondRefusal::Late(late) = &refusal else {
        panic!("a late refusal: {refusal:?}");
    };
    let [LateSet { reference, refusal }] = late.as_slice() else {
        panic!("one late set: {late:?}");
    };
    assert_eq!(*reference, Reference::Set(1));
    match refusal {
        AnswerRefusal::AlreadyAnswered {
            identity,
            login,
            client,
            ..
        } => {
            assert_eq!(identity.as_ref(), Some(&identity_of_ann()));
            assert_eq!(login.as_deref(), Some(OWNER));
            assert_eq!(*client, Some(PersonClient::ConsoleMcp));
        }
        refusal => panic!("already answered: {refusal:?}"),
    }
    assert_eq!(asking.draft(&bob()).await, Some(draft));
    assert_eq!(asking.rows().await, rows);

    // A withdrawn set: its asking job is deleted once its attempt holds no lease.
    let withdrawn = Asking::new().await;
    withdrawn.opens(vec![rated("q1")]).await;
    withdrawn.suspend().await;
    let reason = "the run was dropped";
    withdrawn
        .plane
        .queue
        .delete(
            vec![withdrawn.job()],
            EndingRule {
                ending: DeletionReason::Withdrawn,
                reason: reason.to_owned(),
                extent: Extent::Run,
            },
        )
        .await
        .expect("the queue answers");
    let refusal = withdrawn
        .refused(&ann(), entries(vec![answer(1, "q1", &["Option a"], None)]))
        .await;
    assert_eq!(refusal.name(), "INTERACTION_WITHDRAWN");
    let RespondRefusal::Late(late) = &refusal else {
        panic!("a late refusal: {refusal:?}");
    };
    assert!(
        matches!(
            &late[0].refusal,
            AnswerRefusal::Ended { ending: InteractionEnding::Withdrawn, reason: Some(r), .. }
                if r == reason
        ),
        "{late:?}"
    );

    // A held set: its job is cancelled while the item waits.
    let held = Asking::new().await;
    held.opens(vec![rated("q1")]).await;
    let [(_, job)] = held.answers().await.try_into().expect("one set");
    held.plane
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&key(&job)],
        )
        .await
        .expect("the test database answers");
    let refusal = held
        .refused(&ann(), entries(vec![answer(1, "q1", &["Option a"], None)]))
        .await;
    assert_eq!(refusal.name(), "INTERACTION_HELD");
}

fn identity_of_ann() -> IdentityId {
    identity(&ann())
}

#[tokio::test]
async fn a_repeated_request_id_gets_the_first_answer() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    let request_id = Uuid::now_v7().to_string();
    let reply = Reply {
        entries: vec![answer(1, "q1", &["Option a"], None)],
        message: Some("Thanks.".to_owned()),
        run: None,
    };
    let first = match asking.respond_as(&ann(), reply.clone(), &request_id).await {
        RespondOutcome::Accepted { answer, encoded } => {
            assert_eq!(encoded, encode(&answer));
            encoded
        }
        outcome => panic!("accepted: {outcome:?}"),
    };
    let rows = asking.rows().await;
    assert_eq!(rows[..3], [1, 1, 1]);
    assert_eq!(
        asking.respond_as(&ann(), reply, &request_id).await,
        RespondOutcome::Replayed(first)
    );
    assert_eq!(asking.rows().await, rows);
}

#[tokio::test]
async fn the_text_form_answers_as_the_structured_form() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1"), rated("q2")]).await;
    asking.opens(vec![rated("q1"), rated("q2")]).await;
    let structured = entries(vec![answer(1, "q1", &["Option b"], Some("Because."))]);
    let text =
        mintswarm_rules::reply::read("s2/q1: Option b\nBecause.\n").expect("the text form reads");
    assert_eq!(
        text,
        entries(vec![answer(2, "q1", &["Option b"], Some("Because."))])
    );
    asking.accepted(&ann(), structured).await;
    asking.accepted(&ann(), text).await;
    let [(first, _), (second, _)] = asking.answers().await.try_into().expect("two sets");
    let first = asking.outcome(first).await.expect("an outcome");
    assert_eq!(asking.outcome(second).await, Some(first));
}

#[tokio::test]
async fn a_person_has_one_draft_per_item_and_a_reply_trims_it() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    asking.opens(vec![rated("q1")]).await;
    asking
        .save_draft(&ann(), &entries(vec![answer(1, "q1", &["Option b"], None)]))
        .await;
    let draft = Reply {
        entries: vec![
            answer(1, "q1", &["Option a"], None),
            answer(2, "q1", &["Option b"], None),
        ],
        message: Some("Soon.".to_owned()),
        run: None,
    };
    asking.save_draft(&ann(), &draft).await;
    let others = message("Mine.");
    asking.save_draft(&bob(), &others).await;
    assert_eq!(
        asking
            .count("SELECT count(*) FROM mintswarm.item_drafts WHERE identity = 'identity-ann'")
            .await,
        1
    );
    assert_eq!(asking.draft(&ann()).await, Some(draft));

    asking
        .accepted(
            &ann(),
            Reply {
                entries: vec![answer(1, "q1", &["Option a"], None)],
                message: Some("Soon.".to_owned()),
                run: None,
            },
        )
        .await;
    assert_eq!(
        asking.draft(&ann()).await,
        Some(entries(vec![answer(2, "q1", &["Option b"], None)]))
    );
    asking
        .accepted(&ann(), entries(vec![answer(2, "q1", &["Option b"], None)]))
        .await;
    assert_eq!(asking.draft(&ann()).await, None);
    assert_eq!(asking.draft(&bob()).await, Some(others));
}

#[tokio::test]
async fn a_message_goes_to_its_run() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    let steps = program(json!([{ "call": "work" }]));
    let (first, _) = asking.admit("", &steps).await;
    let (second, _) = asking.admit("b", &steps).await;
    let (ended, fence) = asking.admit("c", &steps).await;
    asking
        .plane
        .runs
        .update_run(&fence, None, Some("done"))
        .await
        .expect("the run ends");
    let run_of = async |id: Uuid| -> Option<Uuid> {
        asking
            .plane
            .admin
            .query_one(
                "SELECT run_id FROM mintswarm.steer_messages WHERE message_id = $1",
                &[&id],
            )
            .await
            .expect("the message is stored")
            .get(0)
    };

    let alone = asking.accepted(&ann(), message("First.")).await;
    let alone = alone.message.expect("a message");
    assert_eq!(alone.run, Some(first));
    assert_eq!(run_of(alone.id).await, Some(first.0));

    asking.bind(second).await;
    let with_set = asking
        .accepted(
            &ann(),
            Reply {
                entries: vec![answer(1, "q1", &["Option a"], None)],
                message: Some("Second.".to_owned()),
                run: None,
            },
        )
        .await;
    assert_eq!(with_set.message.expect("a message").run, Some(second));

    let rows = asking.rows().await;
    let refusal = asking
        .refused(
            &ann(),
            Reply {
                message: Some("Too late.".to_owned()),
                run: Some(mintswarm_domain::ids::RunId(ended.0.to_string())),
                ..Reply::default()
            },
        )
        .await;
    assert_eq!(refusal.name(), "RUN_ENDED");
    let RespondRefusal::RunEnded(live) = refusal else {
        panic!("RUN_ENDED");
    };
    let live: Vec<RunId> = live.iter().map(|run| run.run).collect();
    assert_eq!(live, [first, second]);
    assert_eq!(asking.rows().await, rows);

    let target = ReplyTarget::Pull {
        repository: "O/R".to_owned(),
        pull: PrNumber(7),
    };
    let on_pull = match asking
        .respond_on(
            &ann(),
            target,
            message("On the PR."),
            &Uuid::now_v7().to_string(),
        )
        .await
    {
        RespondOutcome::Accepted { answer, .. } => answer.message.expect("a message"),
        outcome => panic!("accepted: {outcome:?}"),
    };
    assert_eq!(on_pull.run, None);
    let row = asking
        .plane
        .admin
        .query_one(
            "SELECT issue, repository, pull, run_id FROM mintswarm.steer_messages \
             WHERE message_id = $1",
            &[&on_pull.id],
        )
        .await
        .expect("the message is stored");
    assert_eq!(row.get::<_, Option<i64>>(0), None);
    assert_eq!(row.get::<_, Option<String>>(1).as_deref(), Some("O/R"));
    assert_eq!(row.get::<_, Option<i64>>(2), Some(7));
    assert_eq!(row.get::<_, Option<Uuid>>(3), None);
}

#[tokio::test]
async fn an_emptied_item_closes_its_messages_and_drops_its_drafts() {
    let asking = Asking::new().await;
    asking
        .plane
        .queue
        .insert(vec![plane_job(2, JobKind::Release)], vec![])
        .await
        .expect("the queue answers");
    let mine = asking.accepted(&ann(), message("Mine.")).await;
    let mine = mine.message.expect("a message").id;
    let other = match asking
        .respond_on(
            &ann(),
            ReplyTarget::Issue(IssueNumber(2)),
            message("Other."),
            &Uuid::now_v7().to_string(),
        )
        .await
    {
        RespondOutcome::Accepted { answer, .. } => answer.message.expect("a message").id,
        outcome => panic!("accepted: {outcome:?}"),
    };
    asking.save_draft(&ann(), &message("Draft.")).await;
    asking.suspend().await;
    let jobs: Vec<JobId> = asking
        .plane
        .admin
        .query(
            "SELECT j.id FROM mintswarm.jobs j JOIN mintswarm.work_items w \
             ON w.id = j.work_item_id WHERE w.issue = 1",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| JobId(row.get::<_, i64>(0).to_string()))
        .collect();
    asking
        .plane
        .queue
        .delete(
            jobs,
            EndingRule {
                ending: DeletionReason::Withdrawn,
                reason: "the item was dropped".to_owned(),
                extent: Extent::Item,
            },
        )
        .await
        .expect("the queue answers");
    let closed = async |id: Uuid| -> bool {
        asking
            .plane
            .admin
            .query_one(
                "SELECT closed_at IS NOT NULL FROM mintswarm.steer_messages \
                 WHERE message_id = $1",
                &[&id],
            )
            .await
            .expect("the message is stored")
            .get(0)
    };
    assert!(closed(mine).await);
    assert!(!closed(other).await);
    assert_eq!(asking.draft(&ann()).await, None);

    // The item has gone: a message and a draft for it are refused.
    assert_eq!(
        asking.refused(&ann(), message("After.")).await,
        RespondRefusal::ItemEnded
    );
    assert_eq!(
        asking
            .save_draft_with(&ann(), None, &message("After."))
            .await,
        DraftSaved::ItemEnded
    );
}

#[tokio::test]
async fn a_draft_save_needs_the_revision_the_draft_holds() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    // An etag with no draft creates none.
    let unknown = Uuid::now_v7().hyphenated().to_string();
    assert_eq!(
        asking
            .save_draft_with(&ann(), Some(&unknown), &message("First."))
            .await,
        DraftSaved::EtagStale
    );
    assert_eq!(asking.stored_draft(&ann()).await, None);
    assert_eq!(asking.latest_revision().await, None);

    let DraftSaved::Saved(first) = asking
        .save_draft_with(&ann(), None, &message("First."))
        .await
    else {
        panic!("a new draft is saved");
    };
    assert_eq!(asking.latest_revision().await, Some(first.revision));
    assert_eq!(asking.stored_draft(&ann()).await, Some(first.clone()));

    // No etag over a draft that exists is refused.
    assert_eq!(
        asking
            .save_draft_with(&ann(), None, &message("Again."))
            .await,
        DraftSaved::EtagStale
    );
    let DraftSaved::Saved(second) = asking
        .save_draft_with(&ann(), Some(&first.etag()), &message("Second."))
        .await
    else {
        panic!("the draft is replaced");
    };
    assert!(second.revision > first.revision);
    assert_eq!(asking.latest_revision().await, Some(second.revision));

    // The first etag is stale now, and so is text that is no revision.
    for stale in [first.etag(), "not-a-revision".to_owned()] {
        assert_eq!(
            asking
                .save_draft_with(&ann(), Some(&stale), &message("Stale."))
                .await,
            DraftSaved::EtagStale
        );
    }
    assert_eq!(asking.stored_draft(&ann()).await, Some(second.clone()));
    assert_eq!(asking.latest_revision().await, Some(second.revision));
}

#[tokio::test]
async fn a_reply_that_trims_a_draft_gives_it_a_new_revision() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    asking.opens(vec![rated("q1")]).await;
    let before = asking
        .save_draft(
            &ann(),
            &entries(vec![
                answer(1, "q1", &["Option a"], None),
                answer(2, "q1", &["Option b"], None),
            ]),
        )
        .await;
    asking
        .accepted(&ann(), entries(vec![answer(1, "q1", &["Option a"], None)]))
        .await;
    let trimmed = asking.stored_draft(&ann()).await.expect("a trimmed draft");
    assert_eq!(
        trimmed.reply,
        entries(vec![answer(2, "q1", &["Option b"], None)])
    );
    assert!(trimmed.revision > before.revision);
    assert_eq!(asking.latest_revision().await, Some(trimmed.revision));
    assert_eq!(
        asking
            .save_draft_with(&ann(), Some(&before.etag()), &message("Old."))
            .await,
        DraftSaved::EtagStale
    );
    assert_eq!(asking.stored_draft(&ann()).await, Some(trimmed));
}

#[tokio::test]
async fn the_answer_marks_entries_with_no_stage_ahead() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    let none = asking.accepted(&ann(), message("Anyone?")).await;
    let none = none.message.expect("a message");
    assert_eq!(none.run, None);
    assert!(none.no_stage_ahead, "a message with no live run");

    let ahead = program(json!([{ "call": "ask" }, { "call": "work" }]));
    let (working, fence) = asking.admit("", &ahead).await;
    asking.frame(&fence, 0).await;
    let behind = program(json!([
        { "call": "work" },
        { "call": "ask" },
        { "call": "check" },
    ]));
    let (stopped, fence) = asking.admit("b", &behind).await;
    asking.frame(&fence, 1).await;

    let first = asking.accepted(&ann(), message("Work on.")).await;
    let first = first.message.expect("a message");
    assert_eq!(first.run, Some(working));
    assert!(!first.no_stage_ahead);

    let last = asking
        .accepted(
            &ann(),
            Reply {
                entries: vec![answer(1, "q1", &["Option a"], None)],
                message: Some("Too late for work.".to_owned()),
                run: Some(mintswarm_domain::ids::RunId(stopped.0.to_string())),
            },
        )
        .await;
    let marked = last.message.expect("a message");
    assert_eq!(marked.run, Some(stopped));
    assert!(marked.no_stage_ahead);
    assert!(last.sets.iter().all(|set| !set.no_stage_ahead));
}

#[tokio::test]
async fn investigate_ends_a_set() {
    let asking = Asking::new().await;
    asking.opens(vec![must_decide("q1")]).await;
    asking.suspend().await;
    let [(interaction, job)] = asking.answers().await.try_into().expect("one set");
    let investigate = ReplyEntry::Investigate {
        set: 1,
        text: Some("Look again.".to_owned()),
    };

    let refusal = asking
        .refused(
            &ann(),
            entries(vec![
                investigate.clone(),
                answer(1, "q1", &["Option a"], None),
            ]),
        )
        .await;
    assert_eq!(
        refusal,
        RespondRefusal::Invalid(vec![ReplyFault::at(
            Reference::Set(1),
            FaultKind::InvestigateWithAnswers
        )])
    );

    let answer = asking.accepted(&ann(), entries(vec![investigate])).await;
    assert_eq!(answer.sets[0].outcome, SetOutcome::Investigate);
    assert_eq!(
        asking.outcome(interaction).await,
        Some((
            "answered".to_owned(),
            Some("investigate".to_owned()),
            json!({ "text": "Look again." })
        ))
    );
    assert!(!asking.live(&job).await);
    assert_eq!(asking.blockers(&asking.job()).await, 0);
}

#[tokio::test]
async fn a_blocked_set_is_not_answerable() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    let [(interaction, job)] = asking.answers().await.try_into().expect("one set");
    let ids = asking
        .plane
        .queue
        .insert(vec![plane_job(1, JobKind::Prepare)], vec![])
        .await
        .expect("the queue answers");
    asking
        .plane
        .queue
        .link(Edge {
            blocked: job.clone(),
            blocker: ids[0].clone(),
            reason: BlockReason::Pipeline,
        })
        .await
        .expect("the queue answers");
    let refusal = asking
        .refused(&ann(), entries(vec![answer(1, "q1", &["Option a"], None)]))
        .await;
    assert_eq!(refusal.name(), "NOT_ANSWERABLE");
    assert_eq!(asking.outcome(interaction).await, None);
    assert!(asking.live(&job).await);
}

#[tokio::test]
async fn an_answer_to_a_yielded_run_resumes_after_the_other_run() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    asking.opens(vec![rated("q1")]).await;
    let sets = asking.answers().await;
    let steps = program(json!([{ "call": "work" }]));
    let (first, fence) = asking.admit("", &steps).await;
    asking.bind(first).await;

    let owned = asking
        .accepted(&ann(), entries(vec![answer(1, "q1", &["Option a"], None)]))
        .await;
    assert_eq!(owned.sets[0].resumes_after, None, "the run holds the item");

    asking
        .plane
        .runs
        .release(&fence)
        .await
        .expect("the ownership is released");
    let (other, _) = asking.admit("", &steps).await;
    let yielded = asking
        .accepted(&ann(), entries(vec![answer(2, "q1", &["Option b"], None)]))
        .await;
    assert_eq!(yielded.sets[0].reference, Reference::Set(2));
    assert_eq!(yielded.sets[0].resumes_after, Some(other));
    assert!(asking.outcome(sets[1].0).await.is_some());
    assert!(!asking.live(&sets[1].1).await);
}

#[tokio::test]
async fn a_blank_message_counts_as_none() {
    let asking = Asking::new().await;
    asking.opens(vec![rated("q1")]).await;
    let rows = asking.rows().await;
    for blank in ["", "  "] {
        let refusal = asking
            .refused(
                &ann(),
                Reply {
                    message: Some(blank.to_owned()),
                    ..Reply::default()
                },
            )
            .await;
        assert_eq!(
            refusal,
            RespondRefusal::Invalid(vec![ReplyFault {
                reference: None,
                kind: FaultKind::EmptyReply
            }]),
            "{blank:?}"
        );
        assert_eq!(asking.rows().await, rows);
    }
    let answer = asking
        .accepted(
            &ann(),
            Reply {
                entries: vec![answer(1, "q1", &["Option a"], None)],
                message: Some("  ".to_owned()),
                run: None,
            },
        )
        .await;
    assert_eq!(answer.message, None);
    assert_eq!(
        asking
            .count("SELECT count(*) FROM mintswarm.steer_messages")
            .await,
        0
    );
}
