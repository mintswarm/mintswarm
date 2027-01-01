//! State-sync and approvals evaluations as `evaluate`, `sweep` and `sweep_commit` jobs, run by
//! real plane executors on a real database over the in-memory tracker: per-number exclusivity
//! across instances, a delivery during a lease, a close and a dependency change within one
//! delivery, fan-out under retries and the settle repeat, the sweep and its commit, a dropped
//! instance's evaluation retried, a project an instance does not serve, and the sweep's lower
//! priority, which a triggered hand-off raises; the pair each delivery plans, a `reconcile`
//! and the `evaluate` it blocks, and the `reconcile_pull` of a pull request in a code
//! repository, read from the queue before any executor runs; and the facts of the keeper's
//! merges on the pull request's cause, appended in the evaluate job's completion after its row
//! locks and before the job log's head, beside other writers without deadlock, and in the
//! failure of an evaluation that merged and then asked for a retry, once; and the approvals'
//! facts on an issue's approvals cause, the same way, with the retry asked for by state-sync or
//! by the approvals themselves.
//!
//! Every wait polls with a bounded deadline; the timings are short, with margins for a loaded
//! machine. Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    BLOCKED, DONE, PLANNING, QUEUED, REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode,
    Trust, TrustPermission,
};
use mintswarm_core::approvals::trigger::ApprovalCause;
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::executor::reconcile::pull::reconcile_pull_job;
use mintswarm_core::executor::reconcile::{NamedFieldReads, Reconcile, TrackerReads};
use mintswarm_core::executor::{
    Done, ExecutorReport, HandlerFuture, Handlers, PlaneExecutor, PlaneJobHandler, Timings,
};
use mintswarm_core::facts::PgFacts;
use mintswarm_core::facts::plane::{plane_fact, plane_item, plane_origin};
use mintswarm_core::item_dag::sweep::{SweepCommitHandler, SweepHandler, SweepProject, plan_sweep};
use mintswarm_core::item_dag::trigger::reconcile_job;
use mintswarm_core::item_dag::{ItemDag, PgItemDag};
use mintswarm_core::job_log::{NewEvent, PgJobLog, Source};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::Settings;
use mintswarm_core::state_sync::queue::{
    Entry, EvaluateHandler, Evaluator, FactWriter, SWEEP_PRIORITY, StateSync, TRIGGERED_PRIORITY,
    evaluate_key, plan_evaluate, plan_pair,
};
use mintswarm_core::state_sync::rule::{BlockerChange, BlockerChangeKind, Cause};
use mintswarm_core::state_sync::store::{CheckpointStore, PgCheckpoints};
use mintswarm_core::testing::handles::{source_handles, tracker_key, tracking_handles};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::{FakeCall, FakePulls, FakeTracker, FakeTrackerError};
use mintswarm_core::tracker::{BlockersListing, Listing};
use mintswarm_core::watch::{
    AdmissionSettings, Normalised, ProjectActions, ProjectAdmission, ProjectSenders, Senders,
    WEBHOOK_KIND, untrusted,
};
use mintswarm_domain::facts::catalogue::StateCause;
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::field::{FieldChange, FieldError, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::hosting::{CodeOwnersFile, Host, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, MappingName, PrNumber, ProjectId, RevId, TrackerKey};
use mintswarm_domain::item_dag::pull::{PullKey, reconcile_pull_key};
use mintswarm_domain::item_dag::{ItemKey, ItemState, reconcile_key};
use mintswarm_domain::project::{Tracker, TrackerRole};
use mintswarm_domain::queue::{Retries, RetryClass, RetryDecision};
use mintswarm_domain::tracker::{
    Artifact, ArtifactReads, AssignmentReason, Assignments, ChangedFile, CheckRun, CheckSuite,
    CodeOwners, Collaborators, CombinedStatus, Comment, CommentEdits, Comments, Cursor, Dependency,
    Direction, FieldHistory, Fields, Issue, IssueRead, IssueState, IssueType, Issues, Kinds,
    LabelHistory, LabelSetters, Link, Links, Login, ParentIssue, PullDetail, Reactions, RepoRole,
    RequestedReviewers, Review, Statuses, SubIssue, SubItem, TrackerBase,
};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{IssueFilter, IssueList, IssueQuery, OpenIssues, PullSummary};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Coalesced, Fenced, Holder, Job, JobQueue, JobScope, LoggedOutcome, RetrySettings, ServiceScope,
    Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::otlp::{self, Export};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use mintswarm_proto::watch::v1::{
    Actor, GitHubWebhook, IssueDependency, ItemKind, ItemRef, Subject, WatchEvent, watch_event,
};
use serde_json::Value;
use tokio::time::Instant;
use tokio_postgres::error::SqlState;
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
    grace: Duration::ZERO,
    poll: Duration::from_millis(100),
    max_running: 4,
};

/// The keeper executors' timings: [`TIMINGS`] with a lease no attempt outlives under load, so
/// the attempt that merges is the one that ends with the merge's facts, never a lost lease's
/// retry.
const KEEPER_TIMINGS: Timings = Timings {
    lease: Duration::from_secs(30),
    renew: Duration::from_secs(1),
    ..TIMINGS
};

/// The lock-order and contention tests' timings: [`TIMINGS`] with a 30 s lease renewed every
/// 1 s, so that the executor never aborts a completion waiting on a held or contended row, and
/// no lost attempt's retry finds its change already written.
const HOLD_TIMINGS: Timings = Timings {
    lease: Duration::from_secs(30),
    renew: Duration::from_secs(1),
    ..TIMINGS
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

    async fn list_open_pulls(&self) -> Result<Vec<PullSummary>, Self::Error> {
        self.inner.list_open_pulls().await
    }
}

impl BlockersListing for Hooked {
    async fn list_issue_blockers(&self, filter: &IssueFilter) -> Result<OpenIssues, Self::Error> {
        self.inner.list_issue_blockers(filter).await
    }
}

impl NamedFieldReads for Hooked {
    async fn read_named_fields(
        &self,
        issue: IssueNumber,
        names: &[String],
    ) -> Result<Vec<Option<String>>, FieldError> {
        self.inner.read_named_fields(issue, names).await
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

    async fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: IssueState,
    ) -> Result<(), Self::Error> {
        self.inner.set_issue_state(issue, state).await
    }
}

impl LabelHistory for Hooked {
    async fn read_label_setters(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, Self::Error> {
        self.inner.read_label_setters(issue, labels).await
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
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if failing {
                return Err(FakeTrackerError::Unreadable { issue });
            }
        }
        self.inner.read_dependencies(issue, direction).await
    }

    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, Self::Error> {
        self.inner.read_sub_issues(issue).await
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

    async fn own_assignees(&self, issue: IssueNumber) -> Result<Vec<Login>, Self::Error> {
        self.inner.own_assignees(issue).await
    }

    async fn release_named(&self, issue: IssueNumber, who: Vec<Login>) -> Result<(), Self::Error> {
        self.inner.release_named(issue, who).await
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

impl FieldHistory for Hooked {
    async fn read_field_history(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<Vec<FieldChange>, Self::Error> {
        self.inner.read_field_history(issue, field).await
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

impl RepoReads for Hooked {
    async fn branch_head(&self, branch: &BranchName) -> Result<RevId, RepoReadError> {
        self.inner.branch_head(branch).await
    }

    async fn default_branch(&self) -> Result<BranchName, RepoReadError> {
        self.inner.default_branch().await
    }

    async fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        self.inner.read_file(rev, path).await
    }
}

impl CodeOwners for Hooked {
    async fn read_codeowners(&self, rev: RevId) -> Result<Option<CodeOwnersFile>, Self::Error> {
        self.inner.read_codeowners(rev).await
    }

    async fn read_changed_files(&self, pr: PrNumber) -> Result<Vec<ChangedFile>, Self::Error> {
        self.inner.read_changed_files(pr).await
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
        ..Trust::default()
    }
}

fn settings(repository: &str) -> Settings {
    Settings {
        repository: repository.to_owned(),
        bot: Login(BOT.to_owned()),
        peer_logins: Vec::new(),
        trust: trust().into(),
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
        commands_since: None,
        sources: Default::default(),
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
        type_name: None,
        author: Login(MAINTAINER.to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: listed.len() as u64,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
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
    for (project, repository) in [(PROJECT, REPO), (OTHER_PROJECT, OTHER_REPO)] {
        admin
            .batch_execute(&format!(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version, decision_tracker) \
                 VALUES ('{project}', '{project}', 1, 1, 'issues'); \
                 INSERT INTO mintswarm.project_trackers \
                 (project_id, tracker_key, kind, locator, role, mapping) \
                 VALUES ('{project}', 'issues', 'github', '{repository}', 'tracking', 'default');"
            ))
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

/// The loaded settings of both projects.
fn admission() -> ProjectAdmission {
    let admission = ProjectAdmission::default();
    for project in [PROJECT, OTHER_PROJECT] {
        let settings = AdmissionSettings {
            trust: trust(),
            permission: TrustPermission::Off,
            kinds: Kinds::issue_types([]),
            item_kinds: Default::default(),
            grace: Duration::from_secs(600),
            state: Some(settings(REPO).state),
            actions: ProjectActions::default(),
            settings_commit: RevId("c".repeat(40)),
            definitions_commit: RevId("c".repeat(40)),
            short_title: None,
            components: None,
            component_names: BTreeSet::new(),
        };
        admission.set(&ProjectId(project.to_owned()), settings);
        admission.record_verdict(&ProjectId(project.to_owned()), ProbeVerdict::Passed);
    }
    admission
}

fn senders() -> ProjectSenders {
    ProjectSenders::new(
        Senders::new(&Trust::default(), vec![Login(BOT.to_owned())]),
        ProjectRoutes::default(),
    )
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
            tracking_handles(Arc::clone(&served.tracker)),
            tracker_key(),
            blobs,
            settings(served.repository),
        )
        .with_approvals()
        .with_facts(fact_writer(served.repository))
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
        self.executor_with(served, settle, Arc::new(Reconciled), TIMINGS)
    }

    /// [`World::executor`] with `reconcile` running the `reconcile` jobs, on `timings`.
    fn executor_with(
        &self,
        served: &[&Served],
        settle: Duration,
        reconcile: Arc<dyn PlaneJobHandler>,
        timings: Timings,
    ) -> PlaneExecutor {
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
            PgItemDag::new(queue.pool().clone()),
            Arc::new(FakePulls::new()),
            admission(),
            senders(),
            served.iter().map(|served| {
                (
                    served.project.clone(),
                    SweepProject {
                        repository: served.repository.to_owned(),
                        listing: Arc::clone(&served.tracker),
                        store: Arc::clone(&served.store),
                        trust: trust(),
                        code_repositories: Vec::new(),
                        evaluates: true,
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
        handlers.insert(Kind::Job(JobKind::Reconcile), reconcile);
        PlaneExecutor::start(
            queue,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            retries(),
            timings,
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

/// The `issues` tracker record of `repository`, as the world's projects store it.
fn issues_tracker(repository: &str) -> Tracker {
    Tracker {
        tracker_key: TrackerKey::new("issues").expect("a tracker key"),
        kind: Host::Github,
        locator: repository.to_owned(),
        field_account: None,
        installation_id: None,
        role: TrackerRole::Tracking,
        mapping: MappingName::new("default").expect("a mapping name"),
        target: None,
    }
}

/// The fact writer of the evaluators of `repository`, with no components.
fn fact_writer(repository: &str) -> FactWriter {
    FactWriter {
        origin: plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host"),
        tracker: issues_tracker(repository),
        components: None,
        component_names: BTreeSet::new(),
    }
}

/// A `reconcile` handler that completes at once, so the `evaluate` each delivery blocks on its
/// number's `reconcile` runs.
struct Reconciled;

impl PlaneJobHandler for Reconciled {
    fn run(&self, _: Job) -> HandlerFuture {
        Box::pin(async {
            Ok(Done {
                usage: Value::Null,
                successors: Successors::default(),
                facts: Vec::new(),
            })
        })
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
    // Reopened while the plane was down, and left at `done`.
    seed(fake, 7, true, DONE, &[]);
    seed(fake, 8, true, QUEUED, &[]);
    // Closed while the plane was down: a closed issue is left as it is.
    seed(fake, 9, false, BLOCKED, &[]);
    Hooked::set(&world.p.tracker.fail_fields, 8, true);
    let _executor = world.executor(&[&world.p], SETTLE);
    plan_sweep(&world.queue, &world.p.project)
        .await
        .expect("the sweep is planned");
    until("the drift corrected", async || {
        world.field(&world.p, 7).as_deref() == Some(QUEUED)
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
    // Every evaluation has finished, and the closed issue was not written.
    assert_eq!(world.field(&world.p, 9).as_deref(), Some(BLOCKED));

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
async fn the_queue_runs_an_evaluation_again_after_its_answer_failed() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    seed(fake, 7, true, PLANNING, &[]);
    let at = "2026-11-29T10:30:00Z";
    fake.add_comment(
        &IssueNumber(7),
        Comment {
            id: 1007,
            author: Login(MAINTAINER.to_owned()),
            author_is_bot: false,
            body: "help".to_owned(),
            created_at: at.to_owned(),
            updated_at: at.to_owned(),
            url: format!("https://github.com/{REPO}/issues/7#issuecomment-1"),
        },
    );
    fake.fail_next_call(FakeCall::PostComment);
    let _executor = world.executor(&[&world.p], SETTLE);
    // One job, with the causes a sweep gives.
    plan_sweep(&world.queue, &world.p.project)
        .await
        .expect("the sweep is planned");
    until("the second evaluation", async || {
        world.approvals_lines_of(7).len() == 2
    })
    .await;
    let lines = world.approvals_lines_of(7);
    assert_eq!(lines[0]["retry"], true, "{lines:?}");
    assert_eq!(lines[1]["wrote"], serde_json::json!(["answer"]));
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        1
    );
}

#[tokio::test]
async fn one_sweep_picks_up_every_change_whose_delivery_was_lost() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    let queue = PgJobQueue::new(pool_on(&world.db));
    let dag = PgItemDag::new(queue.pool().clone());
    let reconcile = Reconcile::new(
        queue.clone(),
        dag.clone(),
        Arc::new(TrackerReads::new(Arc::clone(&world.p.tracker))),
        admission(),
        senders(),
        HashMap::from([(world.p.project.clone(), REPO.to_owned())]),
    );
    seed(fake, 20, true, PLANNING, &[]);
    seed(fake, 21, true, BLOCKED, &[(20, true)]);
    seed(fake, 22, true, BLOCKED, &[(23, true)]);
    for number in [23, 24, 25] {
        seed(fake, number, true, PLANNING, &[]);
    }
    let _executor = world.executor_with(&[&world.p], SETTLE, Arc::new(reconcile), TIMINGS);
    let plan = async || {
        plan_sweep(&world.queue, &world.p.project)
            .await
            .expect("the sweep is planned");
    };
    let checkpoint = async |time: &str| {
        let stored = world.p.store.load(REPO).await;
        stored.expect("the store answers").as_deref() == Some(time)
    };
    plan().await;
    until("the first fill", async || checkpoint(FIRST).await).await;

    // While the plane is down: #20 closes, #22 loses its blocker, #26 is filed, and #24 and #25
    // get a command. #25's later label delivery arrives, and brings its row up to date.
    let down = "2026-11-29T10:30:00Z";
    let after = "2026-11-29T11:00:00Z";
    fake.set_now(down);
    fake.set_issue_state(
        IssueNumber(20),
        IssueState::Closed(mintswarm_domain::tracker::CloseReason::Completed),
    )
    .await
    .expect("#20 closes");
    seed(fake, 21, true, BLOCKED, &[(20, false)]);
    seed(fake, 22, true, BLOCKED, &[]);
    seed(fake, 26, true, BLOCKED, &[]);
    for number in [24, 25] {
        let mut issue = fake
            .read_issue(IssueNumber(number), None)
            .await
            .expect("a seeded issue")
            .issue;
        issue.updated_at = Some(down.to_owned());
        if number == 25 {
            issue.labels.push("urgent".to_owned());
        }
        fake.add_issue(issue);
        fake.add_comment(
            &IssueNumber(number),
            Comment {
                id: 1000 + number,
                author: Login(MAINTAINER.to_owned()),
                author_is_bot: false,
                body: "Approve".to_owned(),
                created_at: down.to_owned(),
                updated_at: down.to_owned(),
                url: format!("https://github.com/{REPO}/issues/{number}#issuecomment-1"),
            },
        );
    }
    let key = |number| ItemKey::new(world.p.project.clone(), REPO, IssueNumber(number));
    let stored = async |number| {
        dag.item(&key(number))
            .await
            .expect("the DAG answers")
            .map(|stored| stored.item)
    };
    world
        .queue
        .coalesce(reconcile_job(&key(25), TRIGGERED_PRIORITY))
        .await
        .expect("the reconcile is planned");
    until("#25's row", async || {
        let row = stored(25).await.expect("#25 has a row").row;
        row.labels.contains(&"urgent".to_owned())
    })
    .await;
    let answered = |number: u64| {
        fake.comments(&IssueNumber(number))
            .iter()
            .any(|comment| comment.author.0 == BOT)
    };
    assert!(!answered(24) && !answered(25));

    fake.set_now(after);
    plan().await;
    until("the second checkpoint", async || checkpoint(after).await).await;
    assert_eq!(
        stored(20).await.expect("#20 has a row").row.state,
        ItemState::Closed
    );
    assert!(stored(22).await.expect("#22 has a row").blockers.is_empty());
    assert!(stored(26).await.is_some(), "the new issue");
    for number in [21, 22, 26] {
        assert_eq!(
            world.field(&world.p, number).as_deref(),
            Some(QUEUED),
            "#{number}"
        );
    }
    assert!(answered(24), "a command");
    assert!(answered(25), "a command followed by a delivery");
}

/// An open pull request `pr` on branch `branch`.
fn pull(pr: u64, branch: &str) -> PullDetail {
    PullDetail {
        number: PrNumber(pr),
        url: format!("https://github.com/{REPO}/pull/{pr}"),
        title: format!("Pull request {pr}"),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(branch.to_owned()),
        head: RevId("a".repeat(40)),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: None,
        body: String::new(),
        created_at: "2026-11-24T09:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    }
}

impl World {
    /// An executor running `served`'s sweeps only, so the `evaluate` jobs a sweep plans stay
    /// on the queue to be read.
    fn sweep_executor(&self, served: &Served) -> PlaneExecutor {
        let queue = PgJobQueue::new(pool_on(&self.db));
        let sweep = SweepHandler::new(
            queue.clone(),
            PgItemDag::new(queue.pool().clone()),
            Arc::new(FakePulls::new()),
            admission(),
            senders(),
            [(
                served.project.clone(),
                SweepProject {
                    repository: served.repository.to_owned(),
                    listing: Arc::clone(&served.tracker),
                    store: Arc::clone(&served.store),
                    trust: trust(),
                    code_repositories: Vec::new(),
                    evaluates: true,
                },
            )],
        );
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Sweep),
            Arc::new(sweep) as Arc<dyn PlaneJobHandler>,
        );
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
}

#[tokio::test]
async fn a_sweep_plans_approvals_for_each_issue_and_the_pr_cause_for_each_open_pr() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    seed(fake, 7, true, QUEUED, &[]);
    fake.add_pull(pull(40, "mintswarm/7-a-change"));
    fake.add_pull(pull(41, "feature/not-a-job"));
    let _executor = world.sweep_executor(&world.p);
    plan_sweep(&world.queue, &world.p.project)
        .await
        .expect("the sweep is planned");
    let key = |number| evaluate_key(&world.p.project, &IssueNumber(number));
    until("the sweep's evaluations", async || {
        world.row(&key(7)).await.is_some()
            && world.row(&key(40)).await.is_some()
            && world.row(&key(41)).await.is_some()
    })
    .await;
    let issue = world.row(&key(7)).await.expect("the issue's evaluate job");
    let keys: Vec<&String> = issue
        .payload
        .as_object()
        .expect("an object")
        .keys()
        .collect();
    assert_eq!(
        keys,
        ["approvals_triggered", "sweep"],
        "{:?}",
        issue.payload
    );
    assert_eq!(issue.priority, SWEEP_PRIORITY);
    let pr = world.row(&key(40)).await.expect("the PR's evaluate job");
    let keys: Vec<&String> = pr.payload.as_object().expect("an object").keys().collect();
    assert_eq!(keys, ["pull"], "{:?}", pr.payload);
    assert_eq!(pr.priority, SWEEP_PRIORITY);
    let other = world
        .row(&key(41))
        .await
        .expect("the evaluate job of a PR whose branch names no issue");
    let keys: Vec<&String> = other
        .payload
        .as_object()
        .expect("an object")
        .keys()
        .collect();
    assert_eq!(keys, ["pull"], "{:?}", other.payload);
    assert_eq!(other.priority, SWEEP_PRIORITY);
    until("the sweep's commit", async || {
        world.jobs("JOB_KIND_SWEEP_COMMIT").await == 1
    })
    .await;
}

#[tokio::test]
async fn a_failed_pull_request_listing_plans_no_commit() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    seed(fake, 7, true, QUEUED, &[]);
    fake.fail_pull_listings();
    let _executor = world.sweep_executor(&world.p);
    plan_sweep(&world.queue, &world.p.project)
        .await
        .expect("the sweep is planned");
    until("the sweep", async || {
        world
            .attempts("JOB_KIND_SWEEP", "ATTEMPT_OUTCOME_KIND_SUCCEEDED")
            .await
            >= 1
    })
    .await;
    let key = evaluate_key(&world.p.project, &IssueNumber(7));
    assert!(
        world.row(&key).await.is_some(),
        "the issue is still planned"
    );
    assert_eq!(world.jobs("JOB_KIND_SWEEP_COMMIT").await, 0);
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

// ---------------------------------------------------------------------------------------------
// A source tracker's key.

/// Takes the one ready `evaluate` job, if there is one.
async fn take_evaluate(world: &World) -> Option<Taken> {
    world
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
        .expect("the take answers")
        .pop()
}

#[tokio::test]
async fn an_evaluation_of_a_project_whose_tracker_is_a_source_is_refused_for_good() {
    let world = world().await;
    seed(&world.p.tracker.inner, 4, true, QUEUED, &[(3, true)]);
    let evaluator = Evaluator::new(
        source_handles(Arc::clone(&world.p.tracker)),
        tracker_key(),
        Arc::new(MemoryBlobs::new()),
        settings(world.p.repository),
    )
    .with_approvals();
    let handler = EvaluateHandler::new(
        PgJobQueue::new(pool_on(&world.db)),
        [(world.p.project.clone(), evaluator)],
    );
    plan_at(&world, 4, &Entry::of(added(3)), TRIGGERED_PRIORITY).await;
    let taken = take_evaluate(&world).await.expect("the job is ready");
    let id: i64 = taken.job.id.0.parse().expect("a job id is a number");
    let failure = handler
        .run(taken.job)
        .await
        .expect_err("a source write is refused")
        .failure;
    assert_eq!(failure.class, RetryClass::Never);
    let decision = world
        .queue
        .fail(taken.fence, failure, Value::Null, retries().default)
        .await
        .expect("the job fails");
    assert_eq!(decision, Fenced::Accepted(RetryDecision::Refuse));

    let attempts = "SELECT count(*) FROM mintswarm.job_attempts WHERE job_id = $1";
    assert_eq!(world.count(attempts, &[&id]).await, 1, "one attempt");
    let refused = "SELECT count(*) FROM mintswarm.jobs WHERE id = $1 AND refused_at IS NOT NULL";
    assert_eq!(world.count(refused, &[&id]).await, 1, "refused_at is set");
    world
        .admin
        .execute("UPDATE mintswarm.jobs SET not_before = now()", &[])
        .await
        .expect("the test database answers");
    assert!(take_evaluate(&world).await.is_none(), "never taken again");
    assert_eq!(world.p.tracker.inner.issue_reads(), 0, "nothing is read");
    assert_eq!(world.p.tracker.inner.writes(), [], "nothing is written");
    assert_eq!(world.jobs("JOB_KIND_EFFECT").await, 0, "no assignment job");
}

// ---------------------------------------------------------------------------------------------
// The pair: each read from the queue with no executor running.

/// A job as the queue holds it.
#[derive(Debug)]
struct Row {
    id: i64,
    priority: i32,
    xmin: String,
    payload: Value,
}

impl World {
    /// The job holding coalesce key `key`, if any.
    async fn row(&self, key: &str) -> Option<Row> {
        self.admin
            .query_opt(
                "SELECT id, priority, xmin::text, payload::text FROM mintswarm.jobs \
                 WHERE coalesce_key = $1",
                &[&key],
            )
            .await
            .expect("the test database answers")
            .map(|row| Row {
                id: row.get(0),
                priority: row.get(1),
                xmin: row.get(2),
                payload: serde_json::from_str(row.get::<_, &str>(3)).expect("a payload is JSON"),
            })
    }

    /// The reasons of the edges "`blocked` blocked by `blocker`".
    async fn edges(&self, blocked: &Row, blocker: &Row) -> Vec<String> {
        self.admin
            .query(
                "SELECT reason FROM mintswarm.job_blocks WHERE blocked_id = $1 AND blocker_id = $2",
                &[&blocked.id, &blocker.id],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    /// How many edges the queue holds.
    async fn all_edges(&self) -> i64 {
        self.count("SELECT count(*) FROM mintswarm.job_blocks", &[])
            .await
    }

    /// The `reconcile` row of `number` in the world's first project's repository.
    async fn reconcile_of(&self, number: u64) -> Option<Row> {
        self.row(&reconcile_key(&key(number))).await
    }

    /// The `evaluate` row of `number` in the world's first project.
    async fn evaluate_of(&self, number: u64) -> Option<Row> {
        self.row(&evaluate_key(&self.p.project, &IssueNumber(number)))
            .await
    }

    /// Asserts that `number` has its pair, planned in one transaction, with one `pipeline`
    /// edge from the `evaluate` to the `reconcile`, and gives the `evaluate`.
    async fn pair_of(&self, number: u64) -> Row {
        let reconcile = self.reconcile_of(number).await.expect("the reconcile");
        let evaluate = self.evaluate_of(number).await.expect("the evaluate");
        assert_eq!(
            self.edges(&evaluate, &reconcile).await,
            ["BLOCK_REASON_PIPELINE"],
            "#{number}"
        );
        assert_eq!(reconcile.xmin, evaluate.xmin, "#{number}: one transaction");
        assert_eq!(reconcile.priority, TRIGGERED_PRIORITY);
        assert_eq!(evaluate.priority, TRIGGERED_PRIORITY);
        evaluate
    }

    /// Takes at most one ready job of `kind`.
    async fn take_one(&self, kind: JobKind) -> Option<Taken> {
        self.queue
            .take(
                TakeFilter {
                    executor: Executor::Plane,
                    runner: None,
                    kinds: Some(vec![Kind::Job(kind)]),
                    limit: 1,
                    retries: retries(),
                },
                Holder::Plane("test".to_owned()),
                Duration::from_secs(30),
            )
            .await
            .expect("the take answers")
            .pop()
    }

    /// Completes `taken` with no successors.
    async fn complete(&self, taken: Taken) {
        self.queue
            .complete(
                taken.fence,
                LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                Value::Null,
                Successors::default(),
                None,
            )
            .await
            .expect("the completion answers");
    }
}

/// The DAG key of `number` in the world's first project's repository.
fn key(number: u64) -> ItemKey {
    ItemKey::new(ProjectId(PROJECT.to_owned()), REPO, IssueNumber(number))
}

/// `event` by `actor`, with the raw `payload`.
fn by(mut event: WatchEvent, actor: &str, payload: &Value) -> Normalised {
    event.actor = Some(Actor {
        login: actor.to_owned(),
        ..Actor::default()
    });
    Normalised {
        event,
        payload: serde_json::to_vec(payload).expect("a payload serialises"),
    }
}

/// The raw payload of a `field_added` delivery that sets `msw-state` to `queued`.
fn set_to_queued() -> Value {
    serde_json::json!({
        "action": "field_added",
        "issue_field": { "field_type": "single_select", "id": 1, "name": "msw-state" },
        "issue_field_value": { "id": 2, "option": { "id": 3, "name": QUEUED }, "value_id": 3 },
    })
}

#[tokio::test]
async fn a_close_or_reopen_plans_the_pair_in_one_transaction() {
    let world = world().await;
    let hand_off = world.hand_off(&world.p);
    hand_off
        .on_delivery(&delivery(closed(3)))
        .await
        .expect("the hand-off plans");
    let evaluate = world.pair_of(3).await;
    assert!(
        evaluate.payload.get("fan_out").is_some(),
        "{:?}",
        evaluate.payload
    );
    hand_off
        .on_delivery(&delivery(webhook("issues", "reopened", REPO, 4, None)))
        .await
        .expect("the hand-off plans");
    world.pair_of(4).await;
    assert_eq!(world.all_edges().await, 2);
}

#[tokio::test]
async fn a_dependency_change_gives_the_blocked_issue_the_pair() {
    let world = world().await;
    world
        .hand_off(&world.p)
        .on_delivery(&delivery(linked(7, 3)))
        .await
        .expect("the hand-off plans");
    let evaluate = world.pair_of(7).await;
    assert!(
        evaluate
            .payload
            .get(format!("blocker:{REPO}#3:added"))
            .is_some(),
        "{:?}",
        evaluate.payload
    );
    // The blocker gets its reconcile alone.
    assert!(world.reconcile_of(3).await.is_some());
    assert!(world.evaluate_of(3).await.is_none());
    assert_eq!(world.all_edges().await, 1);
}

#[tokio::test]
async fn a_pick_up_by_anyone_but_the_keeper_plans_the_pair() {
    let world = world().await;
    let field_added = || webhook("issues", "field_added", REPO, 5, None);
    let hand_off = world.hand_off(&world.p);
    hand_off
        .on_delivery(&by(field_added(), MAINTAINER, &set_to_queued()))
        .await
        .expect("the hand-off plans");
    world.pair_of(5).await;

    // The keeper's same write is reconciled, with no evaluate.
    hand_off
        .on_delivery(&by(
            webhook("issues", "field_added", REPO, 6, None),
            "keeper[bot]",
            &set_to_queued(),
        ))
        .await
        .expect("the hand-off plans");
    assert!(world.evaluate_of(6).await.is_none());
    let reconcile = world
        .reconcile_of(6)
        .await
        .expect("the keeper's write is reconciled");
    assert_eq!(reconcile.priority, TRIGGERED_PRIORITY);

    // In labels mode the keeper's `labeled` of `queued` is reconciled, with no evaluate.
    let labels = StateSync::new(
        PgJobQueue::new(pool_on(&world.db)),
        world.p.project.clone(),
        REPO.to_owned(),
        &FieldSource::Labels {
            label: "msw-state:{option}".to_owned(),
        },
        Login("keeper[bot]".to_owned()),
    );
    let mut event = webhook("issues", "labeled", REPO, 8, None);
    if let Some(watch_event::Body::GithubWebhook(webhook)) = event.body.as_mut() {
        webhook
            .detail
            .insert("label".to_owned(), untrusted("msw-state:queued"));
    }
    labels
        .on_delivery(&by(event, "keeper[bot]", &serde_json::json!({})))
        .await
        .expect("the hand-off plans");
    assert!(world.reconcile_of(8).await.is_some());
    assert!(world.evaluate_of(8).await.is_none());
    assert_eq!(world.all_edges().await, 1);
}

#[tokio::test]
async fn a_pull_request_plans_its_evaluate_alone_and_a_comment_the_pair() {
    let world = world().await;
    let hand_off = world.hand_off(&world.p);
    let mut pushed = webhook("pull_request", "synchronize", REPO, 9, None);
    if let Some(subject) = pushed.subject.as_mut() {
        subject.item_kind = ItemKind::PullRequest.into();
    }
    hand_off
        .on_delivery(&delivery(pushed))
        .await
        .expect("the hand-off plans");
    let evaluate = world
        .evaluate_of(9)
        .await
        .expect("the pull request's evaluate");
    assert!(
        evaluate.payload.get("pull").is_some(),
        "{:?}",
        evaluate.payload
    );
    assert!(world.reconcile_of(9).await.is_none());
    assert_eq!(world.all_edges().await, 0);

    hand_off
        .on_delivery(&delivery(commented(7)))
        .await
        .expect("the hand-off plans");
    world.pair_of(7).await;
}

/// The `pull_request` or `pull_request_review` delivery `action` of pull request `number` in
/// [`REPO`].
fn pulled(event: &str, action: &str, number: u64) -> Normalised {
    let mut event = webhook(event, action, REPO, number, None);
    if let Some(subject) = event.subject.as_mut() {
        subject.item_kind = ItemKind::PullRequest.into();
    }
    delivery(event)
}

/// The pull key of `number` in the world's first project's repository.
fn pull_key(number: u64) -> PullKey {
    PullKey::new(ProjectId(PROJECT.to_owned()), REPO, PrNumber(number))
}

impl World {
    /// The `reconcile_pull` row of pull request `number` in the world's first project's
    /// repository.
    async fn reconcile_pull_of(&self, number: u64) -> Option<Row> {
        self.row(&reconcile_pull_key(&pull_key(number))).await
    }
}

#[tokio::test]
async fn a_pull_request_delivery_plans_its_reconcile_pull() {
    let world = world().await;
    let hand_off = world
        .hand_off(&world.p)
        .with_code_repositories(vec![REPO.to_owned()]);
    hand_off
        .on_delivery(&pulled("pull_request", "synchronize", 9))
        .await
        .expect("the hand-off plans");
    assert_eq!(
        reconcile_pull_key(&pull_key(9)),
        format!("reconcile_pull:{PROJECT}:{REPO}#9")
    );
    let reconcile_pull = world
        .reconcile_pull_of(9)
        .await
        .expect("the pull request's reconcile_pull");
    assert_eq!(reconcile_pull.priority, TRIGGERED_PRIORITY);
    // Beside approvals' evaluate of the pull request, with no edge between them.
    let evaluate = world
        .evaluate_of(9)
        .await
        .expect("the pull request's evaluate");
    assert!(world.edges(&evaluate, &reconcile_pull).await.is_empty());
    assert!(world.edges(&reconcile_pull, &evaluate).await.is_empty());
    assert_eq!(world.all_edges().await, 0);

    // A hand-off whose code repositories do not hold it plans none.
    world
        .hand_off(&world.p)
        .with_code_repositories(vec![OTHER_REPO.to_owned()])
        .on_delivery(&pulled("pull_request", "synchronize", 10))
        .await
        .expect("the hand-off plans");
    assert!(world.reconcile_pull_of(10).await.is_none());
    assert_eq!(world.jobs("JOB_KIND_RECONCILE_PULL").await, 1);
}

#[tokio::test]
async fn a_triggered_reconcile_pull_raises_a_held_sweep_planned_one() {
    let world = world().await;
    let held = world
        .queue
        .coalesce(reconcile_pull_job(&pull_key(9), SWEEP_PRIORITY))
        .await
        .expect("the reconcile_pull is planned");
    assert_eq!(world.priority(held.job()).await, SWEEP_PRIORITY);
    world
        .hand_off(&world.p)
        .with_code_repositories(vec![REPO.to_owned()])
        .on_delivery(&pulled("pull_request_review", "submitted", 9))
        .await
        .expect("the hand-off plans");
    assert_eq!(world.jobs("JOB_KIND_RECONCILE_PULL").await, 1);
    let row = world
        .reconcile_pull_of(9)
        .await
        .expect("the reconcile_pull");
    assert_eq!(row.id.to_string(), held.job().0, "merged into the held job");
    assert_eq!(row.priority, TRIGGERED_PRIORITY);
}

#[tokio::test]
async fn a_reconcile_only_hand_off_plans_reconcile_pull() {
    let world = world().await;
    StateSync::reconcile_only(
        PgJobQueue::new(pool_on(&world.db)),
        world.p.project.clone(),
        REPO.to_owned(),
    )
    .with_code_repositories(vec![REPO.to_owned()])
    .on_delivery(&pulled("pull_request_review", "dismissed", 9))
    .await
    .expect("the hand-off plans");
    let row = world
        .reconcile_pull_of(9)
        .await
        .expect("the reconcile_pull");
    assert_eq!(row.priority, TRIGGERED_PRIORITY);
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 0);
}

#[tokio::test]
async fn an_edit_plans_a_reconcile_alone() {
    let world = world().await;
    world
        .hand_off(&world.p)
        .on_delivery(&delivery(webhook("issues", "edited", REPO, 7, None)))
        .await
        .expect("the hand-off plans");
    assert!(world.reconcile_of(7).await.is_some());
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 0);
    assert_eq!(world.jobs("JOB_KIND_RECONCILE").await, 1);
}

#[tokio::test]
async fn planning_the_pair_twice_leaves_one_edge() {
    let world = world().await;
    let hand_off = world.hand_off(&world.p);
    for _ in 0..2 {
        hand_off
            .on_delivery(&delivery(closed(3)))
            .await
            .expect("the hand-off plans");
    }
    world.pair_of(3).await;
    assert_eq!(world.all_edges().await, 1);
    assert_eq!(world.jobs("JOB_KIND_RECONCILE").await, 1);
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 1);
}

#[tokio::test]
async fn a_triggered_pair_raises_a_held_sweep_planned_reconcile_and_evaluate() {
    let world = world().await;
    let reconcile = world
        .queue
        .coalesce(reconcile_job(&key(7), SWEEP_PRIORITY))
        .await
        .expect("the reconcile is planned");
    let evaluate = plan_at(&world, 7, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
    assert_eq!(world.priority(reconcile.job()).await, SWEEP_PRIORITY);
    assert_eq!(world.priority(evaluate.job()).await, SWEEP_PRIORITY);

    let pair = plan_pair(
        &world.queue,
        &key(7),
        Some(&Entry::triggered(Vec::new())),
        TRIGGERED_PRIORITY,
    )
    .await
    .expect("the pair is planned");
    assert_eq!(pair.reconcile, Coalesced::Merged(reconcile.job().clone()));
    assert_eq!(
        pair.evaluate,
        Some(Coalesced::Merged(evaluate.job().clone()))
    );
    assert_eq!(world.priority(reconcile.job()).await, TRIGGERED_PRIORITY);
    assert_eq!(world.priority(evaluate.job()).await, TRIGGERED_PRIORITY);
    assert_eq!(world.all_edges().await, 1);
}

#[tokio::test]
async fn a_cancelled_reconcile_gets_no_edge() {
    let world = world().await;
    let reconcile = world
        .queue
        .coalesce(reconcile_job(&key(7), TRIGGERED_PRIORITY))
        .await
        .expect("the reconcile is planned");
    let id: i64 = reconcile.job().0.parse().expect("a job id is a number");
    world
        .admin
        .execute(
            "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1",
            &[&id],
        )
        .await
        .expect("the test database answers");
    let pair = plan_pair(
        &world.queue,
        &key(7),
        Some(&Entry::triggered(Vec::new())),
        TRIGGERED_PRIORITY,
    )
    .await
    .expect("the pair is planned");
    assert_eq!(
        pair.reconcile,
        Coalesced::Unchanged(reconcile.job().clone())
    );
    assert!(
        matches!(pair.evaluate, Some(Coalesced::Inserted(_))),
        "{pair:?}"
    );
    assert_eq!(world.all_edges().await, 0);
}

#[tokio::test]
async fn an_evaluate_waits_for_a_leased_reconcile_and_its_rerun() {
    let world = world().await;
    let entry = Entry::triggered(Vec::new());
    plan_pair(&world.queue, &key(7), Some(&entry), TRIGGERED_PRIORITY)
        .await
        .expect("the pair is planned");
    let leased = world
        .take_one(JobKind::Reconcile)
        .await
        .expect("the reconcile is ready");
    let again = plan_pair(&world.queue, &key(7), Some(&entry), TRIGGERED_PRIORITY)
        .await
        .expect("the pair is planned");
    assert_eq!(again.reconcile, Coalesced::Rerun(leased.job.id.clone()));
    assert!(
        matches!(again.evaluate, Some(Coalesced::Merged(_))),
        "{again:?}"
    );
    assert_eq!(world.all_edges().await, 1);

    assert!(world.take_one(JobKind::Evaluate).await.is_none());
    // The rerun re-opens the reconcile, which still blocks the evaluate.
    world.complete(leased).await;
    assert!(world.take_one(JobKind::Evaluate).await.is_none());
    let rerun = world
        .take_one(JobKind::Reconcile)
        .await
        .expect("the rerun is ready");
    world.complete(rerun).await;
    let evaluate = world
        .take_one(JobKind::Evaluate)
        .await
        .expect("the evaluate is ready once its reconcile is done");
    assert_eq!(
        evaluate.job.scope,
        JobScope::Service(ServiceScope {
            project: world.p.project.clone(),
            issue: Some(IssueNumber(7)),
        })
    );
}

// ---------------------------------------------------------------------------------------------
// The transitions state-sync records.

/// `event` as the ingest hands it off, with the X-GitHub-Delivery id `id`.
fn delivery_with_id(event: WatchEvent, id: &str) -> Normalised {
    let mut delivery = delivery(event);
    if let Some(watch_event::Body::GithubWebhook(webhook)) = delivery.event.body.as_mut() {
        webhook.delivery = id.to_owned();
    }
    delivery
}

/// The `blocked_by_removed` delivery of the link of `blocked` to `blocking`.
fn unlinked(blocked: u64, blocking: u64) -> WatchEvent {
    webhook(
        "issue_dependencies",
        "blocked_by_removed",
        REPO,
        blocked,
        Some((blocked, blocking)),
    )
}

impl World {
    /// The facts store, on a pool of its own.
    fn facts(&self) -> PgFacts {
        PgFacts::new(pool_on(&self.db))
    }

    /// The stored `state_changed` facts of issue `number`, in feed order; every other fact, of
    /// another kind or another issue, is left out.
    async fn state_changed_of(&self, number: u64) -> Vec<kinds::StateChanged> {
        self.facts()
            .every(100)
            .await
            .expect("the facts store answers")
            .iter()
            .filter_map(|row| match otlp::decode_bytes(row.signal, &row.bytes) {
                Ok(Fact::StateChanged(fact)) if fact.item.key().number() == number => {
                    Some(fact.attributes)
                }
                _ => None,
            })
            .collect()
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

const EVALUATE_ROWS: &str = "SELECT id FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EVALUATE'";
const FACTS_HEAD_ROW: &str = "SELECT feed_id FROM mintswarm.facts_head";
const JOB_LOG_HEAD_ROW: &str = "SELECT item_seq FROM mintswarm.job_log_head";

/// A connection of its own that holds `row` `FOR UPDATE` in an open transaction.
async fn hold(world: &World, row: &str) -> Client {
    let (holder, connection) = world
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

/// Waits until a session of the test database is blocked by a lock that `holder` holds.
async fn until_blocked_by(world: &World, holder: &Client) {
    let pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .expect("the holder answers")
        .get(0);
    until("a session blocked by the holder", async || {
        world
            .count(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))",
                &[&pid],
            )
            .await
            > 0
    })
    .await;
}

#[tokio::test]
async fn one_delivery_that_changes_the_value_stores_one_state_changed_with_its_id() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, BLOCKED, &[]);
    let _executor = world.executor(&[&world.p], SETTLE);
    world
        .hand_off(&world.p)
        .on_delivery(&delivery_with_id(unlinked(7, 3), "d-1"))
        .await
        .expect("the hand-off plans");
    until("the evaluation and its settle repeat", async || {
        world.lines_of(7).len() == 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    assert_eq!(world.field(&world.p, 7).as_deref(), Some(QUEUED));
    let facts = world.state_changed_of(7).await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(
        (facts[0].from.as_str(), facts[0].to.as_str()),
        (BLOCKED, QUEUED)
    );
    assert_eq!(facts[0].cause, Some(StateCause::Delivery));
    assert_eq!(facts[0].delivery.as_deref(), Some("d-1"));
}

#[tokio::test]
async fn a_sweep_evaluation_that_changes_the_value_stores_cause_sweep_and_no_delivery() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, BLOCKED, &[]);
    let _executor = world.executor(&[&world.p], SETTLE);
    plan_at(&world, 7, &Entry::swept(), SWEEP_PRIORITY).await;
    until("the evaluation", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    let facts = world.state_changed_of(7).await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(
        (facts[0].from.as_str(), facts[0].to.as_str()),
        (BLOCKED, QUEUED)
    );
    assert_eq!(facts[0].cause, Some(StateCause::Sweep));
    assert_eq!(facts[0].delivery, None);
}

#[tokio::test]
async fn an_evaluation_that_writes_no_new_value_stores_no_state_changed() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, QUEUED, &[]);
    let _executor = world.executor(&[&world.p], SETTLE);
    world
        .hand_off(&world.p)
        .on_delivery(&delivery_with_id(unlinked(7, 3), "d-1"))
        .await
        .expect("the hand-off plans");
    until("the evaluation and its settle repeat", async || {
        world.lines_of(7).len() == 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    assert!(world.lines_of(7).iter().all(|line| line["fact"].is_null()));
    assert!(world.state_changed_of(7).await.is_empty());
}

#[tokio::test]
async fn an_evaluation_coalesced_from_two_deliveries_stores_cause_delivery_with_no_id() {
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, BLOCKED, &[]);
    let hand_off = world.hand_off(&world.p);
    for (blocker, id) in [(3, "d-1"), (4, "d-2")] {
        hand_off
            .on_delivery(&delivery_with_id(unlinked(7, blocker), id))
            .await
            .expect("the hand-off plans");
    }
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 1);
    let _executor = world.executor(&[&world.p], SETTLE);
    until("the evaluation and its settle repeat", async || {
        world.lines_of(7).len() == 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    let facts = world.state_changed_of(7).await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0].cause, Some(StateCause::Delivery));
    assert_eq!(facts[0].delivery, None);
}

#[tokio::test]
async fn an_evaluations_fact_follows_the_row_locks_and_precedes_the_job_log_head() {
    // With `facts_head` held, the completion waits on it holding the job's row and not the job
    // log's head.
    let world = world().await;
    seed(&world.p.tracker.inner, 7, true, BLOCKED, &[]);
    let holder = hold(&world, FACTS_HEAD_ROW).await;
    let _executor = world.executor_with(&[&world.p], SETTLE, Arc::new(Reconciled), HOLD_TIMINGS);
    plan_at(&world, 7, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
    until("the evaluation", async || world.lines_of(7).len() == 1).await;
    until_blocked_by(&world, &holder).await;
    assert!(
        held(&world.admin, EVALUATE_ROWS).await,
        "the job's row is locked"
    );
    assert!(
        !held(&world.admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    assert!(world.state_changed_of(7).await.is_empty());
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the fact", async || {
        world.state_changed_of(7).await.len() == 1
    })
    .await;

    // With the job log's head held, the completion still commits its fact: nothing before the
    // append takes the head.
    let world = self::world().await;
    seed(&world.p.tracker.inner, 7, true, BLOCKED, &[]);
    let holder = hold(&world, JOB_LOG_HEAD_ROW).await;
    let _executor = world.executor(&[&world.p], SETTLE);
    plan_at(&world, 7, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
    until("the fact while the head is held", async || {
        world.state_changed_of(7).await.len() == 1
    })
    .await;
    holder.batch_execute("COMMIT").await.expect("the hold ends");
}

/// A plane `state_changed` of issue `number`, unique to `round`, as another writer appends it.
fn other_fact(number: u64, round: usize) -> Export {
    let item = plane_item(
        &issues_tracker(REPO),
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
                from: PLANNING.to_owned(),
                to: QUEUED.to_owned(),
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

#[tokio::test]
async fn evaluations_recording_transitions_beside_job_log_appends_finish_without_deadlock() {
    const ISSUES: u64 = 8;
    const ROUNDS: usize = 20;
    let world = world().await;
    for number in 1..=ISSUES {
        seed(&world.p.tracker.inner, number, true, BLOCKED, &[]);
    }
    let _first = world.executor_with(&[&world.p], SETTLE, Arc::new(Reconciled), HOLD_TIMINGS);
    let _second = world.executor_with(&[&world.p], SETTLE, Arc::new(Reconciled), HOLD_TIMINGS);
    for number in 1..=ISSUES {
        plan_at(&world, number, &Entry::of(Cause::Sweep), SWEEP_PRIORITY).await;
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
    let evaluations = until("every evaluation", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(logs, appends, evaluations)
    })
    .await
    .expect("every writer ends");
    for number in 1..=ISSUES {
        let recorded = world.state_changed_of(number).await;
        assert_eq!(recorded.len(), 1, "#{number}: {recorded:?}");
    }
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        0,
        "no attempt failed, on a deadlock or otherwise"
    );
    assert_eq!(world.state_changed_of(100).await.len(), ROUNDS);
}

#[tokio::test]
async fn a_write_then_an_approvals_retry_stores_its_state_changed_in_the_failure_once() {
    let world = world().await;
    let fake = &world.p.tracker.inner;
    seed(fake, 7, true, BLOCKED, &[]);
    let at = "2026-11-29T10:30:00Z";
    fake.add_comment(
        &IssueNumber(7),
        Comment {
            id: 1007,
            author: Login(MAINTAINER.to_owned()),
            author_is_bot: false,
            body: "help".to_owned(),
            created_at: at.to_owned(),
            updated_at: at.to_owned(),
            url: format!("https://github.com/{REPO}/issues/7#issuecomment-1"),
        },
    );
    fake.fail_next_call(FakeCall::PostComment);
    let holder = hold(&world, FACTS_HEAD_ROW).await;
    let _executor = world.executor_with(&[&world.p], SETTLE, Arc::new(Reconciled), HOLD_TIMINGS);
    plan_at(&world, 7, &Entry::swept(), SWEEP_PRIORITY).await;
    until("the first approvals line", async || {
        world.approvals_lines_of(7).len() == 1
    })
    .await;
    until_blocked_by(&world, &holder).await;
    assert!(
        held(&world.admin, EVALUATE_ROWS).await,
        "the job's row is locked"
    );
    let lines = world.approvals_lines_of(7);
    assert_eq!(lines[0]["retry"], true, "{lines:?}");
    assert!(world.state_changed_of(7).await.is_empty());
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the failure's fact", async || {
        world.state_changed_of(7).await.len() == 1
    })
    .await;
    until("the second evaluation", async || {
        world.approvals_lines_of(7).len() == 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    assert_eq!(
        world.approvals_lines_of(7)[1]["wrote"],
        serde_json::json!(["answer"])
    );
    let facts = world.state_changed_of(7).await;
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(
        (facts[0].from.as_str(), facts[0].to.as_str()),
        (BLOCKED, QUEUED)
    );
    assert_eq!(facts[0].cause, Some(StateCause::Sweep));
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        1
    );
}

// ---------------------------------------------------------------------------------------------
// The keeper's merge facts on the pull request's cause.

/// The settings of the keeper's evaluations: code owners approve, the keeper's App merges.
fn keeper_settings() -> Settings {
    use mintswarm_config::{Action, ActionTable, ActionTrust, People};
    Settings {
        actions: ActionTable::default()
            .with(
                Action::ApprovePr,
                ActionTrust {
                    people: People::Codeowners,
                    apps: Vec::new(),
                    required_checks: Vec::new(),
                },
            )
            .with(
                Action::Merge,
                ActionTrust {
                    people: People::None,
                    apps: vec!["bee".to_owned()],
                    required_checks: Vec::new(),
                },
            ),
        ..settings(REPO)
    }
}

/// Seeds pull request `pr` on `mintswarm/<issue>-a-change`, ready to merge, approved by its
/// code owner and closing `issue`, an implementation issue in `awaiting merge`.
fn seed_ready_pull(fake: &FakeTracker, pr: u64, issue: u64) {
    let head = RevId("a".repeat(40));
    let base = RevId("f".repeat(40));
    let number = PrNumber(pr);
    seed(fake, issue, true, mintswarm_config::AWAITING_MERGE, &[]);
    fake.set_created_at(&IssueNumber(issue), "2026-11-20T09:00:00Z");
    fake.add_issue(Issue {
        number: IssueNumber(pr),
        title: "feat(core): a change".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: Vec::new(),
        issue_type: None,
        type_name: None,
        author: Login(BOT.to_owned()),
        author_is_bot: true,
        url: format!("https://github.com/{REPO}/pull/{pr}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.add_pull(PullDetail {
        number: number.clone(),
        url: format!("https://github.com/{REPO}/pull/{pr}"),
        title: "feat(core): a change".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName(format!("mintswarm/{issue}-a-change")),
        head: head.clone(),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        author: None,
        body: format!("A change.\n\nCloses #{issue}\n"),
        created_at: "2026-11-24T09:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    });
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.put_file(&base, ".github/CODEOWNERS", &format!("* @{MAINTAINER}\n"));
    fake.set_branch_head(&BranchName("master".to_owned()), base);
    fake.set_changed_files(
        &number,
        vec![ChangedFile {
            path: "file.rs".to_owned(),
            previous_path: None,
            status: "modified".to_owned(),
        }],
    );
    fake.set_reviews(
        &number,
        vec![Review {
            id: 1,
            author: Login(MAINTAINER.to_owned()),
            state: "APPROVED".to_owned(),
            submitted_at: Some("2026-11-29T09:00:00Z".to_owned()),
            commit: Some(head.clone()),
            url: format!("https://github.com/{REPO}/pull/{pr}#pullrequestreview-1"),
            author_is_bot: false,
            body: String::new(),
        }],
    );
    fake.set_review_threads(&number, Vec::new());
    fake.set_requested_reviewers(&number, RequestedReviewers::default());
    fake.set_check_runs(
        &head,
        vec![CheckRun {
            id: 1,
            name: "gates".to_owned(),
            status: "completed".to_owned(),
            conclusion: Some("success".to_owned()),
            app: Some("github-actions".to_owned()),
            suite: Some(7),
        }],
    );
    fake.set_check_suites(
        &head,
        vec![CheckSuite {
            id: 7,
            app: Some("github-actions".to_owned()),
            status: Some("completed".to_owned()),
            conclusion: Some("success".to_owned()),
            latest_check_runs_count: 1,
        }],
    );
    fake.set_statuses(
        &head,
        CombinedStatus {
            state: "success".to_owned(),
            total_count: 0,
            statuses: Vec::new(),
        },
    );
}

impl World {
    /// The keeper's evaluators over `fake`, approvals on, writing the merges' facts and reading
    /// the item's facts from the facts table, their lines in the world's.
    fn keeper_evaluator(&self, fake: &Arc<FakeTracker>) -> Evaluator<FakeTracker, MemoryBlobs> {
        let lines = Arc::clone(&self.lines);
        Evaluator::new(
            tracking_handles(Arc::clone(fake)),
            tracker_key(),
            Arc::new(MemoryBlobs::new()),
            keeper_settings(),
        )
        .with_approvals()
        .with_keeper(
            BranchName("master".to_owned()),
            vec!["gates".to_owned()],
            Vec::new(),
        )
        .with_facts(fact_writer(REPO))
        .with_item_facts(Arc::new(self.facts()))
        .with_sink(Arc::new(move |line: &str| {
            let line: Value = serde_json::from_str(line).expect("a line is JSON");
            lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((Instant::now(), line));
        }))
    }

    /// An executor running the `evaluate` jobs of the world's first project with the keeper's
    /// evaluators over `fake`, on a queue of its own.
    fn keeper_executor(&self, fake: &Arc<FakeTracker>) -> PlaneExecutor {
        let queue = PgJobQueue::new(pool_on(&self.db));
        let evaluate = EvaluateHandler::new(
            queue.clone(),
            [(self.p.project.clone(), self.keeper_evaluator(fake))],
        )
        .with_settle(SETTLE);
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Evaluate),
            Arc::new(evaluate) as Arc<dyn PlaneJobHandler>,
        );
        PlaneExecutor::start(
            queue,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            retries(),
            KEEPER_TIMINGS,
            |_: &ExecutorReport<'_>| {},
        )
    }

    /// The keeper's lines of pull request `pr`, in order.
    fn keeper_lines_of(&self, pr: u64) -> Vec<Value> {
        self.lines_where(|line| line["evaluator"] == "keeper-merge" && line["pr"] == pr)
    }

    /// The keeper's line of pull request `pr` that built the merge's facts, waited for: the
    /// attempt that merged, whatever lines came before it.
    async fn built_line_of(&self, pr: u64) -> Value {
        let built = |line: &Value| line["merge_facts"]["pr_merged"] == "built";
        until("the merge's line", async || {
            self.keeper_lines_of(pr).iter().any(built)
        })
        .await;
        self.keeper_lines_of(pr)
            .into_iter()
            .find(built)
            .expect("the line was seen")
    }

    /// Every stored fact whose item is issue `number`, in feed order.
    async fn facts_of(&self, number: u64) -> Vec<Fact> {
        self.facts()
            .every(100)
            .await
            .expect("the facts store answers")
            .iter()
            .filter_map(|row| otlp::decode_bytes(row.signal, &row.bytes).ok())
            .filter(|fact| fact.item().key().number() == number)
            .collect()
    }

    /// The stored `pr_merged` facts of issue `number`.
    async fn merged_of(&self, number: u64) -> usize {
        self.facts_of(number)
            .await
            .iter()
            .filter(|fact| matches!(fact, Fact::PrMerged(_)))
            .count()
    }
}

#[tokio::test]
async fn a_merges_facts_follow_the_row_locks_and_precede_the_job_log_head() {
    // With `facts_head` held, the completion waits on it holding the job's row and not the job
    // log's head.
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    seed_ready_pull(&fake, 40, 4);
    let holder = hold(&world, FACTS_HEAD_ROW).await;
    let _executor = world.keeper_executor(&fake);
    plan_at(&world, 40, &Entry::pull(), TRIGGERED_PRIORITY).await;
    let line = world.built_line_of(40).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    until_blocked_by(&world, &holder).await;
    assert!(
        held(&world.admin, EVALUATE_ROWS).await,
        "the job's row is locked"
    );
    assert!(
        !held(&world.admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    assert!(world.facts_of(4).await.is_empty());
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the merge's facts", async || world.merged_of(4).await == 1).await;
    assert!(
        world.facts_of(40).await.is_empty(),
        "no fact on the PR's number"
    );

    // With the job log's head held, the completion still commits its facts: nothing before the
    // append takes the head.
    let world = self::world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    seed_ready_pull(&fake, 40, 4);
    let holder = hold(&world, JOB_LOG_HEAD_ROW).await;
    let _executor = world.keeper_executor(&fake);
    plan_at(&world, 40, &Entry::pull(), TRIGGERED_PRIORITY).await;
    world.built_line_of(40).await;
    until("the facts while the head is held", async || {
        world.merged_of(4).await == 1
    })
    .await;
    holder.batch_execute("COMMIT").await.expect("the hold ends");
}

#[tokio::test]
async fn merges_recording_facts_beside_job_log_appends_finish_without_deadlock() {
    const PULLS: u64 = 8;
    const ROUNDS: usize = 20;
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    for issue in 1..=PULLS {
        seed_ready_pull(&fake, 40 + issue, issue);
    }
    let _first = world.keeper_executor(&fake);
    let _second = world.keeper_executor(&fake);
    for issue in 1..=PULLS {
        plan_at(&world, 40 + issue, &Entry::pull(), TRIGGERED_PRIORITY).await;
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
    let merges = until("every merge", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(logs, appends, merges)
    })
    .await
    .expect("every writer ends");
    for issue in 1..=PULLS {
        assert_eq!(world.merged_of(issue).await, 1, "#{issue}");
        assert_eq!(
            world.keeper_lines_of(40 + issue)[0]["outcome"],
            "merged",
            "#{issue}"
        );
    }
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        0,
        "no attempt failed, on a deadlock or otherwise"
    );
    assert_eq!(world.state_changed_of(100).await.len(), ROUNDS);
}

#[tokio::test]
async fn a_merge_whose_evaluation_then_fails_stores_its_facts_once() {
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    seed_ready_pull(&fake, 40, 4);
    // The approvals cause's issue read fails in a way that may clear, before the keeper merges.
    fake.fail_next_call(FakeCall::ReadIssue);
    let holder = hold(&world, FACTS_HEAD_ROW).await;
    let _executor = world.keeper_executor(&fake);
    let mut entry = Entry::pull();
    entry.merge(Entry::approvals(ApprovalCause::Triggered));
    plan_at(&world, 40, &entry, TRIGGERED_PRIORITY).await;
    assert_eq!(world.built_line_of(40).await["outcome"], "merged");
    let approvals = world.approvals_lines_of(40);
    assert_eq!(approvals[0]["retry"], true, "{approvals:?}");
    until_blocked_by(&world, &holder).await;
    assert!(
        held(&world.admin, EVALUATE_ROWS).await,
        "the failing attempt holds the job's row"
    );
    assert!(world.facts_of(4).await.is_empty());
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the failure's facts", async || {
        world.merged_of(4).await == 1
    })
    .await;
    until("the retried evaluation", async || {
        world.keeper_lines_of(40).len() >= 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    let second = &world.keeper_lines_of(40).pop().expect("a line");
    assert_eq!(second["outcome"], "merged", "the completion pass: {second}");
    assert!(second["merge_facts"].is_null(), "{second}");
    let facts = world.facts_of(4).await;
    let count = |pick: fn(&Fact) -> bool| facts.iter().filter(|fact| pick(fact)).count();
    assert_eq!(
        count(|fact| matches!(fact, Fact::PrMerged(_))),
        1,
        "{facts:?}"
    );
    assert_eq!(count(|fact| matches!(fact, Fact::DecisionTaken(_))), 1);
    assert_eq!(count(|fact| matches!(fact, Fact::ItemRoot(_))), 1);
    assert!(
        world.facts_of(40).await.is_empty(),
        "no fact on the PR's number"
    );
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        1
    );
}

#[tokio::test]
async fn a_merge_whose_release_then_fails_stores_its_facts_once() {
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    seed_ready_pull(&fake, 40, 4);
    // The release after the merge fails in a way that may clear: the merge landed.
    fake.fail_next_call(FakeCall::Release);
    let _executor = world.keeper_executor(&fake);
    plan_at(&world, 40, &Entry::pull(), TRIGGERED_PRIORITY).await;
    let line = world.built_line_of(40).await;
    assert_eq!(line["outcome"], "merged", "{line}");
    assert_eq!(line["release"], "failed", "{line}");
    until("the retried evaluation", async || {
        world.keeper_lines_of(40).len() >= 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    let last = world.keeper_lines_of(40).pop().expect("a line");
    assert_eq!(last["outcome"], "merged", "the completion pass: {last}");
    assert!(last["merge_facts"].is_null(), "{last}");
    let facts = world.facts_of(4).await;
    let count = |pick: fn(&Fact) -> bool| facts.iter().filter(|fact| pick(fact)).count();
    assert_eq!(
        count(|fact| matches!(fact, Fact::PrMerged(_))),
        1,
        "{facts:?}"
    );
    assert_eq!(count(|fact| matches!(fact, Fact::DecisionTaken(_))), 1);
    assert_eq!(count(|fact| matches!(fact, Fact::ItemRoot(_))), 1);
    assert!(
        world.facts_of(40).await.is_empty(),
        "no fact on the PR's number"
    );
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        1,
        "the release's attempt failed and was tried again"
    );
}

// ---------------------------------------------------------------------------------------------
// The approvals' facts on an issue's approvals cause.

/// The plan artefact's body, which every approval package binds.
const APPROVED_PLAN: &str = "# Plan\n";

/// The settings of the approvals' evaluations: the issue's owner approves a plan, which may be
/// `plan approved`.
fn approvals_settings() -> Settings {
    use mintswarm_config::{Action, ActionTable, ActionTrust, PLAN_APPROVED, People};
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    let mut settings = settings(REPO);
    settings.state.options = REQUIRED_OPTIONS
        .iter()
        .chain(&[PLAN_APPROVED])
        .map(|name| StateOption {
            name: (*name).to_owned(),
            status: status_of(name),
        })
        .collect();
    settings.actions = ActionTable::default().with(Action::ApprovePlan, owner);
    settings
}

/// Seeds issue `number` awaiting approval with a plan package binding its plan artefact, and
/// the owner's `approve` after it.
fn seed_approval(fake: &FakeTracker, number: u64) {
    use mintswarm_config::AWAITING_APPROVAL;
    use mintswarm_rules::binding::digest;
    use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
    use mintswarm_rules::output::canonical;
    seed(fake, number, true, AWAITING_APPROVAL, &[]);
    fake.set_role(Login(MAINTAINER.to_owned()), RepoRole::Write);
    fake.add_artifact(
        &IssueNumber(number),
        2,
        Artifact {
            name: "Plan".to_owned(),
            body: APPROVED_PLAN.to_owned(),
        },
    );
    let sha = digest(canonical(APPROVED_PLAN).as_bytes());
    let kind = PackageKind::Plan;
    let entries = [BindingEntry {
        kind: kind.artefact_kind(),
        sha256: sha.clone(),
        number: 2,
    }];
    let comment = |id: u64, author: &str, at: &str, body: String| Comment {
        id,
        author: Login(author.to_owned()),
        author_is_bot: author.ends_with("[bot]"),
        body,
        created_at: at.to_owned(),
        updated_at: at.to_owned(),
        url: format!("https://github.com/{REPO}/issues/{number}#issuecomment-{id}"),
    };
    fake.add_comment(
        &IssueNumber(number),
        comment(
            10,
            BOT,
            "2026-11-29T09:00:00Z",
            format!(
                "{}\n{}\n{}\n",
                kind.marker(),
                kind.digest_line(&sha),
                binding_list(&entries)
            ),
        ),
    );
    fake.add_comment(
        &IssueNumber(number),
        comment(11, MAINTAINER, "2026-11-29T09:05:00Z", "approve".to_owned()),
    );
}

impl World {
    /// The approvals' evaluators over `fake`, writing their facts and reading the item's facts
    /// from the facts table, their lines in the world's.
    fn approvals_evaluator(&self, fake: &Arc<FakeTracker>) -> Evaluator<FakeTracker, MemoryBlobs> {
        let lines = Arc::clone(&self.lines);
        Evaluator::new(
            tracking_handles(Arc::clone(fake)),
            tracker_key(),
            Arc::new(MemoryBlobs::new()),
            approvals_settings(),
        )
        .with_approvals()
        .with_facts(fact_writer(REPO))
        .with_item_facts(Arc::new(self.facts()))
        .with_sink(Arc::new(move |line: &str| {
            let line: Value = serde_json::from_str(line).expect("a line is JSON");
            lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((Instant::now(), line));
        }))
    }

    /// An executor running the `evaluate` jobs of the world's first project with the
    /// approvals' evaluators over `fake`, on a queue of its own.
    fn approvals_executor(&self, fake: &Arc<FakeTracker>) -> PlaneExecutor {
        let queue = PgJobQueue::new(pool_on(&self.db));
        let evaluate = EvaluateHandler::new(
            queue.clone(),
            [(self.p.project.clone(), self.approvals_evaluator(fake))],
        )
        .with_settle(SETTLE);
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Evaluate),
            Arc::new(evaluate) as Arc<dyn PlaneJobHandler>,
        );
        PlaneExecutor::start(
            queue,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            retries(),
            KEEPER_TIMINGS,
            |_: &ExecutorReport<'_>| {},
        )
    }

    /// The stored `decision_taken` facts of issue `number`.
    async fn decisions_of(&self, number: u64) -> usize {
        self.facts_of(number)
            .await
            .iter()
            .filter(|fact| matches!(fact, Fact::DecisionTaken(_)))
            .count()
    }

    /// The stored `state_changed` facts of issue `number` with cause `approval`.
    async fn approval_changes_of(&self, number: u64) -> Vec<kinds::StateChanged> {
        self.state_changed_of(number)
            .await
            .into_iter()
            .filter(|fact| fact.cause == Some(StateCause::Approval))
            .collect()
    }
}

/// How many decision records the plane posted on issue `number`.
fn records_on(fake: &FakeTracker, number: u64) -> usize {
    fake.comments(&IssueNumber(number))
        .iter()
        .filter(|comment| {
            matches!(
                mintswarm_rules::render::decision::read(&comment.body),
                Some(mintswarm_rules::render::decision::Marker::Decision { .. })
            )
        })
        .count()
}

#[tokio::test]
async fn an_approvals_facts_follow_the_row_locks_and_precede_the_job_log_head() {
    // With `facts_head` held, the completion waits on it holding the job's row and not the job
    // log's head.
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    fake.set_now(FIRST);
    seed_approval(&fake, 7);
    let holder = hold(&world, FACTS_HEAD_ROW).await;
    let _executor = world.approvals_executor(&fake);
    plan_at(
        &world,
        7,
        &Entry::approvals(ApprovalCause::Triggered),
        TRIGGERED_PRIORITY,
    )
    .await;
    until("the approvals line", async || {
        world.approvals_lines_of(7).len() == 1
    })
    .await;
    let line = &world.approvals_lines_of(7)[0];
    assert_eq!(line["facts"]["decision"], "built", "{line}");
    until_blocked_by(&world, &holder).await;
    assert!(
        held(&world.admin, EVALUATE_ROWS).await,
        "the job's row is locked"
    );
    assert!(
        !held(&world.admin, JOB_LOG_HEAD_ROW).await,
        "the job log's head is not taken yet"
    );
    assert_eq!(world.decisions_of(7).await, 0);
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the approval's facts", async || {
        world.decisions_of(7).await == 1
    })
    .await;
    assert_eq!(world.approval_changes_of(7).await.len(), 1);

    // With the job log's head held, the completion still commits its facts: nothing before the
    // append takes the head.
    let world = self::world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    fake.set_now(FIRST);
    seed_approval(&fake, 7);
    let holder = hold(&world, JOB_LOG_HEAD_ROW).await;
    let _executor = world.approvals_executor(&fake);
    plan_at(
        &world,
        7,
        &Entry::approvals(ApprovalCause::Triggered),
        TRIGGERED_PRIORITY,
    )
    .await;
    until("the facts while the head is held", async || {
        world.decisions_of(7).await == 1
    })
    .await;
    holder.batch_execute("COMMIT").await.expect("the hold ends");
}

#[tokio::test]
async fn approvals_recording_facts_beside_job_log_appends_finish_without_deadlock() {
    const ISSUES: u64 = 8;
    const ROUNDS: usize = 20;
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    fake.set_now(FIRST);
    for number in 1..=ISSUES {
        seed_approval(&fake, number);
    }
    let _first = world.approvals_executor(&fake);
    let _second = world.approvals_executor(&fake);
    for number in 1..=ISSUES {
        plan_at(
            &world,
            number,
            &Entry::approvals(ApprovalCause::Triggered),
            TRIGGERED_PRIORITY,
        )
        .await;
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
    let approvals = until("every approval", async || {
        world.jobs("JOB_KIND_EVALUATE").await == 0
    });
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(logs, appends, approvals)
    })
    .await
    .expect("every writer ends");
    for number in 1..=ISSUES {
        assert_eq!(world.decisions_of(number).await, 1, "#{number}");
        assert_eq!(
            world.approval_changes_of(number).await.len(),
            1,
            "#{number}"
        );
    }
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        0,
        "no attempt failed, on a deadlock or otherwise"
    );
    assert_eq!(world.state_changed_of(100).await.len(), ROUNDS);
}

#[tokio::test]
async fn an_approval_whose_state_sync_then_fails_stores_its_facts_in_the_failure_once() {
    use mintswarm_config::{AWAITING_APPROVAL, PLAN_APPROVED};
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    fake.set_now(FIRST);
    seed_approval(&fake, 7);
    // State-sync's blocker read fails once: its line ends `failed` and asks for the retry, and
    // the approvals still post their record in the same run.
    fake.fail_blocked_by_reads(&IssueNumber(7), 1);
    let holder = hold(&world, FACTS_HEAD_ROW).await;
    let _executor = world.approvals_executor(&fake);
    plan_at(&world, 7, &Entry::swept(), SWEEP_PRIORITY).await;
    until("the first approvals line", async || {
        world.approvals_lines_of(7).len() == 1
    })
    .await;
    let sync = world.lines_of(7);
    assert_eq!(sync[0]["outcome"], "failed", "{sync:?}");
    assert!(
        sync[0]["detail"]
            .as_str()
            .is_some_and(|detail| detail.starts_with("blocker read")),
        "{sync:?}"
    );
    let approvals = world.approvals_lines_of(7);
    assert_eq!(approvals[0]["retry"], false, "{approvals:?}");
    assert!(
        approvals[0]["wrote"]
            .as_array()
            .is_some_and(|wrote| wrote.contains(&Value::from("record"))),
        "{approvals:?}"
    );
    until_blocked_by(&world, &holder).await;
    assert!(
        held(&world.admin, EVALUATE_ROWS).await,
        "the failing attempt holds the job's row"
    );
    assert_eq!(world.decisions_of(7).await, 0);
    holder.batch_execute("COMMIT").await.expect("the hold ends");
    until("the failure's facts", async || {
        world.decisions_of(7).await == 1
    })
    .await;
    until("the retried evaluation", async || {
        world.approvals_lines_of(7).len() >= 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    assert_eq!(records_on(&fake, 7), 1, "the retry posts no record");
    assert_eq!(world.decisions_of(7).await, 1);
    let changes = world.approval_changes_of(7).await;
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert_eq!(
        (changes[0].from.as_str(), changes[0].to.as_str()),
        (AWAITING_APPROVAL, PLAN_APPROVED)
    );
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        1
    );
}

#[tokio::test]
async fn an_approval_whose_release_then_fails_stores_its_facts_in_the_failure_once() {
    let world = world().await;
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    fake.set_now(FIRST);
    seed_approval(&fake, 7);
    // The release after the record fails in a way that may clear: the approvals ask for the
    // retry.
    fake.fail_next_call(FakeCall::Release);
    let _executor = world.approvals_executor(&fake);
    plan_at(
        &world,
        7,
        &Entry::approvals(ApprovalCause::Triggered),
        TRIGGERED_PRIORITY,
    )
    .await;
    until("the retried evaluation", async || {
        world.approvals_lines_of(7).len() >= 2 && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    let lines = world.approvals_lines_of(7);
    assert_eq!(lines[0]["retry"], true, "{lines:?}");
    assert_eq!(lines[0]["facts"]["decision"], "built", "{lines:?}");
    // The retry's completion pass finds the decision stored by the failure and adds none.
    assert_eq!(lines[1]["facts"]["decision"], "stored", "{lines:?}");
    assert_eq!(records_on(&fake, 7), 1);
    assert_eq!(world.decisions_of(7).await, 1);
    assert_eq!(world.approval_changes_of(7).await.len(), 1);
    assert_eq!(
        world
            .attempts("JOB_KIND_EVALUATE", "ATTEMPT_OUTCOME_KIND_FAILED")
            .await,
        1
    );
}
