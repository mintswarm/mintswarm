//! The DAG's sweep on a real job queue and `PgItemDag`, over the in-memory tracker and pull
//! listing: the first fill, an unchanged project, one changed issue, the active set's stubs, the
//! pull listing with its page bounds and its deletion of old unlinked rows, the commit's edges
//! and checkpoint, the runs that plan no commit, the time the updated issues are taken from, a
//! project that does not evaluate, and a sweep never lowering a held `reconcile_pull`. One sweep
//! runs over the GitHub tracker and a scripted local server, whose requests its line counts.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode, Trust, TrustPermission,
};
use mintswarm_core::executor::reconcile::pull::reconcile_pull_job;
use mintswarm_core::executor::reconcile::{Reconcile, TrackerReads};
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
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::queue::{SWEEP_PRIORITY, evaluate_key};
use mintswarm_core::state_sync::store::{CheckpointStore, PgCheckpoints};
use mintswarm_core::testing::item_dag::full_row;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::{FakeCall, FakePulls, FakeTracker, PullListingCall};
use mintswarm_core::tracker::BlockersListing;
use mintswarm_core::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use mintswarm_core::watch::{
    AdmissionSettings, ProjectActions, ProjectAdmission, ProjectSenders, Senders,
};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::item_dag::pull::{
    PullFacts, PullKey, PullRow, PullRowWrite, PullState as RowState, reconcile_pull_key,
};
use mintswarm_domain::item_dag::{
    Edge, EdgeKind, ItemKey, ItemProvenance, ItemRow, ItemState, Observed, ObservedIssue, RowWrite,
    Surface, TrackerFields, diff, reconcile_key,
};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::{
    Dependency, Direction, Issue, IssueType, Kinds, LabelHistory, LabelSetter, Login, SetBy,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{
    CheckRunWrites, Clock, CommentClient, ContentLimiter, FieldClient, GitHubReads, IssueWrites,
    MAX_PAGES, MergeClient, Permissions, PullState, PullSummary, PullWrites, ReviewWrites,
    StatusClient, Token, TokenError,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, RetrySettings, Successors};
use mintswarm_proto::job::v1::JobKind;
use serde_json::{Value, json};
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
    grace: Duration::ZERO,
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
        authors: vec![Login("maintainer".to_owned())],
        ..Trust::default()
    }
}

fn state_field() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn admission_settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: trust(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: Some(StateSettings {
            source: state_field(),
            status: StatusMode::Off,
            options: REQUIRED_OPTIONS
                .iter()
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        }),
        actions: ProjectActions::default(),
        settings_commit: RevId("c".repeat(40)),
        definitions_commit: RevId("c".repeat(40)),
        short_title: None,
        components: None,
        component_names: BTreeSet::new(),
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` as a time.
fn at(text: &str) -> SystemTime {
    let seconds = parse_utc_seconds(text).expect("a UTC time");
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
                facts: Vec::new(),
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
    senders: ProjectSenders,
    /// The lines the sweeps gave.
    lines: Arc<Mutex<Vec<Value>>>,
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
        .batch_execute(&format!(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version, decision_tracker) \
             VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
             INSERT INTO mintswarm.project_trackers \
             (project_id, tracker_key, kind, locator, role, mapping) \
             VALUES ('{PROJECT}', 'issues', 'github', '{REPO}', 'tracking', 'default');"
        ))
        .await
        .expect("the test database answers");
    let tracker = FakeTracker::new(Login(BOT.to_owned()));
    tracker.set_now(NOW);
    let admission = ProjectAdmission::default();
    admission.set(&project(), admission_settings());
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    World {
        queue: PgJobQueue::new(pool_on(&db)),
        dag: PgItemDag::new(pool_on(&db)),
        store: Arc::new(PgCheckpoints::new(pool_on(&db))),
        tracker: Arc::new(tracker),
        pulls: Arc::new(FakePulls::new()),
        admission,
        senders: ProjectSenders::new(
            Senders::new(&Trust::default(), vec![Login(BOT.to_owned())]),
            ProjectRoutes::default(),
        ),
        lines: Arc::default(),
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
        let completes = completed
            .iter()
            .map(|kind| (*kind, Arc::new(Completes) as Arc<dyn PlaneJobHandler>));
        self.executor_over(Arc::clone(&self.tracker), evaluates, code, completes)
    }

    /// An executor running the sweep over `listing`, its commit, and `others`.
    fn executor_over<L: BlockersListing + LabelHistory + 'static>(
        &self,
        listing: Arc<L>,
        evaluates: bool,
        code: &[&str],
        others: impl IntoIterator<Item = (JobKind, Arc<dyn PlaneJobHandler>)>,
    ) -> PlaneExecutor {
        let lines = Arc::clone(&self.lines);
        let queue = PgJobQueue::new(pool_on(&self.db));
        let sweep = SweepHandler::new(
            queue.clone(),
            self.dag.clone(),
            Arc::clone(&self.pulls),
            self.admission.clone(),
            self.senders.clone(),
            [(
                project(),
                SweepProject {
                    repository: REPO.to_owned(),
                    listing,
                    store: Arc::clone(&self.store),
                    trust: trust(),
                    code_repositories: code.iter().map(|&code| code.to_owned()).collect(),
                    evaluates,
                },
            )],
        )
        .with_sink(Arc::new(move |line: &str| {
            lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(serde_json::from_str(line).expect("a line is JSON"));
        }));
        let commit =
            SweepCommitHandler::new([(project(), REPO.to_owned(), Arc::clone(&self.store))]);
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Sweep),
            Arc::new(sweep) as Arc<dyn PlaneJobHandler>,
        );
        handlers.insert(Kind::Job(JobKind::SweepCommit), Arc::new(commit));
        for (kind, handler) in others {
            handlers.insert(Kind::Job(kind), handler);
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

    /// Sweeps the project with the real `reconcile` handler and evaluations that do nothing, and
    /// waits until the DAG holds what the tracker does and the checkpoint is [`NOW`].
    async fn fill(&self) {
        let reconcile = Reconcile::new(
            self.queue.clone(),
            self.dag.clone(),
            Arc::new(TrackerReads::new(Arc::clone(&self.tracker))),
            self.admission.clone(),
            self.senders.clone(),
            HashMap::from([(project(), REPO.to_owned())]),
        );
        let others: [(JobKind, Arc<dyn PlaneJobHandler>); 3] = [
            (JobKind::Reconcile, Arc::new(reconcile)),
            (JobKind::Evaluate, Arc::new(Completes)),
            (JobKind::Replan, Arc::new(Completes)),
        ];
        let _executor = self.executor_over(Arc::clone(&self.tracker), true, &[], others);
        self.sweep().await;
        until("the fill's checkpoint", async || {
            self.checkpoint().await.as_deref() == Some(NOW)
        })
        .await;
        until("the fill's jobs to end", async || {
            self.count("SELECT count(*) FROM mintswarm.jobs", &[]).await == 1
        })
        .await;
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// The last sweep's own line.
    fn line(&self) -> Value {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        let line = lines.iter().rfind(|line| line["outcome"] != "step_failed");
        line.expect("a sweep gave its line").clone()
    }

    /// The `Date` the sweep job's payload names for the next sweep.
    async fn listed_at(&self) -> Option<String> {
        self.admin
            .query_one(
                "SELECT payload->>'listed' FROM mintswarm.jobs WHERE kind = 'JOB_KIND_SWEEP'",
                &[],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// Asserts which issues have a `reconcile` and which an `evaluate`.
    async fn assert_planned(&self, reconciled: &[i64], evaluated: &[i64]) {
        for (kind, expected) in [
            ("JOB_KIND_RECONCILE", reconciled),
            ("JOB_KIND_EVALUATE", evaluated),
        ] {
            let rows = self
                .admin
                .query(
                    "SELECT issue FROM mintswarm.jobs WHERE kind = $1 ORDER BY issue",
                    &[&kind],
                )
                .await
                .expect("the test database answers");
            let issues: Vec<i64> = rows.iter().map(|row| row.get(0)).collect();
            assert_eq!(issues, expected, "{kind}");
        }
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
async fn the_first_fill_gives_every_open_issue_its_pair_and_a_closed_one_its_reconcile() {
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
    world.assert_pair(1).await;
    world.assert_planned(&[1, 2], &[1]).await;
    let line = world.line();
    assert_eq!(line["issues"], 2);
    assert_eq!(line["chosen"]["changed"], 2);
    assert_eq!(line["jobs"], 3);
    assert_eq!(line["clean"], true);
}

#[tokio::test]
async fn with_a_checkpoint_the_open_issues_and_those_updated_since_are_compared() {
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
    world.assert_planned(&[1, 2], &[1]).await;
}

#[tokio::test]
async fn an_unlisted_open_row_and_a_blocking_stub_get_their_reconcile_alone() {
    let world = world().await;
    world.tracker.add_issue(issue(1, true));
    world.seed([admitted(1, &[]), admitted(5, &[key(6)])]).await;
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_pair(1).await;
    let stub = world.must(&reconcile_key(&key(6))).await;
    assert_eq!(stub.priority, SWEEP_PRIORITY);
    world.assert_planned(&[1, 5, 6], &[1]).await;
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
    // #1's reconcile and evaluate, and the reconciles of #5 and #6: each blocks the commit once.
    let mut planned = BTreeSet::new();
    for job in [
        reconcile_key(&key(1)),
        evaluate_key(&project(), &IssueNumber(1)),
        reconcile_key(&key(5)),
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

// ---------------------------------------------------------------------------------------------
// The comparison over a filled DAG.

/// Before and after [`NOW`], and the times of the sweeps after the fill.
const EARLIER: &str = "2026-12-10T09:00:00Z";
const LATER: &str = "2026-12-10T10:30:00Z";
const SECOND: &str = "2026-12-10T11:00:00Z";
const THIRD: &str = "2026-12-10T12:00:00Z";

/// Seeds trusted open issue `number` in `implementing` in `tracker`, updated at `updated`, with
/// one open blocker.
fn seed_issue(tracker: &FakeTracker, number: u64, updated: &str) {
    tracker.add_issue(Issue {
        updated_at: Some(updated.to_owned()),
        blocked_by: 1,
        ..issue(number, true)
    });
    tracker.put_field(&IssueNumber(number), state_field(), "implementing");
    tracker.set_dependencies(
        &IssueNumber(number),
        Direction::BlockedBy,
        vec![Dependency {
            repository: REPO.to_owned(),
            number: IssueNumber(900),
            open: true,
        }],
    );
}

impl World {
    /// A tracker of its own over the issues 1 to `count`, #1 updated after the fill's listing,
    /// its clock at `now`: what a restarted plane reads.
    fn restart_at(&mut self, now: &str, count: u64) {
        let tracker = FakeTracker::new(Login(BOT.to_owned()));
        tracker.set_now(now);
        for number in 1..=count {
            seed_issue(&tracker, number, if number == 1 { LATER } else { EARLIER });
        }
        self.tracker = Arc::new(tracker);
    }
}

/// A world over 12 issues, filled, then restarted at [`SECOND`] with nothing changed.
async fn filled() -> World {
    let mut world = world().await;
    world.restart_at(NOW, 12);
    world.fill().await;
    world.restart_at(SECOND, 12);
    world
}

#[tokio::test]
async fn an_unchanged_project_plans_no_issue_job_and_a_restart_repeats_only_the_listings() {
    let mut world = filled().await;
    {
        let _executor = world.executor(true, &[], &[]);
        world.sweep().await;
    }
    // The one issue updated since the fill's listing, though its row is equal.
    world.assert_planned(&[], &[1]).await;
    assert_eq!(world.line()["chosen"]["updated"], 1);
    assert_eq!(world.checkpoint().await.as_deref(), Some(NOW));
    assert_eq!(world.listed_at().await.as_deref(), Some(SECOND));
    let listings = world.tracker.listings();
    let queries = world.tracker.blocker_listings();

    // A restart before the checkpoint moved: the same listings, and no job again.
    world.restart_at(THIRD, 12);
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[1]).await;
    assert_eq!(world.tracker.listings(), listings);
    assert_eq!(world.tracker.blocker_listings(), queries);
    let line = world.line();
    assert_eq!(line["jobs"], 0);
    assert_eq!(line["clean"], true);
}

#[tokio::test]
async fn only_a_changed_issue_among_many_gets_its_pair() {
    let world = filled().await;
    world
        .tracker
        .put_field(&IssueNumber(7), state_field(), "reviewing");
    // The query at the fill's time, so #1's update is not counted.
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET payload = jsonb_build_object('listed', $1::text) \
             WHERE kind = 'JOB_KIND_SWEEP'",
            &[&SECOND],
        )
        .await
        .expect("the test database answers");
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_pair(7).await;
    world.assert_planned(&[7], &[7]).await;
}

#[tokio::test]
async fn a_failed_blockers_query_over_more_than_ten_issues_plans_none_of_them() {
    let world = filled().await;
    world.tracker.fail_blockers(true);
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[1]).await;
    assert_eq!(world.jobs("JOB_KIND_SWEEP_COMMIT").await, 0);
    let line = world.line();
    assert_eq!(line["clean"], false);
    assert_eq!(line["unread_blockers"], 12);
    assert_eq!(line["chosen"]["unread"], 0);
    {
        let lines = world.lines.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(lines[0]["evaluator"], "sweep");
        assert_eq!(lines[0]["outcome"], "step_failed");
        assert_eq!(lines[0]["step"], "blockers query");
        assert!(lines[0]["detail"].is_string());
        let at = lines[0]["at"].as_str().and_then(parse_utc_seconds);
        assert!(at.is_some(), "{lines:?}");
    }
    // The evaluations are on the queue, so the time they were taken from moves.
    assert_eq!(world.listed_at().await.as_deref(), Some(SECOND));
    world.tracker.fail_blockers(false);
    world.sweep().await;
    assert_eq!(world.line()["clean"], true);
}

/// A world at [`NOW`] over `count` trusted-labelled open issues an outsider labelled, none with a
/// row, each one's label event outside the sweep's window, updated in the order of their numbers.
async fn outside_the_window(count: u64) -> World {
    let world = world().await;
    for number in 1..=count {
        seed_issue(
            &world.tracker,
            number,
            &format!("2026-12-01T00:00:{number:02}Z"),
        );
        world.tracker.put_label_setter(
            &IssueNumber(number),
            LABEL,
            SetBy::Known(LabelSetter {
                login: Login("mallory".to_owned()),
                bot: false,
            }),
        );
        world.tracker.hide_label_setters(&IssueNumber(number), true);
    }
    world
}

#[tokio::test]
async fn an_untrusted_issue_outside_the_window_plans_nothing_on_any_sweep() {
    let world = outside_the_window(1).await;
    let _executor = world.executor(true, &[], &[]);
    for sweep in 1..=2 {
        world.sweep().await;
        world.assert_planned(&[], &[]).await;
        let line = world.line();
        assert_eq!(line["clean"], true, "sweep {sweep}");
        assert_eq!(line["unread_setters"], 0, "sweep {sweep}");
        assert_eq!(
            world.tracker.setter_reads(),
            vec![IssueNumber(1); sweep],
            "one read of its own history a sweep"
        );
        until("the checkpoint", async || {
            world.checkpoint().await.as_deref() == Some(NOW)
        })
        .await;
    }
}

#[tokio::test]
async fn a_trusted_issue_outside_the_window_gets_its_pair() {
    let world = outside_the_window(1).await;
    world.tracker.put_label_setter(
        &IssueNumber(1),
        LABEL,
        SetBy::Known(LabelSetter {
            login: Login("maintainer".to_owned()),
            bot: false,
        }),
    );
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_pair(1).await;
}

#[tokio::test]
async fn eleven_unread_issues_make_ten_reads_and_the_oldest_is_counted() {
    let world = outside_the_window(11).await;
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[]).await;
    let read = world.tracker.setter_reads();
    let latest: Vec<_> = (2..=11).rev().map(IssueNumber).collect();
    assert_eq!(read, latest);
    let line = world.line();
    assert_eq!(line["unread_setters"], 1);
    assert_eq!(line["clean"], true);
}

#[tokio::test]
async fn a_failed_read_of_a_setter_leaves_it_unread_and_the_run_clean() {
    let world = outside_the_window(1).await;
    world.tracker.fail_next_call(FakeCall::ReadLabelSetters);
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[]).await;
    let line = world.line();
    assert_eq!(line["unread_setters"], 1);
    assert_eq!(line["clean"], true);
}

#[tokio::test]
async fn a_failed_query_over_more_than_ten_issues_with_no_row_reads_no_setter() {
    let world = outside_the_window(11).await;
    world.tracker.fail_blockers(true);
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[]).await;
    assert_eq!(world.tracker.setter_reads(), []);
    let line = world.line();
    assert_eq!(line["clean"], false);
    assert_eq!(line["unread_setters"], 11);
}

#[tokio::test]
async fn after_a_failed_issue_listing_the_next_sweep_takes_the_updates_from_the_old_time() {
    let mut world = filled().await;
    world.tracker.fail_listings();
    {
        let _executor = world.executor(true, &[], &[]);
        world.sweep().await;
    }
    world.assert_planned(&[], &[]).await;
    assert_eq!(world.line()["clean"], false);
    assert_eq!(world.listed_at().await.as_deref(), Some(NOW));
    world.restart_at(THIRD, 12);
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[1]).await;
    assert_eq!(world.listed_at().await.as_deref(), Some(THIRD));
}

#[tokio::test]
async fn a_failed_pull_request_listing_does_not_hold_the_time_back() {
    let world = filled().await;
    world.tracker.fail_pull_listings();
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[1]).await;
    assert_eq!(world.line()["clean"], false);
    assert_eq!(world.listed_at().await.as_deref(), Some(SECOND));
}

#[tokio::test]
async fn a_cancelled_evaluation_of_a_listed_issue_holds_the_time_back() {
    let world = filled().await;
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' \
             WHERE kind = 'JOB_KIND_EVALUATE'",
            &[],
        )
        .await
        .expect("the test database answers");
    world.tracker.set_now(THIRD);
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET payload = payload || jsonb_build_object('listed', $1::text) \
             WHERE kind = 'JOB_KIND_SWEEP'",
            &[&NOW],
        )
        .await
        .expect("the test database answers");
    world.sweep().await;
    let line = world.line();
    assert_eq!(line["chosen"]["updated"], 1);
    assert_eq!(line["clean"], false);
    assert_eq!(world.listed_at().await.as_deref(), Some(NOW));
}

#[tokio::test]
async fn with_no_stored_time_the_updates_are_taken_from_the_checkpoint_or_are_every_issue() {
    let world = filled().await;
    let forget = async |text: &str| {
        world
            .admin
            .batch_execute(text)
            .await
            .expect("the test database answers");
    };
    forget("DELETE FROM mintswarm.jobs").await;
    let _executor = world.executor(true, &[], &[]);
    world.sweep().await;
    world.assert_planned(&[], &[1]).await;

    forget("DELETE FROM mintswarm.jobs; DELETE FROM mintswarm.state_sync_checkpoint").await;
    world.sweep().await;
    let every: Vec<i64> = (1..=12).collect();
    world.assert_planned(&[], &every).await;
}

#[tokio::test]
async fn a_sweep_waits_for_the_projects_settings() {
    let world = filled().await;
    let unloaded = World {
        admission: ProjectAdmission::default(),
        ..world
    };
    let _executor = unloaded.executor(true, &[], &[]);
    plan_sweep(&unloaded.queue, &project())
        .await
        .expect("the sweep is planned");
    until("a failed attempt", async || {
        unloaded
            .count(
                "SELECT count(*) FROM mintswarm.job_attempts WHERE kind = 'JOB_KIND_SWEEP' \
                 AND outcome = 'ATTEMPT_OUTCOME_KIND_FAILED'",
                &[],
            )
            .await
            >= 1
    })
    .await;
    assert!(unloaded.tracker.listings().is_empty());
}

// ---------------------------------------------------------------------------------------------
// A sweep over the GitHub tracker.

/// Gives one token for everything.
struct OneToken;

impl InstallationTokens for OneToken {
    async fn token(&self, _: &str, _: &str, _: &Permissions) -> Result<Token, TokenError> {
        Ok(Token::new("ghs_sw33pT0ken".to_owned(), u64::MAX))
    }
}

/// The GitHub tracker of [`REPO`] on the API at `base`.
fn github(base: &str) -> GitHubTracker<OneToken> {
    let (owner, repo) = REPO.split_once('/').expect("owner/name");
    let bot = Login(BOT.to_owned());
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    let limit = || Arc::clone(&limiter);
    let kinds = Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]);
    let clients = GitHubClients {
        reads: GitHubReads::new(base, owner, repo, kinds, Vec::new(), bot.clone())
            .expect("a client"),
        fields: FieldClient::new(base, owner, repo).expect("a client"),
        statuses: StatusClient::new(base, owner, repo).expect("a client"),
        comments: CommentClient::new(base, owner, repo, bot, limit(), clock).expect("a client"),
        writes: IssueWrites::new(base, owner, repo, limit()).expect("a client"),
        merges: MergeClient::new(base, owner, repo).expect("a client"),
        pulls: PullWrites::new(base, owner, repo, limit()).expect("a client"),
        reviews: ReviewWrites::new(base, owner, repo, limit()).expect("a client"),
        checks: CheckRunWrites::new(base, owner, repo, 1, limit()).expect("a client"),
    };
    mintswarm_core::tracker::handles::github_tracker(
        owner,
        repo,
        OneToken,
        clients,
        &mintswarm_core::tracker::sources::ResolvedSources::fixture(
            mintswarm_domain::source_ref::SourceRefs::empty(),
        ),
    )
    .expect("a tracker")
}

/// Issue `number` as GitHub lists it: every tenth one blocked by `x/y#7`.
fn listed_json(number: u64) -> Value {
    let blocked = u64::from(number.is_multiple_of(10));
    json!({
        "id": 1_000_000 + number,
        "number": number,
        "title": format!("Issue {number}"),
        "body": "",
        "state": "open",
        "state_reason": null,
        "labels": [{ "name": LABEL }],
        "type": { "name": "Task" },
        "user": { "login": "maintainer", "type": "User" },
        "html_url": format!("https://github.com/{REPO}/issues/{number}"),
        "assignees": [],
        "created_at": EARLIER,
        "updated_at": EARLIER,
        "closed_at": null,
        "status": { "name": "In progress" },
        "issue_field_values": [{
            "issue_field_name": "msw-state",
            "single_select_option": { "name": "implementing" },
        }],
        "sub_issues_summary": { "total": 0, "completed": 0 },
        "issue_dependencies_summary": { "blocked_by": blocked, "total_blocked_by": blocked },
    })
}

/// The same issue as the blockers query gives it.
fn blockers_json(number: u64) -> Value {
    let blockers = if number.is_multiple_of(10) {
        json!([{ "number": 7, "state": "OPEN", "repository": { "nameWithOwner": "x/y" } }])
    } else {
        json!([])
    };
    json!({
        "number": number,
        "blockedBy": { "nodes": blockers },
        "timelineItems": { "pageInfo": { "hasPreviousPage": false, "startCursor": null }, "nodes": [{
            "__typename": "LabeledEvent",
            "label": { "name": LABEL },
            "actor": { "__typename": "User", "login": "maintainer" },
        }] },
    })
}

/// The same issue's row, as a `reconcile` stores it.
fn stored(number: u64) -> ItemWrite {
    let maintainer = Login("maintainer".to_owned());
    let blockers = if number.is_multiple_of(10) {
        vec![Dependency {
            repository: "x/y".to_owned(),
            number: IssueNumber(7),
            open: true,
        }]
    } else {
        Vec::new()
    };
    let observed = Observed::Issue(ObservedIssue {
        key: key(number),
        state: ItemState::Open,
        issue_type: Some("Task".to_owned()),
        kind: Some(IssueType::Implementation.into()),
        labels: vec![LABEL.to_owned()],
        provenance: ItemProvenance {
            author: maintainer.clone(),
            author_is_bot: false,
            surface: Surface::Tracker,
            owner: Some(maintainer),
        },
        trusted: true,
        blockers,
        unread_blockers: 0,
        parent: None,
        tracker: TrackerFields {
            title: format!("Issue {number}"),
            short_title: None,
            msw_state: Some("implementing".to_owned()),
            assignees: Vec::new(),
            updated_at: Some(at(EARLIER)),
            closed_at: None,
        },
    });
    let change = diff(None, &observed, false);
    let edges = change.edges.unwrap_or_default();
    let mut write = ItemWrite::new(key(number), change.row, None);
    write.stub_states = edges
        .iter()
        .map(|edge| (edge.to.clone(), ItemState::Open))
        .collect();
    write.with_edges(edges)
}

#[tokio::test]
async fn a_sweep_of_650_unchanged_issues_takes_14_requests_for_them_and_logs_its_cost() {
    const ISSUES: u64 = 650;
    let world = world().await;
    world.seed((1..=ISSUES).map(stored)).await;
    world
        .store
        .advance(REPO, EARLIER)
        .await
        .expect("the checkpoint is stored");
    // The sweep before this one listed after every issue's last update.
    plan_sweep(&world.queue, &project())
        .await
        .expect("the sweep is planned");
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET payload = jsonb_build_object('listed', $1::text) \
             WHERE kind = 'JOB_KIND_SWEEP'",
            &[&NOW],
        )
        .await
        .expect("the test database answers");

    let responder = Responder::start().await;
    let numbers: Vec<u64> = (1..=ISSUES).collect();
    let pages: Vec<&[u64]> = numbers.chunks(100).collect();
    let mut remaining = 5000_u64;
    let mut rest = |link: &str, body: Value| {
        remaining -= 1;
        responder.reply_with(
            200,
            &[
                ("date", "Thu, 10 Dec 2026 11:00:00 GMT"),
                ("link", link),
                ("x-ratelimit-remaining", &remaining.to_string()),
                ("x-ratelimit-limit", "5000"),
                ("x-ratelimit-resource", "core"),
            ],
            body.to_string(),
        );
    };
    // The open issues, those updated since the checkpoint, and the open pull requests.
    for (at, page) in pages.iter().enumerate() {
        let next = format!(
            "<https://api.github.com/issues?page={}>; rel=\"next\"",
            at + 2
        );
        let link = if at + 1 < pages.len() { &next } else { "" };
        rest(link, page.iter().copied().map(listed_json).collect());
    }
    rest("", json!([]));
    for (at, page) in pages.iter().enumerate() {
        let more = at + 1 < pages.len();
        let nodes: Value = page.iter().copied().map(blockers_json).collect();
        let body = json!({ "data": { "repository": { "issues": {
            "pageInfo": { "hasNextPage": more, "endCursor": format!("c{at}") },
            "nodes": nodes,
        } } } });
        responder.reply_with(
            200,
            &[
                ("x-ratelimit-remaining", &(4990 - at).to_string()),
                ("x-ratelimit-limit", "5000"),
                ("x-ratelimit-resource", "graphql"),
            ],
            body.to_string(),
        );
    }
    rest("", json!([]));

    let tracker = Arc::new(github(&responder.base));
    let _executor = world.executor_over(tracker, true, &[], []);
    until("the sweep", async || world.sweeps().await == 1).await;

    let lines = world
        .lines
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(lines.len(), 1, "no step failed: {lines:?}");
    world.assert_planned(&[], &[]).await;
    let requests = responder.requests();
    let queries = requests
        .iter()
        .filter(|request| request.path == "/graphql")
        .count();
    assert_eq!((requests.len() - queries, queries), (9, 7));
    let line = world.line();
    assert_eq!(
        line["requests"],
        json!({ "rest": 9, "graphql": 7, "not_modified": 0 })
    );
    assert_eq!(
        line["quota"],
        json!({
            "core": { "remaining": 4991, "limit": 5000 },
            "graphql": { "remaining": 4984, "limit": 5000 },
        })
    );
    assert_eq!(line["issues"], ISSUES);
    assert_eq!(line["unread_blockers"], 0);
    assert_eq!(line["jobs"], 0);
    assert_eq!(line["clean"], true);
}
