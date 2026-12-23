//! The Postgres harness of the writer's tests: a migrated database per test with the project, a
//! program compiled from inline YAML and put in [`MemoryBlobs`], a run admitted and entered
//! through the writer, and a driver that ends the ready call jobs through it by their call site.
//!
//! [`World::rebuild`] drops the writer and builds another over the same database, [`World::dump`]
//! reads every table the writer writes, and [`World::check`] is run after every commit: `release`
//! is not ready while the run is active, and no resource of the item names a job that is gone.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::parse_yaml;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::{Entered, Entry, IssueFacts, JobResult, Plan, entry};
use mintswarm_domain::ids::{
    AttemptId, Fence, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId, RunnerId,
};
use mintswarm_domain::interaction::Answerer;
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::pipeline::Outcome;
use mintswarm_domain::pipeline::load::{
    CompiledProgram, DocumentSet, LoadContext, LoadInput, compile,
};
use mintswarm_domain::queue::Retries;
use mintswarm_proto::job::interaction::{Answer, NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Job, NewJob, NewJobScope, NewWorkItem, RetrySettings};
use mintswarm_proto::job::v1::{
    Executor, InteractionKind as QueueInteraction, JobKind, JobStatus, WorkItemKind,
};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

use super::apply::EndOf;
use super::load::Loaded;
use super::resolve::Finished;
use super::{EngineWriter, Finish, WriterError, Written};
use crate::blob::{BlobStore, MemoryBlobs};
use crate::migrations;
use crate::queue::{ChargedJob, ItemJobs, PgJobQueue};
use crate::runs::{self, NewRun, OwnerKey, PgRuns, SubjectKind, TriggerKind};
use crate::testing::pg::{self, TestDatabase};

/// The project of every test.
pub(super) const PROJECT: &str = "p";
/// The work item of every test.
pub(super) const ISSUE: u64 = 7;
/// The run's home runner.
pub(super) const HOME: &str = "runner-1";

/// The head of every program: its version and its agent.
pub(super) const HEAD: &str = "version: 1\nagents:\n  coder: {}\n";

/// The retries every test's writer fails attempts under.
pub(super) fn retries() -> RetrySettings {
    RetrySettings {
        default: Retries {
            max_attempts: 3,
            backoff_seconds: 0,
        },
        by_kind: BTreeMap::new(),
    }
}

/// The program `definitions` compiles to, after [`HEAD`].
pub(super) fn program(definitions: &str) -> CompiledProgram {
    let text = format!("{HEAD}{definitions}");
    let path = "pipelines/p.yaml".to_owned();
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![(
                path.clone(),
                parse_yaml(&text).expect("the program is YAML"),
            )],
            listing: [(path.clone(), sha256_hex(path.as_bytes()))].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    };
    compile(
        input,
        &LoadContext::default().with_tracker_actions(["approve"]),
    )
    .unwrap_or_else(|errors| panic!("the program compiles: {errors:#?}"))
}

/// A test's world: its database, the queue on it, an admin connection, the program and its
/// writer, and the work item's run.
pub(super) struct World {
    /// The database, kept for the test's length.
    pub(super) db: TestDatabase,
    /// The queue.
    pub(super) queue: PgJobQueue,
    /// An admin connection.
    pub(super) admin: Client,
    /// The program.
    pub(super) program: CompiledProgram,
    /// The writer.
    pub(super) writer: EngineWriter<MemoryBlobs>,
    /// The run.
    pub(super) run: runs::RunId,
    /// The jobs ended through the writer, to check that each is gone after its commit.
    pub(super) gone: Vec<JobId>,
}

/// The queue over a new pool on `db`.
fn queue_on(db: &TestDatabase) -> PgJobQueue {
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(2)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    PgJobQueue::new(pool)
}

/// A writer over `queue` with `program` stored.
async fn writer_over(queue: PgJobQueue, program: &CompiledProgram) -> EngineWriter<MemoryBlobs> {
    let blobs = MemoryBlobs::new();
    blobs
        .put(&program.sha256(), &program.canonical_bytes())
        .await
        .expect("the program is stored");
    EngineWriter::new(queue, blobs, retries())
}

/// A job of `kind` on the work item, with `payload`.
pub(super) fn item_job(kind: Kind, executor: Executor, payload: Value) -> NewJob {
    NewJob {
        scope: NewJobScope::Item(NewWorkItem {
            project: project(),
            issue: issue(),
            kind: WorkItemKind::Implementation,
            parent: None,
        }),
        kind,
        executor,
        requirements: json!({}),
        payload,
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: None,
    }
}

/// The project.
pub(super) fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

/// The work item's number.
pub(super) fn issue() -> IssueNumber {
    IssueNumber(ISSUE)
}

impl World {
    /// A world whose run of `definitions`'s pipeline `p` is admitted and entered, its `prepare`
    /// ended so that the first call is ready.
    pub(super) async fn start(definitions: &str) -> World {
        let world = World::admitted(definitions).await;
        world.end_prepare().await;
        world
    }

    /// A world whose run is admitted and entered, its `prepare` still live.
    pub(super) async fn admitted(definitions: &str) -> World {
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
        let queue = queue_on(&db);
        let program = program(definitions);
        let writer = writer_over(queue.clone(), &program).await;
        let mut ids = Vec::new();
        for kind in [JobKind::Prepare, JobKind::Release, JobKind::Pin] {
            ids.push(
                insert(
                    &queue,
                    item_job(Kind::Job(kind), Executor::Plane, json!({})),
                )
                .await,
            );
        }
        let pin = ids.pop().expect("the pin is inserted");
        let (run, _) = PgRuns::new(queue.clone())
            .admit(
                &NewRun {
                    project: project(),
                    issue: issue(),
                    pipeline: "p".to_owned(),
                    definitions_digest: "0".repeat(64),
                    program_sha256: program.sha256(),
                    trigger_kind: TriggerKind::Issue,
                    trigger_subject: json!({}),
                    lineage: Vec::new(),
                    origin: None,
                    home_runner: Some(RunnerId(HOME.to_owned())),
                },
                &OwnerKey {
                    project: project(),
                    kind: SubjectKind::WorkItem,
                    number: ISSUE,
                    group: String::new(),
                },
                None,
            )
            .await
            .expect("the run's tables answer")
            .expect("the run is admitted");
        let mut world = World {
            db,
            queue,
            admin,
            program,
            writer,
            run,
            gone: Vec::new(),
        };
        let entered = world
            .write_plan(
                |program, loaded| {
                    let input = Entry {
                        run: loaded.state.run.clone(),
                        issue: IssueFacts {
                            type_: "Task".to_owned(),
                            labels: Vec::new(),
                            trusted: true,
                        },
                        lineage: &[],
                        previous: None,
                        pin: &pin,
                        jobs: &loaded.state.jobs,
                        resources: &loaded.state.resources,
                    };
                    match entry(program, &input).expect("the entry plans") {
                        Entered::Run(run) => run.plan,
                        other => panic!("no run starts: {other:?}"),
                    }
                },
                Finished {
                    job: Some(pin.clone()),
                    ..Finished::default()
                },
                EndOf::Unleased { job: pin.clone() },
            )
            .await
            .expect("the entry is written");
        assert!(matches!(entered, Written::Committed { .. }), "{entered:?}");
        world.gone.push(pin);
        world
    }

    /// Writes the plan `make` gives, as [`EngineWriter::write_plan`] does, then checks the world.
    pub(super) async fn write_plan(
        &mut self,
        make: impl FnOnce(&CompiledProgram, &Loaded) -> Plan,
        finished: Finished,
        end: EndOf,
    ) -> Result<Written, WriterError> {
        let written = self
            .writer
            .write_plan(&project(), &issue(), make, finished, end)
            .await;
        if written.is_ok() {
            self.check().await;
        }
        written
    }

    /// Writes `finish`, then checks the world.
    pub(super) async fn write(&mut self, finish: Finish) -> Result<Written, WriterError> {
        let ended = match &finish {
            Finish::Leased { job, .. }
            | Finish::Observed { job, .. }
            | Finish::Exhausted { job }
            | Finish::Refused { job } => Some(job.clone()),
            _ => None,
        };
        let written = self.writer.write(&project(), &issue(), finish).await;
        if let Ok(Written::Committed { .. }) = &written {
            self.gone.extend(ended);
            self.check().await;
        }
        written
    }

    /// Drops the writer and builds another over the same database.
    pub(super) async fn rebuild(&mut self) {
        let queue = queue_on(&self.db);
        self.writer = writer_over(queue.clone(), &self.program).await;
        self.queue = queue;
    }

    /// Ends the item's `prepare` without a lease, as its executor would.
    pub(super) async fn end_prepare(&self) {
        let item = self.item().await;
        let prepare = item.prepare.clone().expect("the item has a live prepare");
        self.end_unleased(&prepare).await;
    }

    /// Ends the unleased job `job` in the queue alone.
    pub(super) async fn end_unleased(&self, job: &JobId) {
        let tx = self
            .queue
            .begin_locked()
            .await
            .expect("the transaction begins");
        let result = PgJobQueue::end_unleased_in(&tx, job, Vec::new(), Vec::new()).await;
        tx.finish(result).await.expect("the job ends");
    }

    /// The work item's live jobs and edges.
    pub(super) async fn item(&self) -> ItemJobs {
        let tx = self
            .queue
            .begin_locked()
            .await
            .expect("the transaction begins");
        let item = PgJobQueue::item_jobs_in(&tx, &project(), &issue()).await;
        tx.rollback().await.expect("the transaction rolls back");
        item.expect("the item's jobs are read")
    }

    /// The live job `job`, when it is live.
    pub(super) async fn job(&self, job: &JobId) -> Option<Job> {
        self.item()
            .await
            .jobs
            .into_iter()
            .find(|live| live.id == *job)
    }

    /// The ready call jobs, open and blocked by nothing, at the call site `site`, oldest first.
    pub(super) async fn ready_at(&self, site: &str) -> Vec<Job> {
        let item = self.item().await;
        let blocked = |job: &Job| item.edges.iter().any(|edge| edge.blocked == job.id);
        item.jobs
            .iter()
            .filter(|job| job.status == JobStatus::Open && !blocked(job))
            .filter(|job| super::convert::is_call(job.kind))
            .cloned()
            .filter(|job| job.payload["place"]["site"] == site)
            .collect()
    }

    /// The one ready call job at `site`.
    pub(super) async fn ready_one(&self, site: &str) -> Job {
        let mut ready = self.ready_at(site).await;
        assert_eq!(
            ready.len(),
            1,
            "one call job at {site} is ready: {ready:#?}"
        );
        ready.remove(0)
    }

    /// Leases the job `job` to the run's home runner, and gives its fence.
    pub(super) async fn lease(&self, job: &JobId) -> Fence {
        self.lease_to(job, &format!("runner:{HOME}")).await
    }

    /// Leases the job `job` to `holder`, and gives its fence.
    pub(super) async fn lease_to(&self, job: &JobId, holder: &str) -> Fence {
        let key: i64 = job.0.parse().expect("a decimal id");
        let row = self
            .admin
            .query_one(
                "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_LEASED', \
                 lease_holder = $2, last_executor = $2, \
                 lease_attempt = 'attempt-' || id || '-' || (lease_epoch + 1), \
                 lease_epoch = lease_epoch + 1, lease_granted_at = now(), \
                 lease_expires_at = now() + interval '60 seconds' \
                 WHERE id = $1 RETURNING lease_attempt, lease_epoch",
                &[&key, &holder],
            )
            .await
            .expect("the lease is written");
        Fence {
            attempt: AttemptId(row.get(0)),
            lease_epoch: LeaseEpoch(row.get::<_, i64>(1).try_into().expect("an epoch")),
        }
    }

    /// Leases the one ready call job at `site` and ends it with `outcome` through the writer.
    pub(super) async fn finish(&mut self, site: &str, outcome: &str) -> Written {
        let job = self.ready_one(site).await;
        let fence = self.lease(&job.id).await;
        self.write(Finish::Leased {
            job: job.id,
            fence,
            end: outcome_of(outcome),
            usage: json!({}),
            continue_for: None,
        })
        .await
        .unwrap_or_else(|error| panic!("{site} ends with {outcome}: {error:?}"))
    }

    /// The interaction record of the job `job`.
    pub(super) async fn interaction_of(&self, job: &JobId) -> InteractionId {
        let key: i64 = job.0.parse().expect("a decimal id");
        let row = self
            .admin
            .query_one(
                "SELECT interaction_id::text FROM mintswarm.interactions WHERE job_id = $1",
                &[&key],
            )
            .await
            .expect("the job has an interaction record");
        InteractionId(row.get(0))
    }

    /// The run's row.
    pub(super) async fn run_row(&self) -> runs::RunRow {
        PgRuns::new(self.queue.clone())
            .run(self.run)
            .await
            .expect("the run's tables answer")
            .expect("the run is stored")
    }

    /// Every row of every table the writer writes, each as its table and its JSON, sorted.
    pub(super) async fn dump(&self) -> Vec<String> {
        let mut rows = Vec::new();
        for table in [
            "work_items",
            "jobs",
            "job_blocks",
            "job_attempts",
            "interactions",
            "interaction_outcomes",
            "pipeline_runs",
            "run_frames",
            "frame_counters",
            "run_revisions",
            "run_results",
            "run_resources",
            "work_item_owner",
            "work_item_pins",
        ] {
            for row in self
                .admin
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

    /// The checks after every commit: `release` has a blocker while the run is active, and no
    /// resource of the item names a job the writer ended.
    pub(super) async fn check(&self) {
        let item = self.item().await;
        let active: bool = self
            .admin
            .query_one(
                "SELECT status = 'active' FROM mintswarm.pipeline_runs WHERE run_id = $1",
                &[&self.run.0],
            )
            .await
            .expect("the run is stored")
            .get(0);
        if let Some(release) = &item.release
            && active
        {
            assert!(
                item.edges.iter().any(|edge| edge.blocked == *release),
                "release is ready while the run is active"
            );
        }
        let gone: Vec<i64> = self
            .gone
            .iter()
            .filter(|job| !item.jobs.iter().any(|live| live.id == **job))
            .map(|job| job.0.parse().expect("a decimal id"))
            .collect();
        let dangling: i64 = self
            .admin
            .query_one(
                "SELECT count(*) FROM mintswarm.run_resources \
                 WHERE owner_kind = 'interaction' AND owner_interaction = ANY($1)",
                &[&gone],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(dangling, 0, "a resource names a job that is gone");
    }

    /// The count of rows of `table` that `filter` selects.
    pub(super) async fn count(&self, table: &str, filter: &str) -> i64 {
        self.admin
            .query_one(
                &format!("SELECT count(*) FROM mintswarm.{table} WHERE {filter}"),
                &[],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }
}

/// An outcome end with no outputs.
pub(super) fn outcome_of(outcome: &str) -> JobResult {
    JobResult::Outcome {
        outcome: Outcome::parse(outcome).expect("an outcome"),
        outputs: Vec::new(),
        facts: Vec::new(),
        made: Vec::new(),
    }
}

/// A person's answer with `outcome`.
pub(super) fn answer(outcome: &str) -> Answer {
    Answer {
        outcome: Some(outcome.to_owned()),
        answer: Value::Null,
        answerer: Answerer::Login {
            login: "ann".to_owned(),
            client: PersonClient::Tracker,
        },
        source_url: None,
    }
}

/// Opens an escalation on the work item, as the `escalate` built-in's executor does.
pub(super) async fn open_escalation(queue: &PgJobQueue) -> JobId {
    let kind = Kind::Interaction(QueueInteraction::Escalation);
    insert(
        queue,
        RecordedJob {
            job: item_job(kind, Executor::Interactive, json!({})),
            record: Some(NewInteraction {
                subject: json!({}),
                ..NewInteraction::default()
            }),
        },
    )
    .await
}

/// Inserts `job` alone.
pub(super) async fn insert(queue: &PgJobQueue, job: impl Into<ChargedJob>) -> JobId {
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let result = PgJobQueue::insert_in(&tx, vec![job.into()], Vec::new()).await;
    tx.finish(result)
        .await
        .expect("the job is inserted")
        .remove(0)
}
