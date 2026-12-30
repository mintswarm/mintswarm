//! The `pin` handler and `PgPins` against a real database, with the fake host: the pins and
//! rows a run writes and the `prepare` it releases, absent stage files, rate limits and missing
//! documents that leave the item `queued` with nothing written, the program's sha256 and the
//! refused definitions, config pushed after pinning, re-pinning, the plane's clock, deletion
//! with the work item, the definitions digest of the rows read back, and the pins and pin
//! program migrations.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::STAGE_FILES;
use mintswarm_core::blob::{BlobStore, MemoryBlobs, PgBlobs};
use mintswarm_core::executor::pin::{GRANT_DROPPED, PIN_FAILED, PinHandler};
use mintswarm_core::executor::{Done, PlaneJobHandler};
use mintswarm_core::job_log::{JobEvents, PgJobLog, PgJobLogError};
use mintswarm_core::migrations;
use mintswarm_core::pins::{ItemPins, PgPins, PgPinsError, definitions_digest, pin_item};
use mintswarm_core::queue::{PgJobQueue, PgJobQueueError};
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RevId, WorkItemId};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::projection::QUEUED;
use mintswarm_domain::queue::{Retries, RetryDecision};
use mintswarm_proto::job::counters::WorkItem;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::planner::{PlanEnd, enter};
use mintswarm_proto::job::projection::{ItemJobs, ItemView, JobView, project};
use mintswarm_proto::job::queue::{
    AttemptFailure, Edge, EdgeEnd, Fenced, Holder, Job, JobQueue, LoggedOutcome, NewEdge, NewJob,
    NewJobScope, NewWorkItem, RetrySettings, TakeFilter,
};
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{BlockReason, Executor, JobKind, JobStatus, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

/// The plane's App slug-to-role pairs the pins load with: the keeper's.
fn pairs() -> Vec<(String, AppRole)> {
    vec![("mintswarm-dev-keeper".to_owned(), AppRole::Keeper)]
}

/// The rows a pinned item stores: the definitions and settings rows the fixture
/// serves (4 + 3 + 3) plus one per stage file, so a new stage needs no edit here. It counts an
/// item without pipeline definitions: each pipeline document, and each referenced file without a
/// row of its own, adds one.
const PINNED_ROWS: i64 = (4 + 3 + 3 + STAGE_FILES.len()) as i64;

const PROJECT: &str = "p";
const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SETTINGS_HEAD: &str = "5555555555555555555555555555555555555555";
const NEW_BASE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const NEW_SETTINGS_HEAD: &str = "6666666666666666666666666666666666666666";

const SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";
const NEW_SETTINGS: &str = "pipeline:\n  plan:\n    approval:\n      mode: human\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 2 }\n";
const REPOSITORY: &str = "components:\n  api:\n    paths: [\"api/**\"]\n";
const MAPPING: &str = "kinds:\n  source: labels\n";
const PLAN_STAGE: &str = "---\nname: plan\ndescription: Plans.\ncapabilities: [read, shell]\n\
                          tier: strong\n---\n# Plan\n";

const REVIEW_STAGE: &str = "---\nname: review\ndescription: Reviews.\ncapabilities: [read]\n\
                            tier: strong\n---\n# Review\n";

const UP: &str = include_str!("../migrations/mintswarm/migrations/20261203231555_pins.up.sql");
const DOWN: &str = include_str!("../migrations/mintswarm/migrations/20261203231555_pins.down.sql");
const PROGRAM_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261214110018_pin_program.up.sql");
const PROGRAM_DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261214110018_pin_program.down.sql");
const POLICY_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261220101921_pin_policy.up.sql");
/// The item rules, which belong to the pins, so they go before [`DOWN`] and come back last.
const ITEM_RULES_UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261226113634_item_permission_rules.up.sql");
const ITEM_RULES_DOWN: &str = include_str!(
    "../migrations/mintswarm/migrations/20261226113634_item_permission_rules.down.sql"
);

/// The path of the pipeline document the program tests put.
const PIPELINE: &str = ".mintswarm/pipelines/p.yaml";

/// The ending a test's deletions give.
fn withdrawn() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Run,
    }
}

/// `settings` with the `approval.plan` knob at `mode`.
fn with_mode(settings: &str, mode: &str) -> String {
    format!("{settings}approval:\n  plan:\n    mode: {mode}\n    threshold: 80\n")
}

/// A pipeline document with a `check_verdict` call site whose mode and threshold are read
/// through `$setting.approval.plan`.
const VERDICT_PIPELINE: &str = "version: 1\n\
agents:\n  writer: { model: m1 }\n  assessor: { model: m2 }\n\
artefacts:\n  plan: {}\n\
actions:\n\
\x20 write:\n    impl: { kind: agent, agent: writer }\n    outputs: { plan: plan }\n\
\x20 assess:\n    impl: { kind: agent, agent: assessor }\n    outputs: { verdict: verdict }\n\
pipelines:\n  p:\n    trigger: { issue: { type: Task } }\n    state: implementing\n\
\x20   calls:\n      - call: write\n      - call: check_verdict\n        params:\n\
\x20         assessment: assess\n          mode: $setting.approval.plan.mode\n\
\x20         threshold: $setting.approval.plan.threshold\n";

/// Serves the project as [`serve_on`] does, with the approval knob at `mode` in `settings` and
/// the pipeline document `pipeline` at `base`.
fn serve_program_on(
    host: &FakeHost,
    base: &str,
    settings_head: &str,
    settings: &str,
    mode: &str,
    pipeline: &str,
) {
    serve_on(host, base, settings_head, &with_mode(settings, mode));
    host.put_file("o/a", base, PIPELINE, pipeline);
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// The project: one repository `o/a` on `main`, definitions in tree, settings on the
/// `mintswarm-settings` ref.
fn project_record() -> ProjectRecord {
    record(PROJECT, &[("o/a", "main")], "o/a")
}

/// Serves every document of the project on `host`: definitions at `base`, settings at
/// `settings_head` with `settings`, and both heads.
fn serve_on(host: &FakeHost, base: &str, settings_head: &str, settings: &str) {
    host.set_head("o/a", "main", base);
    host.set_head("o/a", "mintswarm-settings", settings_head);
    host.put_file("o/a", base, ".mintswarm/definitions.yaml", "{}\n");
    host.put_file("o/a", base, ".mintswarm/repositories/o--a.yaml", REPOSITORY);
    host.put_file(
        "o/a",
        base,
        ".mintswarm/pipelines/agents/plan.md",
        PLAN_STAGE,
    );
    host.put_file("o/a", settings_head, "settings.yaml", settings);
    host.put_file("o/a", settings_head, "mappings/default.yaml", MAPPING);
}

fn serve() -> Arc<FakeHost> {
    let host = FakeHost::new();
    serve_on(&host, BASE, SETTINGS_HEAD, SETTINGS);
    Arc::new(host)
}

struct Setup {
    _db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    pins: PgPins,
    pool: Pool,
}

impl Setup {
    async fn new() -> Self {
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
        let pool = pool_on(&db);
        let queue = PgJobQueue::new(pool.clone());
        Self {
            _db: db,
            admin,
            pins: PgPins::new(queue.clone()),
            queue,
            pool,
        }
    }

    fn handler(&self, host: Arc<FakeHost>) -> PinHandler<FakeHost, PgBlobs> {
        PinHandler::new(
            host,
            self.pins.clone(),
            Arc::new(PgBlobs::new(self.pool.clone())),
            PgJobLog::new(self.pool.clone()),
            [project_record()],
            pairs(),
        )
    }

    /// Enters issue `issue` into work as `planner::enter` plans it: `pin`, `prepare` and
    /// `release`, with their edges. Returns the jobs' ids, in that order.
    async fn enter(&self, issue: u64) -> Vec<JobId> {
        let planned = enter(WorkItem::new(WorkItemKind::Implementation));
        let jobs = planned
            .jobs
            .iter()
            .map(|job| NewJob {
                scope: NewJobScope::Item(NewWorkItem {
                    project: ProjectId(PROJECT.into()),
                    issue: IssueNumber(issue),
                    kind: WorkItemKind::Implementation,
                    parent: None,
                }),
                kind: job.kind,
                executor: job.executor,
                requirements: json!({}),
                payload: job.payload.clone(),
                priority: 0,
                delay: Duration::ZERO,
                coalesce_key: None,
            })
            .collect();
        let end = |end: &PlanEnd| match end {
            PlanEnd::Job(index) => EdgeEnd::New(*index),
            other => panic!("enter plans no {other:?} end"),
        };
        let edges = planned
            .edges
            .iter()
            .map(|edge| NewEdge {
                blocked: end(&edge.blocked),
                blocker: end(&edge.blocker),
                reason: edge.reason,
            })
            .collect();
        self.queue
            .insert(jobs, edges)
            .await
            .expect("the jobs insert")
    }

    async fn item_of(&self, job: &JobId) -> WorkItemId {
        let row = self
            .admin
            .query_one(
                "SELECT work_item_id FROM mintswarm.jobs WHERE id = $1",
                &[&key(job)],
            )
            .await
            .expect("the job is there");
        WorkItemId(row.get::<_, i64>(0).to_string())
    }

    /// Takes the ready `pin` job, runs `handler` on it and ends it as the executor does.
    /// Returns the taken job and the run's result, with the retry decision of a failure.
    async fn run_pin(
        &self,
        handler: &PinHandler<FakeHost, PgBlobs>,
    ) -> (Job, Result<Done, (AttemptFailure, RetryDecision)>) {
        let taken = self
            .queue
            .take(
                TakeFilter {
                    executor: Executor::Plane,
                    runner: None,
                    kinds: Some(vec![Kind::Job(JobKind::Pin)]),
                    limit: 1,
                    retries: RetrySettings::default(),
                },
                Holder::Plane("test".into()),
                Duration::from_secs(30),
            )
            .await
            .expect("the take answers")
            .pop()
            .expect("a pin job is ready");
        let result = handler.run(taken.job.clone()).await;
        let result = match result.map_err(|failed| failed.failure) {
            Ok(done) => {
                let completed = self
                    .queue
                    .complete(
                        taken.fence,
                        LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                        done.usage.clone(),
                        done.successors.clone(),
                        None,
                    )
                    .await
                    .expect("the completion answers");
                assert!(matches!(completed, Fenced::Accepted(_)));
                Ok(done)
            }
            Err(failure) => {
                let decision = self
                    .queue
                    .fail(taken.fence, failure, Value::Null, Retries::default())
                    .await
                    .expect("the failure answers");
                let Fenced::Accepted(decision) = decision else {
                    panic!("the fence is current");
                };
                Err((failure, decision))
            }
        };
        (taken.job, result)
    }

    async fn count(&self, sql: &str, item: &WorkItemId) -> i64 {
        self.admin
            .query_one(sql, &[&item_key(item)])
            .await
            .expect("the count answers")
            .get(0)
    }

    /// The pins, bases and rows of `item`.
    async fn stored(&self, item: &WorkItemId) -> (i64, i64, i64) {
        (
            self.count(
                "SELECT count(*) FROM mintswarm.work_item_pins WHERE work_item_id = $1",
                item,
            )
            .await,
            self.count(
                "SELECT count(*) FROM mintswarm.work_item_bases WHERE work_item_id = $1",
                item,
            )
            .await,
            self.count(
                "SELECT count(*) FROM mintswarm.job_config WHERE work_item_id = $1",
                item,
            )
            .await,
        )
    }

    /// The item's `msw-state`, projected from its live jobs and edges.
    async fn state(&self, item: &WorkItemId) -> &'static str {
        let jobs = self
            .admin
            .query(
                "SELECT id, kind, attempts, lease_epoch > 0 FROM mintswarm.jobs \
                 WHERE work_item_id = $1",
                &[&item_key(item)],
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
            .collect();
        let edges = self
            .admin
            .query(
                "SELECT b.blocked_id, b.blocker_id, b.reason FROM mintswarm.job_blocks b \
                 JOIN mintswarm.jobs j ON j.id = b.blocked_id WHERE j.work_item_id = $1",
                &[&item_key(item)],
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

    /// The seconds from the plane's clock to the job's `not_before`.
    async fn wait_of(&self, job: &JobId) -> f64 {
        self.admin
            .query_one(
                "SELECT extract(epoch FROM not_before - now())::float8 \
                 FROM mintswarm.jobs WHERE id = $1",
                &[&key(job)],
            )
            .await
            .expect("the job is there")
            .get(0)
    }

    /// Makes the job due now.
    async fn due(&self, job: &JobId) {
        self.admin
            .execute(
                "UPDATE mintswarm.jobs SET not_before = now() WHERE id = $1",
                &[&key(job)],
            )
            .await
            .expect("the job updates");
    }
}

impl Setup {
    /// The stored `program_sha256` of `item`.
    async fn program_column(&self, item: &WorkItemId) -> Option<String> {
        self.admin
            .query_one(
                "SELECT program_sha256 FROM mintswarm.work_item_pins WHERE work_item_id = $1",
                &[&item_key(item)],
            )
            .await
            .expect("the pins are there")
            .get(0)
    }

    /// The stored `policy_sha256` of `item`.
    async fn policy_column(&self, item: &WorkItemId) -> Option<String> {
        self.admin
            .query_one(
                "SELECT policy_sha256 FROM mintswarm.work_item_pins WHERE work_item_id = $1",
                &[&item_key(item)],
            )
            .await
            .expect("the pins are there")
            .get(0)
    }

    /// The bodies of the events of `kind`, of every job, in the log's order.
    async fn bodies(&self, kind: &str) -> Vec<Value> {
        self.admin
            .query(
                "SELECT body FROM mintswarm.job_log WHERE kind = $1 ORDER BY item_seq",
                &[&kind],
            )
            .await
            .expect("the job log reads")
            .iter()
            .map(|row| serde_json::from_slice(row.get(0)).expect("the body is JSON"))
            .collect()
    }

    /// The ready `pin` jobs a take finds, taken.
    async fn take_pins(&self) -> usize {
        self.queue
            .take(
                TakeFilter {
                    executor: Executor::Plane,
                    runner: None,
                    kinds: Some(vec![Kind::Job(JobKind::Pin)]),
                    limit: 10,
                    retries: RetrySettings::default(),
                },
                Holder::Plane("test".into()),
                Duration::from_secs(30),
            )
            .await
            .expect("the take answers")
            .len()
    }
}

/// The sha256 of the row of `pins` for the pipeline document [`PIPELINE`], when it has one.
fn pipeline_sha256(pins: &ItemPins) -> Option<String> {
    pins.rows
        .iter()
        .find(|row| row.path.0 == PIPELINE.as_bytes())
        .and_then(|row| row.sha256.clone())
}

fn key(job: &JobId) -> i64 {
    job.0.parse().expect("a numeric job id")
}

fn item_key(item: &WorkItemId) -> i64 {
    item.0.parse().expect("a numeric work item id")
}

#[tokio::test]
async fn the_pin_handler_writes_pins_and_rows_and_unblocks_prepare() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    assert_eq!(setup.state(&item).await, QUEUED);
    let handler = setup.handler(serve());
    let (_, result) = setup.run_pin(&handler).await;
    let done = result.expect("the pin succeeds");
    assert_eq!(done.usage, json!({ "written": true }));

    let pins = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    assert_eq!(pins.pins.definitions, RevId(BASE.to_owned()));
    assert_eq!(pins.pins.settings, RevId(SETTINGS_HEAD.to_owned()));
    assert_eq!(pins.bases.len(), 1);
    assert_eq!(pins.rows.len() as i64, PINNED_ROWS);
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));

    // The pin is gone and prepare has no blocker left: it is the fresh frontier.
    let blockers: i64 = setup
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.job_blocks WHERE blocked_id = $1",
            &[&key(&jobs[1])],
        )
        .await
        .expect("the count answers")
        .get(0);
    assert_eq!(blockers, 0);
    let pin_left: i64 = setup
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("the count answers")
        .get(0);
    assert_eq!(pin_left, 0);
    assert_eq!(setup.state(&item).await, QUEUED);
}

#[tokio::test]
async fn an_absent_stage_file_is_stored_with_a_null_sha256() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let handler = setup.handler(serve());
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    let sha256_of = async |document: &str| -> Option<String> {
        setup
            .admin
            .query_one(
                "SELECT sha256 FROM mintswarm.job_config \
                 WHERE work_item_id = $1 AND document = $2",
                &[&item_key(&item), &document],
            )
            .await
            .expect("the row is there")
            .get(0)
    };
    assert_eq!(sha256_of("pipelines/agents/review.md").await, None);
    assert_eq!(sha256_of("tenets.yaml").await, None);
    let plan = sha256_of("pipelines/agents/plan.md").await;
    assert_eq!(plan, Some(sha256_hex(PLAN_STAGE.as_bytes())));
    let blobs = PgBlobs::new(setup.pool.clone());
    assert_eq!(
        blobs
            .get(&sha256_hex(PLAN_STAGE.as_bytes()))
            .await
            .expect("the blob store answers")
            .as_deref(),
        Some(PLAN_STAGE.as_bytes())
    );
}

#[tokio::test]
async fn a_rate_limited_pin_leaves_the_item_queued_with_no_pins_or_rows() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = serve();
    let wait = Duration::from_secs(600);
    host.rate_limit(Some(wait));
    let handler = setup.handler(host);
    let (_, result) = setup.run_pin(&handler).await;
    let (failure, decision) = result.expect_err("a rate limit fails the pin");
    assert_eq!(failure.retry_after, Some(wait));
    assert!(matches!(decision, RetryDecision::Retry { .. }));

    let status: String = setup
        .admin
        .query_one(
            "SELECT status FROM mintswarm.jobs WHERE id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("the pin is there")
        .get(0);
    assert_eq!(status, JobStatus::Failed.as_str_name());
    assert!(setup.wait_of(&jobs[0]).await >= wait.as_secs_f64() - 5.0);
    let prepare_epoch: i64 = setup
        .admin
        .query_one(
            "SELECT lease_epoch FROM mintswarm.jobs WHERE id = $1",
            &[&key(&jobs[1])],
        )
        .await
        .expect("prepare is there")
        .get(0);
    assert_eq!(prepare_epoch, 0, "prepare was never leased");
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(setup.state(&item).await, QUEUED);
}

#[tokio::test]
async fn a_missing_required_document_leaves_the_item_queued_and_logs_its_class() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = serve();
    host.remove_file("o/a", SETTINGS_HEAD, "settings.yaml");
    let handler = setup.handler(host);
    assert_eq!(handler.reopen_exhausted(), Some(PENDING_RETRY));

    let (_, result) = setup.run_pin(&handler).await;
    let (failure, _) = result.expect_err("a missing document fails the pin");
    assert_eq!(failure.retry_after, Some(PENDING_RETRY));
    let refused: Option<SystemTime> = setup
        .admin
        .query_one(
            "SELECT refused_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("the pin is there")
        .get(0);
    assert_eq!(refused, None);
    let pending = PENDING_RETRY.as_secs_f64();
    let wait = setup.wait_of(&jobs[0]).await;
    assert!(wait >= pending - 5.0 && wait <= pending + 5.0, "{wait}");
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(setup.state(&item).await, QUEUED);

    let events = setup
        .admin
        .query(
            "SELECT body FROM mintswarm.job_log WHERE job_id = $1 AND kind = $2",
            &[&key(&jobs[0]), &PIN_FAILED],
        )
        .await
        .expect("the job log reads");
    assert_eq!(events.len(), 1);
    let body: Value =
        serde_json::from_slice(events[0].get::<_, &[u8]>(0)).expect("the body is JSON");
    assert_eq!(body["class"], "missing_document");
    assert_eq!(body["location"], "settings");
    assert_eq!(body["document"], "settings.yaml");
    assert_eq!(body["path"], "settings.yaml");

    // Run until its retries run out: no escalation, and it is re-opened PENDING_RETRY later.
    let mut decision = None;
    for _ in 0..Retries::default().max_attempts {
        setup.due(&jobs[0]).await;
        let (_, result) = setup.run_pin(&handler).await;
        decision = Some(result.expect_err("the document is still missing").1);
        if decision == Some(RetryDecision::Escalate) {
            break;
        }
    }
    assert_eq!(decision, Some(RetryDecision::Escalate));
    assert_eq!(setup.state(&item).await, QUEUED);
    let reopened = setup
        .queue
        .repeat_exhausted_kind(Kind::Job(JobKind::Pin), Retries::default(), PENDING_RETRY)
        .await
        .expect("the re-opening answers");
    assert_eq!(reopened, [jobs[0].clone()]);
    let wait = setup.wait_of(&jobs[0]).await;
    assert!(wait >= pending - 5.0 && wait <= pending + 5.0, "{wait}");
    let row = setup
        .admin
        .query_one(
            "SELECT attempts, refused_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("the pin is there");
    assert_eq!(row.get::<_, i32>(0), 0);
    assert_eq!(row.get::<_, Option<SystemTime>>(1), None);
    assert_eq!(setup.state(&item).await, QUEUED);
}

#[tokio::test]
async fn config_pushed_after_pinning_changes_no_pins_or_rows() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = serve();
    let handler = setup.handler(Arc::clone(&host));
    let (job, result) = setup.run_pin(&handler).await;
    result.expect("the pin succeeds");
    let before = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");

    // New heads and new settings on the host.
    serve_on(&host, NEW_BASE, NEW_SETTINGS_HEAD, NEW_SETTINGS);
    // A second run of the same job, as a retry after a crash would be.
    let done = handler.run(job).await.expect("a pinned item completes");
    assert_eq!(done.usage, json!({ "written": false }));
    assert_eq!(
        setup.pins.get(&item).await.expect("the pins read"),
        Some(before.clone())
    );

    // A second instance that pinned on the new config cannot move the pins.
    let blobs = PgBlobs::new(setup.pool.clone());
    let other = pin_item(&*host, &project_record(), &pairs(), &blobs)
        .await
        .expect("the new config pins")
        .pins;
    assert_ne!(other, before);
    assert!(
        !setup
            .pins
            .insert(&item, &other)
            .await
            .expect("the insert answers")
    );
    assert_eq!(
        setup.pins.get(&item).await.expect("the pins read"),
        Some(before)
    );

    // Two instances running at once on a fresh item: one write lands, whole.
    let jobs = setup.enter(2).await;
    let item = setup.item_of(&jobs[0]).await;
    let first = setup.handler(serve());
    let late = FakeHost::new();
    serve_on(&late, NEW_BASE, NEW_SETTINGS_HEAD, NEW_SETTINGS);
    let second = setup.handler(Arc::new(late));
    let job = setup
        .queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: Some(vec![Kind::Job(JobKind::Pin)]),
                limit: 1,
                retries: RetrySettings::default(),
            },
            Holder::Plane("test".into()),
            Duration::from_secs(30),
        )
        .await
        .expect("the take answers")
        .pop()
        .expect("the pin is ready")
        .job;
    let (a, b) = tokio::join!(first.run(job.clone()), second.run(job.clone()));
    let written = [a, b]
        .into_iter()
        .map(|done| done.expect("both runs end well").usage["written"] == json!(true))
        .filter(|written| *written)
        .count();
    assert_eq!(written, 1);
    let stored = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    let commit = &stored.pins.definitions.0;
    assert!(commit == BASE || commit == NEW_BASE);
    assert!(stored.rows.iter().all(|row| match row.location {
        mintswarm_config::LocationKind::Definitions => row.commit.0 == *commit,
        mintswarm_config::LocationKind::Settings => {
            row.commit == stored.pins.settings
        }
    }));
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));
    let again = first.run(job).await.expect("a pinned item completes");
    assert_eq!(again.usage, json!({ "written": false }));
    assert_eq!(
        setup.pins.get(&item).await.expect("the pins read"),
        Some(stored)
    );
}

#[tokio::test]
async fn a_repin_moves_every_pin_and_row_together() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let blobs = PgBlobs::new(setup.pool.clone());
    let first = pin_item(&*serve(), &project_record(), &pairs(), &blobs)
        .await
        .expect("the item pins")
        .pins;
    assert_eq!(first.program, None);
    assert!(
        setup
            .pins
            .insert(&item, &first)
            .await
            .expect("the insert answers")
    );
    assert_eq!(setup.program_column(&item).await, None);

    // A re-pin with definitions replaces the null program sha256, and one with a changed
    // pipeline document against other settings replaces it again.
    let host = FakeHost::new();
    serve_program_on(
        &host,
        BASE,
        SETTINGS_HEAD,
        SETTINGS,
        "judged",
        VERDICT_PIPELINE,
    );
    let judged = pin_item(&host, &project_record(), &pairs(), &blobs)
        .await
        .expect("the item pins with a program")
        .pins;
    assert!(judged.program.is_some());
    assert!(
        setup
            .pins
            .repin(&item, &judged)
            .await
            .expect("the re-pin answers")
    );
    assert_eq!(setup.program_column(&item).await, judged.program);
    assert_eq!(
        pipeline_sha256(&judged),
        Some(sha256_hex(VERDICT_PIPELINE.as_bytes()))
    );
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS + 1));
    let changed = VERDICT_PIPELINE.replace("model: m1", "model: m3");
    let host = FakeHost::new();
    serve_program_on(&host, BASE, NEW_SETTINGS_HEAD, SETTINGS, "human", &changed);
    let human = pin_item(&host, &project_record(), &pairs(), &blobs)
        .await
        .expect("the item pins with a program")
        .pins;
    assert!(human.program.is_some());
    assert_ne!(human.program, judged.program);
    // The policy has another source, so it is the same.
    assert_eq!(human.policy, judged.policy);
    assert!(
        setup
            .pins
            .repin(&item, &human)
            .await
            .expect("the re-pin answers")
    );
    let stored = setup.pins.get(&item).await.expect("the pins read");
    assert_eq!(stored.as_ref(), Some(&human));
    // The pipeline document's row moved with the others, to its new bytes.
    assert_eq!(
        pipeline_sha256(&human),
        Some(sha256_hex(changed.as_bytes()))
    );
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS + 1));

    let host = FakeHost::new();
    serve_on(&host, NEW_BASE, NEW_SETTINGS_HEAD, NEW_SETTINGS);
    host.put_file(
        "o/a",
        NEW_BASE,
        ".mintswarm/pipelines/agents/review.md",
        REVIEW_STAGE,
    );
    let mut moved: ItemPins = pin_item(&host, &project_record(), &pairs(), &blobs)
        .await
        .expect("the item pins again")
        .pins;
    assert!(
        setup
            .pins
            .repin(&item, &moved)
            .await
            .expect("the re-pin answers")
    );
    let stored = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    assert_eq!(stored, moved);
    // The new stage file changes the policy, and the re-pin moves its sha256.
    assert_ne!(moved.policy, human.policy);
    assert_eq!(setup.policy_column(&item).await, moved.policy);
    // A re-pin with no pipeline definitions sets the program sha256 back to null.
    assert_eq!(stored.program, None);
    assert_eq!(setup.program_column(&item).await, None);
    // Nor does it leave a row for the pipeline document.
    assert_eq!(pipeline_sha256(&stored), None);
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));
    assert_eq!(stored.pins.definitions, RevId(NEW_BASE.to_owned()));
    assert_eq!(stored.pins.settings, RevId(NEW_SETTINGS_HEAD.to_owned()));
    assert!(stored.bases.values().all(|base| base.0 == NEW_BASE));
    assert!(
        stored
            .rows
            .iter()
            .all(|row| row.commit.0 == NEW_BASE || row.commit.0 == NEW_SETTINGS_HEAD)
    );

    // A re-pin with fewer rows leaves none of the old ones behind.
    moved.rows.retain(|row| row.sha256.is_some());
    assert!(
        setup
            .pins
            .repin(&item, &moved)
            .await
            .expect("the re-pin answers")
    );
    assert_eq!(setup.stored(&item).await, (1, 1, 6));

    // A gone item is never pinned.
    let gone = WorkItemId("999999".into());
    assert!(
        !setup
            .pins
            .repin(&gone, &moved)
            .await
            .expect("the re-pin answers")
    );
    assert!(
        !setup
            .pins
            .insert(&gone, &moved)
            .await
            .expect("the insert answers")
    );
    assert_eq!(setup.pins.get(&gone).await.expect("the pins read"), None);
}

#[tokio::test]
async fn events_are_appended_only_with_the_pins_they_are_about() {
    let setup = Setup::new().await;
    let blobs = PgBlobs::new(setup.pool.clone());
    let pins = pin_item(&*serve(), &project_record(), &pairs(), &blobs)
        .await
        .expect("the item pins")
        .pins;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let events = JobEvents {
        job_id: key(&jobs[0]),
        project_id: Some(ProjectId(PROJECT.into())),
        issue: Some(IssueNumber(1)),
        attempt: None,
        lease_epoch: None,
        events: vec![
            ("first".to_owned(), b"1".to_vec()),
            ("second".to_owned(), b"2".to_vec()),
        ],
    };
    let logged = async || -> i64 {
        setup
            .admin
            .query_one("SELECT count(*) FROM mintswarm.job_log", &[])
            .await
            .expect("the log reads")
            .get(0)
    };
    let before = logged().await;

    // An append that fails takes the pins with it.
    let mut refused = events.clone();
    refused.issue = Some(IssueNumber(u64::MAX));
    let error = setup.pins.insert_with(&item, &pins, Some(&refused)).await;
    assert!(
        matches!(
            error,
            Err(PgPinsError::JobLog(PgJobLogError::OutOfRange(_)))
        ),
        "{error:?}"
    );
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(logged().await, before);

    // So does a row that cannot be stored, which the events come after.
    let mut twice = pins.clone();
    twice.rows.push(twice.rows[0].clone());
    let error = setup.pins.insert_with(&item, &twice, Some(&events)).await;
    assert!(matches!(error, Err(PgPinsError::Postgres(_))), "{error:?}");
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(logged().await, before);

    // Of two writers at once, one writes, and its events are the only ones.
    let (a, b) = tokio::join!(
        setup.pins.insert_with(&item, &pins, Some(&events)),
        setup.pins.insert_with(&item, &pins, Some(&events)),
    );
    let wrote = [a, b].map(|wrote| wrote.expect("the insert answers"));
    assert!(wrote[0] != wrote[1], "{wrote:?}");
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));
    assert_eq!(logged().await, before + 2);
    let again = setup.pins.insert_with(&item, &pins, Some(&events)).await;
    assert!(!again.expect("the insert answers"));
    // Nor does a gone item get any.
    let gone = WorkItemId("999999".into());
    let none = setup.pins.insert_with(&gone, &pins, Some(&events)).await;
    assert!(!none.expect("the insert answers"));
    assert_eq!(logged().await, before + 2);
}

#[tokio::test]
async fn the_pin_handler_pins_again_after_a_clear() {
    let setup = Setup::new().await;
    let host = serve();
    let handler = setup.handler(Arc::clone(&host));
    let other = setup.enter(2).await;
    let other = setup.item_of(&other[0]).await;
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    // An item without pins has none to clear.
    assert!(!setup.pins.clear(&item).await.expect("the clear answers"));
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    let first = setup.pins.get(&item).await.expect("the pins read");
    assert!(first.is_some());

    // Both heads move. A second `pin` job writes nothing while the item has pins.
    serve_on(&host, NEW_BASE, NEW_SETTINGS_HEAD, NEW_SETTINGS);
    let again = setup.enter(1).await;
    assert_eq!(setup.item_of(&again[0]).await, item);
    let done = setup.run_pin(&handler).await.1.expect("the pin succeeds");
    assert_eq!(done.usage, json!({ "written": false }));
    assert_eq!(setup.pins.get(&item).await.expect("the pins read"), first);

    // The clear removes the item's pins, bases and rows, and no other item's.
    assert!(setup.pins.clear(&item).await.expect("the clear answers"));
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(setup.pins.get(&item).await.expect("the pins read"), None);
    assert_eq!(setup.stored(&other).await, (1, 1, PINNED_ROWS));
    assert!(!setup.pins.clear(&item).await.expect("the clear answers"));

    // The next `pin` job stores the new commits.
    setup.enter(1).await;
    let done = setup.run_pin(&handler).await.1.expect("the pin succeeds");
    assert_eq!(done.usage, json!({ "written": true }));
    let blobs = PgBlobs::new(setup.pool.clone());
    let fresh = pin_item(&*host, &project_record(), &pairs(), &blobs)
        .await
        .expect("the new config pins")
        .pins;
    assert_eq!(fresh.pins.definitions, RevId(NEW_BASE.to_owned()));
    assert_eq!(fresh.pins.settings, RevId(NEW_SETTINGS_HEAD.to_owned()));
    assert_eq!(
        setup.pins.get(&item).await.expect("the pins read"),
        Some(fresh)
    );
}

#[tokio::test]
async fn pinned_at_is_the_plane_clock() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let blobs = PgBlobs::new(setup.pool.clone());
    let pins = pin_item(&*serve(), &project_record(), &pairs(), &blobs)
        .await
        .expect("the item pins")
        .pins;
    let clock = async || -> SystemTime {
        setup
            .admin
            .query_one("SELECT now()", &[])
            .await
            .expect("the clock reads")
            .get(0)
    };
    let pinned_at = async || -> SystemTime {
        setup
            .admin
            .query_one(
                "SELECT pinned_at FROM mintswarm.work_item_pins WHERE work_item_id = $1",
                &[&item_key(&item)],
            )
            .await
            .expect("the pins are there")
            .get(0)
    };
    let before = clock().await;
    assert!(
        setup
            .pins
            .insert(&item, &pins)
            .await
            .expect("the insert answers")
    );
    let after = clock().await;
    let first = pinned_at().await;
    assert!(
        before <= first && first <= after,
        "{before:?} {first:?} {after:?}"
    );

    tokio::time::sleep(Duration::from_millis(20)).await;
    let before = clock().await;
    assert!(
        setup
            .pins
            .repin(&item, &pins)
            .await
            .expect("the re-pin answers")
    );
    let after = clock().await;
    let second = pinned_at().await;
    assert!(
        before <= second && second <= after,
        "{before:?} {second:?} {after:?}"
    );
    assert!(second > first);

    // Outside a locked transaction the clock is unset, so a stamp cannot be written.
    let refused = setup
        .admin
        .execute(
            "INSERT INTO mintswarm.work_item_pins \
             (work_item_id, definitions_commit, settings_commit) VALUES ($1, $2, $2)",
            &[&item_key(&item), &BASE],
        )
        .await;
    assert!(refused.is_err(), "pinned_at has no default");
}

#[tokio::test]
async fn pins_go_with_their_work_item() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let handler = setup.handler(serve());
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));
    setup
        .queue
        .delete(jobs[1..].to_vec(), withdrawn())
        .await
        .expect("the jobs delete");
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(setup.pins.get(&item).await.expect("the pins read"), None);
}

#[tokio::test]
async fn the_pins_migration_reverts_and_applies_again() {
    let setup = Setup::new().await;
    setup
        .queue
        .schema_ready()
        .await
        .expect("the schema is ready");
    let tables = async || -> i64 {
        setup
            .admin
            .query_one(
                "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'mintswarm' \
                 AND c.relname IN ('work_item_pins', 'work_item_bases', 'job_config')",
                &[],
            )
            .await
            .expect("the catalogue reads")
            .get(0)
    };
    assert_eq!(tables().await, 3);
    for round in 0..2 {
        setup
            .admin
            .batch_execute(&format!(
                "SET search_path TO mintswarm; BEGIN; {ITEM_RULES_DOWN} {DOWN} COMMIT;"
            ))
            .await
            .expect("the down migration applies");
        assert_eq!(tables().await, 0, "round {round}");
        assert!(matches!(
            setup.queue.schema_ready().await,
            Err(PgJobQueueError::NotMigrated)
        ));
        setup
            .admin
            .batch_execute(&format!(
                "SET search_path TO mintswarm; BEGIN; {UP} {PROGRAM_UP} {POLICY_UP} \
                 {ITEM_RULES_UP} COMMIT;"
            ))
            .await
            .expect("the up migration applies");
        assert_eq!(tables().await, 3, "round {round}");
        setup
            .queue
            .schema_ready()
            .await
            .expect("the schema is ready");
    }
}

#[tokio::test]
async fn the_pin_handler_records_the_program_sha256() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = FakeHost::new();
    serve_program_on(
        &host,
        BASE,
        SETTINGS_HEAD,
        SETTINGS,
        "judged",
        VERDICT_PIPELINE,
    );
    let handler = setup.handler(Arc::new(host));
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    let pins = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    let sha256 = pins.program.clone().expect("a program is recorded");
    assert_eq!(setup.program_column(&item).await, Some(sha256.clone()));
    let blobs = PgBlobs::new(setup.pool.clone());
    let bytes = blobs
        .get(&sha256)
        .await
        .expect("the blob store answers")
        .expect("the program is stored");
    assert_eq!(sha256_hex(&bytes), sha256);
    // The pipeline document has a row, and its bytes are stored under the row's sha256.
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS + 1));
    let document = pipeline_sha256(&pins).expect("the pipeline document has a row");
    let bytes = blobs.get(&document).await.expect("the blob store answers");
    assert_eq!(bytes.as_deref(), Some(VERDICT_PIPELINE.as_bytes()));

    // A pin without pipeline definitions stores NULL.
    let jobs = setup.enter(2).await;
    let item = setup.item_of(&jobs[0]).await;
    let handler = setup.handler(serve());
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    assert_eq!(setup.program_column(&item).await, None);
    let pins = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    assert_eq!(pins.program, None);
}

/// Runs the pin on definitions `pipeline`, which the pin refuses with `class`, and checks the
/// refused job: no retry, no re-opening, nothing stored, and not taken again even once the
/// definitions are fixed.
async fn check_refused(pipeline: &str, class: &str) {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = Arc::new(FakeHost::new());
    serve_program_on(&host, BASE, SETTINGS_HEAD, SETTINGS, "judged", pipeline);
    let handler = setup.handler(Arc::clone(&host));
    let (_, result) = setup.run_pin(&handler).await;
    let (_, decision) = result.expect_err("the definitions fail the pin");
    assert_eq!(decision, RetryDecision::Refuse, "{class}");
    let refused: Option<SystemTime> = setup
        .admin
        .query_one(
            "SELECT refused_at FROM mintswarm.jobs WHERE id = $1",
            &[&key(&jobs[0])],
        )
        .await
        .expect("the pin is there")
        .get(0);
    assert!(refused.is_some(), "{class}");

    let events = setup
        .admin
        .query(
            "SELECT body FROM mintswarm.job_log WHERE job_id = $1 AND kind = $2",
            &[&key(&jobs[0]), &PIN_FAILED],
        )
        .await
        .expect("the job log reads");
    assert_eq!(events.len(), 1, "{class}");
    let body: Value =
        serde_json::from_slice(events[0].get::<_, &[u8]>(0)).expect("the body is JSON");
    assert_eq!(body["class"], class);
    assert!(
        body["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty()),
        "{body}"
    );
    assert_eq!(setup.stored(&item).await, (0, 0, 0), "{class}");
    assert_eq!(setup.state(&item).await, QUEUED, "{class}");

    // Due again, it is not taken, and nothing re-opens it.
    setup.due(&jobs[0]).await;
    assert_eq!(setup.take_pins().await, 0, "{class}");
    let reopened = setup
        .queue
        .repeat_exhausted_kind(Kind::Job(JobKind::Pin), Retries::default(), PENDING_RETRY)
        .await
        .expect("the re-opening answers");
    assert!(reopened.is_empty(), "{class}");

    // Fixing the definitions re-pins nothing: the job stays refused.
    host.put_file("o/a", BASE, PIPELINE, VERDICT_PIPELINE);
    setup.due(&jobs[0]).await;
    assert_eq!(setup.take_pins().await, 0, "{class}");
    assert_eq!(setup.stored(&item).await, (0, 0, 0), "{class}");
    assert_eq!(setup.state(&item).await, QUEUED, "{class}");
}

#[tokio::test]
async fn definitions_that_fail_to_compile_refuse_the_pin_job() {
    check_refused("version: 1\nunknown_key: 1\n", "pipeline_invalid").await;
}

#[tokio::test]
async fn definitions_with_imports_refuse_the_pin_job() {
    let pipeline = format!("imports:\n  - {{ pack: \"@acme/base\" }}\n{VERDICT_PIPELINE}");
    check_refused(&pipeline, "pipeline_imports").await;
}

#[tokio::test]
async fn a_later_settings_commit_moves_the_program_only_through_repin() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = Arc::new(FakeHost::new());
    serve_program_on(
        &host,
        BASE,
        SETTINGS_HEAD,
        SETTINGS,
        "judged",
        VERDICT_PIPELINE,
    );
    let handler = setup.handler(Arc::clone(&host));
    let (job, result) = setup.run_pin(&handler).await;
    result.expect("the pin succeeds");
    let before = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    assert!(before.program.is_some());

    // A new settings head with another mode: a handler re-run leaves the program.
    serve_program_on(
        &host,
        BASE,
        NEW_SETTINGS_HEAD,
        SETTINGS,
        "human",
        VERDICT_PIPELINE,
    );
    let done = handler.run(job).await.expect("a pinned item completes");
    assert_eq!(done.usage, json!({ "written": false }));
    assert_eq!(setup.program_column(&item).await, before.program);

    // pin_item and repin move it.
    let blobs = PgBlobs::new(setup.pool.clone());
    let moved = pin_item(&*host, &project_record(), &pairs(), &blobs)
        .await
        .expect("the new settings pin")
        .pins;
    assert_ne!(moved.program, before.program);
    assert!(
        setup
            .pins
            .repin(&item, &moved)
            .await
            .expect("the re-pin answers")
    );
    assert_eq!(setup.program_column(&item).await, moved.program);
}

#[tokio::test]
async fn the_pin_program_migration_reverts_and_applies_again() {
    let setup = Setup::new().await;
    let column = async || -> i64 {
        setup
            .admin
            .query_one(
                "SELECT count(*) FROM information_schema.columns \
                 WHERE table_schema = 'mintswarm' AND table_name = 'work_item_pins' \
                 AND column_name = 'program_sha256'",
                &[],
            )
            .await
            .expect("the catalogue reads")
            .get(0)
    };
    assert_eq!(column().await, 1);
    for round in 0..2 {
        setup
            .admin
            .batch_execute(&format!(
                "SET search_path TO mintswarm; BEGIN; {PROGRAM_DOWN} COMMIT;"
            ))
            .await
            .expect("the down migration applies");
        assert_eq!(column().await, 0, "round {round}");
        setup
            .admin
            .batch_execute(&format!(
                "SET search_path TO mintswarm; BEGIN; {PROGRAM_UP} COMMIT;"
            ))
            .await
            .expect("the up migration applies");
        assert_eq!(column().await, 1, "round {round}");
    }
}

/// Puts two grants at the settings head of `host` that the policy leaves out, for an agent that
/// does not exist, and gives their paths, in order.
fn put_dropped(host: &FakeHost) -> [&'static str; 2] {
    let paths = [
        "permissions/nobody/shell/a.yaml",
        "permissions/nobody/shell/b.yaml",
    ];
    for path in paths {
        let text = "version: 1\neffect: deny\nmatch: rm\n";
        host.put_file("o/a", SETTINGS_HEAD, path, text);
    }
    paths
}

#[tokio::test]
async fn the_pin_handler_stores_the_policy_and_logs_each_dropped_grant_once() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = serve();
    let paths = put_dropped(&host);
    let handler = setup.handler(Arc::clone(&host));
    let (job, result) = setup.run_pin(&handler).await;
    result.expect("the pin succeeds");

    let pins = setup.pins.get(&item).await.expect("the pins read");
    let sha256 = pins.and_then(|pins| pins.policy).expect("a policy");
    assert_eq!(setup.policy_column(&item).await, Some(sha256.clone()));
    let blobs = PgBlobs::new(setup.pool.clone());
    let bytes = blobs.get(&sha256).await.expect("the blob store answers");
    assert_eq!(sha256_hex(&bytes.expect("the policy is stored")), sha256);
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));

    let logged = setup.bodies(GRANT_DROPPED).await;
    let of: Vec<&Value> = logged.iter().map(|body| &body["path"]).collect();
    assert_eq!(of, paths);
    assert_eq!(logged[0]["agent"], "nobody");
    assert_eq!(logged[0]["effect"], "deny");
    assert_eq!(logged[0]["errors"][0]["code"], "UnknownAgent");

    // A second run of the job, as after a crash before its completion, appends nothing.
    let done = handler.run(job).await.expect("a pinned item completes");
    assert_eq!(done.usage, json!({ "written": false }));
    assert_eq!(setup.bodies(GRANT_DROPPED).await.len(), 2);
    // A clear takes the policy with the pins.
    assert!(setup.pins.clear(&item).await.expect("the clear answers"));
    assert_eq!(setup.pins.get(&item).await.expect("the pins read"), None);
}

#[tokio::test]
async fn two_pins_at_once_log_the_dropped_grants_of_one() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = serve();
    put_dropped(&host);
    let first = setup.handler(Arc::clone(&host));
    let second = setup.handler(host);
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(JobKind::Pin)]),
        limit: 1,
        retries: RetrySettings::default(),
    };
    let holder = Holder::Plane("test".into());
    let taken = setup.queue.take(filter, holder, Duration::from_secs(30));
    let job = taken.await.expect("the take answers").remove(0).job;
    let (a, b) = tokio::join!(first.run(job.clone()), second.run(job));
    a.expect("the run ends well");
    b.expect("the run ends well");
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));
    assert_eq!(setup.bodies(GRANT_DROPPED).await.len(), 2);
}

#[tokio::test]
async fn an_item_with_an_invalid_policy_waits_and_pins_itself_once_it_is_fixed() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = serve();
    put_dropped(&host);
    let path = "permissions/plan/shell/x.yaml";
    let text = "version: 1\neffect: deny\nmatch: \"git *\"\n";
    host.put_file("o/a", SETTINGS_HEAD, path, text);
    let handler = setup.handler(Arc::clone(&host));
    let (_, result) = setup.run_pin(&handler).await;
    let (failure, decision) = result.expect_err("the policy does not build");
    assert_eq!(failure.retry_after, Some(PENDING_RETRY));
    assert!(matches!(decision, RetryDecision::Retry { .. }));
    assert_eq!(setup.stored(&item).await, (0, 0, 0));
    assert_eq!(setup.state(&item).await, QUEUED);
    let failed = setup.bodies(PIN_FAILED).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["class"], "policy_invalid");
    assert_eq!(failed[0]["errors"][0]["file"], path);
    assert!(setup.bodies(GRANT_DROPPED).await.is_empty());

    host.remove_file("o/a", SETTINGS_HEAD, path);
    setup.due(&jobs[0]).await;
    setup.run_pin(&handler).await.1.expect("the pin succeeds");
    assert_eq!(setup.stored(&item).await, (1, 1, PINNED_ROWS));
    assert!(setup.policy_column(&item).await.is_some());
    assert_eq!(setup.bodies(GRANT_DROPPED).await.len(), 2);
}

#[tokio::test]
async fn the_rows_read_back_give_the_digest_of_the_rows_written() {
    let setup = Setup::new().await;
    let jobs = setup.enter(1).await;
    let item = setup.item_of(&jobs[0]).await;
    let host = FakeHost::new();
    serve_program_on(
        &host,
        BASE,
        SETTINGS_HEAD,
        SETTINGS,
        "judged",
        VERDICT_PIPELINE,
    );
    let mut pins = pin_item(&host, &project_record(), &pairs(), &MemoryBlobs::new())
        .await
        .expect("the item pins")
        .pins;
    let written = definitions_digest(&pins.rows);
    // Built out of the stored order.
    pins.rows.reverse();
    assert!(
        setup
            .pins
            .insert(&item, &pins)
            .await
            .expect("the pins are stored")
    );
    let read = setup
        .pins
        .get(&item)
        .await
        .expect("the pins read")
        .expect("the item is pinned");
    assert_ne!(
        read.rows, pins.rows,
        "the rows read back in the stored order"
    );
    assert_eq!(read.rows.len(), pins.rows.len());
    assert_eq!(definitions_digest(&read.rows), written);
    assert_eq!(definitions_digest(&pins.rows), written);
}
