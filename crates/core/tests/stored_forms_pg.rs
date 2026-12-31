//! The stored forms the presence rows and job payloads held before the plane read them as the
//! generated `runner/v1` messages: a capabilities value, a heartbeat budget and a payload's work,
//! each written by SQL in that form, read through the queue, the assigner and the runner link (a
//! stage job's beside its item's pinned policy); and the forms a `Hello` and a `Heartbeat` write now, one part at a time.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::queue::{JobReads as _, PgJobQueue};
use mintswarm_core::runner_link::{ClaimAnswer, LinkSettings, RunnerLink};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::policy::{pin_policy, policy};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RunnerId};
use mintswarm_domain::queue::DEFAULT_ASSIGNMENT_TIMEOUT;
use mintswarm_proto::job::assignment::ProbeSummary;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AffinityGraces, AssignSettings, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::assignment::Work;
use mintswarm_proto::runner::v1::{
    ArtefactKind, Harness, Heartbeat, Hello, LoadSummary, ProbeResult, RunnerMode, RunnerState,
    StepKind, probe_result, usage,
};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const RUNNER: &str = "r";
const LEASE: Duration = Duration::from_secs(60);

/// A capabilities value as the presence rows held it.
const CAPABILITIES: &str = r#"{"harnesses":[{"id":"claude","version":"2.1.0","models":["opus"]}],"probes":[{"id":"git","passed":true}],"step_kinds":["push","keep_round"]}"#;

/// A heartbeat budget as the presence rows held it.
const BUDGET: &str = r#"[{"name":"five_hour","used_percent":100.0,"resets_at":"2099-01-01T00:00:00Z","observed_at":"2026-12-01T00:00:00Z"}]"#;

/// 10000-01-01T00:00:00Z, a time RFC 3339 cannot write.
const UNWRITABLE: Timestamp = Timestamp {
    seconds: 253_402_300_800,
    nanos: 0,
};

/// 2099-01-01T00:00:00Z.
const LATER: Timestamp = Timestamp {
    seconds: 4_070_908_800,
    nanos: 0,
};

/// 2026-12-01T00:00:00Z.
const MEASURED: Timestamp = Timestamp {
    seconds: 1_796_083_200,
    nanos: 0,
};

struct Plane {
    db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
}

/// A migrated database holding [`PROJECT`] with [`RUNNER`] registered to it, its queue and an
/// admin connection.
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
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(10)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let queue = PgJobQueue::new(pool);
    register_runner(queue.pool(), &project(), &runner())
        .await
        .expect("the runner registers");
    Plane { db, queue, admin }
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn runner() -> RunnerId {
    RunnerId(RUNNER.to_owned())
}

/// A worker's `Hello` with one free worker and nothing else.
fn hello() -> Hello {
    Hello {
        runner_version: "0.1.0".into(),
        host: "host".into(),
        workers_total: 1,
        mode: RunnerMode::Worker.into(),
        ..Hello::default()
    }
}

/// An online heartbeat with one free worker.
fn heartbeat() -> Heartbeat {
    Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 1,
        workers_total: 1,
        ..Heartbeat::default()
    }
}

impl Plane {
    /// Says `hello` for [`RUNNER`], then sends `hb`.
    async fn connect(&self, hello: &Hello, hb: &Heartbeat) {
        self.queue
            .hello_presence(&runner(), hello, "i-1", LEASE)
            .await
            .expect("the queue answers")
            .expect("the runner is registered");
        self.queue
            .heartbeat_presence(&runner(), hb, "i-1", LEASE)
            .await
            .expect("the queue answers")
            .expect("the runner said hello");
    }

    /// Sets the runner row's column `column` to the JSON `text`.
    async fn store(&self, column: &str, text: &str) {
        self.admin
            .execute(
                &format!(
                    "UPDATE mintswarm.runners SET {column} = $2::text::jsonb WHERE runner_id = $1"
                ),
                &[&RUNNER, &text],
            )
            .await
            .expect("the test database answers");
    }

    /// Inserts a runner job of `kind` with `requirements` and `payload`.
    async fn insert(&self, kind: JobKind, requirements: Value, payload: Value) -> JobId {
        let job = NewJob {
            scope: NewJobScope::Item(NewWorkItem {
                project: project(),
                issue: IssueNumber(1),
                kind: WorkItemKind::Implementation,
                parent: None,
            }),
            kind: Kind::Job(kind),
            executor: Executor::Runner,
            requirements,
            payload,
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        self.queue
            .insert(vec![job], vec![])
            .await
            .expect("the queue answers")
            .remove(0)
    }

    /// The runner a job is assigned to.
    async fn assigned_to(&self, job: &JobId) -> Option<String> {
        let key: i64 = job.0.parse().expect("a stored id is a decimal");
        self.admin
            .query_one(
                "SELECT assigned_runner FROM mintswarm.jobs WHERE id = $1",
                &[&key],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }
}

fn link_on(db: &TestDatabase, queue: &PgJobQueue) -> RunnerLink {
    RunnerLink::start(
        queue.clone(),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: Duration::from_millis(100),
            poll: Duration::from_millis(50),
        },
        RetrySettings::default(),
        |_| {},
    )
    .with_sources(
        [(ProjectId(PROJECT.into()), Ok(ResolvedSources::default()))]
            .into_iter()
            .collect(),
    )
}

fn at(time: Timestamp) -> SystemTime {
    SystemTime::try_from(time).expect("a time in range")
}

/// A stored capabilities value reads as its harnesses, probes and step kinds, and the assigner's
/// live-runner read fits a job on them.
#[tokio::test]
async fn a_stored_capabilities_value_reads() {
    let plane = setup().await;
    plane.connect(&hello(), &heartbeat()).await;
    plane.store("capabilities", CAPABILITIES).await;

    let stored = plane
        .queue
        .runner_presence(&runner())
        .await
        .expect("the queue answers")
        .expect("the runner has a row");
    assert_eq!(
        stored.harnesses,
        [Harness {
            id: "claude".into(),
            version: "2.1.0".into(),
            models: vec!["opus".into()],
            ..Harness::default()
        }]
    );
    assert_eq!(
        stored.probes,
        [ProbeSummary {
            id: "git".into(),
            passed: true,
        }]
    );
    assert_eq!(stored.step_kinds, [StepKind::Push, StepKind::KeepRound]);

    let job = plane
        .insert(
            JobKind::Gates,
            json!({
                "work": {"kind": "step", "step": "keep_round"},
                "harness": "claude",
                "model": "opus",
                "probes": ["git"],
            }),
            json!({}),
        )
        .await;
    let assigned = plane
        .queue
        .assign(AssignSettings {
            assignment_timeout: DEFAULT_ASSIGNMENT_TIMEOUT,
            liveness: LEASE,
            retries: RetrySettings::default(),
            affinity_grace: AffinityGraces::default(),
        })
        .await
        .expect("the queue answers");
    assert_eq!(assigned.assigned.len(), 1, "{assigned:?}");
    assert_eq!(plane.assigned_to(&job).await.as_deref(), Some(RUNNER));
}

/// A stored budget whose only limit is used up and resets later leaves the runner's budget
/// exhausted, and the budget read gives the limit.
#[tokio::test]
async fn a_stored_budget_reads() {
    let plane = setup().await;
    plane.connect(&hello(), &heartbeat()).await;
    plane.store("budget", BUDGET).await;

    let stored = plane
        .queue
        .runner_presence(&runner())
        .await
        .expect("the queue answers")
        .expect("the runner has a row");
    assert!(stored.budget_exhausted);
    let listed = plane
        .queue
        .budget(&project(), LEASE)
        .await
        .expect("the queue answers");
    let limits = &listed.rows[0].limits;
    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0].name, "five_hour");
    assert_eq!(limits[0].used_percent, Some(100.0));
    assert_eq!(limits[0].resets_at, Some(at(LATER)));
    assert_eq!(limits[0].observed_at, Some(at(MEASURED)));
}

/// A payload's work stored as the stage job was written is claimed as a generated stage job,
/// with the claimed job's id and attempt in place of the stored ones.
#[tokio::test]
async fn a_stored_stage_job_is_claimed() {
    let plane = setup().await;
    plane
        .connect(
            &Hello {
                harnesses: vec![Harness {
                    id: "claude".into(),
                    version: "2.1.0".into(),
                    ..Harness::default()
                }],
                ..hello()
            },
            &heartbeat(),
        )
        .await;
    let work = json!({"kind": "stage", "job": {
        "job": "x",
        "attempt": "y",
        "issue": 7,
        "components": ["core"],
        "stage": "plan",
        "harness": "claude",
        "model": "opus",
        "effort": null,
        "base": "a".repeat(40),
        "instructions": "b".repeat(40),
        "artefact": "plan",
        "round": 1,
        "inputs": [{"path": "issue.md", "sha256": "c".repeat(64)}],
    }});
    let job = plane
        .insert(
            JobKind::Plan,
            json!({"work": {"kind": "stage", "stage": "plan"}}),
            json!({ "work": work }),
        )
        .await;
    let key: i64 = job.0.parse().expect("a stored id is a decimal");
    plane
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET assigned_runner = $2, assigned_at = now() WHERE id = $1",
            &[&key, &RUNNER],
        )
        .await
        .expect("the test database answers");
    let item: i64 = plane
        .admin
        .query_one(
            "SELECT work_item_id FROM mintswarm.jobs WHERE id = $1",
            &[&key],
        )
        .await
        .expect("the test database answers")
        .get(0);
    let sha256 = pin_policy(&plane.admin, item, &policy(&["plan"], &[])).await;

    let link = link_on(&plane.db, &plane.queue);
    let answer = link
        .claim(&runner(), 1)
        .await
        .expect("the claim is answered");
    let ClaimAnswer::Assignments(assignments) = answer else {
        panic!("the runner has an assignment: {answer:?}");
    };
    let attempt: String = plane
        .admin
        .query_one(
            "SELECT lease_attempt FROM mintswarm.jobs WHERE id = $1",
            &[&key],
        )
        .await
        .expect("the test database answers")
        .get(0);
    let Some(Work::Stage(stage)) = &assignments[0].work else {
        panic!("a stage job: {assignments:?}");
    };
    assert_eq!(stage.job_id, job.0);
    assert_eq!(stage.attempt_id, attempt);
    assert_eq!(stage.issue, 7);
    assert_eq!(stage.components, ["core"]);
    assert_eq!(stage.stage, "plan");
    assert_eq!(stage.harness, "claude");
    assert_eq!(stage.model, "opus");
    assert_eq!(stage.effort, None);
    assert_eq!(stage.base, "a".repeat(40));
    assert_eq!(stage.instructions, "b".repeat(40));
    assert_eq!(stage.artefact(), ArtefactKind::Plan);
    assert_eq!(stage.round, 1);
    assert_eq!(stage.inputs.len(), 1);
    assert_eq!(stage.inputs[0].path, "issue.md");
    assert_eq!(stage.inputs[0].sha256, "c".repeat(64));
    assert_eq!(stage.inputs[0].size, 0);
    assert_eq!(stage.policy_sha256, sha256);
    assert!(stage.item_rules.is_empty());
}

/// A `Hello` stores each probe as passed when its result is known; a heartbeat stores its
/// one-minute load average, and a limit time outside the years 1 to 9999 as `null` on its own,
/// with the rest of the heartbeat stored.
#[tokio::test]
async fn hello_and_heartbeat_write_each_part_on_its_own() {
    let plane = setup().await;
    let probe = |id: &str, result| ProbeResult {
        id: id.into(),
        result: Some(result),
        ..ProbeResult::default()
    };
    let probes = Hello {
        capabilities: vec![
            probe(
                "git",
                probe_result::Result::Known(probe_result::Known::default()),
            ),
            probe(
                "gpu",
                probe_result::Result::Unknown(probe_result::Unknown {}),
            ),
        ],
        ..hello()
    };
    let limit = |name: &str, resets_at| usage::Limit {
        name: name.into(),
        used_percent: 50.0,
        resets_at: Some(resets_at),
        observed_at: Some(MEASURED),
    };
    let report = Heartbeat {
        state: RunnerState::Draining.into(),
        load: Some(LoadSummary {
            load_1m: 1.25,
            ..LoadSummary::default()
        }),
        budget: vec![limit("five_hour", UNWRITABLE), limit("weekly", LATER)],
        ..heartbeat()
    };
    plane
        .queue
        .hello_presence(&runner(), &probes, "i-1", LEASE)
        .await
        .expect("the queue answers")
        .expect("the runner is registered");
    let written = plane
        .queue
        .heartbeat_presence(&runner(), &report, "i-1", LEASE)
        .await
        .expect("the queue answers");
    assert!(written.is_some(), "the heartbeat is written");

    let stored = plane
        .queue
        .runner_presence(&runner())
        .await
        .expect("the queue answers")
        .expect("the runner has a row");
    assert_eq!(
        stored.probes,
        [
            ProbeSummary {
                id: "git".into(),
                passed: true,
            },
            ProbeSummary {
                id: "gpu".into(),
                passed: false,
            },
        ]
    );
    assert_eq!(stored.load, 1.25);
    assert_eq!(stored.state, RunnerState::Draining);
    assert_eq!(stored.budget[0]["name"], "five_hour");
    assert_eq!(stored.budget[0]["resets_at"], Value::Null);
    assert_eq!(stored.budget[0]["observed_at"], "2026-12-01T00:00:00Z");
    assert_eq!(stored.budget[1]["resets_at"], "2099-01-01T00:00:00Z");

    let listed = plane
        .queue
        .budget(&project(), LEASE)
        .await
        .expect("the queue answers");
    let limits = &listed.rows[0].limits;
    assert_eq!(limits.len(), 2);
    assert_eq!(limits[0].name, "five_hour");
    assert_eq!(limits[0].used_percent, Some(50.0));
    assert_eq!(limits[0].resets_at, None);
    assert_eq!(limits[0].observed_at, Some(at(MEASURED)));
    assert_eq!(limits[1].resets_at, Some(at(LATER)));
}
