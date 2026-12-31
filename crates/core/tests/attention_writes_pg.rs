//! `AttentionService`'s writes end to end: `Respond`, `SaveDraft` and `AnswerPermission` over
//! question sets and permission requests opened through the runner link, each with its action
//! record in the transaction of its effect and its replay; the draft's etag, the revision it
//! holds, which never repeats; and `ListDrafts`.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::attention::{
    ANSWER_PERMISSION_RPC, AttentionService, RESPOND_RPC, SAVE_DRAFT_RPC,
};
use mintswarm_core::blob::{BlobStore, PgBlobs};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::runner_link::{ClaimAnswer, LinkSettings, PermissionReply, RunnerLink};
use mintswarm_core::runs::{NewRun, OwnerKey, PgRuns, RunId, SubjectKind, TriggerKind};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::policy::{pin_policy, policy};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{
    AttemptId, Fence, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId,
};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::pipeline::load::{
    CompiledProgram, DocumentSet, LoadContext, LoadInput, compile,
};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings};
use mintswarm_proto::job::v1::{
    Executor, JobKind, PermissionDecision, PermissionRequest, ShellCommand, ShellCommands,
    WorkItemKind, permission_acknowledgement, permission_request,
};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    Harness, Heartbeat, Hello, Question, QuestionKind, QuestionOption, QuestionRecommendation,
    QuestionSetRequest, QuestionShape, RunnerMode, RunnerState, StageJob,
    question_set_acknowledgement,
};
use prost::Message;
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;
use uuid::{Builder, Uuid};

const PROJECT: &str = "p";
/// A second project, which holds no interaction.
const OTHER: &str = "q";
const RUNNER: &str = "r";
const LEASE: Duration = Duration::from_secs(60);
const PLAN: &str = "plan";
const CLIENT: &str = "console-mcp";

struct World {
    /// Kept so the database outlives the plane's connections.
    _db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
    link: RunnerLink,
    blobs: PgBlobs,
    runs: PgRuns,
    service: AttentionService,
    stage: StageJob,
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

/// A fresh session or request id.
fn fresh() -> String {
    Uuid::now_v7().to_string()
}

/// `message` with the client header.
fn request<T>(message: T) -> Request<T> {
    let mut request = Request::new(message);
    request
        .metadata_mut()
        .insert("x-mintswarm-client", CLIENT.parse().expect("a value"));
    request
}

/// A UUIDv7 dated an hour after the wall clock, which a fresh one does not sort after.
fn future_id() -> Uuid {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after the epoch");
    let millis = u64::try_from(since.as_millis()).expect("millis fit");
    Builder::from_unix_timestamp_millis(millis + 3_600_000, &[0x5a; 10]).into_uuid()
}

fn reason(status: &Status) -> String {
    status
        .get_details_error_info()
        .map(|info| info.reason)
        .unwrap_or_default()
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

/// An answer to question `q1` of set `set` by `label`.
fn answer(set: u64, label: &str) -> pb::ReplyEntry {
    pb::ReplyEntry {
        set,
        kind: Some(pb::reply_entry::Kind::Answer(pb::ReplyAnswer {
            question: "q1".to_owned(),
            labels: vec![label.to_owned()],
            text: None,
        })),
    }
}

fn entries(entries: Vec<pb::ReplyEntry>) -> pb::Reply {
    pb::Reply {
        entries,
        ..pb::Reply::default()
    }
}

fn message(body: &str) -> pb::Reply {
    pb::Reply {
        message: Some(body.to_owned()),
        ..pb::Reply::default()
    }
}

/// A program of one pipeline `p` running one agent call.
fn program() -> CompiledProgram {
    const FILE: &str = "pipelines/a.yaml";
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": { "work": { "impl": { "kind": "agent", "agent": "g" } } },
        "pipelines": {
            "p": {
                "trigger": { "issue": { "type": "Task" } },
                "state": "implementing",
                "calls": [{ "call": "work" }],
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
    compile(input, &LoadContext::default()).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

/// A migrated database holding [`PROJECT`], tracked in `O/R` with issue 1, and [`OTHER`], with
/// [`RUNNER`] connected and a plan job on issue 1 leased to it, its item pinned under a policy of
/// the plan agent, beside the item's live `release`.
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
             VALUES ('{PROJECT}', 'o/r', 1, 'full', 'open', 'ann', 1); \
             INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
             VALUES ('{OTHER}', '{OTHER}', 1, 1);"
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
    let ids = queue
        .insert(vec![stage_job, plane_job(1, JobKind::Release)], vec![])
        .await
        .expect("the queue answers");
    let row = admin
        .query_one(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() \
             WHERE id = $1 RETURNING work_item_id",
            &[&key(&ids[0]), &RUNNER],
        )
        .await
        .expect("the test database answers");
    pin_policy(&admin, row.get(0), &policy(&[PLAN], &[])).await;
    let stage = match link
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
    World {
        _db: db,
        service: AttentionService::new(queue.clone(), ProjectAdmission::default()),
        runs: PgRuns::new(queue.clone()),
        blobs: PgBlobs::new(pool),
        queue,
        admin,
        link,
        stage,
    }
}

impl World {
    /// Opens a set of one rated question `q1`.
    async fn opens(&self) {
        let request = QuestionSetRequest {
            request_id: fresh(),
            job_id: self.stage.job_id.clone(),
            attempt_id: self.stage.attempt_id.clone(),
            lease_epoch: 1,
            agent: PLAN.to_owned(),
            questions: vec![rated("q1")],
        };
        let acknowledgement = self
            .link
            .question_set_request(&runner(), &request)
            .await
            .expect("the request is answered");
        assert!(
            matches!(
                acknowledgement.result,
                Some(question_set_acknowledgement::Result::Opened(_))
            ),
            "{acknowledgement:?}"
        );
    }

    /// Opens a permission request of the plan agent for `argv`, and gives its interaction id.
    async fn asks(&self, argv: &[&str]) -> String {
        let text = argv.join(" ");
        let request = PermissionRequest {
            request_id: fresh(),
            job_id: self.stage.job_id.clone(),
            attempt_id: self.stage.attempt_id.clone(),
            lease_epoch: 1,
            agent: PLAN.to_owned(),
            command_sha256: sha256_hex(text.as_bytes()),
            suggestion: Some(text),
            trace: "no rule".to_owned(),
            command: Some(permission_request::Command::Commands(ShellCommands {
                commands: vec![ShellCommand {
                    argv: argv.iter().map(|word| (*word).to_owned()).collect(),
                    ..ShellCommand::default()
                }],
            })),
            ..PermissionRequest::default()
        };
        match self
            .link
            .permission_request(&runner(), &request)
            .await
            .expect("the request is answered")
        {
            PermissionReply::Acknowledged(ack) => match ack.result {
                Some(permission_acknowledgement::Result::JobOpened(opened)) => {
                    opened.interaction_id
                }
                result => panic!("an interaction: {result:?}"),
            },
            reply => panic!("an acknowledgement: {reply:?}"),
        }
    }

    /// Admits a run of issue 1 under ownership group `group`.
    async fn admit(&self, group: &str) -> RunId {
        let program = program();
        let bytes = program.canonical_bytes();
        let sha256 = sha256_hex(&bytes);
        self.blobs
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
        self.runs
            .admit(&run, &owner, None)
            .await
            .expect("the runs answer")
            .expect("the key is free")
            .0
    }

    /// `Respond` on issue 1.
    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        reply: pb::Reply,
    ) -> Result<pb::RespondResponse, Status> {
        self.service
            .respond(request(pb::RespondRequest {
                project: PROJECT.to_owned(),
                number: 1,
                owner: String::new(),
                repo: String::new(),
                session: session.to_owned(),
                request_id: request_id.to_owned(),
                reply: Some(reply),
            }))
            .await
            .map(tonic::Response::into_inner)
    }

    /// `SaveDraft` on `issue`.
    async fn save_on(
        &self,
        issue: u64,
        session: &str,
        request_id: &str,
        etag: &str,
        reply: pb::Reply,
    ) -> Result<pb::ItemDraft, Status> {
        self.service
            .save_draft(request(pb::SaveDraftRequest {
                project: PROJECT.to_owned(),
                number: issue,
                session: session.to_owned(),
                request_id: request_id.to_owned(),
                etag: etag.to_owned(),
                reply: Some(reply),
            }))
            .await
            .map(tonic::Response::into_inner)
    }

    /// `SaveDraft` on issue 1 under a fresh request id.
    async fn save(
        &self,
        session: &str,
        etag: &str,
        reply: pb::Reply,
    ) -> Result<pb::ItemDraft, Status> {
        self.save_on(1, session, &fresh(), etag, reply).await
    }

    /// `ListDrafts` of `session`.
    async fn list(
        &self,
        session: &str,
        page_size: i32,
        page_token: &str,
    ) -> pb::ListDraftsResponse {
        self.service
            .list_drafts(request(pb::ListDraftsRequest {
                project: PROJECT.to_owned(),
                session: session.to_owned(),
                page_size,
                page_token: page_token.to_owned(),
            }))
            .await
            .expect("the drafts are listed")
            .into_inner()
    }

    /// The draft of `session` for issue 1, as `ListDrafts` serves it.
    async fn draft(&self, session: &str) -> Option<pb::ItemDraft> {
        self.list(session, 0, "")
            .await
            .drafts
            .into_iter()
            .find(|draft| draft.number == 1)
    }

    /// `AnswerPermission` under `project` with an allow.
    async fn allow(
        &self,
        project: &str,
        session: &str,
        request_id: &str,
        interaction: &str,
        subject_sha256: &str,
    ) -> Result<pb::AnswerPermissionResponse, Status> {
        self.service
            .answer_permission(request(pb::AnswerPermissionRequest {
                project: project.to_owned(),
                interaction: interaction.to_owned(),
                subject_sha256: subject_sha256.to_owned(),
                session: session.to_owned(),
                request_id: request_id.to_owned(),
                decision: PermissionDecision::Allow as i32,
                message: None,
                prefix: Vec::new(),
            }))
            .await
            .map(tonic::Response::into_inner)
    }

    /// The digest `GetItemAttention` serves for the entry of `interaction` on issue 1.
    async fn served_digest(&self, interaction: &str) -> String {
        self.service
            .get_item_attention(Request::new(pb::GetItemAttentionRequest {
                project: PROJECT.to_owned(),
                number: 1,
            }))
            .await
            .expect("the item is read")
            .into_inner()
            .entries
            .into_iter()
            .find(|entry| entry.interaction == interaction)
            .expect("the entry is served")
            .subject_sha256
    }

    async fn count(&self, sql: &str) -> i64 {
        self.admin
            .query_one(sql, &[])
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// The action rows: identity, client, request id, RPC, target and time, in order of id.
    async fn actions(&self) -> Vec<(String, Option<String>, String, String, String, SystemTime)> {
        self.admin
            .query(
                "SELECT identity, client, request_id, rpc, target, recorded_at \
                 FROM mintswarm.actions ORDER BY id",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| {
                (
                    row.get(0),
                    row.get(1),
                    row.get(2),
                    row.get(3),
                    row.get(4),
                    row.get(5),
                )
            })
            .collect()
    }

    /// The highest draft revision issued.
    async fn latest(&self) -> Option<Uuid> {
        self.admin
            .query_one("SELECT latest FROM mintswarm.item_draft_revision", &[])
            .await
            .expect("the high-water row reads")
            .get(0)
    }

    /// Whether the interaction `interaction` has an outcome.
    async fn ended(&self, interaction: &str) -> bool {
        let id = Uuid::parse_str(interaction).expect("a UUID");
        self.admin
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM mintswarm.interaction_outcomes \
                 WHERE interaction_id = $1)",
                &[&id],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// The `answer` interaction of the first question set.
    async fn first_set(&self) -> String {
        let id: Uuid = self
            .admin
            .query_one(
                "SELECT i.interaction_id FROM mintswarm.interactions i \
                 JOIN mintswarm.asks a ON a.ask_id = i.ask_id \
                 WHERE i.kind = 'INTERACTION_KIND_ANSWER' ORDER BY a.ask_id LIMIT 1",
                &[],
            )
            .await
            .expect("the test database answers")
            .get(0);
        id.to_string()
    }

    /// Deletes every job of issue 1, so its work item goes with its drafts, then gives issue 1
    /// a work item again.
    async fn empty_and_recreate_item(&self) {
        let fence = Fence {
            attempt: AttemptId(self.stage.attempt_id.clone()),
            lease_epoch: LeaseEpoch(1),
        };
        self.queue
            .suspend(fence, json!({}), None)
            .await
            .expect("the queue answers");
        let jobs: Vec<JobId> = self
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
        self.queue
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
        assert_eq!(
            self.count("SELECT count(*) FROM mintswarm.work_items WHERE issue = 1")
                .await,
            0
        );
        self.queue
            .insert(vec![plane_job(1, JobKind::Release)], vec![])
            .await
            .expect("the queue answers");
    }

    /// Sets the revision of every draft and the highest issued revision to `revision`.
    async fn force_revision(&self, revision: Uuid) {
        self.admin
            .execute(
                "UPDATE mintswarm.item_drafts SET revision = $1",
                &[&revision],
            )
            .await
            .expect("the test database answers");
        self.admin
            .execute(
                "UPDATE mintswarm.item_draft_revision SET latest = $1",
                &[&revision],
            )
            .await
            .expect("the test database answers");
    }
}

/// The revision an etag names.
fn revision(draft: &pb::ItemDraft) -> Uuid {
    Uuid::parse_str(&draft.etag).expect("an etag is a revision")
}

#[tokio::test]
async fn each_write_records_one_action_in_the_transaction_of_its_effect() {
    let world = world().await;
    world.opens().await;
    let interaction = world.asks(&["git", "status"]).await;
    let session = fresh();
    let identity = format!("session:{session}");

    let respond_id = fresh();
    let responded = world
        .respond(
            &session,
            &respond_id,
            pb::Reply {
                message: Some("Thanks.".to_owned()),
                ..entries(vec![answer(1, "Option a")])
            },
        )
        .await
        .expect("the reply is accepted");
    assert_eq!(responded.sets.len(), 1);
    assert_eq!(responded.sets[0].reference, "s1");
    assert!(responded.message.is_some());

    let save_id = fresh();
    let draft = world
        .save_on(1, &session, &save_id, "", message("Later."))
        .await
        .expect("the draft is saved");

    let digest = world.served_digest(&interaction).await;
    let answer_id = fresh();
    let answered = world
        .allow(PROJECT, &session, &answer_id, &interaction, &digest)
        .await
        .expect("the answer is accepted");
    assert!(!answered.rule_id.is_empty());
    assert_eq!(
        answered.answer.expect("an answer").decision,
        PermissionDecision::Allow as i32
    );

    let actions = world.actions().await;
    let expected = [
        (respond_id, RESPOND_RPC, "projects/p/items/1".to_owned()),
        (save_id, SAVE_DRAFT_RPC, "projects/p/items/1".to_owned()),
        (
            answer_id,
            ANSWER_PERMISSION_RPC,
            format!("projects/p/interactions/{interaction}"),
        ),
    ];
    assert_eq!(actions.len(), expected.len(), "{actions:?}");
    for (action, (request_id, rpc, target)) in actions.iter().zip(&expected) {
        assert_eq!(action.0, identity);
        assert_eq!(action.1.as_deref(), Some(CLIENT));
        assert_eq!(&action.2, request_id);
        assert_eq!(action.3, *rpc);
        assert_eq!(&action.4, target);
    }
    // Each row carries the clock its effect was stamped with.
    let admin = &world.admin;
    let stamp = async |sql: &'static str| {
        admin
            .query_one(sql, &[])
            .await
            .expect("the test database answers")
            .get::<_, SystemTime>(0)
    };
    assert_eq!(
        actions[0].5,
        stamp("SELECT created_at FROM mintswarm.steer_messages").await
    );
    assert_eq!(
        actions[1].5,
        stamp("SELECT updated_at FROM mintswarm.item_drafts").await
    );
    assert_eq!(
        actions[2].5,
        stamp("SELECT created_at FROM mintswarm.item_permission_rules").await
    );
    assert_eq!(
        draft.etag,
        world.latest().await.expect("a revision").to_string()
    );
}

#[tokio::test]
async fn a_refused_write_leaves_neither_its_effect_nor_its_action() {
    let world = world().await;
    world.opens().await;
    let interaction = world.asks(&["git", "status"]).await;
    let live = world.admit("").await;
    let session = fresh();
    let draft = world
        .save(&session, "", message("Kept."))
        .await
        .expect("the draft is saved");
    let rows = async || {
        [
            world.count("SELECT count(*) FROM mintswarm.actions").await,
            world
                .count("SELECT count(*) FROM mintswarm.steer_messages")
                .await,
            world
                .count("SELECT count(*) FROM mintswarm.interaction_outcomes")
                .await,
            world
                .count("SELECT count(*) FROM mintswarm.item_permission_rules")
                .await,
        ]
    };
    let before = rows().await;
    let latest = world.latest().await;

    // A run that is no live run of the item.
    let status = world
        .respond(
            &session,
            &fresh(),
            pb::Reply {
                message: Some("For a gone run.".to_owned()),
                run: fresh(),
                ..entries(vec![answer(1, "Option a")])
            },
        )
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(reason(&status), "RUN_ENDED");
    let decoded = tonic_types::pb::Status::decode(status.details()).expect("a Status");
    let detail = decoded
        .details
        .iter()
        .find(|any| {
            any.type_url
                .ends_with("mintswarm.control.v1.RespondRefusalDetail")
        })
        .expect("a RespondRefusalDetail");
    let detail = pb::RespondRefusalDetail::decode(&detail.value[..]).expect("the detail");
    assert_eq!(
        detail
            .live_runs
            .iter()
            .map(|run| run.run.clone())
            .collect::<Vec<_>>(),
        [live.0.to_string()]
    );
    // A run that is not a UUID.
    let status = world
        .respond(
            &session,
            &fresh(),
            pb::Reply {
                message: Some("For no run.".to_owned()),
                run: "not-a-run".to_owned(),
                ..pb::Reply::default()
            },
        )
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(reason(&status), "REQUEST_INVALID");

    // A stale etag.
    let status = world
        .save(&session, &fresh(), message("Stale."))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(reason(&status), "ETAG_STALE");

    // A stale digest, then another project's interaction.
    let status = world
        .allow(PROJECT, &session, &fresh(), &interaction, &"0".repeat(64))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(reason(&status), "STALE_SUBJECT");
    let digest = world.served_digest(&interaction).await;
    let status = world
        .allow(OTHER, &session, &fresh(), &interaction, &digest)
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::NotFound);
    assert_eq!(reason(&status), "INTERACTION_NOT_FOUND");

    assert_eq!(rows().await, before);
    assert_eq!(world.latest().await, latest);
    assert_eq!(world.draft(&session).await, Some(draft));
    assert!(!world.ended(&interaction).await);
    assert!(!world.ended(&world.first_set().await).await);

    // The digest the entry serves is taken.
    world
        .allow(PROJECT, &session, &fresh(), &interaction, &digest)
        .await
        .expect("the answer is accepted");
    assert!(world.ended(&interaction).await);
}

#[tokio::test]
async fn a_reply_with_answers_alone_and_a_gone_run_is_run_ended_and_changes_nothing() {
    let world = world().await;
    world.opens().await;
    let live = world.admit("").await;
    let session = fresh();
    let rows = async || {
        [
            world.count("SELECT count(*) FROM mintswarm.actions").await,
            world
                .count("SELECT count(*) FROM mintswarm.steer_messages")
                .await,
            world
                .count("SELECT count(*) FROM mintswarm.interaction_outcomes")
                .await,
        ]
    };
    let before = rows().await;

    let status = world
        .respond(
            &session,
            &fresh(),
            pb::Reply {
                run: fresh(),
                ..entries(vec![answer(1, "Option a")])
            },
        )
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(reason(&status), "RUN_ENDED");
    assert_eq!(rows().await, before);
    assert!(!world.ended(&world.first_set().await).await);

    // The same answers for the live run are taken.
    world
        .respond(
            &session,
            &fresh(),
            pb::Reply {
                run: live.0.to_string(),
                ..entries(vec![answer(1, "Option a")])
            },
        )
        .await
        .expect("the reply is accepted");
    assert!(world.ended(&world.first_set().await).await);
}

#[tokio::test]
async fn a_repeated_request_id_gets_the_first_answer_and_changes_nothing_more() {
    let world = world().await;
    world.opens().await;
    let interaction = world.asks(&["git", "status"]).await;
    let session = fresh();

    let respond_id = fresh();
    let reply = pb::Reply {
        message: Some("Once.".to_owned()),
        ..entries(vec![answer(1, "Option a")])
    };
    let first = world
        .respond(&session, &respond_id, reply.clone())
        .await
        .expect("the reply is accepted");
    let again = world
        .respond(&session, &respond_id, reply)
        .await
        .expect("the replay answers");
    assert_eq!(again, first);
    assert_eq!(
        world
            .count("SELECT count(*) FROM mintswarm.steer_messages")
            .await,
        1
    );

    let save_id = fresh();
    let saved = world
        .save_on(1, &session, &save_id, "", message("Draft."))
        .await
        .expect("the draft is saved");
    let latest = world.latest().await;
    // The replay answers before the etag is checked, so a stale one still gets the first draft.
    let replayed = world
        .save_on(1, &session, &save_id, &fresh(), message("Other."))
        .await
        .expect("the replay answers");
    assert_eq!(replayed, saved);
    assert_eq!(world.latest().await, latest);
    assert_eq!(world.draft(&session).await, Some(saved));

    let digest = world.served_digest(&interaction).await;
    let answer_id = fresh();
    let answered = world
        .allow(PROJECT, &session, &answer_id, &interaction, &digest)
        .await
        .expect("the answer is accepted");
    let rules = world
        .count("SELECT count(*) FROM mintswarm.item_permission_rules")
        .await;
    let replayed = world
        .allow(PROJECT, &session, &answer_id, &interaction, &digest)
        .await
        .expect("the replay answers");
    assert_eq!(replayed, answered);
    assert_eq!(
        world
            .count("SELECT count(*) FROM mintswarm.item_permission_rules")
            .await,
        rules
    );
    assert_eq!(
        world.count("SELECT count(*) FROM mintswarm.actions").await,
        3
    );
}

#[tokio::test]
async fn a_save_with_a_stale_etag_is_aborted_and_leaves_the_draft() {
    let world = world().await;
    let session = fresh();
    let first = world
        .save(&session, "", message("One."))
        .await
        .expect("the draft is created");
    let second = world
        .save(&session, &first.etag, message("Two."))
        .await
        .expect("the draft is replaced");
    assert_ne!(second.etag, first.etag);
    let status = world
        .save(&session, &first.etag, message("Three."))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(reason(&status), "ETAG_STALE");
    assert_eq!(world.draft(&session).await, Some(second.clone()));
    assert_eq!(world.latest().await, Some(revision(&second)));
}

#[tokio::test]
async fn a_save_without_an_etag_over_a_draft_or_with_one_and_none_is_aborted() {
    let world = world().await;
    let session = fresh();
    let status = world
        .save(&session, &fresh(), message("None yet."))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(reason(&status), "ETAG_STALE");
    assert_eq!(world.draft(&session).await, None);
    assert_eq!(world.latest().await, None);

    let draft = world
        .save(&session, "", message("First."))
        .await
        .expect("the draft is created");
    let status = world
        .save(&session, "", message("Over it."))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(reason(&status), "ETAG_STALE");
    assert_eq!(world.draft(&session).await, Some(draft.clone()));
    assert_eq!(world.latest().await, Some(revision(&draft)));
}

#[tokio::test]
async fn list_drafts_pages_the_sessions_drafts_by_issue_with_their_etags() {
    let world = world().await;
    world
        .queue
        .insert(
            vec![
                plane_job(2, JobKind::Release),
                plane_job(3, JobKind::Release),
            ],
            vec![],
        )
        .await
        .expect("the queue answers");
    let session = fresh();
    let mut saved = Vec::new();
    for issue in [3, 1, 2] {
        saved.push(
            world
                .save_on(
                    issue,
                    &session,
                    &fresh(),
                    "",
                    message(&format!("On {issue}.")),
                )
                .await
                .expect("the draft is saved"),
        );
    }
    saved.sort_by_key(|draft| draft.number);
    let other = fresh();
    world
        .save_on(2, &other, &fresh(), "", message("Not yours."))
        .await
        .expect("another session's draft is saved");

    let all = world.list(&session, 0, "").await;
    assert_eq!(all.drafts, saved);
    assert!(all.next_page_token.is_empty());
    let first = world.list(&session, 2, "").await;
    assert_eq!(first.drafts, saved[..2]);
    assert!(!first.next_page_token.is_empty());
    let second = world.list(&session, 2, &first.next_page_token).await;
    assert_eq!(second.drafts, saved[2..]);
    assert!(second.next_page_token.is_empty());
    // Another session's token reads nothing of this one.
    let status = world
        .service
        .list_drafts(request(pb::ListDraftsRequest {
            project: PROJECT.to_owned(),
            session: other,
            page_size: 2,
            page_token: first.next_page_token,
        }))
        .await
        .expect_err("refused");
    assert_eq!(reason(&status), "PAGE_TOKEN_INVALID");
}

#[tokio::test]
async fn a_new_draft_never_carries_a_deleted_drafts_etag() {
    let world = world().await;
    world.opens().await;
    let session = fresh();

    // Deleted by a reply that sends it whole.
    world
        .save(&session, "", entries(vec![answer(1, "Option a")]))
        .await
        .expect("the draft is saved");
    let ahead = future_id();
    world.force_revision(ahead).await;
    world
        .respond(&session, &fresh(), entries(vec![answer(1, "Option a")]))
        .await
        .expect("the reply is accepted");
    assert_eq!(world.draft(&session).await, None);
    assert_eq!(world.latest().await, Some(ahead));
    let after = world
        .save(&session, "", message("Again."))
        .await
        .expect("a new draft is saved");
    assert!(revision(&after) > ahead, "{} after {ahead}", after.etag);
    assert_eq!(world.latest().await, Some(revision(&after)));

    // Deleted with its work item.
    let ahead = future_id();
    let ahead = if ahead > revision(&after) {
        ahead
    } else {
        revision(&after)
    };
    world.force_revision(ahead).await;
    world.empty_and_recreate_item().await;
    assert_eq!(world.draft(&session).await, None);
    assert_eq!(world.latest().await, Some(ahead));
    let recreated = world
        .save(&session, "", message("Once more."))
        .await
        .expect("a new draft is saved");
    assert!(revision(&recreated) > ahead);
    assert_eq!(world.latest().await, Some(revision(&recreated)));

    // Every save raises the row, and none lowers it.
    let mut last = recreated;
    for step in 0..3 {
        let next = world
            .save(&session, &last.etag, message(&format!("Step {step}.")))
            .await
            .expect("the draft is replaced");
        assert!(revision(&next) > revision(&last));
        assert_eq!(world.latest().await, Some(revision(&next)));
        last = next;
    }
}

#[tokio::test]
async fn a_reply_that_trims_the_draft_gives_it_a_new_etag() {
    let world = world().await;
    world.opens().await;
    world.opens().await;
    let session = fresh();
    let before = world
        .save(
            &session,
            "",
            entries(vec![answer(1, "Option a"), answer(2, "Option b")]),
        )
        .await
        .expect("the draft is saved");
    world
        .respond(&session, &fresh(), entries(vec![answer(1, "Option a")]))
        .await
        .expect("the reply is accepted");
    let trimmed = world.draft(&session).await.expect("a trimmed draft");
    assert_eq!(trimmed.reply, Some(entries(vec![answer(2, "Option b")])));
    assert_ne!(trimmed.etag, before.etag);
    assert!(revision(&trimmed) > revision(&before));
    let status = world
        .save(&session, &before.etag, message("Old."))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(reason(&status), "ETAG_STALE");
    assert_eq!(world.draft(&session).await, Some(trimmed.clone()));

    // Sent whole, the draft is deleted, and its etag creates none.
    world
        .respond(&session, &fresh(), entries(vec![answer(2, "Option b")]))
        .await
        .expect("the reply is accepted");
    assert_eq!(world.draft(&session).await, None);
    let status = world
        .save(&session, &trimmed.etag, message("Gone."))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::Aborted);
    assert_eq!(world.draft(&session).await, None);
}
