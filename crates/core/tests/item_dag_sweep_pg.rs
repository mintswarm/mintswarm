//! The DAG's sweep on a real job queue and `PgItemDag`, over the in-memory tracker and pull
//! listing: the trusted listing's pairs with and without a checkpoint, the active set, the pull
//! listing with its page bounds and its deletion of old unlinked rows, the commit's edges and
//! checkpoint, the runs that plan no commit, a project that does not evaluate, and a sweep never
//! lowering a held `reconcile_pull`.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{ActionTable, Trust, TrustMatch};
use mintswarm_core::executor::reconcile::pull::reconcile_pull_job;
use mintswarm_core::executor::{
    Done, ExecutorReport, HandlerFuture, Handlers, PlaneExecutor, PlaneJobHandler, Timings,
};
use mintswarm_core::item_dag::sweep::{
    CLOSED_PULL_PAGES, SweepCommitHandler, SweepHandler, SweepProject, plan_sweep,
};
use mintswarm_core::item_dag::{
    ItemDag, ItemWrite, LockedItems, Mark, PgItemDag, PullWrite, TrackedItems,
};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::queue::{SWEEP_PRIORITY, evaluate_key};
use mintswarm_core::state_sync::store::{CheckpointStore, PgCheckpoints};
use mintswarm_core::testing::item_dag::full_row;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::{FakePulls, FakeTracker, PullListingCall};
use mintswarm_core::watch::{AdmissionSettings, ProjectAdmission};
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::item_dag::pull::{
    PullFacts, PullKey, PullRow, PullRowWrite, PullState as RowState, reconcile_pull_key,
};
use mintswarm_domain::item_dag::{Edge, EdgeKind, ItemKey, ItemRow, RowWrite, reconcile_key};
use mintswarm_domain::tracker::{Issue, IssueType, Kinds, Login};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{MAX_PAGES, PullState, PullSummary};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, RetrySettings, Successors};
use mintswarm_proto::job::v1::JobKind;
use serde_json::Value;
use tokio::time::Instant;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
/// The tracker repository, the one `full_row`'s keys use.
const REPO: &str = "o/r";
/// The project's code repository.
const CODE: &str = "o/code";
const BOT: &str = "bee[bot]";
const LABEL: &str = "mintswarm";
/// The fake's clock, which dates every listing: the commit's `since`.
const NOW: &str = "2026-12-10T10:00:00Z";
/// A checkpoint before [`NOW`].
const CHECKPOINT: &str = "2026-12-01T00:00:00Z";

const TIMINGS: Timings = Timings {
    lease: Duration::from_secs(1),
    renew: Duration::from_millis(200),
    expiry_tick: Duration::from_millis(200),
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(20);

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn key(issue: u64) -> ItemKey {
    ItemKey::new(project(), REPO, IssueNumber(issue))
}

fn pull_key(repository: &str, number: u64) -> PullKey {
    PullKey::new(project(), repository, PrNumber(number))
}

fn trust() -> Trust {
    Trust {
        labels: vec![LABEL.to_owned()],
        authors: Vec::new(),
        r#match: TrustMatch::Any,
    }
}

fn admission_settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: trust(),
        kinds: Kinds::issue_types([]),
        grace: Duration::from_secs(600),
        state: None,
        actions: ActionTable::default(),
        commit: RevId("c".repeat(40)),
        short_title: None,
        components: None,
        component_names: BTreeSet::new(),
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` as a time.
fn at(text: &str) -> SystemTime {
    let seconds = mintswarm_domain::time::parse_utc_seconds(text).expect("a UTC time");
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// A trusted issue `number`, open or closed.
fn issue(number: u64, open: bool) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: if open { "open" } else { "closed" }.to_owned(),
        labels: vec![LABEL.to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login("maintainer".to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// Pull request `number` as a listing shows it, updated at `updated`, closed at `closed` when
/// given.
fn summary(number: u64, updated: &str, closed: Option<&str>) -> PullSummary {
    PullSummary {
        number: PrNumber(number),
        head: BranchName(format!("feat/{}-x", number + 100)),
        head_sha: "a".repeat(40),
        state: if closed.is_some() {
            PullState::Closed
        } else {
            PullState::Open
        },
        draft: false,
        merged_at: None,
        closed_at: closed.map(str::to_owned),
        updated_at: updated.to_owned(),
    }
}

/// The pull row of `key` on `branch`, updated at `updated` and closed at `closed`, linked to
/// `item`.
fn pull_row(
    key: PullKey,
    branch: &str,
    updated: Option<&str>,
    closed: Option<&str>,
    item: Option<ItemKey>,
) -> PullRow {
    let facts = PullFacts {
        title: "A pull".to_owned(),
        head_branch: branch.to_owned(),
        head_sha: "a".repeat(40),
        state: if closed.is_some() {
            RowState::Closed
        } else {
            RowState::Open
        },
        draft: false,
        requested_reviewers: Vec::new(),
        requested_teams: Vec::new(),
        approved_by: Vec::new(),
        changes_requested_by: Vec::new(),
        created_at: Some(at("2026-11-01T00:00:00Z")),
        updated_at: updated.map(at),
        merged_at: None,
        closed_at: closed.map(at),
    };
    PullRow::new(key, facts, item)
}

/// A handler that completes every job at once.
struct Completes;

impl PlaneJobHandler for Completes {
    fn run(&self, _: mintswarm_proto::job::queue::Job) -> HandlerFuture {
        Box::pin(async {
            Ok(Done {
                usage: Value::Null,
                successors: Successors::default(),
            })
        })
    }
}

/// A job as the queue holds it.
#[derive(Debug)]
struct Row {
    id: i64,
    kind: String,
    priority: i32,
}

struct World {
    db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    dag: PgItemDag,
    tracker: Arc<FakeTracker>,
    store: Arc<PgCheckpoints>,
    pulls: Arc<FakePulls>,
    admission: ProjectAdmission,
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A migrated database holding [`PROJECT`], an empty tracker at [`NOW`], an empty pull
/// listing, and the project's settings loaded.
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
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let tracker = FakeTracker::new(Login(BOT.to_owned()));
    tracker.set_now(NOW);
    let admission = ProjectAdmission::default();
    admission.set(&project(), admission_settings());
    World {
        queue: PgJobQueue::new(pool_on(&db)),
        dag: PgItemDag::new(pool_on(&db)),
        store: Arc::new(PgCheckpoints::new(pool_on(&db))),
        tracker: Arc::new(tracker),
        pulls: Arc::new(FakePulls::new()),
        admission,
        admin,
        db,
    }
}

/// Polls `check` every 20 ms until it holds, failing the test after [`DEADLINE`].
async fn until<F: AsyncFnMut() -> bool>(what: &str, mut check: F) {
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

impl World {
    /// An executor running the sweep and its commit for the project, which evaluates when
    /// `evaluates`, over `code`, and completing the jobs of `completed` at once.
    fn executor(&self, evaluates: bool, code: &[&str], completed: &[JobKind]) -> PlaneExecutor {
        let queue = PgJobQueue::new(pool_on(&self.db));
        let sweep = SweepHandler::new(
            queue.clone(),
            self.dag.clone(),
            Arc::clone(&self.pulls),
            self.admission.clone(),
            [(
                project(),
                SweepProject {
                    repository: REPO.to_owned(),
                    listing: Arc::clone(&self.tracker),
                    store: Arc::clone(&self.store),
                    trust: trust(),
                    code_repositories: code.iter().map(|&code| code.to_owned()).collect(),
                    evaluates,
                },
            )],
        );
        let commit =
            SweepCommitHandler::new([(project(), REPO.to_owned(), Arc::clone(&self.store))]);
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Sweep),
            Arc::new(sweep) as Arc<dyn PlaneJobHandler>,
        );
        handlers.insert(Kind::Job(JobKind::SweepCommit), Arc::new(commit));
        for kind in completed {
            handlers.insert(Kind::Job(*kind), Arc::new(Completes));
        }
        PlaneExecutor::start(
            queue,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            RetrySettings::default(),
            TIMINGS,
            |_: &ExecutorReport<'_>| {},
        )
    }

    /// Plans one sweep of the project and waits until an attempt of it succeeded.
    async fn sweep(&self) {
        let before = self.sweeps().await;
        plan_sweep(&self.queue, &project())
            .await
            .expect("the sweep is planned");
        until("the sweep", async || self.sweeps().await > before).await;
    }

    async fn count(
        &self,
        text: &str,
        params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    ) -> i64 {
        self.admin
            .query_one(text, params)
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// How many sweep attempts succeeded.
    async fn sweeps(&self) -> i64 {
        self.count(
            "SELECT count(*) FROM mintswarm.job_attempts \
             WHERE kind = 'JOB_KIND_SWEEP' AND outcome = 'ATTEMPT_OUTCOME_KIND_SUCCEEDED'",
            &[],
        )
        .await
    }

    /// How many jobs of `kind` are on the queue.
    async fn jobs(&self, kind: &str) -> i64 {
        self.count(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = $1",
            &[&kind],
        )
        .await
    }

    /// The job holding coalesce key `key`, if any.
    async fn row(&self, key: &str) -> Option<Row> {
        self.admin
            .query_opt(
                "SELECT id, kind, priority FROM mintswarm.jobs WHERE coalesce_key = $1",
                &[&key],
            )
            .await
            .expect("the test database answers")
            .map(|row| Row {
                id: row.get(0),
                kind: row.get(1),
                priority: row.get(2),
            })
    }

    /// The job of `key`, which must be on the queue.
    async fn must(&self, key: &str) -> Row {
        self.row(key)
            .await
            .unwrap_or_else(|| panic!("no job holds {key}"))
    }

    /// Whether the edge "`blocked` blocked by `blocker`" is a `pipeline` edge.
    async fn pipeline(&self, blocked: &Row, blocker: &Row) -> bool {
        self.count(
            "SELECT count(*) FROM mintswarm.job_blocks \
             WHERE blocked_id = $1 AND blocker_id = $2 AND reason = 'BLOCK_REASON_PIPELINE'",
            &[&blocked.id, &blocker.id],
        )
        .await
            == 1
    }

    /// The jobs blocking the one `sweep_commit`, each with its reason, which must be
    /// `pipeline`.
    async fn commit_blockers(&self) -> BTreeSet<i64> {
        let rows = self
            .admin
            .query(
                "SELECT b.blocker_id, b.reason FROM mintswarm.job_blocks b \
                 JOIN mintswarm.jobs j ON j.id = b.blocked_id \
                 WHERE j.kind = 'JOB_KIND_SWEEP_COMMIT'",
                &[],
            )
            .await
            .expect("the test database answers");
        rows.iter()
            .map(|row| {
                assert_eq!(row.get::<_, &str>(1), "BLOCK_REASON_PIPELINE");
                row.get(0)
            })
            .collect()
    }

    async fn checkpoint(&self) -> Option<String> {
        self.store.load(REPO).await.expect("the store answers")
    }

    /// Commits `writes` to the DAG in one locked transaction.
    async fn seed(&self, writes: impl IntoIterator<Item = ItemWrite>) {
        let mut tx = self.dag.begin().await.expect("begin");
        for write in writes {
            tx.write(write).await.expect("a seed write");
        }
        tx.commit().await.expect("commit of a seed");
    }

    /// Inserts the pull rows `rows`.
    async fn seed_pulls(&self, rows: impl IntoIterator<Item = PullRow>) {
        let mut tx = self.dag.begin().await.expect("begin");
        for row in rows {
            tx.write_pull(PullWrite {
                key: row.key.clone(),
                row: PullRowWrite::Insert(row),
                expected: None,
                phase_since: Mark::Now,
                ready_at: Mark::Keep,
            })
            .await
            .expect("a pull insert");
        }
        tx.commit().await.expect("commit of the pulls");
    }

    /// Whether the pull row of `key` is stored.
    async fn has_pull(&self, key: &PullKey) -> bool {
        let mut tx = self.dag.begin().await.expect("begin");
        let found = tx.pull(key).await.expect("a pull read").is_some();
        tx.rollback().await.expect("rollback of a read");
        found
    }

    /// Asserts the pair of number `number`: its `reconcile` and `evaluate` at
    /// [`SWEEP_PRIORITY`], the `evaluate` blocked by the `reconcile` through a `pipeline` edge.
    async fn assert_pair(&self, number: u64) {
        let reconcile = self.must(&reconcile_key(&key(number))).await;
        let evaluate = self
            .must(&evaluate_key(&project(), &IssueNumber(number)))
            .await;
        assert_eq!(reconcile.kind, "JOB_KIND_RECONCILE");
        assert_eq!(reconcile.priority, SWEEP_PRIORITY, "#{number}");
        assert_eq!(evaluate.priority, SWEEP_PRIORITY, "#{number}");
        assert!(self.pipeline(&evaluate, &reconcile).await, "#{number}");
    }

    /// Whether number `number` has an `evaluate` job.
    async fn evaluated(&self, number: u64) -> bool {
        self.row(&evaluate_key(&project(), &IssueNumber(number)))
            .await
            .is_some()
    }
}

/// A full admitted open row of `issue` blocked by `blockers`.
fn admitted(issue: u64, blockers: &[ItemKey]) -> ItemWrite {
    let row = ItemRow {
        admitted: true,
        ..full_row(key(issue))
    };
    ItemWrite::new(key(issue), RowWrite::Insert(row), None).with_edges(
        blockers
            .iter()
            .map(|blocker| Edge {
                kind: EdgeKind::BlockedBy,
                to: blocker.clone(),
            })
            .collect(),
    )
}

#[tokio::test]
async fn without_a_checkpoint_every_trusted_issue_gets_its_pair() {
    let world = world().await;
    world.tracker.add_issue(issue(1, true));
    world.tracker.add_issue(issue(2, false));
    world
        .admin
        .execute(
            "INSERT INTO mintswarm.work_items (project_id, issue, kind) \
             VALUES ($1, 1, 'WORK_ITEM_KIND_IMPLEMENTATION')",
            &[&PROJECT],
        )
        .await
        .expect("the work item is inserted");
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    for number in [1, 2] {
        world.assert_pair(number).await;
    }
}

#[tokio::test]
async fn with_a_checkpoint_the_open_issues_and_those_updated_since_get_their_pairs() {
    let world = world().await;
    world
        .store
        .advance(REPO, CHECKPOINT)
        .await
        .expect("the checkpoint is stored");
    world.tracker.add_issue(issue(1, true));
    world.tracker.add_issue(issue(2, false));
    world.tracker.add_issue(issue(3, false));
    world
        .tracker
        .set_updated(&IssueNumber(2), "2026-12-05T00:00:00Z");
    world
        .tracker
        .set_updated(&IssueNumber(3), "2026-11-01T00:00:00Z");
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_pair(1).await;
    world.assert_pair(2).await;
    assert!(world.row(&reconcile_key(&key(3))).await.is_none());
    assert!(!world.evaluated(3).await);
}

#[tokio::test]
async fn the_active_set_gets_pairs_for_full_rows_and_a_reconcile_for_blocking_stubs() {
    let world = world().await;
    world.tracker.add_issue(issue(1, true));
    world.seed([admitted(1, &[]), admitted(5, &[key(6)])]).await;
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_pair(1).await;
    world.assert_pair(5).await;
    let stub = world.must(&reconcile_key(&key(6))).await;
    assert_eq!(stub.priority, SWEEP_PRIORITY);
    assert!(!world.evaluated(6).await, "a stub gets its reconcile alone");
    for kind in ["JOB_KIND_RECONCILE", "JOB_KIND_EVALUATE"] {
        assert_eq!(
            world
                .count(
                    "SELECT count(*) FROM mintswarm.jobs WHERE kind = $1 AND issue = 1",
                    &[&kind],
                )
                .await,
            1,
            "{kind}"
        );
    }
    // #1's reconcile and evaluate, #5's, and #6's reconcile: each blocks the commit once.
    let mut planned = BTreeSet::new();
    for job in [
        reconcile_key(&key(1)),
        evaluate_key(&project(), &IssueNumber(1)),
        reconcile_key(&key(5)),
        evaluate_key(&project(), &IssueNumber(5)),
        reconcile_key(&key(6)),
    ] {
        planned.insert(world.must(&job).await.id);
    }
    assert_eq!(world.commit_blockers().await, planned);
}

#[tokio::test]
async fn the_pull_listing_plans_moved_pulls_and_deletes_old_unlinked_rows() {
    let world = world().await;
    world
        .store
        .advance(REPO, CHECKPOINT)
        .await
        .expect("the checkpoint is stored");
    let two_days = Some("2026-12-08T09:00:00Z");
    let an_hour = Some("2026-12-10T09:00:00Z");
    world.seed([admitted(130, &[])]).await;
    world
        .seed_pulls([
            pull_row(pull_key(CODE, 11), "feat/111-x", None, None, None),
            pull_row(
                pull_key(CODE, 12),
                "feat/112-x",
                Some("2026-12-09T00:00:00Z"),
                None,
                None,
            ),
            pull_row(
                pull_key(CODE, 13),
                "feat/113-x",
                Some("2026-12-09T00:00:00Z"),
                None,
                None,
            ),
            pull_row(pull_key(CODE, 20), "feat/120-x", two_days, two_days, None),
            pull_row(
                pull_key("o/gone", 21),
                "feat/121-x",
                two_days,
                two_days,
                None,
            ),
            pull_row(
                pull_key(CODE, 22),
                "feat/130-x",
                two_days,
                two_days,
                Some(key(130)),
            ),
            pull_row(pull_key(CODE, 23), "feat/123-x", an_hour, an_hour, None),
            pull_row(pull_key(CODE, 24), "feat/124-x", two_days, two_days, None),
            pull_row(
                pull_key("o/failing", 25),
                "feat/125-x",
                two_days,
                two_days,
                None,
            ),
            pull_row(
                pull_key("acme/widgets", 26),
                "feat/126-x",
                two_days,
                two_days,
                None,
            ),
        ])
        .await;
    for pull in [
        summary(10, "2026-12-09T00:00:00Z", None),
        summary(11, "2026-12-09T00:00:00Z", None),
        summary(12, "2026-12-09T05:00:00Z", None),
        summary(13, "2026-12-09T00:00:00Z", None),
        summary(14, "2026-11-20T00:00:00Z", Some("2026-11-20T00:00:00Z")),
        summary(24, "2026-12-09T00:00:00Z", Some("2026-12-08T09:00:00Z")),
    ] {
        world.pulls.put(CODE, pull);
    }
    world.pulls.fail("o/failing");
    world.pulls.fail("acme/widgets");
    let _executor = world.executor(true, &[CODE, "o/failing", "Acme/Widgets"], &[]);
    world.sweep().await;

    for number in [10, 11, 12, 24] {
        let job = world
            .must(&reconcile_pull_key(&pull_key(CODE, number)))
            .await;
        assert_eq!(job.kind, "JOB_KIND_RECONCILE_PULL");
        assert_eq!(job.priority, SWEEP_PRIORITY, "#{number}");
    }
    for number in [13, 14] {
        assert!(
            world
                .row(&reconcile_pull_key(&pull_key(CODE, number)))
                .await
                .is_none(),
            "#{number}"
        );
    }

    let calls = world.pulls.calls();
    for (state, max_pages) in [
        (PullState::Open, MAX_PAGES),
        (PullState::Closed, CLOSED_PULL_PAGES),
    ] {
        assert!(
            calls.contains(&PullListingCall {
                repository: CODE.to_owned(),
                state,
                max_pages,
            }),
            "{calls:?}"
        );
    }

    assert!(
        !world.has_pull(&pull_key(CODE, 20)).await,
        "old and unlinked"
    );
    assert!(
        !world.has_pull(&pull_key("o/gone", 21)).await,
        "of a repository no longer configured"
    );
    for (key, why) in [
        (pull_key(CODE, 22), "linked"),
        (pull_key(CODE, 23), "closed an hour before"),
        (pull_key(CODE, 24), "planned by the run"),
        (pull_key("o/failing", 25), "its listing failed"),
        (
            pull_key("acme/widgets", 26),
            "its mixed-case listing failed",
        ),
    ] {
        assert!(world.has_pull(&key).await, "{key:?}: {why}");
    }
}

#[tokio::test]
async fn the_commit_waits_for_every_planned_job_and_stores_the_listing_date() {
    let world = world().await;
    world.tracker.add_issue(issue(1, true));
    world
        .pulls
        .put(CODE, summary(10, "2026-12-09T00:00:00Z", None));
    let _executor = world.executor(true, &[CODE], &[]);
    world.sweep().await;
    let mut planned = BTreeSet::new();
    for job in [
        reconcile_key(&key(1)),
        evaluate_key(&project(), &IssueNumber(1)),
        reconcile_pull_key(&pull_key(CODE, 10)),
    ] {
        planned.insert(world.must(&job).await.id);
    }
    assert_eq!(world.commit_blockers().await, planned);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.checkpoint().await, None, "not before its blockers");

    let _finishing = world.executor(
        true,
        &[CODE],
        &[
            JobKind::Reconcile,
            JobKind::Evaluate,
            JobKind::ReconcilePull,
        ],
    );
    until("the checkpoint", async || {
        world.checkpoint().await.as_deref() == Some(NOW)
    })
    .await;
}

#[tokio::test]
async fn a_cancelled_holder_or_a_failed_pull_listing_plans_no_commit() {
    let world = world().await;
    world.tracker.add_issue(issue(1, true));
    world
        .queue
        .coalesce(mintswarm_core::item_dag::trigger::reconcile_job(&key(1), 0))
        .await
        .expect("the reconcile is planned");
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE kind = 'JOB_KIND_RECONCILE'",
            &[],
        )
        .await
        .expect("the test database answers");
    let _executor = world.executor(true, &[CODE], &[]);
    world.sweep().await;
    assert_eq!(
        world.jobs("JOB_KIND_SWEEP_COMMIT").await,
        0,
        "a cancelled holder"
    );

    world
        .admin
        .execute(
            "DELETE FROM mintswarm.jobs WHERE kind = 'JOB_KIND_RECONCILE'",
            &[],
        )
        .await
        .expect("the test database answers");
    world.pulls.fail(CODE);
    world.sweep().await;
    assert_eq!(
        world.jobs("JOB_KIND_SWEEP_COMMIT").await,
        0,
        "a failed pull listing"
    );
}

#[tokio::test]
async fn a_project_that_does_not_evaluate_gets_reconcile_and_reconcile_pull_jobs_only() {
    let world = world().await;
    world.tracker.add_issue(issue(1, true));
    world.seed([admitted(5, &[])]).await;
    world
        .pulls
        .put(CODE, summary(10, "2026-12-09T00:00:00Z", None));
    let _executor = world.executor(false, &[CODE], &[]);
    world.sweep().await;
    for number in [1, 5] {
        assert!(
            world.row(&reconcile_key(&key(number))).await.is_some(),
            "#{number}"
        );
    }
    assert!(
        world
            .row(&reconcile_pull_key(&pull_key(CODE, 10)))
            .await
            .is_some()
    );
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 0);
    assert_eq!(world.jobs("JOB_KIND_SWEEP_COMMIT").await, 1);
}

#[tokio::test]
async fn a_sweep_never_lowers_a_triggered_reconcile_pull() {
    let world = world().await;
    let held = world
        .queue
        .coalesce(reconcile_pull_job(&pull_key(CODE, 10), 0))
        .await
        .expect("the reconcile_pull is planned");
    world
        .pulls
        .put(CODE, summary(10, "2026-12-09T00:00:00Z", None));
    let _executor = world.executor(true, &[CODE], &[]);
    world.sweep().await;
    let row = world.must(&reconcile_pull_key(&pull_key(CODE, 10))).await;
    assert_eq!(row.id.to_string(), held.job().0, "merged into the held job");
    assert_eq!(row.priority, 0);
    assert_eq!(world.commit_blockers().await, BTreeSet::from([row.id]));
}
