//! The Postgres harness of the writer's tests: a migrated database per test with the project, a
//! program compiled from inline YAML and put in [`MemoryBlobs`], a run admitted and entered
//! through the writer, and a driver that ends the ready call jobs through it by their call site.
//!
//! [`World::pinned`] gives a world whose item is pinned but has no run, for the entry write, and
//! [`World::store_pins`] stores the item's pins with their rows and program.
//!
//! [`World::rebuild`] drops the writer and builds another over the same database, [`World::dump`]
//! reads every table the writer writes, and [`World::check`] is run after every commit: `release`
//! is not ready while the run is active, and no resource of the item names a job that is gone.

use std::collections::BTreeMap;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::Pins;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::{
    Entered, Entry, IssueFacts, JobResult, LineageRun, LiveWork, NewResource, Owner, Plan,
    ReportedFact, entry,
};
use mintswarm_domain::ids::{
    AttemptId, Fence, InteractionId, IssueNumber, JobId, LeaseEpoch, ProjectId, RevId, RunnerId,
    WorkItemId,
};
use mintswarm_domain::interaction::{Answerer, InteractionEnding};
use mintswarm_domain::ownership::Client as PersonClient;
use mintswarm_domain::pipeline::load::{CompiledProgram, Sha256};
use mintswarm_domain::pipeline::{Name, Outcome, StatusKey};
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
use crate::pins::{ConfigRow, ItemPins, PgPins};
use crate::queue::{ChargedJob, ItemJobs, PgJobQueue};
use crate::runs::{self, NewRun, OwnerKey, PgRuns, SubjectKind, TriggerKind};
use crate::testing::pg::{self, TestDatabase};

/// The project of every test.
pub(super) const PROJECT: &str = "p";
/// The work item of every test.
pub(super) const ISSUE: u64 = 7;
/// The run's home runner.
pub(super) const HOME: &str = "runner-1";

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
    /// How many jobs the driver has ended at each call path.
    pub(super) visits: BTreeMap<String, u32>,
}

/// What the driver ends each call with, by call path and visit, counted from 1; a visit of 0
/// stands for every visit. A call with nothing scripted ends `done`, a human call `approve`, and
/// a rewind job makes nothing.
#[derive(Debug, Clone, Default)]
pub(super) struct Script {
    /// Outcomes.
    pub(super) outcomes: BTreeMap<(String, u32), String>,
    /// Statuses.
    pub(super) statuses: BTreeMap<(String, u32), StatusKey>,
    /// The visits that suspend behind a request with this subject.
    pub(super) suspends: BTreeMap<(String, u32), Value>,
    /// The effect of what each call path makes.
    pub(super) makes: BTreeMap<String, String>,
    /// The call paths that report a push.
    pub(super) pushes: std::collections::BTreeSet<String>,
    /// The text of an output, by call path and output.
    pub(super) documents: BTreeMap<(String, String), String>,
}

impl Script {
    /// The call at `path` ends with `outcome` at every visit.
    pub(super) fn outcome(mut self, path: &str, outcome: &str) -> Self {
        self.outcomes
            .insert((path.to_owned(), 0), outcome.to_owned());
        self
    }

    /// The `visit`th call at `path` ends with `outcome`.
    pub(super) fn outcome_at(mut self, path: &str, visit: u32, outcome: &str) -> Self {
        self.outcomes
            .insert((path.to_owned(), visit), outcome.to_owned());
        self
    }

    /// The `visit`th call at `path` ends with `status`.
    pub(super) fn status(mut self, path: &str, visit: u32, status: StatusKey) -> Self {
        self.statuses.insert((path.to_owned(), visit), status);
        self
    }

    /// The `visit`th call at `path` suspends behind a request.
    pub(super) fn suspends(mut self, path: &str, visit: u32) -> Self {
        self.suspends
            .insert((path.to_owned(), visit), json!({ "question": path }));
        self
    }

    /// The call at `path` makes a resource of `effect`.
    pub(super) fn makes(mut self, path: &str, effect: &str) -> Self {
        self.makes.insert(path.to_owned(), effect.to_owned());
        self
    }

    /// The call at `path` reports a push.
    pub(super) fn pushes(mut self, path: &str) -> Self {
        self.pushes.insert(path.to_owned());
        self
    }

    /// The call at `path` produces `output` with `text`.
    pub(super) fn document(mut self, path: &str, output: &str, text: &str) -> Self {
        self.documents
            .insert((path.to_owned(), output.to_owned()), text.to_owned());
        self
    }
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
        let (mut world, pin) = World::fresh(definitions).await;
        world.enter(&pin, Vec::new(), "p", &[]).await;
        world
    }

    /// A world with no run whose work item has its `prepare`, its `release` and a `pin` that names
    /// no run, for the entry write; the item has no pins until [`World::store_pins`].
    pub(super) async fn pinned(definitions: &str) -> World {
        World::fresh(definitions).await.0
    }

    /// Stores the work item's pins, replacing any, with `rows` and the sha256 of `program`, whose
    /// canonical bytes go into the writer's blob store.
    pub(super) async fn store_pins(&self, rows: Vec<ConfigRow>, program: Option<&CompiledProgram>) {
        if let Some(program) = program {
            self.writer
                .blobs()
                .put(&program.sha256(), &program.canonical_bytes())
                .await
                .expect("the program is stored");
        }
        let id: i64 = self
            .admin
            .query_one("SELECT id FROM mintswarm.work_items", &[])
            .await
            .expect("the work item is stored")
            .get(0);
        let pins = ItemPins {
            bases: BTreeMap::new(),
            pins: Pins {
                definitions: RevId("a".repeat(40)),
                settings: RevId("b".repeat(40)),
            },
            rows,
            program: program.map(CompiledProgram::sha256),
            policy: None,
        };
        let written = PgPins::new(self.queue.clone())
            .repin(&WorkItemId(id.to_string()), &pins)
            .await
            .expect("the pins are stored");
        assert!(written, "the work item is there");
    }

    /// A world with no run, whose item has its `prepare`, its `release` and a `pin` with an empty
    /// payload, which it gives.
    async fn fresh(definitions: &str) -> (World, JobId) {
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
        let program = super::resolve_test::program(definitions);
        let writer = writer_over(queue.clone(), &program).await;
        for kind in [JobKind::Prepare, JobKind::Release] {
            insert(
                &queue,
                item_job(Kind::Job(kind), Executor::Plane, json!({})),
            )
            .await;
        }
        let pin = insert(
            &queue,
            item_job(Kind::Job(JobKind::Pin), Executor::Plane, json!({})),
        )
        .await;
        let world = World {
            db,
            queue,
            admin,
            program,
            writer,
            run: runs::RunId(uuid::Uuid::nil()),
            visits: BTreeMap::new(),
        };
        (world, pin)
    }

    /// Admits a run of `pipeline` with `lineage` and enters it through `engine::entry` in the plan
    /// that ends `pin`, for an issue with `labels`. A rematched run, the last of `lineage`, is the
    /// entry's previous run.
    pub(super) async fn enter(
        &mut self,
        pin: &JobId,
        lineage: Vec<runs::RunId>,
        pipeline: &str,
        labels: &[&str],
    ) {
        let (run, _) = PgRuns::new(self.queue.clone())
            .admit(
                &NewRun {
                    project: project(),
                    issue: issue(),
                    pipeline: pipeline.to_owned(),
                    definitions_digest: "0".repeat(64),
                    program_sha256: self.program.sha256(),
                    trigger_kind: TriggerKind::Issue,
                    trigger_subject: json!({}),
                    lineage: lineage.clone(),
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
        self.run = run;
        let earlier: Vec<LineageRun> = lineage
            .iter()
            .rev()
            .skip(1)
            .rev()
            .map(|run| LineageRun {
                run: super::convert::run_id(*run),
                pipeline: Name::parse("p").expect("a name"),
            })
            .collect();
        let entering = pin.clone();
        let labels: Vec<String> = labels.iter().map(|label| (*label).to_owned()).collect();
        let entered = self
            .write_plan(
                move |program, loaded| {
                    let input = Entry {
                        run: loaded.state.run.clone(),
                        issue: IssueFacts {
                            type_: "Task".to_owned(),
                            labels: labels.clone(),
                            trusted: true,
                        },
                        lineage: &earlier,
                        previous: loaded.state.previous.as_ref(),
                        subject: None,
                        pin: &entering,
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
    }

    /// The loaded state of the active run, read in a transaction that rolls back; `None` when the
    /// item has no active run.
    pub(super) async fn loaded(&self) -> Option<Loaded> {
        let tx = self
            .queue
            .begin_locked()
            .await
            .expect("the transaction begins");
        let active = PgRuns::active_run_in(&tx, &project(), &issue())
            .await
            .expect("the run's tables answer");
        let loaded = match active {
            Some((run, _)) => {
                let item = PgJobQueue::item_jobs_in(&tx, &project(), &issue())
                    .await
                    .expect("the item's jobs are read");
                Some(
                    super::load::load_in(&tx, &run, item, &project(), &issue())
                        .await
                        .expect("the run loads"),
                )
            }
            None => None,
        };
        tx.rollback().await.expect("the transaction rolls back");
        loaded
    }

    /// The call path of each live call job of the active run.
    pub(super) async fn paths(&self) -> BTreeMap<JobId, String> {
        let Some(loaded) = self.loaded().await else {
            return BTreeMap::new();
        };
        loaded
            .state
            .jobs
            .iter()
            .filter_map(|job| match &job.work {
                LiveWork::Call { frame, place, .. } => Some((
                    job.id.clone(),
                    super::resolve::path_of(&self.program, &loaded.state, frame, place)
                        .expect("the place resolves")
                        .to_string(),
                )),
                _ => None,
            })
            .collect()
    }

    /// The call job at `path` that is ready, with nothing blocking it, if one is.
    pub(super) async fn ready_path(&self, path: &str) -> Option<Job> {
        let paths = self.paths().await;
        let item = self.item().await;
        item.jobs
            .iter()
            .filter(|job| job.status == JobStatus::Open)
            .filter(|job| !item.edges.iter().any(|edge| edge.blocked == job.id))
            .find(|job| paths.get(&job.id).is_some_and(|at| at == path))
            .cloned()
    }

    /// The live call job at `path`, ready or not.
    pub(super) async fn live_path(&self, path: &str) -> Option<Job> {
        let paths = self.paths().await;
        self.item()
            .await
            .jobs
            .into_iter()
            .find(|job| paths.get(&job.id).is_some_and(|at| at == path))
    }

    /// The live jobs of `kind`.
    pub(super) async fn live_of(&self, kind: Kind) -> Vec<Job> {
        self.item()
            .await
            .jobs
            .into_iter()
            .filter(|job| job.kind == kind)
            .collect()
    }

    /// Ends the ready jobs one at a time, oldest first, as `script` says, until the call job at
    /// `until` is ready, which it gives without ending it, or nothing is ready. Escalations and
    /// `cancelled` interactions are never ended: they wait for a person.
    pub(super) async fn drive(&mut self, script: &Script, until: Option<&str>) -> Option<Job> {
        self.drive_to(script, |_, path| {
            until.is_some_and(|until| path == Some(until))
        })
        .await
    }

    /// [`World::drive`] until a ready job, with its call path, meets `stop`.
    pub(super) async fn drive_to(
        &mut self,
        script: &Script,
        stop: impl Fn(&Job, Option<&str>) -> bool,
    ) -> Option<Job> {
        for _ in 0..300 {
            let paths = self.paths().await;
            let item = self.item().await;
            let ready: Vec<Job> = item
                .jobs
                .iter()
                .filter(|job| job.status == JobStatus::Open)
                .filter(|job| !item.edges.iter().any(|edge| edge.blocked == job.id))
                .filter(|job| {
                    !matches!(
                        job.kind,
                        Kind::Job(JobKind::Release | JobKind::AwaitMerged | JobKind::Pin)
                            | Kind::Interaction(
                                QueueInteraction::Escalation
                                    | QueueInteraction::Cancelled
                                    | QueueInteraction::Capacity,
                            )
                    )
                })
                .cloned()
                .collect();
            if let Some(job) = ready
                .iter()
                .find(|job| stop(job, paths.get(&job.id).map(String::as_str)))
            {
                return Some(job.clone());
            }
            let job = ready.into_iter().next()?;
            let path = paths.get(&job.id).cloned();
            self.end_scripted(&job, path.as_deref(), script).await;
        }
        panic!("the drive does not settle");
    }

    /// Whether `job` is a human call's own job.
    pub(super) fn is_human(job: &Job) -> bool {
        job.kind == Kind::Interaction(QueueInteraction::HumanCall)
    }

    /// Ends `job`, the call at `path` when it is a call job, as `script` says.
    pub(super) async fn end_scripted(&mut self, job: &Job, path: Option<&str>, script: &Script) {
        match (job.kind, path) {
            (Kind::Job(JobKind::Prepare), _) => {
                self.end_unleased(&job.id).await;
            }
            (Kind::Job(JobKind::CancelPath), _) => {
                self.end_leased(&job.id, outcome_of("done")).await;
            }
            (Kind::Interaction(QueueInteraction::Answer), _) => {
                let interaction = self.interaction_of(&job.id).await;
                self.answer(interaction, "answered", Vec::new()).await;
            }
            (kind, Some(path)) => {
                let visit = {
                    let count = self.visits.entry(path.to_owned()).or_insert(0);
                    *count += 1;
                    *count
                };
                let result = self.scripted(job, path, visit, script).await;
                if kind == Kind::Interaction(QueueInteraction::HumanCall) {
                    let interaction = self.interaction_of(&job.id).await;
                    let (outcome, outputs) = match result {
                        JobResult::Outcome {
                            outcome, outputs, ..
                        } => (outcome.to_string(), outputs),
                        other => panic!("a human call answers with an outcome: {other:?}"),
                    };
                    self.answer(interaction, &outcome, outputs).await;
                } else if let Some(subject) = script.suspends.get(&(path.to_owned(), visit)) {
                    self.suspend(&job.id, &subject.clone()).await;
                } else {
                    self.end_leased(&job.id, result).await;
                }
            }
            (kind, None) => panic!("the drive cannot end a job of {kind:?}"),
        }
    }

    /// The scripted end of the `visit`th job at `path`.
    async fn scripted(&self, job: &Job, path: &str, visit: u32, script: &Script) -> JobResult {
        if let Some(status) = script.statuses.get(&(path.to_owned(), visit)) {
            return JobResult::Status(*status);
        }
        let outcome = script
            .outcomes
            .get(&(path.to_owned(), visit))
            .or_else(|| script.outcomes.get(&(path.to_owned(), 0)))
            .cloned()
            .unwrap_or_else(|| {
                if job.kind == Kind::Interaction(QueueInteraction::HumanCall) {
                    "approve".to_owned()
                } else {
                    "done".to_owned()
                }
            });
        let required: Vec<String> = job.payload["bindings"]["required"]
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter_map(|name| name.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut outputs = Vec::new();
        for output in required {
            let text = script
                .documents
                .get(&(path.to_owned(), output.clone()))
                .cloned()
                .unwrap_or_else(|| format!("{path}@{visit}/{output}"));
            let sha = sha256_hex(text.as_bytes());
            self.writer
                .blobs()
                .put(&sha, text.as_bytes())
                .await
                .expect("the output is stored");
            outputs.push((Name::parse(&output).expect("a name"), Sha256(sha)));
        }
        let builtin = job.kind == Kind::Job(JobKind::BuiltinCall);
        let call = path.rsplit('/').next().unwrap_or(path);
        let mut facts = Vec::new();
        if script.pushes.contains(path) {
            facts.push(ReportedFact::Pushed(RevId(
                sha256_hex(format!("{path}@{visit}").as_bytes())[..40].to_owned(),
            )));
        }
        if builtin && call == "escalate" {
            facts.push(ReportedFact::Escalated(open_escalation(&self.queue).await));
        }
        let rewinding = super::convert::place_of(&job.payload["place"])
            .is_ok_and(|place| super::convert::in_rewind(&place));
        let effect = match call {
            _ if rewinding => None,
            "assign" if builtin => Some("assign".to_owned()),
            _ => script.makes.get(path).cloned(),
        };
        let made = effect
            .map(|effect| NewResource {
                effect,
                resource: json!({ "made_by": path, "visit": visit }),
                owner: Owner::WorkItem,
            })
            .into_iter()
            .collect();
        JobResult::Outcome {
            outcome: Outcome::parse(&outcome).expect("an outcome"),
            outputs,
            facts,
            made,
        }
    }

    /// Leases `job` and ends it with `result` through the writer.
    pub(super) async fn end_leased(&mut self, job: &JobId, result: JobResult) -> Written {
        let fence = self.lease(job).await;
        self.write(Finish::Leased {
            job: job.clone(),
            fence,
            end: result,
            usage: json!({}),
            continue_for: None,
        })
        .await
        .unwrap_or_else(|error| panic!("{job:?} ends: {error:?}"))
    }

    /// Leases `job`, opens the `answer` request `subject` on it, as its attempt does, and suspends
    /// it through the writer.
    pub(super) async fn suspend(&mut self, job: &JobId, subject: &Value) -> JobId {
        let fence = self.lease(job).await;
        let request = open_request(&self.queue, job, subject).await;
        let written = self
            .write(Finish::Leased {
                job: job.clone(),
                fence,
                end: JobResult::Suspended,
                usage: json!({}),
                continue_for: None,
            })
            .await
            .unwrap_or_else(|error| panic!("{job:?} suspends: {error:?}"));
        assert!(matches!(written, Written::Committed { .. }), "{written:?}");
        request
    }

    /// Answers `interaction` with `outcome` and `outputs` through the writer.
    pub(super) async fn answer(
        &mut self,
        interaction: InteractionId,
        outcome: &str,
        outputs: Vec<(Name, Sha256)>,
    ) -> Written {
        self.write(Finish::Answer {
            interaction,
            answer: answer(outcome),
            ending: InteractionEnding::Answered,
            outputs,
        })
        .await
        .unwrap_or_else(|error| panic!("the answer {outcome} is written: {error:?}"))
    }

    /// Answers the escalation `job` with `outcome`, `continue`, `steer` or `cancel`.
    pub(super) async fn answer_escalation(&mut self, job: &JobId, outcome: &str) -> Written {
        let interaction = self.interaction_of(job).await;
        self.answer(interaction, outcome, Vec::new()).await
    }

    /// Pins the work item with one base for each of `bases`, by repository key and commit.
    pub(super) async fn pin_item(&self, bases: &[(&str, &str)]) {
        self.admin
            .execute(
                "INSERT INTO mintswarm.work_item_pins \
                 (work_item_id, definitions_commit, settings_commit, pinned_at) \
                 SELECT id, repeat('a', 40), repeat('b', 40), now() FROM mintswarm.work_items",
                &[],
            )
            .await
            .expect("the pins are stored");
        for (repo, base) in bases {
            self.admin
                .execute(
                    "INSERT INTO mintswarm.work_item_bases (work_item_id, repo_key, base_commit) \
                     SELECT id, $1, $2 FROM mintswarm.work_items",
                    &[repo, base],
                )
                .await
                .expect("the base is stored");
        }
    }

    /// The run's current fence, from its owner row.
    pub(super) async fn fence(&self) -> runs::RunFence {
        let tx = self
            .queue
            .begin_locked()
            .await
            .expect("the transaction begins");
        let active = PgRuns::active_run_in(&tx, &project(), &issue())
            .await
            .expect("the run's tables answer");
        tx.rollback().await.expect("the transaction rolls back");
        active.expect("the run is active").1
    }

    /// The live escalations, oldest first.
    pub(super) async fn escalations(&self) -> Vec<JobId> {
        self.live_of(Kind::Interaction(QueueInteraction::Escalation))
            .await
            .into_iter()
            .map(|job| job.id)
            .collect()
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
        // A call job whose invocation the write finishes: a result that is not a suspension.
        let finishes = match &finish {
            Finish::Leased { end, .. } => !matches!(end, JobResult::Suspended),
            Finish::Observed { .. } | Finish::Exhausted { .. } => true,
            _ => false,
        };
        let path = match (&ended, finishes) {
            (Some(job), true) => self.paths().await.get(job).cloned(),
            _ => None,
        };
        let written = self.writer.write(&project(), &issue(), finish).await;
        if let Ok(Written::Committed { .. }) = &written {
            if let (Some(job), Some(path)) = (&ended, &path) {
                let stored = self
                    .count(
                        "run_results",
                        &format!("job_id = {} AND call_path = '{path}'", job.0),
                    )
                    .await;
                assert!(
                    stored >= 1,
                    "{path}: its result is in the commit that ends {job:?}"
                );
            }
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
            .filter(|job| job.payload["place"]["site"] == site)
            .cloned()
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
        // Every interaction a resource names is a live job of the item, whichever write ended,
        // deleted or withdrew the others.
        let live: Vec<i64> = item
            .jobs
            .iter()
            .map(|job| job.id.0.parse().expect("a decimal id"))
            .collect();
        let dangling: i64 = self
            .admin
            .query_one(
                "SELECT count(*) FROM mintswarm.run_resources \
                 WHERE owner_kind = 'interaction' AND NOT (owner_interaction = ANY($1))",
                &[&live],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(dangling, 0, "a resource names a job that is gone");
    }

    /// Registers the home runner as a live worker of the project with a free slot and the
    /// Claude Code harness, which fits the item's runner jobs.
    pub(super) async fn register_runner(&self) {
        self.admin
            .batch_execute(&format!(
                "INSERT INTO mintswarm.runners \
                 (runner_id, project_id, connected_instance, state, mode, workers_total, \
                  workers_free, public_key, capabilities, last_seen) \
                 VALUES ('{HOME}', '{PROJECT}', 'i1', 'online', 'worker', 1, 1, \
                  decode(repeat('ab', 32), 'hex'), \
                  '{{\"harnesses\": [{{\"id\": \"claude\", \"version\": \"1\", \"models\": []}}]}}', \
                  now())"
            ))
            .await
            .expect("the runner is stored");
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

/// Opens an `answer` request with `subject` on `job`, with its blocking edge, as an attempt's
/// request does before it suspends.
pub(super) async fn open_request(queue: &PgJobQueue, job: &JobId, subject: &Value) -> JobId {
    let kind = Kind::Interaction(QueueInteraction::Answer);
    let request = insert(
        queue,
        RecordedJob {
            job: item_job(kind, Executor::Interactive, json!({})),
            record: Some(NewInteraction {
                subject: subject.clone(),
                ..NewInteraction::default()
            }),
        },
    )
    .await;
    let tx = queue.begin_locked().await.expect("the transaction begins");
    let linked = PgJobQueue::link_in(
        &tx,
        &mintswarm_proto::job::queue::Edge {
            blocked: job.clone(),
            blocker: request.clone(),
            reason: mintswarm_proto::job::v1::BlockReason::Interaction,
        },
    )
    .await;
    tx.finish(linked)
        .await
        .expect("the request's edge is written");
    request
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
