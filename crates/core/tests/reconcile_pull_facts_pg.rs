//! The facts of `reconcile_pull`, run by real plane executors on a real database over the
//! in-memory tracker: `pr_opened` on the linked item at the pull request's `created_at`, once
//! across repeated runs; `pr_reverted` on the reverted pull request's item for a merged revert
//! pull request; both appended in the job's completion after its row locks and before the job
//! log's head, beside other writers without deadlock, and in the failure of a run that wrote the
//! pull row and left a team unread, once; and never on the pull request's number.
//!
//! Every wait polls with a bounded deadline. Runs only with `--features pg-tests` and a local
//! Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::executor::reconcile::TrackerReads;
use mintswarm_core::executor::reconcile::pull::{ReconcilePull, reconcile_pull_job};
use mintswarm_core::executor::reconcile::pull_facts::PullFactWriter;
use mintswarm_core::executor::{ExecutorReport, Handlers, PlaneExecutor, Timings};
use mintswarm_core::facts::PgFacts;
use mintswarm_core::facts::plane::{plane_fact, plane_item_at, plane_origin};
use mintswarm_core::item_dag::{ItemDag, ItemWrite, LockedItems, PgItemDag, TrackedItems};
use mintswarm_core::job_log::{NewEvent, PgJobLog, Source};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::testing::item_dag::{self as spec, PROJECT, full_row};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_core::tracker::ReadFailureKind;
use mintswarm_core::watch::{AdmissionSettings, ProjectActions, ProjectAdmission};
use mintswarm_domain::facts::catalogue::{PrAuthor, ProvenanceSource};
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::item_dag::RowWrite;
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_domain::queue::Retries;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{IssueType, Kinds, Login, PullDetail, RequestedReviewers};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, RetrySettings};
use mintswarm_proto::job::v1::JobKind;
use mintswarm_proto::otlp::{self, Export};
use tokio::time::Instant;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};

/// The project's tracker repository, whose full rows pull rows link to.
const TRACKER: &str = "o/r";
/// The project's code repository, whose pull requests are reconciled.
const CODE: &str = "o/code";
const BEE: &str = "mintswarm-dev-bee[bot]";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const HEAD: &str = "89abcdef0123456789abcdef0123456789abcdef";
/// When every test pull request was opened.
const CREATED: &str = "2027-01-15T08:00:00Z";
/// When every merged test pull request was merged.
const MERGED: &str = "2027-01-16T12:30:00Z";
/// The team a review is requested from.
const TEAM: &str = "core";

const RECONCILE_PULL_ROWS: &str =
    "SELECT id FROM mintswarm.jobs WHERE kind = 'JOB_KIND_RECONCILE_PULL'";
const FACTS_HEAD_ROW: &str = "SELECT feed_id FROM mintswarm.facts_head";
const JOB_LOG_HEAD_ROW: &str = "SELECT item_seq FROM mintswarm.job_log_head";

/// Short timings: a 30 s lease no attempt outlives under load, renewed every second, a 200 ms
/// expiry tick and a 100 ms poll.
const TIMINGS: Timings = Timings {
    lease: Duration::from_secs(30),
    renew: Duration::from_secs(1),
    expiry_tick: Duration::from_millis(200),
    grace: Duration::ZERO,
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(20);

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn key(number: u64) -> PullKey {
    PullKey::new(project(), CODE, PrNumber(number))
}

fn settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![login("zmij")],
            ..Trust::default()
        },
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId(COMMIT.to_owned()),
        definitions_commit: RevId(COMMIT.to_owned()),
        short_title: None,
    }
}

/// Retries with a 1 s backoff and attempts to spare, so a failed run is retried soon.
fn retries() -> RetrySettings {
    RetrySettings {
        default: Retries {
            max_attempts: 10,
            backoff_seconds: 1,
        },
        ..RetrySettings::default()
    }
}

/// The instance id of the plane process the tests' executors run as, unless a test names another.
const INSTANCE: &str = "0190a9b8-0000-7000-8000-000000000001";
/// Another plane process's instance id, as after a restart or on a second instance.
const OTHER_INSTANCE: &str = "0190a9b8-0000-7000-8000-000000000003";

/// The fact writer of the plane process `instance`.
fn writer(instance: &str) -> PullFactWriter {
    PullFactWriter {
        origin: plane_origin(instance, "plane-host"),
        factory: vec![login(BEE), login(KEEPER)],
    }
}

/// Open pull request `number` on `branch` by `author`, opened at [`CREATED`].
fn pull(number: u64, branch: &str, author: &str) -> PullDetail {
    PullDetail {
        number: PrNumber(number),
        url: format!("https://github.com/{CODE}/pull/{number}"),
        title: format!("Pull {number}"),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(branch.to_owned()),
        head: RevId(HEAD.to_owned()),
        head_repo: Some(CODE.to_owned()),
        labels: Vec::new(),
        mergeable: None,
        mergeable_state: None,
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: Some(login(author)),
        body: String::new(),
        created_at: CREATED.to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: Some("2027-01-15T09:00:00Z".to_owned()),
        closed_at: None,
    }
}

/// [`pull`], merged at [`MERGED`].
fn merged(number: u64, branch: &str, author: &str) -> PullDetail {
    PullDetail {
        state: "closed".to_owned(),
        merged: true,
        merge_commit: Some(RevId(COMMIT.to_owned())),
        merged_at: Some(MERGED.to_owned()),
        merged_by: Some(login(KEEPER)),
        closed_at: Some(MERGED.to_owned()),
        ..pull(number, branch, author)
    }
}

/// GitHub's revert of pull request `reverted`, as pull request `number` on its
/// `revert-<reverted>-…` branch, with the body GitHub writes.
fn revert(number: u64, reverted: u64, branch: &str) -> PullDetail {
    PullDetail {
        title: format!("Revert \"Pull {reverted}\""),
        body: format!("Reverts {CODE}#{reverted}\r\n\r\nIt broke the build."),
        ..merged(number, &format!("revert-{reverted}-{branch}"), "alice")
    }
}

/// `time` in Unix nanoseconds.
fn nanos(time: &str) -> u64 {
    parse_utc_seconds(time).expect("a GitHub time") * 1_000_000_000
}

/// A plane `state_changed` of issue `number`, unique to `round`, as another writer appends it.
fn other_fact(number: u64, round: usize) -> Export {
    let item = plane_item_at(
        Host::Github,
        TRACKER,
        IssueNumber(number),
        IssueType::Implementation,
        Vec::new(),
    )
    .expect("an item");
    let origin = plane_origin("0190a9b8-0000-7000-8000-000000000002", "other-host");
    plane_fact(&origin, item, |item, provenance| {
        Fact::StateChanged(LogFact {
            item,
            time: 1_767_000_000_000_000_000 + u64::try_from(round).unwrap_or(0),
            concerns: None,
            attributes: kinds::StateChanged {
                provenance,
                from: "planning".to_owned(),
                to: "queued".to_owned(),
                cause: None,
                delivery: None,
            },
        })
    })
    .expect("a plane fact")
}

/// A plane event of a job no test plans, as another writer appends it.
fn other_event() -> NewEvent {
    NewEvent {
        job_id: Some(1_000_000),
        project_id: None,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane { runner: None },
        at: None,
        kind: "k".into(),
        body: Vec::new(),
        runner_job: None,
    }
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// Polls `check` every 20 ms until it holds, failing the test after [`DEADLINE`].
async fn until<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Whether another transaction holds the rows `select` names: `select ... FOR UPDATE NOWAIT`
/// in a transaction of `prober`'s, rolled back after.
async fn held(prober: &Client, select: &str) -> bool {
    prober.batch_execute("BEGIN").await.expect("a transaction");
    let probed = prober
        .query(&format!("{select} FOR UPDATE NOWAIT"), &[])
        .await;
    prober
        .batch_execute("ROLLBACK")
        .await
        .expect("the probe rolls back");
    match probed {
        Ok(_) => false,
        Err(error) if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) => true,
        Err(error) => panic!("the probe failed: {error}"),
    }
}

/// A migrated database holding project [`PROJECT`], with a fake tracker and the project's
/// loaded settings.
struct World {
    db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    dag: PgItemDag,
    tracker: Arc<FakeTracker>,
    admission: ProjectAdmission,
}

impl World {
    async fn new() -> Self {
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
        let admission = ProjectAdmission::default();
        admission.set(&project(), settings());
        admission.record_verdict(&project(), ProbeVerdict::Passed);
        let pool = pool_on(&db);
        Self {
            queue: PgJobQueue::new(pool.clone()),
            dag: PgItemDag::new(pool),
            tracker: Arc::new(FakeTracker::new(login(BEE))),
            admission,
            admin,
            db,
        }
    }

    /// Writes a full row of tracker issue `issue`, an implementation.
    async fn full(&self, issue: u64) {
        let mut tx = self.dag.begin().await.expect("the test store answers");
        let key = spec::key(issue);
        tx.write(ItemWrite::new(
            key.clone(),
            RowWrite::Insert(full_row(key)),
            None,
        ))
        .await
        .expect("the full row is written");
        tx.commit().await.expect("the test store answers");
    }

    /// An executor running `reconcile_pull` on a queue of its own, with the fact writer when
    /// `facts` is set.
    fn executor(&self, facts: bool) -> PlaneExecutor {
        self.executor_as(facts.then_some(INSTANCE))
    }

    /// An executor running `reconcile_pull` on a queue of its own, writing facts as the plane
    /// process `instance` when one is given.
    fn executor_as(&self, instance: Option<&str>) -> PlaneExecutor {
        let queue = PgJobQueue::new(pool_on(&self.db));
        let handler = ReconcilePull::new(
            queue.clone(),
            Arc::new(TrackerReads::new(Arc::clone(&self.tracker))),
            self.admission.clone(),
            HashMap::from([(project(), "O/R".to_owned())]),
        );
        let handler = match instance {
            Some(instance) => handler.with_facts(writer(instance)),
            None => handler,
        };
        let mut handlers = Handlers::new();
        handlers.insert(Kind::Job(JobKind::ReconcilePull), Arc::new(handler));
        PlaneExecutor::start(
            queue,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            retries(),
            TIMINGS,
            |_: &ExecutorReport<'_>| {},
        )
    }

    /// Plans the `reconcile_pull` of pull request `number`.
    async fn plan(&self, number: u64) {
        self.queue
            .coalesce(reconcile_pull_job(&key(number), 0))
            .await
            .expect("the job is planned");
    }

    /// Plans the `reconcile_pull` of pull request `number` and waits until it succeeded.
    async fn reconcile(&self, number: u64) {
        let before = self.attempts("ATTEMPT_OUTCOME_KIND_SUCCEEDED").await;
        self.plan(number).await;
        until("the reconcile_pull", async || {
            self.attempts("ATTEMPT_OUTCOME_KIND_SUCCEEDED").await > before && self.jobs().await == 0
        })
        .await;
    }

    async fn count(&self, sql: &str) -> i64 {
        self.admin
            .query_one(sql, &[])
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// How many `reconcile_pull` jobs are on the queue.
    async fn jobs(&self) -> i64 {
        self.count("SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_RECONCILE_PULL'")
            .await
    }

    /// How many `reconcile_pull` attempts ended with `outcome`.
    async fn attempts(&self, outcome: &str) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.job_attempts \
                 WHERE kind = 'JOB_KIND_RECONCILE_PULL' AND outcome = $1",
                &[&outcome],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// A connection of its own that holds `row` `FOR UPDATE` in an open transaction.
    async fn hold(&self, row: &str) -> Client {
        let (holder, connection) = self
            .db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        holder.batch_execute("BEGIN").await.expect("a transaction");
        holder
            .batch_execute(&format!("{row} FOR UPDATE"))
            .await
            .expect("the lock is taken");
        holder
    }

    /// Waits until a session of the test database waits on a lock `holder` holds, such as the
    /// row [`World::hold`] took: a wait on any other lock, as on the queue's between two of the
    /// executor's own transactions, does not count.
    async fn until_blocked_by(&self, holder: &Client) {
        let pid: i32 = holder
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .expect("the holder answers")
            .get(0);
        until("a session waiting on the held row", async || {
            let blocked: i64 = self
                .admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))",
                    &[&pid],
                )
                .await
                .expect("the test database answers")
                .get(0);
            blocked > 0
        })
        .await;
    }

    fn facts(&self) -> PgFacts {
        PgFacts::new(pool_on(&self.db))
    }

    /// Every stored fact, in feed order.
    async fn every(&self) -> Vec<Fact> {
        self.facts()
            .every(100)
            .await
            .expect("the facts store answers")
            .iter()
            .map(|row| otlp::decode_bytes(row.signal, &row.bytes).expect("a stored fact decodes"))
            .collect()
    }

    /// Every stored fact whose item is issue `number`, in feed order.
    async fn facts_of(&self, number: u64) -> Vec<Fact> {
        self.every()
            .await
            .into_iter()
            .filter(|fact| fact.item().key().number() == number)
            .collect()
    }

    /// The stored `pr_opened` of issue `number`.
    async fn opened_of(&self, number: u64) -> Vec<LogFact<kinds::PrOpened>> {
        self.facts_of(number)
            .await
            .into_iter()
            .filter_map(|fact| match fact {
                Fact::PrOpened(fact) => Some(fact),
                _ => None,
            })
            .collect()
    }

    /// The stored `pr_reverted` of issue `number`.
    async fn reverted_of(&self, number: u64) -> Vec<LogFact<kinds::PrReverted>> {
        self.facts_of(number)
            .await
            .into_iter()
            .filter_map(|fact| match fact {
                Fact::PrReverted(fact) => Some(fact),
                _ => None,
            })
            .collect()
    }

    /// Asserts that no stored fact names one of `pulls` as its item.
    async fn none_on(&self, pulls: &[u64]) {
        for pr in pulls {
            assert_eq!(
                self.facts_of(*pr).await,
                [],
                "no fact on the PR's number #{pr}"
            );
        }
    }
}

fn no_requests() -> RequestedReviewers {
    RequestedReviewers {
        users: Vec::new(),
        teams: Vec::new(),
        bots: Vec::new(),
    }
}

#[tokio::test]
async fn a_linked_pull_stores_pr_opened_at_its_created_at_on_its_item() {
    let world = World::new().await;
    world.full(4).await;
    world.full(5).await;
    world.tracker.add_pull(pull(40, "mintswarm/4-x", BEE));
    world.tracker.add_pull(pull(42, "feat/5-y", "alice"));
    let _executor = world.executor(true);
    world.reconcile(40).await;
    world.reconcile(42).await;

    let opened = world.opened_of(4).await;
    assert_eq!(opened.len(), 1, "{opened:?}");
    let fact = &opened[0];
    assert_eq!(fact.time, nanos(CREATED));
    assert_eq!(fact.item.key().repository(), "r");
    assert_eq!(fact.item.kind(), IssueType::Implementation);
    assert_eq!(fact.attributes.provenance.source, ProvenanceSource::Plane);
    assert_eq!(fact.attributes.pr.number, 40);
    assert_eq!(fact.attributes.pr.authored_by, PrAuthor::Factory);

    let opened = world.opened_of(5).await;
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0].attributes.pr.number, 42);
    assert_eq!(opened[0].attributes.pr.authored_by, PrAuthor::Human);
    world.none_on(&[40, 42]).await;
}

#[tokio::test]
async fn reconciling_again_stores_no_second_pr_opened() {
    let world = World::new().await;
    world.full(4).await;
    let _executor = world.executor(true);
    for round in 0..3 {
        world.tracker.add_pull(PullDetail {
            title: format!("Round {round}"),
            ..pull(40, "mintswarm/4-x", BEE)
        });
        world.reconcile(40).await;
    }
    assert_eq!(
        world.attempts("ATTEMPT_OUTCOME_KIND_SUCCEEDED").await,
        3,
        "three runs"
    );
    let opened = world.opened_of(4).await;
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(world.every().await.len(), 1);
}

#[tokio::test]
async fn another_plane_instance_reconciling_again_stores_no_second_row() {
    let world = World::new().await;
    world.full(4).await;
    world.tracker.add_pull(merged(40, "mintswarm/4-x", BEE));
    world.tracker.add_pull(revert(41, 40, "mintswarm/4-x"));
    let first = world.executor_as(Some(INSTANCE));
    world.reconcile(40).await;
    world.reconcile(41).await;
    drop(first);
    assert_eq!(world.every().await.len(), 2, "pr_opened and pr_reverted");

    // A restarted or second plane process writes other bytes for the same facts.
    world.tracker.add_pull(PullDetail {
        title: "Retitled".to_owned(),
        ..merged(40, "mintswarm/4-x", BEE)
    });
    let _second = world.executor_as(Some(OTHER_INSTANCE));
    world.reconcile(40).await;
    world.reconcile(41).await;
    assert_eq!(world.opened_of(4).await.len(), 1);
    assert_eq!(world.reverted_of(4).await.len(), 1);
    let every = world.every().await;
    assert_eq!(every.len(), 2, "{every:?}");
}

#[tokio::test]
async fn a_merged_revert_stores_pr_reverted_on_the_reverted_pr_s_item() {
    let world = World::new().await;
    world.full(4).await;
    world.full(6).await;
    // The revert of a merged pull request of item 4.
    world.tracker.add_pull(merged(40, "mintswarm/4-x", BEE));
    world.tracker.add_pull(revert(41, 40, "mintswarm/4-x"));
    // A revert that is not merged.
    world.tracker.add_pull(PullDetail {
        merged: false,
        merged_at: None,
        state: "open".to_owned(),
        ..revert(51, 40, "mintswarm/4-x")
    });
    // The revert of a pull request of item 6 that was never merged.
    world.tracker.add_pull(pull(60, "mintswarm/6-x", BEE));
    world.tracker.add_pull(revert(61, 60, "mintswarm/6-x"));
    // The revert of a pull request the tracker does not find.
    world.tracker.add_pull(revert(71, 70, "mintswarm/6-z"));
    // The revert of a merged pull request whose branch names no full row.
    world.tracker.add_pull(merged(80, "mintswarm/99-x", BEE));
    world.tracker.add_pull(revert(81, 80, "mintswarm/99-x"));
    let _executor = world.executor(true);
    for revert in [41, 51, 61, 71, 81] {
        world.reconcile(revert).await;
    }

    let reverted = world.reverted_of(4).await;
    assert_eq!(reverted.len(), 1, "{reverted:?}");
    let fact = &reverted[0];
    assert_eq!(fact.time, nanos(MERGED), "the revert's merged_at");
    assert_eq!(fact.attributes.provenance.source, ProvenanceSource::Plane);
    assert_eq!(fact.attributes.pr.number, 40);
    assert_eq!(fact.attributes.pr.authored_by, PrAuthor::Factory);
    assert_eq!(fact.attributes.revert_pr, 41);
    let every = world.every().await;
    assert_eq!(
        every.len(),
        1,
        "no pr_opened for a revert branch, and nothing for the other reverts: {every:?}"
    );
    world.none_on(&[40, 41, 51, 60, 61, 70, 71, 80, 81]).await;
}

#[tokio::test]
async fn pull_facts_follow_the_row_locks_and_precede_the_job_log_head() {
    // With `facts_head` held, the completion waits on it holding the job's row and not the job
    // log's head.
    let world = World::new().await;
    world.full(4).await;
    world.tracker.add_pull(pull(40, "mintswarm/4-x", BEE));
    let holder = world.hold(FACTS_HEAD_ROW).await;
    let _executor = world.executor(true);
    world.plan(40).await;
    world.until_blocked_by(&holder).await;
    assert!(
        held(&world.admin, RECONCILE_PULL_ROWS).await,
        "the job's row is locked"
    );
    assert!(
        !held(&world.admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    assert!(world.every().await.is_empty());
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the fact", async || world.opened_of(4).await.len() == 1).await;
    until("the job's success", async || world.jobs().await == 0).await;
    assert_eq!(world.attempts("ATTEMPT_OUTCOME_KIND_SUCCEEDED").await, 1);

    // With the job log's head held, the completion still commits its fact: nothing before the
    // append takes the head.
    let world = World::new().await;
    world.full(4).await;
    world.tracker.add_pull(pull(40, "mintswarm/4-x", BEE));
    let holder = world.hold(JOB_LOG_HEAD_ROW).await;
    let _executor = world.executor(true);
    world.plan(40).await;
    until("the fact while the head is held", async || {
        world.opened_of(4).await.len() == 1
    })
    .await;
    holder.batch_execute("COMMIT").await.expect("the hold ends");
}

#[tokio::test]
async fn pull_completions_with_facts_beside_job_log_appends_finish_without_deadlock() {
    const PULLS: u64 = 8;
    const ROUNDS: usize = 20;
    let world = World::new().await;
    for issue in 1..=PULLS {
        world.full(issue).await;
        world
            .tracker
            .add_pull(pull(40 + issue, &format!("mintswarm/{issue}-x"), BEE));
    }
    let _first = world.executor(true);
    let _second = world.executor(true);
    for issue in 1..=PULLS {
        world.plan(40 + issue).await;
    }
    let log = PgJobLog::new(pool_on(&world.db));
    let facts = world.facts();
    let logs = async {
        for _ in 0..ROUNDS {
            log.append(other_event())
                .await
                .expect("the job log appends");
        }
    };
    let appends = async {
        for round in 0..ROUNDS {
            let appended = facts
                .append(&[other_fact(100, round)])
                .await
                .expect("the facts append");
            assert_eq!(appended.stored, 1);
        }
    };
    let completions = until("every reconcile_pull", async || world.jobs().await == 0);
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(logs, appends, completions)
    })
    .await
    .expect("every writer ends");
    for issue in 1..=PULLS {
        let opened = world.opened_of(issue).await;
        assert_eq!(opened.len(), 1, "#{issue}: {opened:?}");
        assert_eq!(opened[0].attributes.pr.number, 40 + issue);
    }
    assert_eq!(
        world.attempts("ATTEMPT_OUTCOME_KIND_FAILED").await,
        0,
        "no attempt failed, on a deadlock or otherwise"
    );
    assert_eq!(world.facts_of(100).await.len(), ROUNDS);
}

#[tokio::test]
async fn an_unread_team_failure_stores_pr_opened_in_fail_s_transaction_once() {
    let world = World::new().await;
    world.full(4).await;
    let pr = PrNumber(50);
    world.tracker.add_pull(pull(50, "mintswarm/4-x", BEE));
    world.tracker.set_requested_reviewers(
        &pr,
        RequestedReviewers {
            teams: vec![TEAM.to_owned()],
            ..no_requests()
        },
    );
    // The opening run, by a handler that writes no facts, opens the team's review request job.
    let opening = world.executor(false);
    world.reconcile(50).await;
    drop(opening);
    assert!(world.every().await.is_empty());

    // The request is removed while the team's members fail to read: every run writes the pull
    // row and then fails on the unread team.
    world
        .tracker
        .fail_team_members(TEAM, ReadFailureKind::Other);
    world.tracker.set_requested_reviewers(&pr, no_requests());
    world.tracker.add_pull(PullDetail {
        title: "Retitled".to_owned(),
        ..pull(50, "mintswarm/4-x", BEE)
    });
    let holder = world.hold(FACTS_HEAD_ROW).await;
    let _executor = world.executor(true);
    world.plan(50).await;
    world.until_blocked_by(&holder).await;
    assert!(
        held(&world.admin, RECONCILE_PULL_ROWS).await,
        "the failing attempt holds the job's row"
    );
    assert!(
        !held(&world.admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    assert!(world.every().await.is_empty());
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the failure's fact", async || {
        world.opened_of(4).await.len() == 1
    })
    .await;
    assert_eq!(world.attempts("ATTEMPT_OUTCOME_KIND_FAILED").await, 1);
    assert_eq!(world.jobs().await, 1, "the job is retried");

    // The retries fail again and store no second row.
    until("a failed retry", async || {
        world.attempts("ATTEMPT_OUTCOME_KIND_FAILED").await >= 2
    })
    .await;
    assert_eq!(world.opened_of(4).await.len(), 1);

    // Once the members read, the run succeeds and stores no second row either.
    world.tracker.set_team_members(TEAM, vec![login("grace")]);
    until("the readable run", async || {
        world.attempts("ATTEMPT_OUTCOME_KIND_SUCCEEDED").await == 2 && world.jobs().await == 0
    })
    .await;
    let opened = world.opened_of(4).await;
    assert_eq!(opened.len(), 1, "{opened:?}");
    assert_eq!(opened[0].attributes.pr.number, 50);
    world.none_on(&[50]).await;
}

#[tokio::test]
async fn no_fact_lands_on_the_pr_s_number_and_an_unlinked_pull_stores_none() {
    let world = World::new().await;
    // A branch naming an issue with no full row, and one naming no issue.
    world.tracker.add_pull(pull(43, "feat/99-x", BEE));
    world.tracker.add_pull(pull(44, "someone/branch", BEE));
    let _executor = world.executor(true);
    world.reconcile(43).await;
    world.reconcile(44).await;
    let every = world.every().await;
    assert!(every.is_empty(), "{every:?}");
}
