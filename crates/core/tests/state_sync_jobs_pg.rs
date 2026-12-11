//! State-sync and approvals evaluations as `evaluate`, `sweep` and `sweep_commit` jobs, run by
//! real plane executors on a real database over the in-memory tracker: per-number exclusivity
//! across instances, a delivery during a lease, a close and a dependency change within one
//! delivery, fan-out under retries and the settle repeat, the sweep and its commit, a dropped
//! instance's evaluation retried, a project an instance does not serve, and the sweep's lower
//! priority, which a triggered hand-off raises.
//!
//! Every wait polls with a bounded deadline; the timings are short, with margins for a loaded
//! machine. Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    BLOCKED, DONE, PLANNING, QUEUED, REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode,
    Trust, TrustMatch,
};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::executor::{ExecutorReport, Handlers, PlaneExecutor, PlaneJobHandler, Timings};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::queue::{
    Entry, EvaluateHandler, Evaluator, SWEEP_PRIORITY, StateSync, TRIGGERED_PRIORITY, plan_evaluate,
};
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::state_sync::store::{CheckpointStore, PgCheckpoints};
use mintswarm_core::state_sync::sweep::{
    Listing, SweepCommitHandler, SweepHandler, SweepProject, plan_sweep,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::{FakeTracker, FakeTrackerError};
use mintswarm_core::watch::{Normalised, WEBHOOK_KIND};
use mintswarm_domain::field::{FieldError, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::queue::Retries;
use mintswarm_domain::tracker::{
    Artifact, ArtifactReads, AssignmentReason, Assignments, Collaborators, Comment, CommentEdits,
    Comments, Cursor, Dependency, Direction, Fields, Issue, IssueRead, IssueType, Issues, Link,
    Links, Login, ParentIssue, Reactions, RepoRole, Statuses, SubItem, TrackerBase,
};
use mintswarm_github::{IssueList, IssueQuery};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Coalesced, Holder, JobQueue, JobScope, RetrySettings, ServiceScope, TakeFilter,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::watch::v1::{
    GitHubWebhook, IssueDependency, ItemKind, ItemRef, Subject, WatchEvent, watch_event,
};
use serde_json::Value;
use tokio::time::Instant;
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const OTHER_PROJECT: &str = "q";
const REPO: &str = "mintswarm/mintswarm";
const OTHER_REPO: &str = "other/repo";
const BOT: &str = "bee[bot]";
const MAINTAINER: &str = "maintainer";
const LABEL: &str = "mintswarm";
const FIRST: &str = "2026-11-29T10:00:00Z";

/// Short timings: a 1 s lease renewed every 200 ms, a 200 ms expiry tick and a 100 ms poll.
const TIMINGS: Timings = Timings {
    lease: Duration::from_secs(1),
    renew: Duration::from_millis(200),
    expiry_tick: Duration::from_millis(200),
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(20);

/// The settle delay of the tests that do not look at it.
const SETTLE: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------------------------
// The tracker with hooks.

/// The in-memory tracker with hooks: issue reads held, hung once or failed per number, field
/// reads failed per number, the first `Blocking` reads failed, and the evaluations of each number
/// in flight counted, from an issue read to state-sync's line.
struct Hooked {
    inner: FakeTracker,
    hold: Mutex<HashSet<u64>>,
    hang_once: Mutex<HashSet<u64>>,
    fail_fields: Mutex<HashSet<u64>>,
    fail_blocking: AtomicUsize,
    blocking_reads: AtomicUsize,
    in_flight: Mutex<HashMap<u64, i64>>,
    most_in_flight: AtomicUsize,
    issue_reads: Mutex<HashMap<u64, usize>>,
}

impl Hooked {
    fn new(inner: FakeTracker) -> Self {
        Self {
            inner,
            hold: Mutex::default(),
            hang_once: Mutex::default(),
            fail_fields: Mutex::default(),
            fail_blocking: AtomicUsize::new(0),
            blocking_reads: AtomicUsize::new(0),
            in_flight: Mutex::default(),
            most_in_flight: AtomicUsize::new(0),
            issue_reads: Mutex::default(),
        }
    }

    fn set(set: &Mutex<HashSet<u64>>, number: u64, on: bool) {
        let mut set = set.lock().unwrap_or_else(PoisonError::into_inner);
        if on {
            set.insert(number);
        } else {
            set.remove(&number);
        }
    }

    fn held(&self, number: u64) -> bool {
        self.hold
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&number)
    }

    fn issue_reads(&self, number: u64) -> usize {
        self.issue_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&number)
            .copied()
            .unwrap_or(0)
    }

    /// Counts an evaluation of `number` as started, on an issue read: an evaluation of a
    /// dependency change with no approvals cause reads its issue once.
    fn enter(&self, number: u64) {
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let count = in_flight.entry(number).or_insert(0);
        *count += 1;
        let now = usize::try_from(*count).unwrap_or(0);
        self.most_in_flight.fetch_max(now, Ordering::SeqCst);
    }

    /// Counts an evaluation of `number` as ended, on its state-sync line.
    fn leave(&self, number: u64) {
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = in_flight.get_mut(&number) {
            *count = (*count - 1).max(0);
        }
    }
}

impl TrackerBase for Hooked {
    type Error = FakeTrackerError;
}

impl Listing for Hooked {
    type Error = FakeTrackerError;

    async fn list_issues(&self, query: &IssueQuery) -> Result<IssueList, Self::Error> {
        self.inner.list_issues(query).await
    }
}

impl Issues for Hooked {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        self.inner.fetch_ready().await
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        let number = issue.0;
        *self
            .issue_reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(number)
            .or_insert(0) += 1;
        self.enter(number);
        if self
            .hang_once
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&number)
        {
            std::future::pending::<()>().await;
        }
        let start = Instant::now();
        while self.held(number) && start.elapsed() < DEADLINE {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.inner.read_issue(issue, since).await
    }

    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, Self::Error> {
        self.inner.create_sub_item(parent, item).await
    }

    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        self.inner.set_issue_type(issue, kind).await
    }
}

impl Links for Hooked {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, Self::Error> {
        self.inner.read_links(issue).await
    }

    async fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> Result<(), Self::Error> {
        self.inner.link_sub_item(parent, child).await
    }

    async fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> Result<(), Self::Error> {
        self.inner.link_dependency(issue, blocker).await
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, Self::Error> {
        if direction == Direction::Blocking {
            self.blocking_reads.fetch_add(1, Ordering::SeqCst);
            let failing = self
                .fail_blocking
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if failing {
                return Err(FakeTrackerError::Unreadable { issue });
            }
        }
        self.inner.read_dependencies(issue, direction).await
    }
}

impl Statuses for Hooked {
    async fn read_status(&self, issue: IssueNumber) -> Result<Option<String>, Self::Error> {
        self.inner.read_status(issue).await
    }

    async fn set_status(&self, issue: IssueNumber, status: String) -> Result<(), Self::Error> {
        self.inner.set_status(issue, status).await
    }
}

impl Comments for Hooked {
    async fn post_comment(&self, issue: IssueNumber, body: String) -> Result<Comment, Self::Error> {
        self.inner.post_comment(issue, body).await
    }
}

impl Collaborators for Hooked {
    async fn read_permission(&self, login: Login) -> Result<RepoRole, Self::Error> {
        self.inner.read_permission(login).await
    }

    async fn read_parent(&self, issue: IssueNumber) -> Result<Option<ParentIssue>, Self::Error> {
        self.inner.read_parent(issue).await
    }
}

impl Fields for Hooked {
    async fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        if self
            .fail_fields
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&issue.0)
        {
            return Err(FieldError::Transport("the test made it fail".to_owned()));
        }
        self.inner.read_field(issue, field).await
    }

    async fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        self.inner.set_field(issue, field, option).await
    }
}

impl Assignments for Hooked {
    async fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        reason: AssignmentReason,
    ) -> Result<(), Self::Error> {
        self.inner.assign(issue, who, reason).await
    }

    async fn release(&self, issue: IssueNumber) -> Result<(), Self::Error> {
        self.inner.release(issue).await
    }
}

impl Reactions for Hooked {
    async fn react_plus_one(&self, comment_id: u64) -> Result<(), Self::Error> {
        self.inner.react_plus_one(comment_id).await
    }
}

impl CommentEdits for Hooked {
    async fn edit_comment(&self, comment_id: u64, body: String) -> Result<Comment, Self::Error> {
        self.inner.edit_comment(comment_id, body).await
    }

    async fn update_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
        body: String,
    ) -> Result<Artifact, Self::Error> {
        self.inner.update_artifact(issue, number, body).await
    }
}

impl ArtifactReads for Hooked {
    async fn read_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
    ) -> Result<Artifact, Self::Error> {
        self.inner.read_artifact(issue, number).await
    }
}

// ---------------------------------------------------------------------------------------------
// The world: a database, a tracker per project, the lines and the executors.

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn status_of(name: &str) -> Option<String> {
    match name {
        n if n == QUEUED => Some("Todo".to_owned()),
        n if n == BLOCKED => Some("Blocked".to_owned()),
        n if n == DONE => Some("Done".to_owned()),
        n if n == mintswarm_config::NONE => None,
        _ => Some("In progress".to_owned()),
    }
}

fn trust() -> Trust {
    Trust {
        labels: vec![LABEL.to_owned()],
        authors: vec![Login(MAINTAINER.to_owned())],
        r#match: TrustMatch::Any,
    }
}

fn settings(repository: &str) -> Settings {
    Settings {
        repository: repository.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: trust(),
        state: StateSettings {
            source: field_source(),
            status: StatusMode::IssueStatus,
            options: REQUIRED_OPTIONS
                .iter()
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: status_of(name),
                })
                .collect(),
        },
        actions: mintswarm_config::ActionTable::default(),
    }
}

fn dependency(number: u64, open: bool) -> Dependency {
    Dependency {
        repository: REPO.to_owned(),
        number: IssueNumber(number),
        open,
    }
}

/// Seeds trusted issue `number` with `value` and its listed blockers.
fn seed(fake: &FakeTracker, number: u64, open: bool, value: &str, blockers: &[(u64, bool)]) {
    let listed: Vec<Dependency> = blockers
        .iter()
        .map(|(blocker, open)| dependency(*blocker, *open))
        .collect();
    fake.add_issue(Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: if open { "open" } else { "closed" }.to_owned(),
        labels: vec![LABEL.to_owned()],
        issue_type: Some(IssueType::Implementation),
        author: Login(MAINTAINER.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        sub_issues: 0,
        blocked_by: listed.len() as u64,
    });
    fake.set_dependencies(&IssueNumber(number), Direction::BlockedBy, listed);
    fake.put_field(&IssueNumber(number), field_source(), value);
}

fn webhook(
    event: &str,
    action: &str,
    repository: &str,
    subject: u64,
    link: Option<(u64, u64)>,
) -> WatchEvent {
    let item = |number: u64| ItemRef {
        repository: repository.to_owned(),
        number,
    };
    WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        subject: Some(Subject {
            repository: repository.to_owned(),
            item_kind: ItemKind::Issue.into(),
            number: subject,
            ..Subject::default()
        }),
        body: Some(watch_event::Body::GithubWebhook(GitHubWebhook {
            event: event.to_owned(),
            action: action.to_owned(),
            dependency: link.map(|(blocked, blocking)| IssueDependency {
                blocked: Some(item(blocked)),
                blocking: Some(item(blocking)),
            }),
            ..GitHubWebhook::default()
        })),
        ..WatchEvent::default()
    }
}

fn closed(number: u64) -> WatchEvent {
    webhook("issues", "closed", REPO, number, None)
}

/// The `blocked_by_added` delivery of a link of `blocked` to `blocking`.
fn linked(blocked: u64, blocking: u64) -> WatchEvent {
    webhook(
        "issue_dependencies",
        "blocked_by_added",
        REPO,
        blocked,
        Some((blocked, blocking)),
    )
}

/// A person's comment delivery on issue `number`.
fn commented(number: u64) -> WatchEvent {
    webhook("issue_comment", "created", REPO, number, None)
}

/// `event` as the ingest hands it off, with an empty raw payload.
fn delivery(event: WatchEvent) -> Normalised {
    Normalised {
        event,
        payload: b"{}".to_vec(),
    }
}

fn added(blocker: u64) -> Cause {
    Cause::Triggered {
        blocker_changes: vec![BlockerChange {
            blocker: IssueNumber(blocker),
            repository: REPO.to_owned(),
            change: BlockerChangeKind::Added,
        }],
    }
}

/// A line an evaluator wrote, with when the test saw it.
type Lines = Arc<Mutex<Vec<(Instant, Value)>>>;

/// One project as the executors serve it: its tracker, settings and checkpoints.
#[derive(Clone)]
struct Served {
    project: ProjectId,
    repository: &'static str,
    tracker: Arc<Hooked>,
    store: Arc<PgCheckpoints>,
}

struct World {
    db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    lines: Lines,
    p: Served,
    q: Served,
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A migrated database with projects [`PROJECT`] and [`OTHER_PROJECT`], each with its own
/// tracker, at [`FIRST`].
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
    for project in [PROJECT, OTHER_PROJECT] {
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&project],
            )
            .await
            .expect("the test database answers");
    }
    let served = |project: &str, repository: &'static str| {
        let fake = FakeTracker::new(Login(BOT.to_owned()));
        fake.set_now(FIRST);
        Served {
            project: ProjectId(project.to_owned()),
            repository,
            tracker: Arc::new(Hooked::new(fake)),
            store: Arc::new(PgCheckpoints::new(pool_on(&db))),
        }
    };
    let p = served(PROJECT, REPO);
    let q = served(OTHER_PROJECT, OTHER_REPO);
    World {
        queue: PgJobQueue::new(pool_on(&db)),
        admin,
        lines: Arc::default(),
        p,
        q,
        db,
    }
}

/// Retries with a 1 s backoff, so a retried evaluation runs soon.
fn retries() -> RetrySettings {
    RetrySettings {
        default: Retries {
            max_attempts: 3,
            backoff_seconds: 1,
        },
        ..RetrySettings::default()
    }
}

impl World {
    /// A hand-off of `served` on a queue of its own, as another instance's.
    fn hand_off(&self, served: &Served) -> StateSync {
        StateSync::new(
            PgJobQueue::new(pool_on(&self.db)),
            served.project.clone(),
            served.repository.to_owned(),
            &field_source(),
            Login("keeper[bot]".to_owned()),
        )
        .with_approvals()
    }

    /// The evaluators of `served`, writing their lines to the world's and counting each
    /// state-sync line as the end of an evaluation of its number.
    fn evaluator(&self, served: &Served) -> Evaluator<Hooked, MemoryBlobs> {
        let lines = Arc::clone(&self.lines);
        let tracker = Arc::clone(&served.tracker);
        let blobs = Arc::new(MemoryBlobs::new());
        Evaluator::new(
            Arc::clone(&served.tracker),
            blobs,
            settings(served.repository),
        )
        .with_approvals()
        .with_sink(Arc::new(move |line: &str| {
            let line: Value = serde_json::from_str(line).expect("a line is JSON");
            if line["evaluator"] == "state_sync"
                && let Some(number) = line["issue"].as_u64()
            {
                tracker.leave(number);
            }
            lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((Instant::now(), line));
        }))
    }

    /// An executor serving `served`, on a queue of its own, with a settle delay of `settle`.
    fn executor(&self, served: &[&Served], settle: Duration) -> PlaneExecutor {
        let queue = PgJobQueue::new(pool_on(&self.db));
        let evaluate = EvaluateHandler::new(
            queue.clone(),
            served
                .iter()
                .map(|served| (served.project.clone(), self.evaluator(served))),
        )
        .with_settle(settle);
        let sweep = SweepHandler::new(
            queue.clone(),
            served.iter().map(|served| {
                (
                    served.project.clone(),
                    SweepProject {
                        repository: served.repository.to_owned(),
                        listing: Arc::clone(&served.tracker),
                        store: Arc::clone(&served.store),
                        trust: trust(),
                    },
                )
            }),
        );
        let commit = SweepCommitHandler::new(served.iter().map(|served| {
            (
                served.project.clone(),
                served.repository.to_owned(),
                Arc::clone(&served.store),
            )
        }));
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Evaluate),
            Arc::new(evaluate) as Arc<dyn PlaneJobHandler>,
        );
        handlers.insert(Kind::Job(JobKind::Sweep), Arc::new(sweep));
        handlers.insert(Kind::Job(JobKind::SweepCommit), Arc::new(commit));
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

    /// The state-sync lines of `number` in `repository`'s project, in order.
    fn lines_of(&self, number: u64) -> Vec<Value> {
        self.lines_where(|line| line["evaluator"] == "state_sync" && line["issue"] == number)
    }

    fn timed_lines_of(&self, number: u64) -> Vec<(Instant, Value)> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, line)| line["evaluator"] == "state_sync" && line["issue"] == number)
            .cloned()
            .collect()
    }

    fn approvals_lines_of(&self, number: u64) -> Vec<Value> {
        self.lines_where(|line| line["evaluator"] == "approvals" && line["issue"] == number)
    }

    fn lines_where(&self, keep: impl Fn(&Value) -> bool) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|(_, line)| line)
            .filter(|line| keep(line))
            .cloned()
            .collect()
    }

    async fn count(&self, sql: &str, params: &[&(dyn tokio_postgres::types::ToSql + Sync)]) -> i64 {
        self.admin
            .query_one(sql, params)
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// The priority of job `id`.
    async fn priority(&self, id: &mintswarm_domain::ids::JobId) -> i32 {
        let key: i64 = id.0.parse().expect("a job id is a number");
        self.admin
            .query_one("SELECT priority FROM mintswarm.jobs WHERE id = $1", &[&key])
            .await
            .expect("the job is on the queue")
            .get(0)
    }

    /// How many jobs of `kind` are on the queue.
    async fn jobs(&self, kind: &str) -> i64 {
        self.count(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = $1",
            &[&kind],
        )
        .await
    }

    /// How many attempts of `kind` jobs ended with `outcome`.
    async fn attempts(&self, kind: &str, outcome: &str) -> i64 {
        self.count(
            "SELECT count(*) FROM mintswarm.job_attempts WHERE kind = $1 AND outcome = $2",
            &[&kind, &outcome],
        )
        .await
    }

    fn field(&self, served: &Served, number: u64) -> Option<String> {
        served
            .tracker
            .inner
            .field(&IssueNumber(number), &field_source())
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

// ---------------------------------------------------------------------------------------------
// The acceptance tests.

#[tokio::test]
async fn two_instances_never_evaluate_one_number_at_once() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, PLANNING, &[(3, true)]);
    let _a = world.executor(&[&world.p], SETTLE);
    let _b = world.executor(&[&world.p], SETTLE);
    let hand_offs = [world.hand_off(&world.p), world.hand_off(&world.p)];
    for round in 0..12 {
        hand_offs[round % 2]
            .on_delivery(&delivery(linked(7, 3)))
            .await
            .expect("the hand-off plans");
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    until("the queue to empty", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    assert!(world.lines_of(7).len() >= 2, "{:?}", world.lines_of(7));
    assert_eq!(
        world.p.tracker.most_in_flight.load(Ordering::SeqCst),
        1,
        "one evaluation of #7 at a time"
    );
}

#[tokio::test]
async fn a_delivery_during_a_lease_gives_exactly_one_further_evaluation() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, PLANNING, &[(3, true)]);
    let hand_off = world.hand_off(&world.p);
    Hooked::set(&world.p.tracker.hold, 7, true);
    let _executor = world.executor(&[&world.p], SETTLE);
    hand_off
        .enqueue(IssueNumber(7), Cause::Sweep)
        .await
        .expect("the hand-off plans");
    until("the held evaluation", async || {
        world.p.tracker.issue_reads(7) == 1
    })
    .await;
    for _ in 0..2 {
        let coalesced = hand_off
            .enqueue(IssueNumber(7), added(3))
            .await
            .expect("the hand-off plans");
        assert!(matches!(coalesced, Coalesced::Rerun(_)), "{coalesced:?}");
    }
    Hooked::set(&world.p.tracker.hold, 7, false);
    until("the queue to empty", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;

    let lines = world.lines_of(7);
    let runs: Vec<&Value> = lines
        .iter()
        .filter(|line| line["repeat"] == false)
        .collect();
    assert_eq!(runs.len(), 2, "{lines:?}");
    assert_eq!(runs[0]["cause"], "sweep");
    assert_eq!(runs[1]["cause"], "triggered");
    assert_eq!(
        runs[1]["causes"],
        serde_json::json!([{ "blocker": "#3", "change": "added" }])
    );
    // The triggered run's one settle repeat follows, with no cause of its own.
    let repeats: Vec<&Value> = lines.iter().filter(|line| line["repeat"] == true).collect();
    assert_eq!(repeats.len(), 1, "{lines:?}");
    assert_eq!(repeats[0]["causes"], serde_json::json!([]));
}

#[tokio::test]
async fn a_close_and_a_dependency_change_each_apply_within_one_delivery() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    seed(fake, 3, false, PLANNING, &[]);
    seed(fake, 5, true, BLOCKED, &[(3, false)]);
    fake.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(5, true)],
    );
    seed(fake, 8, true, QUEUED, &[(9, true)]);
    seed(fake, 9, true, PLANNING, &[]);
    let _executor = world.executor(&[&world.p], SETTLE);
    let hand_off = world.hand_off(&world.p);

    hand_off
        .on_delivery(&delivery(closed(3)))
        .await
        .expect("the hand-off plans");
    until("the close and its fan-out", async || {
        world.field(&world.p, 3).as_deref() == Some(DONE)
            && world.field(&world.p, 5).as_deref() == Some(QUEUED)
    })
    .await;
    assert_eq!(fake.status(&IssueNumber(3)).as_deref(), Some("Done"));
    assert_eq!(fake.status(&IssueNumber(5)).as_deref(), Some("Todo"));

    hand_off
        .on_delivery(&delivery(linked(8, 9)))
        .await
        .expect("the hand-off plans");
    until("the dependency change", async || {
        world.field(&world.p, 8).as_deref() == Some(BLOCKED)
    })
    .await;
    assert_eq!(fake.status(&IssueNumber(8)).as_deref(), Some("Blocked"));
}

#[tokio::test]
async fn a_retried_fan_out_still_gives_the_blocked_issue_its_cause() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    seed(fake, 3, false, PLANNING, &[]);
    seed(fake, 5, true, BLOCKED, &[(3, false)]);
    fake.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(5, true)],
    );
    // The fan-out reads no field, so it succeeds while `#3`'s own evaluation fails.
    Hooked::set(&world.p.tracker.fail_fields, 3, true);
    let _executor = world.executor(&[&world.p], SETTLE);
    world
        .hand_off(&world.p)
        .on_delivery(&delivery(closed(3)))
        .await
        .expect("the hand-off plans");
    until("the failed attempt", async || {
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await
            >= 1
    })
    .await;
    Hooked::set(&world.p.tracker.fail_fields, 3, false);
    until("the retry and the blocked issue", async || {
        world.field(&world.p, 3).as_deref() == Some(DONE)
            && world.field(&world.p, 5).as_deref() == Some(QUEUED)
    })
    .await;
    let three = world.lines_of(3);
    assert_eq!(three[0]["outcome"], "failed");
    assert_eq!(three[0]["fan_out"], "done");
    let five = world.lines_of(5);
    assert!(
        five.iter()
            .any(|line| line["causes"]
                == serde_json::json!([{ "blocker": "#3", "change": "closed" }])),
        "{five:?}"
    );
}

#[tokio::test]
async fn a_failed_fan_out_reaches_the_settle_repeat_at_its_due_time() {
    let world = world().await;
    let settle = Duration::from_secs(3);
    let fake = &world.p.tracker.inner;
    seed(fake, 3, false, DONE, &[]);
    seed(fake, 5, true, BLOCKED, &[(3, false)]);
    fake.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(5, true)],
    );
    world.p.tracker.fail_blocking.store(1, Ordering::SeqCst);
    let _executor = world.executor(&[&world.p], settle);
    let hand_off = world.hand_off(&world.p);
    hand_off
        .on_delivery(&delivery(closed(3)))
        .await
        .expect("the hand-off plans");
    until("the failed fan-out", async || {
        world
            .lines_of(3)
            .first()
            .is_some_and(|line| line["fan_out"] == "failed")
    })
    .await;
    let approvals = world.approvals_lines_of(3).len();

    // A comment before the repeat is due runs approvals, without reading the blocked issues.
    hand_off
        .on_delivery(&delivery(commented(3)))
        .await
        .expect("the hand-off plans");
    until("the comment's run", async || {
        world.approvals_lines_of(3).len() > approvals
    })
    .await;
    assert_eq!(world.lines_of(3).len(), 1, "no state-sync run yet");
    assert_eq!(world.p.tracker.blocking_reads.load(Ordering::SeqCst), 1);
    assert_eq!(world.field(&world.p, 5).as_deref(), Some(BLOCKED));

    // The repeat, at its due time, fans out again.
    until("the settle repeat", async || world.lines_of(3).len() == 2).await;
    let repeat = &world.lines_of(3)[1];
    assert_eq!(repeat["repeat"], true);
    assert_eq!(repeat["fan_out"], "done");
    until("the blocked issue", async || {
        world.field(&world.p, 5).as_deref() == Some(QUEUED)
    })
    .await;
}

#[tokio::test]
async fn a_dependency_change_during_the_settle_wait_reads_the_blocked_issues_at_once() {
    let world = world().await;
    // Long enough that only the new delivery can explain a fan-out within the deadline.
    let settle = Duration::from_secs(600);
    let fake = &world.p.tracker.inner;
    seed(fake, 3, false, DONE, &[]);
    seed(fake, 5, true, BLOCKED, &[(3, false)]);
    seed(fake, 10, true, PLANNING, &[]);
    fake.set_dependencies(
        &IssueNumber(3),
        Direction::Blocking,
        vec![dependency(5, true)],
    );
    world.p.tracker.fail_blocking.store(1, Ordering::SeqCst);
    let _executor = world.executor(&[&world.p], settle);
    let hand_off = world.hand_off(&world.p);
    hand_off
        .on_delivery(&delivery(closed(3)))
        .await
        .expect("the hand-off plans");
    until("the failed fan-out", async || {
        world
            .lines_of(3)
            .first()
            .is_some_and(|line| line["fan_out"] == "failed")
    })
    .await;
    hand_off
        .on_delivery(&delivery(linked(3, 10)))
        .await
        .expect("the hand-off plans");
    until("the fresh run's fan-out", async || {
        world.field(&world.p, 5).as_deref() == Some(QUEUED)
    })
    .await;
    let lines = world.lines_of(3);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["repeat"], false);
    assert_eq!(lines[1]["fan_out"], "done");
}

#[tokio::test]
async fn a_sweep_corrects_drift_and_stores_its_checkpoint_after_its_evaluations() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    // Closed while the plane was down, and left at `blocked`.
    seed(fake, 7, false, BLOCKED, &[]);
    seed(fake, 8, true, QUEUED, &[]);
    Hooked::set(&world.p.tracker.fail_fields, 8, true);
    let _executor = world.executor(&[&world.p], SETTLE);
    plan_sweep(&world.queue, &world.p.project)
        .await
        .expect("the sweep is planned");
    until("the drift corrected", async || {
        world.field(&world.p, 7).as_deref() == Some(DONE)
    })
    .await;
    until("#8 failing", async || {
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await
            >= 1
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_SWEEP_COMMIT").await, 1);
    assert_eq!(
        world.p.store.load(REPO).await.expect("the store answers"),
        None,
        "not while an evaluation keeps failing"
    );

    Hooked::set(&world.p.tracker.fail_fields, 8, false);
    until("the checkpoint", async || {
        world
            .p
            .store
            .load(REPO)
            .await
            .expect("the store answers")
            .as_deref()
            == Some(FIRST)
    })
    .await;
    until("the commit to end", async || {
        world.jobs("JOB_KIND_SWEEP_COMMIT").await == 0
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_SWEEP").await, 1, "the sweep repeats");

    // A failed listing plans no commit.
    fake.fail_listings();
    let sweeps = world
        .attempts("JOB_KIND_SWEEP", "ATTEMPT_OUTCOME_KIND_SUCCEEDED")
        .await;
    plan_sweep(&world.queue, &world.p.project)
        .await
        .expect("the sweep is planned");
    until("the second sweep", async || {
        world
            .attempts("JOB_KIND_SWEEP", "ATTEMPT_OUTCOME_KIND_SUCCEEDED")
            .await
            > sweeps
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_SWEEP_COMMIT").await, 0);
    assert_eq!(
        world
            .attempts("JOB_KIND_SWEEP_COMMIT", "ATTEMPT_OUTCOME_KIND_SUCCEEDED")
            .await,
        1
    );
}

#[tokio::test]
async fn a_dropped_instances_evaluation_is_retried_after_its_lease_expires() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, QUEUED, &[(3, true)]);
    Hooked::set(&world.p.tracker.hang_once, 7, true);
    let a = world.executor(&[&world.p], SETTLE);
    world
        .hand_off(&world.p)
        .enqueue(IssueNumber(7), added(3))
        .await
        .expect("the hand-off plans");
    until("the hung evaluation", async || {
        world.p.tracker.issue_reads(7) == 1
    })
    .await;
    drop(a);
    let _b = world.executor(&[&world.p], SETTLE);
    until("the retried evaluation's write", async || {
        world.field(&world.p, 7).as_deref() == Some(BLOCKED)
    })
    .await;
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_LOST")
            .await,
        1
    );
}

#[tokio::test]
async fn a_job_of_a_project_an_instance_does_not_serve_waits_for_one_that_does() {
    let world = world().await;
    seed(&world.q.tracker.inner, 4, true, QUEUED, &[(3, true)]);
    let a = world.executor(&[&world.p], SETTLE);
    world
        .hand_off(&world.q)
        .enqueue(IssueNumber(4), added(3))
        .await
        .expect("the hand-off plans");
    until("the refused attempt", async || {
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await
            >= 1
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 1, "the job stays");
    assert_eq!(world.field(&world.q, 4).as_deref(), Some(QUEUED));

    // The instance that does not serve it stops, so its refusals cannot use up the retries
    // before the serving one takes the job.
    drop(a);
    let _b = world.executor(&[&world.q], SETTLE);
    until("the serving instance's write", async || {
        world.field(&world.q, 4).as_deref() == Some(BLOCKED)
    })
    .await;
}

#[tokio::test]
async fn a_settle_repeat_runs_once_its_delay_after_the_first_run() {
    let world = world().await;
    let settle = Duration::from_secs(2);
    seed(
        &world.p.tracker.inner,
        6,
        true,
        PLANNING,
        &[(3, true), (4, true)],
    );
    let _executor = world.executor(&[&world.p], settle);
    let hand_off = world.hand_off(&world.p);
    hand_off
        .on_delivery(&delivery(linked(6, 4)))
        .await
        .expect("the hand-off plans");
    until("the first run", async || world.lines_of(6).len() == 1).await;
    let first = world.timed_lines_of(6)[0].0;

    tokio::time::sleep(Duration::from_millis(300)).await;
    hand_off
        .on_delivery(&delivery(commented(6)))
        .await
        .expect("the hand-off plans");
    until("the comment's run", async || {
        !world.approvals_lines_of(6).is_empty()
    })
    .await;
    assert_eq!(
        world.lines_of(6).len(),
        1,
        "the comment does not consume the repeat"
    );

    until("the settle repeat", async || world.lines_of(6).len() == 2).await;
    let (at, repeat) = world.timed_lines_of(6)[1].clone();
    assert_eq!(repeat["repeat"], true);
    assert_eq!(repeat["reported"], false);
    assert!(
        at.duration_since(first) >= settle - Duration::from_millis(200),
        "{:?}",
        at.duration_since(first)
    );
    until("the queue to empty", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    tokio::time::sleep(settle).await;
    assert_eq!(world.lines_of(6).len(), 2, "the repeat is never repeated");
}

// ---------------------------------------------------------------------------------------------
// The sweep's lower priority.

/// Plans `entry` for `number` of the world's first project at `priority`.
async fn plan_at(world: &World, number: u64, entry: &Entry, priority: i32) -> Coalesced {
    plan_evaluate(
        &world.queue,
        &world.p.project,
        IssueNumber(number),
        entry,
        priority,
    )
    .await
    .expect("the evaluation is planned")
}

#[tokio::test]
async fn a_triggered_hand_off_raises_a_sweep_planned_evaluation() {
    let world = world().await;
    let swept = plan_at(&world, 7, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
    assert!(matches!(swept, Coalesced::Inserted(_)), "{swept:?}");
    assert_eq!(world.priority(swept.job()).await, SWEEP_PRIORITY);

    world
        .hand_off(&world.p)
        .on_delivery(&delivery(linked(7, 3)))
        .await
        .expect("the hand-off plans");
    assert_eq!(world.priority(swept.job()).await, TRIGGERED_PRIORITY);
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 1);
}

#[tokio::test]
async fn a_sweep_never_lowers_a_triggered_evaluation() {
    let world = world().await;
    let triggered = plan_at(&world, 7, &Entry::triggered(Vec::new()), TRIGGERED_PRIORITY).await;
    let swept = plan_at(&world, 7, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
    assert!(matches!(swept, Coalesced::Merged(_)), "{swept:?}");
    assert_eq!(swept.job(), triggered.job());
    assert_eq!(world.priority(triggered.job()).await, TRIGGERED_PRIORITY);
}

#[tokio::test]
async fn a_triggered_evaluation_is_taken_ahead_of_a_sweep_backlog() {
    let world = world().await;
    for number in 1..=5 {
        plan_at(&world, number, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
    }
    world
        .hand_off(&world.p)
        .enqueue(IssueNumber(9), added(3))
        .await
        .expect("the hand-off plans");
    let taken = world
        .queue
        .take(
            TakeFilter {
                executor: Executor::Plane,
                runner: None,
                kinds: Some(vec![Kind::Job(JobKind::Evaluate)]),
                limit: 1,
                retries: retries(),
            },
            Holder::Plane("test".to_owned()),
            Duration::from_secs(30),
        )
        .await
        .expect("the take answers");
    assert_eq!(taken.len(), 1);
    assert_eq!(
        taken[0].job.scope,
        JobScope::Service(ServiceScope {
            project: world.p.project.clone(),
            issue: Some(IssueNumber(9)),
        })
    );
    assert_eq!(taken[0].job.priority, TRIGGERED_PRIORITY);
}
