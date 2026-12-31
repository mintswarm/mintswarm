//! The plane's side of a runner's question sets, end to end through the runner link: what a
//! valid set opens, its acknowledgement and short reference, a resend, and the refusals.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::runner_link::{ClaimAnswer, LinkSettings, RunnerLink};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::policy::{pin_policy, policy};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::projection::ESCALATED;
use mintswarm_proto::check::question_set_violations;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::projection::{ItemJobs, ItemView, JobView, project};
use mintswarm_proto::job::queue::{
    Edge, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    Harness, Heartbeat, Hello, Question, QuestionKind, QuestionOption, QuestionRecommendation,
    QuestionSetAcknowledgement, QuestionSetOpened, QuestionSetRefusal, QuestionSetRefused,
    QuestionSetRequest, QuestionShape, RunnerMode, RunnerState, StageJob,
    question_set_acknowledgement,
};
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const LEASE: Duration = Duration::from_secs(60);
const PLAN: &str = "plan";
const OWNER: &str = "ann";

const ANSWER: &str = "INTERACTION_KIND_ANSWER";
const ASSUMPTION: &str = "INTERACTION_KIND_ASSUMPTION";

struct Plane {
    /// Kept so the database outlives the plane's connections.
    _db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
    link: RunnerLink,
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
    let queue = PgJobQueue::new(pool);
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
    Plane {
        _db: db,
        queue,
        admin,
        link,
    }
}

fn item() -> NewWorkItem {
    NewWorkItem {
        project: project_id(),
        issue: IssueNumber(1),
        kind: WorkItemKind::Implementation,
        parent: None,
    }
}

/// The plane with a leased plan job on issue 1, its item pinned, and the item's live `release`.
struct Asking {
    plane: Plane,
    stage: StageJob,
    release: JobId,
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
            scope: NewJobScope::Item(item()),
            kind: Kind::Job(JobKind::Plan),
            executor: Executor::Runner,
            requirements: json!({"work": {"kind": "stage", "stage": PLAN}}),
            payload: json!({ "work": work }),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let release = NewJob {
            scope: NewJobScope::Item(item()),
            kind: Kind::Job(JobKind::Release),
            executor: Executor::Plane,
            requirements: json!({}),
            payload: json!({}),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let ids = plane
            .queue
            .insert(vec![stage_job, release], vec![])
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
        Self {
            plane,
            stage,
            release: ids[1].clone(),
        }
    }

    fn job(&self) -> JobId {
        JobId(self.stage.job_id.clone())
    }

    /// A request of `questions` under the stage's fence and a fresh request id.
    fn request(&self, questions: Vec<Question>) -> QuestionSetRequest {
        QuestionSetRequest {
            request_id: Uuid::now_v7().to_string(),
            job_id: self.stage.job_id.clone(),
            attempt_id: self.stage.attempt_id.clone(),
            lease_epoch: 1,
            agent: PLAN.to_owned(),
            questions,
        }
    }

    async fn send(&self, request: &QuestionSetRequest) -> QuestionSetAcknowledgement {
        self.plane
            .link
            .question_set_request(&runner(), request)
            .await
            .expect("the request is answered")
    }

    /// Sends `request` and expects it opened.
    async fn opens(&self, request: &QuestionSetRequest) -> QuestionSetOpened {
        let acknowledgement = self.send(request).await;
        assert_eq!(acknowledgement.request_id, request.request_id);
        match acknowledgement.result {
            Some(question_set_acknowledgement::Result::Opened(opened)) => opened,
            result => panic!("an opened set: {result:?}"),
        }
    }

    /// Sends `request` and expects it refused.
    async fn refuses(&self, request: &QuestionSetRequest) -> QuestionSetRefused {
        let acknowledgement = self.send(request).await;
        assert_eq!(acknowledgement.request_id, request.request_id);
        match acknowledgement.result {
            Some(question_set_acknowledgement::Result::Refused(refused)) => refused,
            result => panic!("a refusal: {result:?}"),
        }
    }

    /// How many rows `asks`, `interactions` and `jobs` hold.
    async fn rows(&self) -> (i64, i64, i64) {
        let row = self
            .plane
            .admin
            .query_one(
                "SELECT (SELECT count(*) FROM mintswarm.asks), \
                        (SELECT count(*) FROM mintswarm.interactions), \
                        (SELECT count(*) FROM mintswarm.jobs)",
                &[],
            )
            .await
            .expect("the test database answers");
        (row.get(0), row.get(1), row.get(2))
    }

    /// The live jobs of `kind`, in order of id.
    async fn jobs_of(&self, kind: &str) -> Vec<JobId> {
        self.plane
            .admin
            .query(
                "SELECT id FROM mintswarm.jobs WHERE kind = $1 ORDER BY id",
                &[&kind],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| JobId(row.get::<_, i64>(0).to_string()))
            .collect()
    }

    /// The blockers of `job`, in order of id.
    async fn blockers_of(&self, job: &JobId) -> Vec<JobId> {
        self.edges("blocked_id", "blocker_id", job).await
    }

    /// The jobs `job` blocks, in order of id.
    async fn blocked_by(&self, job: &JobId) -> Vec<JobId> {
        self.edges("blocker_id", "blocked_id", job).await
    }

    async fn edges(&self, at: &str, other: &str, job: &JobId) -> Vec<JobId> {
        self.plane
            .admin
            .query(
                &format!(
                    "SELECT {other} FROM mintswarm.job_blocks WHERE {at} = $1 ORDER BY {other}"
                ),
                &[&key(job)],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| JobId(row.get::<_, i64>(0).to_string()))
            .collect()
    }

    /// The ask, question and assigned logins of the record of `job`.
    async fn record_of(&self, job: &JobId) -> (Option<Uuid>, Option<String>, Vec<String>) {
        let row = self
            .plane
            .admin
            .query_one(
                "SELECT ask_id, question_id, assigned_logins FROM mintswarm.interactions \
                 WHERE job_id = $1",
                &[&key(job)],
            )
            .await
            .expect("the job has a record");
        (row.get(0), row.get(1), row.get(2))
    }

    /// The item's `msw-state`, projected from its live jobs, but for `leaving`, and their edges.
    async fn state_without(&self, leaving: &[JobId]) -> &'static str {
        let leaving: Vec<i64> = leaving.iter().map(key).collect();
        let jobs = self
            .plane
            .admin
            .query(
                "SELECT j.id, j.kind, j.attempts, j.lease_epoch > 0 FROM mintswarm.jobs j \
                 JOIN mintswarm.work_items w ON w.id = j.work_item_id \
                 WHERE w.project_id = $1 AND w.issue = 1 AND NOT (j.id = ANY($2))",
                &[&PROJECT, &leaving],
            )
            .await
            .expect("the jobs read")
            .iter()
            .map(|row| JobView {
                id: JobId(row.get::<_, i64>(0).to_string()),
                kind: Kind::from_str_name(row.get(1)).expect("a known kind"),
                attempts: u32::try_from(row.get::<_, i32>(2)).expect("attempts"),
                ever_leased: row.get(3),
            })
            .collect::<Vec<_>>();
        let edges = self
            .plane
            .admin
            .query(
                "SELECT b.blocked_id, b.blocker_id, b.reason FROM mintswarm.job_blocks b \
                 WHERE NOT (b.blocker_id = ANY($1)) AND NOT (b.blocked_id = ANY($1))",
                &[&leaving],
            )
            .await
            .expect("the edges read")
            .iter()
            .map(|row| Edge {
                blocked: JobId(row.get::<_, i64>(0).to_string()),
                blocker: JobId(row.get::<_, i64>(1).to_string()),
                reason: specified::<BlockReason>()
                    .find(|reason| reason.as_str_name() == row.get::<_, &str>(2))
                    .expect("a known reason"),
            })
            .collect();
        project(&ItemView {
            admitted: true,
            closed: false,
            item: Some(ItemJobs {
                review_round: 0,
                jobs,
                edges,
            }),
        })
    }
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

/// A valid question `id` of `kind`, rated and selecting `a`.
fn rated(id: &str, kind: QuestionKind) -> Question {
    Question {
        id: id.to_owned(),
        kind: kind.into(),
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

fn assumption(id: &str) -> Question {
    rated(id, QuestionKind::Assumption)
}

fn must_decide(id: &str) -> Question {
    Question {
        kind: QuestionKind::MustDecide.into(),
        options: vec![option("a", None, false), option("b", None, false)],
        recommendation: None,
        ..assumption(id)
    }
}

/// One must-decide question, one recommended question and two assumptions.
fn mixed() -> Vec<Question> {
    vec![
        must_decide("q1"),
        rated("q2", QuestionKind::Recommended),
        assumption("q3"),
        assumption("q4"),
    ]
}

#[tokio::test]
async fn a_valid_set_opens_one_answer_and_one_job_per_assumption() {
    let asking = Asking::new().await;
    let before = asking.state_without(&[]).await;
    let (asks, interactions, _) = asking.rows().await;
    asking.opens(&asking.request(mixed())).await;

    let (asks_after, interactions_after, _) = asking.rows().await;
    assert_eq!(
        (asks_after - asks, interactions_after - interactions),
        (1, 3)
    );
    let answers = asking.jobs_of(ANSWER).await;
    let assumptions = asking.jobs_of(ASSUMPTION).await;
    assert_eq!((answers.len(), assumptions.len()), (1, 2));
    let answer = &answers[0];

    // One ask, shared by the three records.
    let (ask, question, logins) = asking.record_of(answer).await;
    assert!(ask.is_some());
    assert_eq!(question, None);
    assert_eq!(logins, [OWNER]);
    for (job, id) in assumptions.iter().zip(["q3", "q4"]) {
        assert_eq!(
            asking.record_of(job).await,
            (ask, Some(id.to_owned()), Vec::new())
        );
    }

    // The answer blocks the asking job and the release; the assumptions block nothing.
    assert!(asking.blockers_of(&asking.job()).await.contains(answer));
    assert!(asking.blockers_of(&asking.release).await.contains(answer));
    let mut blocked = asking.blocked_by(answer).await;
    blocked.sort_by_key(key);
    let mut expected = vec![asking.job(), asking.release.clone()];
    expected.sort_by_key(key);
    assert_eq!(blocked, expected);
    for job in &assumptions {
        assert_eq!(asking.blocked_by(job).await, Vec::<JobId>::new());
        assert_eq!(asking.blockers_of(job).await, Vec::<JobId>::new());
    }

    // The answer projects the issue as escalated; the assumptions are not projected.
    assert_ne!(before, ESCALATED);
    assert_eq!(asking.state_without(&[]).await, ESCALATED);
    assert_eq!(
        asking.state_without(std::slice::from_ref(answer)).await,
        before
    );
}

#[tokio::test]
async fn the_acknowledgement_names_the_set_and_whether_it_blocks() {
    let asking = Asking::new().await;
    let first = asking.opens(&asking.request(mixed())).await;
    assert_eq!(
        first,
        QuestionSetOpened {
            reference: "s1".to_owned(),
            assumptions: vec!["s1/q3".to_owned(), "s1/q4".to_owned()],
            blocks: true,
        }
    );

    let second = asking.opens(&asking.request(vec![assumption("q1")])).await;
    assert_eq!(
        second,
        QuestionSetOpened {
            reference: "s2".to_owned(),
            assumptions: vec!["s2/q1".to_owned()],
            blocks: false,
        }
    );
    assert_eq!(asking.jobs_of(ANSWER).await.len(), 1);
    assert_eq!(asking.jobs_of(ASSUMPTION).await.len(), 3);
}

#[tokio::test]
async fn a_resend_gets_the_first_acknowledgement() {
    let asking = Asking::new().await;
    let request = asking.request(mixed());
    let first = asking.send(&request).await;
    let rows = asking.rows().await;
    assert_eq!(asking.send(&request).await, first);
    assert_eq!(asking.rows().await, rows);
}

#[tokio::test]
async fn broken_questions_are_refused_with_every_violation() {
    let asking = Asking::new().await;
    let rows = asking.rows().await;
    let mut open = assumption("q1");
    open.shape = QuestionShape::Open.into();
    open.options = Vec::new();
    let questions = vec![open, must_decide("q2"), assumption("q2")];
    let expected: Vec<_> = question_set_violations(&questions)
        .iter()
        .map(|violation| violation.to_wire())
        .collect();
    assert!(expected.len() >= 2, "{expected:?}");

    let refused = asking.refuses(&asking.request(questions)).await;
    assert_eq!(
        refused,
        QuestionSetRefused {
            reason: QuestionSetRefusal::Violations.into(),
            violations: expected,
        }
    );
    assert_eq!(asking.rows().await, rows);
}

#[tokio::test]
async fn a_stale_epoch_is_refused() {
    let asking = Asking::new().await;
    let rows = asking.rows().await;
    let stale = QuestionSetRefused {
        reason: QuestionSetRefusal::StaleFence.into(),
        violations: Vec::new(),
    };
    let requests = [
        QuestionSetRequest {
            lease_epoch: 7,
            ..asking.request(mixed())
        },
        QuestionSetRequest {
            job_id: "999999".to_owned(),
            ..asking.request(mixed())
        },
        QuestionSetRequest {
            agent: "implement".to_owned(),
            ..asking.request(mixed())
        },
        QuestionSetRequest {
            request_id: "not-a-uuid".to_owned(),
            ..asking.request(mixed())
        },
    ];
    for request in &requests {
        assert_eq!(asking.refuses(request).await, stale, "{request:?}");
    }
    assert_eq!(asking.rows().await, rows);
}
