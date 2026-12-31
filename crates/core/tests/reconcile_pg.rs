//! The `reconcile` handler against Postgres: the work-item DAG row, edges and stubs it writes from
//! a [`FakeTracker`], the `replan` jobs it coalesces in the same transaction, the pull rows its
//! writes link and unlink, the `plane.item_changed` and `plane.pull_changed` events it appends
//! in that transaction, the body rewrite jobs it plans there and what they write when the
//! `effect` handler runs them, and the `replan` stub handler.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{StateOption, StateSettings, StatusMode, Trust, TrustPermission};
use mintswarm_core::executor::effect::{EffectHandler, EffectProject};
use mintswarm_core::executor::priority_read::plan_priority_read;
use mintswarm_core::executor::reconcile::{Reconcile, TrackerReads};
use mintswarm_core::executor::replan::Replan;
use mintswarm_core::executor::{Done, PlaneJobHandler};
use mintswarm_core::item_dag::sources::ProjectSources;
use mintswarm_core::item_dag::trigger::reconcile_job;
use mintswarm_core::item_dag::{
    ItemDag, LockedItems, Mark, PgItemDag, PullWrite, StoredItem, TrackedItems,
};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::Served;
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::testing::permissions::FakePermissions;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::testing::tracker::{FakeCall, FakeTracker, FakeWrite};
use mintswarm_core::tracker::handles::TrackerHandles;
use mintswarm_core::watch::{
    AdmissionLookup, AdmissionSettings, ITEM_CHANGED_KIND, ItemKinds, PULL_CHANGED_KIND,
    ProjectActions, ProjectAdmission, ProjectSenders, Senders, TRANSIENT_RETRY_MIN, TrackerKinds,
};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::field::{FieldError, FieldFinding, FieldSource};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, JobId, PrNumber, ProjectId, RevId, TrackerKey};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::item_dag::pull::{PullFacts, PullKey, PullRow, PullRowWrite, PullState};
use mintswarm_domain::item_dag::{
    self, Depth, ItemKey, ItemState, NodeKind, ReplanCause, Surface, TrackerFields,
};
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::retry::{Exhausted, Failure};
use mintswarm_domain::source_ref::{self, DROP_MARKER, RepoLocator, SourceRefs, SourceRepo};
use mintswarm_domain::tracker::{
    Assignee, Dependency, Direction, Issue, IssueType, Kinds, LabelSetter, Link, LinkKind, Login,
    RepoRole, SetBy,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Coalesced, Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem,
    RetrySettings, ServiceScope, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use mintswarm_proto::watch::v1::{WatchEvent, watch_event};
use prost::Message;
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const REPO: &str = "o/r";
const TRUSTED_LABEL: &str = "trusted";
const MAINTAINER: &str = "zmij";
const BEE: &str = "mintswarm-dev-bee[bot]";
const KEEPER: &str = "keeper[bot]";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
/// A source whose target is the project's tracker.
const UPSTREAM: &str = "up/stream";
/// A source whose target is another tracker.
const ELSEWHERE: &str = "else/where";
/// The definitions commit, apart from the settings commit [`COMMIT`], which admission records.
const DEFINITIONS_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

/// The ending a test's deletions give.
fn withdrawn() -> EndingRule {
    EndingRule {
        ending: DeletionReason::Withdrawn,
        reason: "the test deletes it".to_owned(),
        extent: Extent::Run,
    }
}

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn key(issue: u64) -> ItemKey {
    ItemKey::new(project(), REPO, IssueNumber(issue))
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn trust() -> Trust {
    Trust {
        labels: vec![TRUSTED_LABEL.to_owned()],
        authors: vec![login(MAINTAINER)],
        ..Trust::default()
    }
    .with_own(vec![login(KEEPER), login(BEE)])
}

fn settings(kinds: Kinds) -> AdmissionSettings {
    AdmissionSettings {
        trust: trust(),
        permission: TrustPermission::Off,
        kinds,
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId(COMMIT.to_owned()),
        definitions_commit: RevId(DEFINITIONS_COMMIT.to_owned()),
        short_title: None,
    }
}

/// An open issue `number` in [`REPO`], of GitHub type `Design`, `Plan` or `Task` by `kind`, with
/// `labels` and the trusted label, which its author set.
fn issue(number: u64, labels: &[&str], kind: Option<IssueType>, author: &str) -> Issue {
    let type_name = kind.map(|kind| match kind {
        IssueType::Design => "Design",
        IssueType::Plan => "Plan",
        IssueType::Implementation => "Task",
    });
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: std::iter::once(&TRUSTED_LABEL)
            .chain(labels)
            .map(|label| (*label).to_owned())
            .collect(),
        issue_type: kind,
        type_name: type_name.map(str::to_owned),
        author: login(author),
        author_is_bot: author.ends_with("[bot]"),
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

/// An open issue `number` by the maintainer, so trusted, with `labels` and GitHub type
/// `type_name`, which maps to no work kind.
fn typed(number: u64, labels: &[&str], type_name: Option<&str>) -> Issue {
    Issue {
        type_name: type_name.map(str::to_owned),
        ..issue(number, labels, None, MAINTAINER)
    }
}

/// Issue-types mode with no work kind mapped, and `Goal` and `Idea` as the goal's and the
/// idea's types.
fn goal_and_idea_types() -> Kinds {
    Kinds::issue_types([])
        .with_goal("Goal".to_owned())
        .with_idea("Idea".to_owned())
}

/// A trusted, typed open issue by the maintainer.
fn trusted(number: u64) -> Issue {
    issue(number, &[], Some(IssueType::Implementation), MAINTAINER)
}

/// An untrusted, typed open issue by another person.
fn untrusted(number: u64) -> Issue {
    issue(number, &[], Some(IssueType::Implementation), "alice")
}

fn closed(mut issue: Issue) -> Issue {
    issue.state = "closed".to_owned();
    issue
}

fn dependency(repository: &str, number: u64, open: bool) -> Dependency {
    Dependency {
        repository: repository.to_owned(),
        number: IssueNumber(number),
        open,
    }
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

/// A migrated database holding project [`PROJECT`] on [`REPO`], the queue and DAG on it, a fake
/// tracker, and the project's loaded settings and senders.
struct Fixture {
    _db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    dag: PgItemDag,
    tracker: Arc<FakeTracker>,
    admission: ProjectAdmission,
    senders: ProjectSenders,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_kinds(Kinds::issue_types([])).await
    }

    /// A fixture whose loaded settings read the kinds as `kinds`.
    async fn with_kinds(kinds: Kinds) -> Self {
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
        let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
            .max_size(8)
            .wait_timeout(Some(Duration::from_secs(5)))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        let admission = ProjectAdmission::default();
        admission.set(&project(), settings(kinds));
        admission.record_verdict(&project(), ProbeVerdict::Passed);
        let routes = ProjectRoutes::new(&[record(PROJECT, &[(REPO, "main")], REPO)])
            .expect("no repository is shared");
        let senders =
            ProjectSenders::new(Senders::new(&Trust::default(), vec![login(BEE)]), routes);
        senders.set(&project(), &trust(), TrustPermission::Off);
        Self {
            _db: db,
            admin,
            queue: PgJobQueue::new(pool.clone()),
            dag: PgItemDag::new(pool),
            tracker: Arc::new(FakeTracker::new(login(BEE))),
            admission,
            senders,
        }
    }

    /// The handler over `tracker` and `admission`.
    fn handler_with(
        &self,
        tracker: &Arc<FakeTracker>,
        admission: ProjectAdmission,
    ) -> Reconcile<TrackerReads<FakeTracker>> {
        self.handler_on(tracker, admission, REPO)
    }

    /// The handler over `tracker` and `admission`, with the project tracking `repository` as
    /// configured, in any case.
    fn handler_on(
        &self,
        tracker: &Arc<FakeTracker>,
        admission: ProjectAdmission,
        repository: &str,
    ) -> Reconcile<TrackerReads<FakeTracker>> {
        Reconcile::new(
            self.queue.clone(),
            self.dag.clone(),
            Arc::new(TrackerReads::new(Arc::clone(tracker))),
            admission,
            self.senders.clone(),
            HashMap::from([(project(), repository.to_owned())]),
        )
    }

    fn handler(&self) -> Reconcile<TrackerReads<FakeTracker>> {
        self.handler_with(&self.tracker, self.admission.clone())
    }

    /// The handler that records source items, with [`UPSTREAM`] a source of the project's
    /// tracker and [`ELSEWHERE`] a source of another tracker.
    fn sourced_handler(&self) -> Reconcile<TrackerReads<FakeTracker>> {
        let locator = |text: &str| RepoLocator::parse(text).expect("a locator");
        self.handler().with_sources(HashMap::from([(
            project(),
            ProjectSources::new(vec![(locator(UPSTREAM), true), (locator(ELSEWHERE), false)]),
        )]))
    }

    /// Every pair `item_sources` holds, as `(issue, source repository, source issue)`, in order.
    async fn sources(&self) -> Vec<(i64, String, i64)> {
        self.admin
            .query(
                "SELECT issue, source_repository, source_issue FROM mintswarm.item_sources \
                 ORDER BY issue, source_repository, source_issue",
                &[],
            )
            .await
            .expect("the test store answers")
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect()
    }

    /// Coalesces the `reconcile` job of `key`.
    async fn plan(&self, key: &ItemKey) -> Coalesced {
        self.queue
            .coalesce(reconcile_job(key, 0))
            .await
            .expect("the test store answers")
    }

    /// Takes the one ready job of `kind`.
    async fn take(&self, kind: JobKind) -> Taken {
        let filter = TakeFilter {
            executor: Executor::Plane,
            runner: None,
            kinds: Some(vec![Kind::Job(kind)]),
            limit: 1,
            retries: RetrySettings::default(),
        };
        let mut taken = self
            .queue
            .take(
                filter,
                Holder::Plane("test".to_owned()),
                Duration::from_secs(60),
            )
            .await
            .expect("the test store answers");
        assert_eq!(taken.len(), 1, "one ready {kind} job");
        taken.remove(0)
    }

    /// Plans, takes and runs the `reconcile` job of `key` under `handler`, then completes it on
    /// success and deletes it on failure.
    async fn run_with(
        &self,
        handler: &Reconcile<TrackerReads<FakeTracker>>,
        key: &ItemKey,
    ) -> Result<Done, AttemptFailure> {
        self.plan(key).await;
        let taken = self.take(JobKind::Reconcile).await;
        let id = taken.job.id.clone();
        let result = handler
            .run(taken.job)
            .await
            .map_err(|failed| failed.failure);
        match &result {
            Ok(done) => {
                self.complete(taken.fence, done.clone()).await;
            }
            Err(_) => drop(
                self.queue
                    .delete(vec![id], withdrawn())
                    .await
                    .expect("the test store answers"),
            ),
        }
        result
    }

    async fn run(&self, number: u64) -> Result<Done, AttemptFailure> {
        self.run_with(&self.handler(), &key(number)).await
    }

    async fn complete(&self, fence: mintswarm_domain::ids::Fence, done: Done) {
        self.queue
            .complete(
                fence,
                LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                done.usage,
                done.successors,
                None,
            )
            .await
            .expect("the test store answers");
    }

    async fn row(&self, key: &ItemKey) -> Option<StoredItem> {
        self.dag.item(key).await.expect("the test store answers")
    }

    /// Marks the row of `key` admitted, as a `replan` would.
    async fn admit(&self, key: &ItemKey) {
        self.admin
            .execute(
                "UPDATE mintswarm.item_dag_nodes SET admitted = true \
                 WHERE project_id = $1 AND repository = $2 AND issue = $3",
                &[&PROJECT, &key.repository(), &(key.issue().0 as i64)],
            )
            .await
            .expect("the test store answers");
    }

    /// Clears the admission of the row of `key`, as the plane does once its de-admission grace
    /// has passed.
    async fn withdraw_admission(&self, key: &ItemKey) {
        self.admin
            .execute(
                "UPDATE mintswarm.item_dag_nodes SET admitted = false \
                 WHERE project_id = $1 AND repository = $2 AND issue = $3",
                &[&PROJECT, &key.repository(), &(key.issue().0 as i64)],
            )
            .await
            .expect("the test store answers");
    }

    /// Every `replan` job's key, with the causes its payload holds.
    async fn replans(&self) -> Vec<(String, BTreeSet<ReplanCause>)> {
        self.admin
            .query(
                "SELECT coalesce_key, payload::text FROM mintswarm.jobs \
                 WHERE kind = 'JOB_KIND_REPLAN' ORDER BY coalesce_key",
                &[],
            )
            .await
            .expect("the test store answers")
            .iter()
            .map(|row| {
                let payload: Value =
                    serde_json::from_str(row.get::<_, &str>(1)).expect("the test store answers");
                let causes = ReplanCause::from_payload(
                    payload.as_object().expect("the test store answers"),
                    &project(),
                )
                .expect("the test store answers");
                (row.get(0), causes)
            })
            .collect()
    }

    async fn clear_replans(&self) {
        self.admin
            .execute(
                "DELETE FROM mintswarm.jobs WHERE kind = 'JOB_KIND_REPLAN'",
                &[],
            )
            .await
            .expect("the test store answers");
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the test store answers")
            .get(0)
    }

    /// Every event in the watch log, in log order, as its kind, its subject's number and, for a
    /// `plane.pull_changed`, the number of the linked item it names.
    async fn events(&self) -> Vec<(String, u64, Option<u64>)> {
        self.admin
            .query("SELECT envelope FROM mintswarm.watch_log ORDER BY id", &[])
            .await
            .expect("the test store answers")
            .iter()
            .map(|row| {
                let event =
                    WatchEvent::decode(row.get::<_, &[u8]>(0)).expect("a stored envelope decodes");
                let number = event.subject.as_ref().map_or(0, |subject| subject.number);
                let item = match &event.body {
                    Some(watch_event::Body::PlanePullChanged(body)) => {
                        body.item.as_ref().map(|item| item.number)
                    }
                    _ => None,
                };
                (event.kind, number, item)
            })
            .collect()
    }

    /// Every node row and edge, as text, for comparing the DAG before and after.
    async fn snapshot(&self) -> (Vec<String>, Vec<String>) {
        let rows = |sql: &'static str| async move {
            self.admin
                .query(sql, &[])
                .await
                .expect("the test store answers")
                .iter()
                .map(|row| row.get::<_, String>(0))
                .collect::<Vec<_>>()
        };
        (
            rows("SELECT n::text FROM mintswarm.item_dag_nodes n ORDER BY n::text").await,
            rows("SELECT e::text FROM mintswarm.item_dag_edges e ORDER BY e::text").await,
        )
    }
}

fn causes<const N: usize>(causes: [ReplanCause; N]) -> BTreeSet<ReplanCause> {
    BTreeSet::from(causes)
}

#[tokio::test]
async fn trusted_typed_open_issue_gets_a_full_admissible_row_and_one_replan() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();

    let stored = fx.row(&key(1)).await.expect("a row");
    let row = &stored.item.row;
    assert_eq!(row.depth, Depth::Full);
    assert_eq!(row.state, ItemState::Open);
    assert_eq!(row.issue_type.as_deref(), Some("Task"));
    assert_eq!(row.kind, Some(NodeKind::Implementation));
    assert!(item_dag::is_work(row));
    assert_eq!(row.labels, [TRUSTED_LABEL]);
    let provenance = row.provenance.as_ref().expect("provenance");
    assert_eq!(provenance.author, login(MAINTAINER));
    assert!(!provenance.author_is_bot);
    assert_eq!(provenance.surface, Surface::Tracker);
    assert_eq!(provenance.owner, Some(login(MAINTAINER)));
    assert!(row.admissible);
    assert!(!row.admitted);
    assert_eq!(stored.judged_with.as_deref(), Some(COMMIT));
    assert_ne!(stored.judged_with.as_deref(), Some(DEFINITIONS_COMMIT));
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::Admissible])
        )]
    );
}

#[tokio::test]
async fn untrusted_unadmitted_unpointed_issue_writes_nothing() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(untrusted(1));
    fx.run(1).await.unwrap();
    assert_eq!(fx.count("item_dag_nodes").await, 0);
    assert_eq!(fx.count("item_dag_edges").await, 0);
    assert_eq!(fx.count("jobs").await, 0);
}

#[tokio::test]
async fn trusted_untyped_and_triage_issues_are_work_without_a_kind() {
    let fx = Fixture::with_kinds(goal_and_idea_types()).await;
    // An untyped issue and a Triage one, both trusted: Triage maps to no kind, so both have none,
    // and both are work.
    fx.tracker.add_issue(issue(1, &[], None, MAINTAINER));
    fx.tracker.add_issue(typed(2, &[], Some("Triage")));
    for (number, issue_type) in [(1, None), (2, Some("Triage"))] {
        fx.run(number).await.unwrap();
        let stored = fx.row(&key(number)).await.expect("a row");
        let row = &stored.item.row;
        assert_eq!(row.depth, Depth::Full);
        assert_eq!(row.issue_type.as_deref(), issue_type);
        assert_eq!(row.kind, None);
        assert!(item_dag::is_work(row), "#{number}");
        assert!(!row.admissible);
    }
    assert!(fx.replans().await.is_empty());
}

#[tokio::test]
async fn trusted_goal_is_a_full_row_that_is_never_admitted() {
    let fx = Fixture::with_kinds(goal_and_idea_types()).await;
    fx.tracker.add_issue(typed(1, &[], Some("Goal")));
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.expect("a row");
    let row = &stored.item.row;
    assert_eq!(row.depth, Depth::Full);
    assert_eq!(row.issue_type.as_deref(), Some("Goal"));
    assert_eq!(row.kind, Some(NodeKind::Goal));
    assert!(!row.admissible);
    assert!(!row.admitted);
    assert!(!item_dag::is_work(row));
    assert!(fx.replans().await.is_empty());
    assert_eq!(fx.count("work_items").await, 0);
}

#[tokio::test]
async fn trusted_idea_with_an_idea_entry_stores_kind_idea() {
    let fx = Fixture::with_kinds(goal_and_idea_types()).await;
    fx.tracker.add_issue(typed(1, &[], Some("Idea")));
    fx.run(1).await.unwrap();
    let row = fx.row(&key(1)).await.expect("a row").item.row;
    assert_eq!(row.issue_type.as_deref(), Some("Idea"));
    assert_eq!(row.kind, Some(NodeKind::Idea));
    assert!(!row.admissible);
    assert!(!item_dag::is_work(&row));
    assert!(fx.replans().await.is_empty());
}

#[tokio::test]
async fn goal_type_without_a_goal_entry_has_no_kind() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(typed(1, &[], Some("Goal")));
    fx.run(1).await.unwrap();
    let row = fx.row(&key(1)).await.expect("a row").item.row;
    assert_eq!(row.issue_type.as_deref(), Some("Goal"));
    assert_eq!(row.kind, None);
    assert!(item_dag::is_work(&row));
    assert!(!row.admissible);
}

#[tokio::test]
async fn labels_mode_stores_the_goal_key_or_null() {
    let kinds = Kinds::labels([(IssueType::Implementation, "kind:task".to_owned())])
        .with_goal("kind:goal".to_owned());
    let fx = Fixture::with_kinds(kinds).await;
    fx.tracker.add_issue(typed(1, &["kind:goal"], None));
    fx.tracker.add_issue(typed(2, &["bug"], None));
    fx.run(1).await.unwrap();
    fx.run(2).await.unwrap();
    let goal = fx.row(&key(1)).await.expect("a row").item.row;
    assert_eq!(goal.issue_type.as_deref(), Some("goal"));
    assert_eq!(goal.kind, Some(NodeKind::Goal));
    assert!(!goal.admissible);
    let unmapped = fx.row(&key(2)).await.expect("a row").item.row;
    assert_eq!(unmapped.issue_type, None);
    assert_eq!(unmapped.kind, None);
}

#[tokio::test]
async fn admitted_task_retyped_goal_starts_de_admission() {
    let fx = Fixture::with_kinds(goal_and_idea_types()).await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    fx.admit(&key(1)).await;
    fx.clear_replans().await;

    fx.tracker.add_issue(typed(1, &[], Some("Goal")));
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.unwrap();
    assert_eq!(stored.item.row.kind, Some(NodeKind::Goal));
    assert!(stored.item.row.admitted);
    assert!(!stored.item.row.admissible);
    assert!(stored.inadmissible_since.is_some());
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::Inadmissible, ReplanCause::KindChanged])
        )]
    );
}

#[tokio::test]
async fn stub_upgraded_in_place_keeps_incoming_edges() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked);
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, true)],
    );
    fx.tracker.add_issue(untrusted(2));
    fx.run(1).await.unwrap();
    let before = fx.row(&key(2)).await.unwrap().item.row;
    assert_eq!(before.depth, Depth::Stub);
    assert_eq!(before.issue_type, None);

    fx.tracker
        .add_issue(issue(2, &[], Some(IssueType::Plan), MAINTAINER));
    fx.run(2).await.unwrap();
    let stub = fx.row(&key(2)).await.unwrap();
    assert_eq!(stub.item.row.depth, Depth::Full);
    assert_eq!(stub.item.row.issue_type.as_deref(), Some("Plan"));
    assert_eq!(stub.item.row.kind, Some(NodeKind::Plan));
    assert!(stub.item.row.admissible);
    assert_eq!(stub.item.blocking, BTreeSet::from([key(1)]));
    let blocked = fx.row(&key(1)).await.unwrap();
    assert_eq!(blocked.item.blockers.len(), 1);
    assert_eq!(blocked.item.blockers[0].key, key(2));
}

#[tokio::test]
async fn self_filed_issue_takes_parent_owner_other_bot_none() {
    let fx = Fixture::new().await;
    // (1) The plane files #11 under #10, whose row is present.
    fx.tracker
        .add_issue(issue(10, &[], Some(IssueType::Design), MAINTAINER));
    fx.run(10).await.unwrap();
    fx.tracker
        .add_issue(issue(11, &[], Some(IssueType::Implementation), BEE));
    fx.tracker.set_links(
        &IssueNumber(11),
        vec![Link {
            kind: LinkKind::Parent,
            number: 10,
        }],
    );
    fx.run(11).await.unwrap();
    let row = fx.row(&key(11)).await.unwrap().item.row;
    let provenance = row.provenance.expect("provenance");
    assert_eq!(provenance.owner, Some(login(MAINTAINER)));
    assert_eq!(provenance.surface, Surface::Plane);
    assert!(row.admissible);

    // (2) The plane files #21 under #20, which has no row: the owner comes from the parent read.
    fx.tracker.add_issue(issue(20, &[], None, MAINTAINER));
    fx.tracker
        .add_issue(issue(21, &[], Some(IssueType::Implementation), BEE));
    fx.tracker.set_links(
        &IssueNumber(21),
        vec![Link {
            kind: LinkKind::Parent,
            number: 20,
        }],
    );
    fx.run(21).await.unwrap();
    let stored = fx.row(&key(21)).await.unwrap();
    let provenance = stored.item.row.provenance.clone().expect("provenance");
    assert_eq!(provenance.owner, Some(login(MAINTAINER)));
    assert!(stored.item.row.admissible);
    assert_eq!(stored.item.parent, Some(key(20)));
    let parent = fx.row(&key(20)).await.unwrap();
    assert_eq!(parent.item.row.depth, Depth::Stub);
    assert_eq!(parent.item.row.state, ItemState::Open);

    // (3) Another bot's issue whose trusted label the maintainer set: a full row, no owner.
    let filed = || issue(30, &[], Some(IssueType::Implementation), "other-app[bot]");
    fx.tracker.add_issue(filed());
    label_set_by(&fx.tracker, 30, Some(MAINTAINER));
    fx.run(30).await.unwrap();
    let row = fx.row(&key(30)).await.unwrap().item.row;
    assert_eq!(row.depth, Depth::Full);
    assert_eq!(row.provenance.expect("provenance").owner, None);

    // (4) The same issue whose label that bot set itself is not trusted, so it is neither
    // admissible nor given a row.
    let own = Fixture::new().await;
    own.tracker.add_issue(filed());
    own.run(30).await.unwrap();
    assert!(own.row(&key(30)).await.is_none());
    assert!(own.replans().await.is_empty());
}

/// Has `login` set the trusted label of issue `number`; `None` when who set it is unknown.
fn label_set_by(fake: &FakeTracker, number: u64, login: Option<&str>) {
    fake.put_label_setter(
        &IssueNumber(number),
        TRUSTED_LABEL,
        login.map_or(SetBy::Unknown, |login| {
            SetBy::Known(LabelSetter {
                login: Login(login.to_owned()),
                bot: login.ends_with("[bot]"),
            })
        }),
    );
}

/// A fixture whose project lists no authors, trusts setters with write on its tracker, and
/// reads their permissions from `source`.
async fn by_permission(source: &FakePermissions) -> Fixture {
    let mut fx = Fixture::new().await;
    fx.admission.set(
        &project(),
        AdmissionSettings {
            trust: Trust {
                labels: vec![TRUSTED_LABEL.to_owned()],
                ..Trust::default()
            }
            .with_own(vec![login(KEEPER), login(BEE)]),
            permission: TrustPermission::Write,
            ..settings(Kinds::issue_types([]))
        },
    );
    let records = [record(PROJECT, &[(REPO, "main")], REPO)];
    let routes = ProjectRoutes::new(&records).expect("no repository is shared");
    fx.senders = ProjectSenders::new(Senders::new(&Trust::default(), vec![login(BEE)]), routes)
        .with_permissions(source.shared(), &records);
    fx.senders
        .set(&project(), &Trust::default(), TrustPermission::Write);
    fx
}

#[tokio::test]
async fn reconcile_records_the_admitting_permission_beside_the_settings_commit() {
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .with("reader", Some(RepoRole::Read));
    let fx = by_permission(&source).await;
    fx.tracker
        .add_issue(issue(1, &[], Some(IssueType::Plan), "writer"));
    label_set_by(&fx.tracker, 1, Some("writer"));
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.expect("a full row");
    assert_eq!(stored.item.row.depth, Depth::Full);
    assert!(stored.item.row.admissible);
    assert_eq!(stored.judged_with.as_deref(), Some(COMMIT));
    assert_eq!(stored.admitted_permission, Some(RepoRole::Write));

    // A child points at it, so a demotion keeps it as a stub.
    fx.tracker
        .add_issue(issue(2, &[], Some(IssueType::Implementation), "writer"));
    label_set_by(&fx.tracker, 2, Some("writer"));
    fx.tracker.set_links(
        &IssueNumber(2),
        vec![Link {
            kind: LinkKind::Parent,
            number: 1,
        }],
    );
    fx.run(2).await.unwrap();
    assert_eq!(fx.row(&key(2)).await.unwrap().item.parent, Some(key(1)));

    // The row is admitted, and then a reader sets the label again: within the de-admission
    // grace the row stays full, judged with the settings commit, and admitted by no one.
    fx.admit(&key(1)).await;
    label_set_by(&fx.tracker, 1, Some("reader"));
    fx.run(1).await.unwrap();
    let kept = fx.row(&key(1)).await.expect("the admitted row stays");
    assert_eq!(kept.item.row.depth, Depth::Full);
    assert!(kept.item.row.admitted);
    assert!(!kept.item.row.admissible);
    assert!(kept.inadmissible_since.is_some());
    assert_eq!(kept.judged_with.as_deref(), Some(COMMIT));
    assert_eq!(kept.admitted_permission, None);

    // Once the grace has passed admission is withdrawn, and the next untrusted read demotes the
    // row to a stub its child still points at.
    fx.withdraw_admission(&key(1)).await;
    fx.run(1).await.unwrap();
    let stub = fx.row(&key(1)).await.expect("the pointed-at stub stays");
    assert_eq!(stub.item.row.depth, Depth::Stub);
    assert_eq!(stub.item.children, BTreeSet::from([key(2)]));
    assert_eq!(stub.judged_with, None);
    assert_eq!(stub.admitted_permission, None);
}

#[tokio::test]
async fn reconcile_does_not_admit_when_the_setter_permission_is_unknown() {
    let source = FakePermissions::new().with("writer", None);
    let fx = by_permission(&source).await;
    fx.tracker
        .add_issue(issue(1, &[], Some(IssueType::Plan), "writer"));
    label_set_by(&fx.tracker, 1, Some("writer"));
    fx.run(1).await.unwrap();
    assert!(
        fx.row(&key(1)).await.is_none(),
        "an untrusted issue gets no row"
    );
    assert!(source.calls() > 0, "the permission was looked up");
}

#[tokio::test]
async fn who_set_the_label_admits_an_issue_and_its_author_does_not() {
    let fx = Fixture::new().await;
    for (number, author, setter, admitted) in [
        (40, "alice", Some(MAINTAINER), true),
        (41, MAINTAINER, Some("alice"), false),
        (42, MAINTAINER, None, false),
        // A person named like the bee's slug is not the bee.
        (43, MAINTAINER, Some("bee"), false),
    ] {
        fx.tracker
            .add_issue(issue(number, &[], Some(IssueType::Implementation), author));
        label_set_by(&fx.tracker, number, setter);
        fx.run(number).await.unwrap();
        let row = fx.row(&key(number)).await;
        assert_eq!(
            row.is_some_and(|stored| stored.item.row.admissible),
            admitted,
            "#{number} by {author}, labelled by {setter:?}"
        );
    }
}

#[tokio::test]
async fn the_issues_the_planes_apps_file_are_admitted_with_no_listed_author() {
    let fx = Fixture::new().await;
    // A child the keeper filed under the maintainer's plan, and a follow-up the bee filed with
    // no parent. Each App set the labels of what it filed, and neither is a listed author.
    fx.tracker
        .add_issue(issue(50, &[], Some(IssueType::Plan), MAINTAINER));
    fx.tracker
        .add_issue(issue(51, &[], Some(IssueType::Implementation), KEEPER));
    fx.tracker.set_links(
        &IssueNumber(51),
        vec![Link {
            kind: LinkKind::Parent,
            number: 50,
        }],
    );
    fx.tracker
        .add_issue(issue(52, &[], Some(IssueType::Implementation), BEE));
    assert_eq!(trust_authors(&fx), [login(MAINTAINER)]);
    for number in [51, 52] {
        fx.run(number).await.unwrap();
        let row = fx.row(&key(number)).await.expect("a row").item.row;
        assert!(row.admissible, "#{number}");
    }
}

/// The authors the fixture's loaded trust lists.
fn trust_authors(fx: &Fixture) -> Vec<Login> {
    let AdmissionLookup::Loaded(settings) = fx.admission.get(&project()) else {
        panic!("the settings are loaded");
    };
    settings.trust.authors.clone()
}

#[tokio::test]
async fn a_failed_read_of_who_set_the_label_fails_the_attempt_and_writes_nothing() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.tracker.fail_next_call(FakeCall::ReadLabelSetters);
    let failure = fx.run(1).await.unwrap_err();
    assert_eq!(failure.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(fx.count("item_dag_nodes").await, 0);
}

#[tokio::test]
async fn unloaded_settings_fail_transient_and_change_nothing() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    fx.clear_replans().await;
    let before = fx.row(&key(1)).await.unwrap();
    let reads = fx.tracker.issue_reads();

    fx.tracker
        .add_issue(issue(1, &[], Some(IssueType::Implementation), "alice"));
    let handler = fx.handler_with(&fx.tracker, ProjectAdmission::default());
    let failure = fx.run_with(&handler, &key(1)).await.unwrap_err();
    assert_eq!(failure.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(failure.retry_after, Some(TRANSIENT_RETRY_MIN));
    assert_eq!(fx.tracker.issue_reads(), reads);
    let after = fx.row(&key(1)).await.unwrap();
    assert_eq!(after.version, before.version);
    assert!(after.item.row.admissible);
    assert_eq!(fx.count("jobs").await, 0);
}

#[tokio::test]
async fn rate_limited_read_fails_throttled_with_retry_after() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.tracker
        .rate_limited(&IssueNumber(1), Duration::from_secs(120));
    let failure = fx.run(1).await.unwrap_err();
    assert_eq!(failure.outcome, AttemptOutcomeKind::Throttled);
    assert_eq!(failure.retry_after, Some(Duration::from_secs(120)));
    assert_eq!(fx.count("item_dag_nodes").await, 0);
    assert_eq!(fx.count("jobs").await, 0);
}

#[tokio::test]
async fn blockers_and_parent_become_edges_with_stub_states_and_stale_edges_go() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 2;
    fx.tracker.add_issue(blocked.clone());
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![
            dependency(REPO, 2, true),
            dependency("Other/Repo", 5, false),
        ],
    );
    fx.tracker.set_links(
        &IssueNumber(1),
        vec![Link {
            kind: LinkKind::Parent,
            number: 3,
        }],
    );
    fx.tracker.add_issue(untrusted(2));
    fx.tracker.add_issue(untrusted(3));
    fx.run(1).await.unwrap();

    let stored = fx.row(&key(1)).await.unwrap();
    let foreign = ItemKey::new(project(), "other/repo", IssueNumber(5));
    let blockers: Vec<_> = stored
        .item
        .blockers
        .iter()
        .map(|blocker| (blocker.key.clone(), blocker.state, blocker.depth))
        .collect();
    assert_eq!(
        blockers,
        [
            (key(2), ItemState::Open, Depth::Stub),
            (foreign.clone(), ItemState::Closed, Depth::Stub),
        ]
    );
    assert_eq!(stored.item.parent, Some(key(3)));
    assert_eq!(
        fx.row(&key(3)).await.unwrap().item.row.state,
        ItemState::Open
    );
    assert_eq!(stored.item.row.unread_blockers, 0);

    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked);
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency("other/repo", 5, false)],
    );
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.unwrap();
    assert_eq!(stored.item.blockers.len(), 1);
    assert_eq!(stored.item.blockers[0].key, foreign);
    assert!(fx.row(&key(2)).await.is_none());
}

#[tokio::test]
async fn inadmissible_since_set_on_admitted_row_and_cleared_on_return() {
    let fx = Fixture::new().await;
    let labelled = issue(1, &[], Some(IssueType::Implementation), "alice");
    label_set_by(&fx.tracker, 1, Some(MAINTAINER));
    fx.tracker.add_issue(labelled.clone());
    fx.run(1).await.unwrap();
    fx.admit(&key(1)).await;
    fx.clear_replans().await;

    let mut unlabelled = labelled.clone();
    unlabelled.labels.clear();
    fx.tracker.add_issue(unlabelled);
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.unwrap();
    assert!(stored.item.row.admitted);
    assert!(!stored.item.row.admissible);
    assert!(stored.inadmissible_since.is_some());
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::Inadmissible])
        )]
    );

    fx.tracker.add_issue(labelled);
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.unwrap();
    assert!(stored.item.row.admissible);
    assert_eq!(stored.inadmissible_since, None);
}

#[tokio::test]
async fn unchanged_read_stamps_reconciled_at_only() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked);
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, true)],
    );
    fx.tracker.add_issue(untrusted(2));
    fx.run(1).await.unwrap();
    let before = fx.row(&key(1)).await.unwrap();
    let replans = fx.replans().await;
    let jobs = fx.count("jobs").await;
    let edges = fx.snapshot().await.1;

    tokio::time::sleep(Duration::from_millis(10)).await;
    fx.run(1).await.unwrap();
    let after = fx.row(&key(1)).await.unwrap();
    assert_eq!(after.version, before.version);
    assert_eq!(after.item, before.item);
    assert!(after.reconciled_at > before.reconciled_at);
    assert_eq!(fx.snapshot().await.1, edges);
    assert_eq!(fx.replans().await, replans);
    assert_eq!(fx.count("jobs").await, jobs);
}

#[tokio::test]
async fn blocker_close_replans_admitted_blocked_row_label_change_does_not() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked.clone());
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, true)],
    );
    fx.tracker.add_issue(untrusted(2));
    fx.run(1).await.unwrap();
    fx.admit(&key(1)).await;
    fx.clear_replans().await;

    fx.tracker.add_issue(closed(untrusted(2)));
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, false)],
    );
    fx.run(2).await.unwrap();
    assert_eq!(
        fx.row(&key(2)).await.unwrap().item.row.state,
        ItemState::Closed
    );
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::BlockerStateChanged])
        )]
    );

    fx.clear_replans().await;
    blocked.labels.push("extra".to_owned());
    fx.tracker.add_issue(blocked);
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.row(&key(1)).await.unwrap().item.row.labels,
        ["extra", TRUSTED_LABEL]
    );
    assert!(fx.replans().await.is_empty());
}

#[tokio::test]
async fn open_state_change_with_external_work_item_replans() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked);
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, true)],
    );
    fx.tracker.add_issue(untrusted(2));
    fx.run(1).await.unwrap();
    fx.clear_replans().await;
    fx.queue
        .insert(
            vec![NewJob {
                scope: NewJobScope::Item(NewWorkItem {
                    project: project(),
                    issue: IssueNumber(2),
                    kind: WorkItemKind::External,
                    parent: None,
                }),
                kind: Kind::Job(JobKind::Effect),
                executor: Executor::External,
                requirements: json!({}),
                payload: json!({}),
                priority: 0,
                delay: Duration::ZERO,
                coalesce_key: None,
            }],
            Vec::new(),
        )
        .await
        .unwrap();

    fx.tracker.add_issue(closed(untrusted(2)));
    fx.run(2).await.unwrap();
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#2".to_owned(),
            causes([ReplanCause::BlockerStateChanged])
        )]
    );
}

#[tokio::test]
async fn two_upserts_while_leased_give_one_rerun_and_last_read_wins() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    assert!(matches!(fx.plan(&key(1)).await, Coalesced::Inserted(_)));
    let taken = fx.take(JobKind::Reconcile).await;
    assert!(matches!(fx.plan(&key(1)).await, Coalesced::Rerun(_)));
    assert!(matches!(fx.plan(&key(1)).await, Coalesced::Rerun(_)));
    let handler = fx.handler();
    let done = handler.run(taken.job).await.unwrap();
    fx.complete(taken.fence, done).await;
    assert_eq!(fx.count("jobs WHERE kind = 'JOB_KIND_RECONCILE'").await, 1);

    fx.tracker.add_issue(issue(
        1,
        &["last"],
        Some(IssueType::Implementation),
        MAINTAINER,
    ));
    let taken = fx.take(JobKind::Reconcile).await;
    let done = handler.run(taken.job).await.unwrap();
    fx.complete(taken.fence, done).await;
    assert_eq!(fx.count("jobs WHERE kind = 'JOB_KIND_RECONCILE'").await, 0);
    assert_eq!(
        fx.row(&key(1)).await.unwrap().item.row.labels,
        ["last", TRUSTED_LABEL]
    );
}

#[tokio::test]
async fn failure_before_commit_leaves_dag_and_queue_unchanged() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.queue
        .insert(
            vec![NewJob {
                scope: NewJobScope::Service(ServiceScope {
                    project: project(),
                    issue: None,
                }),
                kind: Kind::Job(JobKind::Sweep),
                executor: Executor::Plane,
                requirements: json!({}),
                payload: json!({}),
                priority: 0,
                delay: Duration::ZERO,
                coalesce_key: Some("replan:p:o/r#1".to_owned()),
            }],
            Vec::new(),
        )
        .await
        .unwrap();
    fx.tracker
        .add_issue(with_body(trusted(1), "Source: up/stream#7\n"));
    let handler = fx.sourced_handler();
    let failure = fx.run_with(&handler, &key(1)).await.unwrap_err();
    assert_eq!(failure.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(fx.count("item_dag_nodes").await, 0);
    assert_eq!(fx.count("item_dag_edges").await, 0);
    assert!(fx.replans().await.is_empty());
    // The events were appended before the refused upsert, and rolled back with it.
    assert_eq!(fx.count("watch_log").await, 0);
    // So was the pair, recorded after the row write.
    assert!(fx.sources().await.is_empty());
    // With the refusal gone, the same run records it once.
    fx.admin
        .execute(
            "DELETE FROM mintswarm.jobs WHERE coalesce_key = 'replan:p:o/r#1'",
            &[],
        )
        .await
        .expect("the test store answers");
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(fx.sources().await, [(1, UPSTREAM.to_owned(), 7)]);

    // A tracker read that fails before the transaction changes nothing either.
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    fx.clear_replans().await;
    let before = fx.snapshot().await;
    fx.tracker.set_links(
        &IssueNumber(1),
        vec![Link {
            kind: LinkKind::Parent,
            number: 99,
        }],
    );
    let failure = fx.run(1).await.unwrap_err();
    assert_eq!(failure.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(fx.snapshot().await, before);
    assert!(fx.replans().await.is_empty());
}

#[tokio::test]
async fn gone_issue_marks_admitted_row_gone_with_closed() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    fx.admit(&key(1)).await;
    fx.clear_replans().await;

    let empty = Arc::new(FakeTracker::new(login(BEE)));
    let handler = fx.handler_with(&empty, fx.admission.clone());
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(empty.issue_reads(), 1);
    assert_eq!(empty.dependency_reads(), 0);
    assert_eq!(empty.parent_reads(), 0);
    assert_eq!(
        fx.row(&key(1)).await.unwrap().item.row.state,
        ItemState::Gone
    );
    assert_eq!(
        fx.replans().await,
        [("replan:p:o/r#1".to_owned(), causes([ReplanCause::Closed]))]
    );
}

#[tokio::test]
async fn foreign_stub_takes_its_state_from_a_pointing_row() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked);
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency("other/repo", 5, true)],
    );
    fx.run(1).await.unwrap();
    fx.admit(&key(1)).await;
    fx.clear_replans().await;

    let foreign = ItemKey::new(project(), "other/repo", IssueNumber(5));
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency("other/repo", 5, false)],
    );
    fx.run_with(&fx.handler(), &foreign).await.unwrap();
    assert_eq!(
        fx.row(&foreign).await.unwrap().item.row.state,
        ItemState::Closed
    );
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::BlockerStateChanged])
        )]
    );
}

#[tokio::test]
async fn replan_job_completes_without_effects() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    let dag = fx.snapshot().await;
    let taken = fx.take(JobKind::Replan).await;
    let id: JobId = taken.job.id.clone();
    let done = Replan.run(taken.job).await.unwrap();
    assert_eq!(done, Done::default());
    assert_eq!(done.successors, Successors::default());
    fx.complete(taken.fence, done).await;
    let left: i64 = fx
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE id = $1",
            &[&id.0.parse::<i64>().unwrap()],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
    assert_eq!(fx.count("jobs").await, 0);
    assert_eq!(fx.snapshot().await, dag);
}

#[tokio::test]
async fn a_parent_change_replans_the_admitted_old_and_new_parents() {
    let fx = Fixture::new().await;
    for parent in [10, 20] {
        fx.tracker.add_issue(trusted(parent));
        fx.run(parent).await.unwrap();
        fx.admit(&key(parent)).await;
    }
    fx.tracker.add_issue(trusted(1));
    fx.tracker.set_links(
        &IssueNumber(1),
        vec![Link {
            kind: LinkKind::Parent,
            number: 10,
        }],
    );
    fx.clear_replans().await;
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.replans().await,
        [
            (
                "replan:p:o/r#1".to_owned(),
                causes([ReplanCause::Admissible, ReplanCause::ParentChanged])
            ),
            (
                "replan:p:o/r#10".to_owned(),
                causes([ReplanCause::ChildrenChanged])
            ),
        ]
    );

    fx.clear_replans().await;
    fx.tracker.set_links(
        &IssueNumber(1),
        vec![Link {
            kind: LinkKind::Parent,
            number: 20,
        }],
    );
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.replans().await,
        [
            (
                "replan:p:o/r#1".to_owned(),
                causes([ReplanCause::ParentChanged])
            ),
            (
                "replan:p:o/r#10".to_owned(),
                causes([ReplanCause::ChildrenChanged])
            ),
            (
                "replan:p:o/r#20".to_owned(),
                causes([ReplanCause::ChildrenChanged])
            ),
        ]
    );
}

#[tokio::test]
async fn a_mixed_case_tracked_repository_reads_own_issues_as_own() {
    let fx = Fixture::new().await;
    let handler = fx.handler_on(&fx.tracker, fx.admission.clone(), "O/R");
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked);
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency("O/R", 2, true)],
    );
    fx.tracker.add_issue(untrusted(2));
    fx.run_with(&handler, &key(1)).await.unwrap();

    let stored = fx.row(&key(1)).await.expect("a full row for an own issue");
    assert_eq!(stored.item.row.depth, Depth::Full);
    assert!(stored.item.row.admissible);
    assert_eq!(stored.item.blockers.len(), 1);
    assert_eq!(stored.item.blockers[0].key, key(2));
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([
                ReplanCause::Admissible,
                ReplanCause::BlockersChanged {
                    added: BTreeSet::from([key(2)]),
                    removed: BTreeSet::new(),
                },
            ])
        )]
    );

    // The same-repository blocker is read as an own issue, not through a pointing row: its own
    // run reads it, and closing it replans the admitted row it blocks.
    fx.admit(&key(1)).await;
    fx.clear_replans().await;
    let reads = fx.tracker.issue_reads();
    fx.tracker.add_issue(closed(untrusted(2)));
    fx.run_with(&handler, &key(2)).await.unwrap();
    assert_eq!(fx.tracker.issue_reads(), reads + 1);
    let stub = fx.row(&key(2)).await.expect("the blocker's stub");
    assert_eq!(stub.item.row.depth, Depth::Stub);
    assert_eq!(stub.item.row.state, ItemState::Closed);
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::BlockerStateChanged])
        )]
    );
}

#[tokio::test]
async fn an_exhausted_reconcile_reopens_after_pending_retry() {
    let fx = Fixture::new().await;
    let handler = fx.handler();
    assert_eq!(handler.reopen_exhausted(), Some(PENDING_RETRY));
    let planned = fx.plan(&key(1)).await;
    let id: i64 = planned.job().0.parse().expect("a job id is a number");
    let retries = mintswarm_domain::queue::Retries::default();
    let mut decision = None;
    for _ in 0..retries.max_attempts {
        fx.admin
            .execute(
                "UPDATE mintswarm.jobs SET not_before = now() WHERE id = $1",
                &[&id],
            )
            .await
            .expect("the test store answers");
        let taken = fx.take(JobKind::Reconcile).await;
        let failed = fx
            .queue
            .fail(taken.fence, AttemptFailure::failed(), Value::Null, retries)
            .await
            .expect("the test store answers");
        let mintswarm_proto::job::queue::Fenced::Accepted(failed) = failed else {
            panic!("the fence is current");
        };
        decision = Some(failed);
        if failed == mintswarm_domain::queue::RetryDecision::Escalate {
            break;
        }
    }
    assert_eq!(
        decision,
        Some(mintswarm_domain::queue::RetryDecision::Escalate)
    );
    let reopened = fx
        .queue
        .repeat_exhausted_kind(Kind::Job(JobKind::Reconcile), retries, PENDING_RETRY)
        .await
        .expect("the test store answers");
    assert_eq!(reopened, [planned.job().clone()]);
    let row = fx
        .admin
        .query_one(
            "SELECT attempts, extract(epoch FROM not_before - now())::float8 \
             FROM mintswarm.jobs WHERE id = $1",
            &[&id],
        )
        .await
        .expect("the reconcile is there");
    assert_eq!(row.get::<_, i32>(0), 0);
    let wait: f64 = row.get(1);
    let pending = PENDING_RETRY.as_secs_f64();
    assert!(wait >= pending - 5.0 && wait <= pending + 5.0, "{wait}");
}

/// The `msw-state` field.
fn state_field() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

/// The short title's field.
fn short_title_field() -> FieldSource {
    FieldSource::Field {
        name: "msw-short-title".to_owned(),
    }
}

/// `tracker.state` from `source`, with three options.
fn state_settings(source: FieldSource) -> StateSettings {
    StateSettings {
        source,
        status: StatusMode::Off,
        options: ["queued", "planning", "implementing"]
            .map(|name| StateOption {
                name: name.to_owned(),
                status: None,
            })
            .to_vec(),
    }
}

/// Loads settings with `tracker.state` from `state` and `tracker.short_title` from
/// `short_title` for the fixture's project.
fn with_roles(fx: &Fixture, state: FieldSource, short_title: FieldSource) {
    fx.admission.set(
        &project(),
        AdmissionSettings {
            state: Some(state_settings(state)),
            short_title: Some(short_title),
            ..settings(Kinds::issue_types([]))
        },
    );
    fx.admission
        .record_verdict(&project(), ProbeVerdict::Passed);
}

/// Both roles in field mode.
fn field_mode(fx: &Fixture) {
    with_roles(fx, state_field(), short_title_field());
}

fn time(text: &str) -> SystemTime {
    let seconds = mintswarm_domain::time::parse_utc_seconds(text).expect("a valid time");
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn assignee(name: &str, bot: bool) -> Assignee {
    Assignee {
        login: login(name),
        bot,
    }
}

/// The eight tracker columns of `key`'s row, each as text, NULL as `None`.
async fn tracker_columns(fx: &Fixture, key: &ItemKey) -> Vec<Option<String>> {
    let row = fx
        .admin
        .query_one(
            "SELECT title, short_title, msw_state, msw_state_since::text, assignees::text, \
             waiting_since::text, tracker_updated_at::text, tracker_closed_at::text \
             FROM mintswarm.item_dag_nodes \
             WHERE project_id = $1 AND repository = $2 AND issue = $3",
            &[&PROJECT, &key.repository(), &(key.issue().0 as i64)],
        )
        .await
        .expect("the row exists");
    (0..8).map(|index| row.get(index)).collect()
}

#[tokio::test]
async fn field_mode_stores_the_tracker_fields_as_read() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    let mut read = closed(trusted(1));
    read.title = "feat(core): the tracker fields".to_owned();
    read.updated_at = Some("2026-12-01T10:00:00Z".to_owned());
    read.closed_at = Some("2026-12-02T11:30:00Z".to_owned());
    fx.tracker.add_issue(read);
    fx.tracker.seed_assignee(&IssueNumber(1), login("zmij"));
    fx.tracker
        .seed_assignee(&IssueNumber(1), login("helper[bot]"));
    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "planning");
    fx.tracker
        .put_field(&IssueNumber(1), short_title_field(), "Tracker fields");
    fx.run(1).await.unwrap();

    let stored = fx.row(&key(1)).await.expect("a row");
    assert_eq!(
        stored.item.row.tracker,
        Some(TrackerFields {
            title: "feat(core): the tracker fields".to_owned(),
            short_title: Some("Tracker fields".to_owned()),
            msw_state: Some("planning".to_owned()),
            assignees: vec![assignee("helper[bot]", true), assignee("zmij", false)],
            updated_at: Some(time("2026-12-01T10:00:00Z")),
            closed_at: Some(time("2026-12-02T11:30:00Z")),
        })
    );
    assert_eq!(fx.tracker.named_field_reads(), 1);
    assert_eq!(stored.msw_state_since, Some(stored.reconciled_at));
    assert_eq!(stored.waiting_since, Some(stored.reconciled_at));
}

#[tokio::test]
async fn labels_mode_reads_both_roles_from_the_labels_with_no_field_read() {
    let fx = Fixture::new().await;
    with_roles(
        &fx,
        FieldSource::Labels {
            label: "s:{option}".to_owned(),
        },
        FieldSource::Labels {
            label: "t:{option}".to_owned(),
        },
    );
    fx.tracker.add_issue(issue(
        1,
        &["s:queued", "t:Reads"],
        Some(IssueType::Implementation),
        MAINTAINER,
    ));
    fx.run(1).await.unwrap();

    let tracker = fx.row(&key(1)).await.expect("a row").item.row.tracker;
    let tracker = tracker.expect("a full row holds tracker fields");
    assert_eq!(tracker.msw_state.as_deref(), Some("queued"));
    assert_eq!(tracker.short_title.as_deref(), Some("Reads"));
    assert_eq!(fx.tracker.named_field_reads(), 0);
}

#[tokio::test]
async fn msw_state_since_moves_only_when_msw_state_changes() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    fx.tracker.add_issue(trusted(1));
    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "queued");
    fx.run(1).await.unwrap();
    let first = fx.row(&key(1)).await.expect("a row");
    let since = first.msw_state_since.expect("the first read stamps it");

    let mut retitled = trusted(1);
    retitled.title = "Retitled".to_owned();
    fx.tracker.add_issue(retitled);
    fx.run(1).await.unwrap();
    let kept = fx.row(&key(1)).await.expect("a row");
    assert!(kept.version > first.version, "the title change is written");
    assert_eq!(kept.msw_state_since, Some(since), "a title change keeps it");

    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "implementing");
    fx.run(1).await.unwrap();
    let moved = fx.row(&key(1)).await.expect("a row");
    let restamped = moved.msw_state_since.expect("still stamped");
    assert!(restamped > since, "a new value restamps it");
    assert_eq!(restamped, moved.reconciled_at);
}

#[tokio::test]
async fn waiting_since_follows_person_assignees_and_ignores_a_bot_alone() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    let number = IssueNumber(1);
    fx.tracker.add_issue(trusted(1));
    fx.tracker.seed_assignee(&number, login(BEE));
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.row(&key(1)).await.unwrap().waiting_since,
        None,
        "a bot alone"
    );

    fx.tracker.seed_assignee(&number, login("zmij"));
    fx.run(1).await.unwrap();
    let first = fx.row(&key(1)).await.unwrap();
    let since = first.waiting_since.expect("the first person stamps it");
    assert_eq!(since, first.reconciled_at);

    fx.tracker.seed_assignee(&number, login("alice"));
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.row(&key(1)).await.unwrap().waiting_since,
        Some(since),
        "kept while a person remains"
    );

    fx.tracker.remove_assignee(&number, &login("zmij"));
    fx.run(1).await.unwrap();
    assert_eq!(fx.row(&key(1)).await.unwrap().waiting_since, Some(since));

    fx.tracker.remove_assignee(&number, &login("alice"));
    fx.run(1).await.unwrap();
    let cleared = fx.row(&key(1)).await.unwrap();
    assert_eq!(
        cleared.waiting_since, None,
        "cleared when no person is left"
    );
    assert_eq!(
        cleared.item.row.tracker.unwrap().assignees,
        [assignee(BEE, true)]
    );
}

#[tokio::test]
async fn a_tracker_only_change_raises_row_version_and_plans_no_replan() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    fx.admit(&key(1)).await;
    fx.clear_replans().await;
    let before = fx.row(&key(1)).await.unwrap();

    let mut changed = trusted(1);
    changed.title = "Retitled".to_owned();
    changed.updated_at = Some("2026-12-03T09:00:00Z".to_owned());
    fx.tracker.add_issue(changed);
    fx.tracker.seed_assignee(&IssueNumber(1), login("zmij"));
    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "planning");
    fx.run(1).await.unwrap();

    let after = fx.row(&key(1)).await.unwrap();
    assert!(after.version > before.version);
    assert!(after.item.row.admitted);
    assert_eq!(
        after.item.row.tracker.as_ref().map(|t| t.title.as_str()),
        Some("Retitled")
    );
    assert_eq!(fx.replans().await, []);
}

#[tokio::test]
async fn unchanged_tracker_fields_leave_the_version_and_both_stamps() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    fx.tracker.add_issue(trusted(1));
    fx.tracker.seed_assignee(&IssueNumber(1), login("zmij"));
    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "queued");
    fx.run(1).await.unwrap();
    let first = fx.row(&key(1)).await.unwrap();
    fx.run(1).await.unwrap();
    let second = fx.row(&key(1)).await.unwrap();
    assert_eq!(second.version, first.version);
    assert_eq!(second.msw_state_since, first.msw_state_since);
    assert_eq!(second.waiting_since, first.waiting_since);
    assert!(second.reconciled_at > first.reconciled_at);
    assert_eq!(fx.tracker.named_field_reads(), 2);
}

#[tokio::test]
async fn a_stub_and_a_foreign_number_make_no_field_read_and_hold_no_tracker_fields() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    let mut blocked = trusted(1);
    blocked.blocked_by = 2;
    fx.tracker.add_issue(blocked);
    fx.tracker.add_issue(untrusted(2));
    fx.tracker
        .put_field(&IssueNumber(2), state_field(), "queued");
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, true), dependency("other/repo", 5, true)],
    );
    fx.run(1).await.unwrap();
    assert_eq!(fx.tracker.named_field_reads(), 1, "the trusted row only");

    let foreign = ItemKey::new(project(), "other/repo", IssueNumber(5));
    fx.run(2).await.unwrap();
    fx.run_with(&fx.handler(), &foreign).await.unwrap();
    assert_eq!(fx.tracker.named_field_reads(), 1, "no read for either");
    for stub in [key(2), foreign] {
        let stored = fx.row(&stub).await.expect("the stub stays");
        assert_eq!(stored.item.row.depth, Depth::Stub);
        assert_eq!(tracker_columns(&fx, &stub).await, vec![None; 8], "{stub:?}");
    }
}

#[tokio::test]
async fn stored_field_values_survive_a_field_finding_on_a_later_read() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    fx.tracker.add_issue(trusted(1));
    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "planning");
    fx.tracker
        .put_field(&IssueNumber(1), short_title_field(), "Reads");
    fx.run(1).await.unwrap();
    let first = fx.row(&key(1)).await.unwrap();

    // A refusal of the field read classifies as `field_missing`, as a deleted field does.
    fx.tracker.fail_fields(
        &IssueNumber(1),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    let mut retitled = trusted(1);
    retitled.title = "Retitled".to_owned();
    fx.tracker.add_issue(retitled);
    fx.run(1).await.unwrap();

    let after = fx.row(&key(1)).await.unwrap();
    let tracker = after.item.row.tracker.as_ref().unwrap();
    assert_eq!(tracker.title, "Retitled", "the run still writes the row");
    assert_eq!(tracker.msw_state.as_deref(), Some("planning"));
    assert_eq!(tracker.short_title.as_deref(), Some("Reads"));
    assert_eq!(after.msw_state_since, first.msw_state_since);
    assert_eq!(fx.tracker.named_field_reads(), 2);
}

#[tokio::test]
async fn a_first_read_that_hits_a_field_finding_stores_null() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    fx.tracker.add_issue(trusted(1));
    fx.tracker
        .put_field(&IssueNumber(1), state_field(), "planning");
    fx.tracker.fail_fields(
        &IssueNumber(1),
        FieldError::Field(FieldFinding::FieldMissing),
    );
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.unwrap();
    let tracker = stored.item.row.tracker.unwrap();
    assert_eq!(tracker.msw_state, None);
    assert_eq!(tracker.short_title, None);
    assert_eq!(tracker.title, "Issue 1");
    assert_eq!(stored.msw_state_since, Some(stored.reconciled_at));
}

#[tokio::test]
async fn a_rate_limited_field_read_fails_throttled_with_its_wait() {
    let fx = Fixture::new().await;
    field_mode(&fx);
    fx.tracker.add_issue(trusted(1));
    fx.tracker.fail_fields(
        &IssueNumber(1),
        FieldError::Exhausted(Exhausted {
            endpoint: "GET /repos/o/r/issues/1/issue-field-values".to_owned(),
            attempts: 3,
            last: Failure::RateLimited {
                wait: Some(Duration::from_secs(75)),
            },
        }),
    );
    let failure = fx.run(1).await.unwrap_err();
    assert_eq!(failure.outcome, AttemptOutcomeKind::Throttled);
    assert_eq!(failure.retry_after, Some(Duration::from_secs(75)));
    assert_eq!(fx.count("item_dag_nodes").await, 0);
}

/// The pull row of pull request `number` on `branch` in [`REPO`], open and ready.
fn pull_row(number: u64, branch: &str) -> PullRow {
    let facts = PullFacts {
        title: format!("Pull {number}"),
        head_branch: branch.to_owned(),
        head_sha: COMMIT.to_owned(),
        state: PullState::Open,
        draft: false,
        requested_reviewers: Vec::new(),
        requested_teams: Vec::new(),
        approved_by: Vec::new(),
        changes_requested_by: Vec::new(),
        created_at: None,
        updated_at: None,
        merged_at: None,
        closed_at: None,
    };
    PullRow::new(PullKey::new(project(), REPO, PrNumber(number)), facts, None)
}

#[tokio::test]
async fn a_reconcile_links_pull_rows_and_its_demotion_clears_them() {
    let fx = Fixture::new().await;
    let (named, other) = (pull_row(40, "feat/12-x"), pull_row(41, "feat/13-x"));
    let mut tx = fx.dag.begin().await.expect("the test store answers");
    for row in [&named, &other] {
        tx.write_pull(PullWrite {
            key: row.key.clone(),
            row: PullRowWrite::Insert(row.clone()),
            expected: None,
            phase_since: Mark::Now,
            ready_at: Mark::Now,
        })
        .await
        .expect("the pull row is written");
    }
    tx.commit().await.expect("the test store answers");
    let pulls = |key: PullKey| {
        let dag = fx.dag.clone();
        async move {
            let mut tx = dag.begin().await.expect("the test store answers");
            let pull = tx.pull(&key).await.expect("the test store answers");
            tx.rollback().await.expect("the test store answers");
            pull.expect("the pull row stays")
        }
    };

    fx.tracker.add_issue(trusted(12));
    fx.run(12).await.unwrap();
    let linked = pulls(named.key.clone()).await;
    assert_eq!(linked.row.item, Some(key(12)));
    assert_eq!(
        linked.version,
        mintswarm_core::store::RowVersion::FIRST.next()
    );
    assert_eq!(pulls(other.key.clone()).await.row.item, None);

    fx.tracker.add_issue(untrusted(12));
    fx.run(12).await.unwrap();
    assert_eq!(fx.row(&key(12)).await, None, "the demoted row is deleted");
    let unlinked = pulls(named.key.clone()).await;
    assert_eq!(unlinked.row.item, None);
    assert_eq!(unlinked.row.head_item, Some(IssueNumber(12)));
    assert_eq!(unlinked.version, linked.version.next());
}

/// The `priority_read` job's status, payload and `xmin`, the last of which changes on every
/// write of the row; `None` when there is none.
async fn priority_read_row(fx: &Fixture) -> Option<(String, Value, String)> {
    fx.admin
        .query_opt(
            "SELECT status, payload::text, xmin::text FROM mintswarm.jobs \
             WHERE kind = 'JOB_KIND_PRIORITY_READ' AND coalesce_key = 'priority_read:p'",
            &[],
        )
        .await
        .expect("the test store answers")
        .map(|row| {
            (
                row.get(0),
                serde_json::from_str(row.get::<_, &str>(1)).expect("a JSON payload"),
                row.get(2),
            )
        })
}

/// Plans the project's `priority_read`, as the loader does for a project it serves.
async fn plan_reads(fx: &Fixture) {
    plan_priority_read(&fx.queue, &ProjectId(PROJECT.to_owned()))
        .await
        .expect("the priority_read is planned");
}

/// The keys of a payload.
fn payload_keys(payload: &Value) -> Vec<String> {
    payload
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_reconcile_marks_the_issue_on_the_projects_priority_read() {
    let fx = Fixture::new().await;
    plan_reads(&fx).await;
    fx.tracker.add_issue(trusted(1));
    let handler = fx.handler().with_priority_reads();
    fx.run_with(&handler, &key(1)).await.unwrap();
    let (status, payload, _) = priority_read_row(&fx).await.expect("a priority_read job");
    assert_eq!(status, "JOB_STATUS_OPEN");
    assert_eq!(payload_keys(&payload), ["issue:1"]);
    let scope: (Option<String>, Option<i64>, Option<i64>) = {
        let row = fx
            .admin
            .query_one(
                "SELECT project_id, issue, work_item_id FROM mintswarm.jobs \
                 WHERE kind = 'JOB_KIND_PRIORITY_READ'",
                &[],
            )
            .await
            .expect("the test store answers");
        (row.get(0), row.get(1), row.get(2))
    };
    assert_eq!(scope, (Some(PROJECT.to_owned()), None, None));

    // A close is marked too.
    fx.tracker.add_issue(closed(trusted(2)));
    fx.run_with(&handler, &key(2)).await.unwrap();
    let (_, payload, _) = priority_read_row(&fx).await.expect("a priority_read job");
    assert_eq!(payload_keys(&payload), ["issue:1", "issue:2"]);
}

#[tokio::test]
async fn a_mark_already_held_by_the_waiting_job_costs_no_write() {
    let fx = Fixture::new().await;
    plan_reads(&fx).await;
    fx.tracker.add_issue(trusted(1));
    let handler = fx.handler().with_priority_reads();
    fx.run_with(&handler, &key(1)).await.unwrap();
    let before = priority_read_row(&fx).await.expect("a priority_read job");

    fx.run_with(&handler, &key(1)).await.unwrap();
    let after = priority_read_row(&fx).await.expect("a priority_read job");
    assert_eq!(after, before, "the job's row is not written again");
}

#[tokio::test]
async fn a_leased_priority_read_takes_the_mark_again_for_its_next_run() {
    let fx = Fixture::new().await;
    plan_reads(&fx).await;
    fx.tracker.add_issue(trusted(1));
    let handler = fx.handler().with_priority_reads();
    fx.run_with(&handler, &key(1)).await.unwrap();
    let taken = fx.take(JobKind::PriorityRead).await;
    let (_, held, _) = priority_read_row(&fx).await.expect("a priority_read job");

    fx.run_with(&handler, &key(1)).await.unwrap();
    let (status, payload, _) = priority_read_row(&fx).await.expect("a priority_read job");
    assert_eq!(status, "JOB_STATUS_LEASED");
    assert_ne!(payload["issue:1"], held["issue:1"], "a new mark value");
    let rerun: bool = fx
        .admin
        .query_one(
            "SELECT rerun FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRIORITY_READ'",
            &[],
        )
        .await
        .expect("the test store answers")
        .get(0);
    assert!(rerun);
    drop(taken);
}

#[tokio::test]
async fn a_reconcile_with_no_planned_priority_read_inserts_none() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    let handler = fx.handler().with_priority_reads();
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(priority_read_row(&fx).await, None);
}

#[tokio::test]
async fn without_priority_reads_a_reconcile_marks_nothing() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    assert_eq!(priority_read_row(&fx).await, None);
}

fn item_changed(number: u64) -> (String, u64, Option<u64>) {
    (ITEM_CHANGED_KIND.to_owned(), number, None)
}

fn pull_changed(number: u64, item: Option<u64>) -> (String, u64, Option<u64>) {
    (PULL_CHANGED_KIND.to_owned(), number, item)
}

#[tokio::test]
async fn a_raised_item_version_appends_one_item_changed_for_it() {
    let fx = Fixture::new().await;
    let mut blocked = trusted(1);
    blocked.blocked_by = 1;
    fx.tracker.add_issue(blocked.clone());
    fx.tracker.set_dependencies(
        &IssueNumber(1),
        Direction::BlockedBy,
        vec![dependency(REPO, 2, true)],
    );
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.events().await,
        [item_changed(1), item_changed(2)],
        "the insert and the stub it created"
    );

    blocked.labels.push("extra".to_owned());
    fx.tracker.add_issue(blocked);
    fx.run(1).await.unwrap();
    assert_eq!(
        fx.events().await,
        [item_changed(1), item_changed(2), item_changed(1)]
    );
}

#[tokio::test]
async fn an_item_write_that_links_a_pull_appends_its_pull_changed() {
    let fx = Fixture::new().await;
    let named = pull_row(40, "feat/12-x");
    let mut tx = fx.dag.begin().await.expect("the test store answers");
    tx.write_pull(PullWrite {
        key: named.key.clone(),
        row: PullRowWrite::Insert(named),
        expected: None,
        phase_since: Mark::Now,
        ready_at: Mark::Now,
    })
    .await
    .expect("the pull row is written");
    tx.commit().await.expect("the test store answers");

    fx.tracker.add_issue(trusted(12));
    fx.run(12).await.unwrap();
    assert_eq!(
        fx.events().await,
        [item_changed(12), pull_changed(40, Some(12))]
    );

    fx.tracker.add_issue(untrusted(12));
    fx.run(12).await.unwrap();
    assert_eq!(
        fx.events().await,
        [
            item_changed(12),
            pull_changed(40, Some(12)),
            pull_changed(40, None)
        ],
        "the deleted row gets no event, and its unlinked pull one"
    );
}

#[tokio::test]
async fn an_unchanged_reconcile_appends_no_event() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    let before = fx.events().await;
    assert_eq!(before, [item_changed(1)]);
    fx.run(1).await.unwrap();
    assert_eq!(fx.events().await, before);

    // An untrusted issue no row points at writes nothing, and appends nothing.
    fx.tracker.add_issue(untrusted(3));
    fx.run(3).await.unwrap();
    assert_eq!(fx.events().await, before);
}

/// `issue` with `body`.
fn with_body(issue: Issue, body: &str) -> Issue {
    Issue {
        body: body.to_owned(),
        ..issue
    }
}

#[tokio::test]
async fn a_source_line_records_its_pair_and_no_other_reference() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(with_body(
        trusted(1),
        "Seen beside up/stream#1 and else/where#4.\n\nSource: up/stream#2\n\nLike up/stream#3.",
    ));
    fx.run_with(&fx.sourced_handler(), &key(1)).await.unwrap();
    assert_eq!(fx.row(&key(1)).await.unwrap().item.row.depth, Depth::Full);
    assert_eq!(fx.sources().await, [(1, UPSTREAM.to_owned(), 2)]);
}

#[tokio::test]
async fn a_sole_reference_records_its_pair_and_two_record_none() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), "Follows up/stream#5 closely."));
    fx.tracker.add_issue(with_body(
        trusted(2),
        "Follows up/stream#5, and up/stream#6 too.",
    ));
    fx.tracker.add_issue(with_body(
        trusted(3),
        "Follows up/stream#5 and else/where#6.",
    ));
    let handler = fx.sourced_handler();
    for issue in [1, 2, 3] {
        fx.run_with(&handler, &key(issue)).await.unwrap();
    }
    assert_eq!(fx.sources().await, [(1, UPSTREAM.to_owned(), 5)]);
}

#[tokio::test]
async fn a_source_of_another_target_or_a_non_source_records_nothing() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), "Source: else/where#5\n"));
    fx.tracker
        .add_issue(with_body(trusted(2), "Follows else/where#5."));
    fx.tracker
        .add_issue(with_body(trusted(3), "Source: some/repo#5\n"));
    fx.tracker
        .add_issue(with_body(trusted(4), "Follows some/repo#5."));
    let handler = fx.sourced_handler();
    for issue in [1, 2, 3, 4] {
        fx.run_with(&handler, &key(issue)).await.unwrap();
        assert!(fx.row(&key(issue)).await.is_some());
    }
    assert!(fx.sources().await.is_empty());
}

#[tokio::test]
async fn reconciling_the_same_body_again_adds_no_row() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), "Source: `up/stream#2`\n"));
    let handler = fx.sourced_handler();
    fx.run_with(&handler, &key(1)).await.unwrap();
    let version = fx.row(&key(1)).await.unwrap().version;
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(fx.sources().await, [(1, UPSTREAM.to_owned(), 2)]);
    assert_eq!(fx.count("item_sources").await, 1);
    // The pair raises no version.
    assert_eq!(fx.row(&key(1)).await.unwrap().version, version);
}

#[tokio::test]
async fn a_later_body_without_the_reference_keeps_the_pair() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), "Follows up/stream#2."));
    let handler = fx.sourced_handler();
    fx.run_with(&handler, &key(1)).await.unwrap();
    fx.tracker.add_issue(with_body(
        Issue {
            title: "Retitled".to_owned(),
            ..trusted(1)
        },
        &format!("Follows {DROP_MARKER}."),
    ));
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(
        fx.row(&key(1))
            .await
            .unwrap()
            .item
            .row
            .tracker
            .unwrap()
            .title,
        "Retitled"
    );
    assert_eq!(fx.sources().await, [(1, UPSTREAM.to_owned(), 2)]);
}

#[tokio::test]
async fn an_untrusted_body_records_nothing() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(untrusted(1), "Source: up/stream#2\n"));
    fx.run_with(&fx.sourced_handler(), &key(1)).await.unwrap();
    assert_eq!(fx.row(&key(1)).await, None);
    assert!(fx.sources().await.is_empty());
}

impl Fixture {
    /// How many body rewrite jobs the queue holds.
    async fn rewrite_jobs(&self) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EFFECT' \
                 AND payload->>'action' = 'neutralise_body'",
                &[],
            )
            .await
            .expect("the test store answers")
            .get(0)
    }

    /// Runs every ready `effect` job with the `effect` handler over the fake tracker, as the
    /// project's tracking tracker, and completes each; gives how many ran.
    async fn run_effects(&self) -> usize {
        let key = TrackerKey::new("o--r").expect("a tracker key");
        let projects = Served::default();
        projects.set(
            &project(),
            EffectProject {
                trackers: Arc::new(TrackerHandles::new([(
                    key.clone(),
                    TrackerRole::Tracking,
                    Some(Arc::clone(&self.tracker)),
                )])),
                tracker_key: key,
                state: None,
            },
        );
        let handler = EffectHandler::shared(self.queue.clone(), projects);
        let mut ran = 0;
        while self.rewrite_jobs().await > 0 {
            let taken = self.take(JobKind::Effect).await;
            let done = handler
                .run(taken.job)
                .await
                .map_err(|failed| failed.failure)
                .expect("the effect job succeeds");
            self.complete(taken.fence, done).await;
            ran += 1;
            assert!(ran < 5, "the effect jobs never end");
        }
        ran
    }

    /// The body rewrites the fake recorded.
    fn rewrites(&self) -> Vec<String> {
        self.tracker
            .writes()
            .into_iter()
            .filter_map(|write| match write {
                FakeWrite::RewriteIssueBody { body, .. } => Some(body),
                _ => None,
            })
            .collect()
    }
}

/// The findings of `text` on the issue surface of [`REPO`] with [`UPSTREAM`] and [`ELSEWHERE`]
/// as sources.
fn source_findings(text: &str) -> Vec<source_ref::Finding> {
    let locator = |text: &str| RepoLocator::parse(text).expect("a locator");
    let refs = SourceRefs::new(
        [UPSTREAM, ELSEWHERE]
            .into_iter()
            .map(|source| SourceRepo {
                locator: locator(source),
                forks: Vec::new(),
            })
            .collect(),
    );
    source_ref::find(text, source_ref::Surface::IssueText, &locator(REPO), &refs)
}

#[tokio::test]
async fn a_raw_reference_is_rewritten_once() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), "Follows up/stream#5 closely."));
    let handler = fx.sourced_handler();
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(fx.rewrite_jobs().await, 1);
    assert_eq!(fx.run_effects().await, 1);
    let rewrites = fx.rewrites();
    assert_eq!(rewrites.len(), 1, "{rewrites:?}");
    let body = &rewrites[0];
    assert!(body.contains(DROP_MARKER), "{body:?}");
    assert!(source_findings(body).is_empty(), "{body:?}");
    assert!(!body.contains("Source:"), "{body:?}");

    // The write raises another reconcile, which finds nothing to rewrite.
    fx.run_with(&handler, &key(1)).await.unwrap();
    assert_eq!(fx.rewrite_jobs().await, 0);
    assert_eq!(fx.rewrites().len(), 1);
    assert_eq!(fx.sources().await, [(1, UPSTREAM.to_owned(), 5)]);
}

#[tokio::test]
async fn two_references_are_rewritten_and_record_no_pair() {
    let fx = Fixture::new().await;
    fx.tracker.add_issue(with_body(
        trusted(2),
        "Follows up/stream#5, and up/stream#6 too.",
    ));
    let handler = fx.sourced_handler();
    fx.run_with(&handler, &key(2)).await.unwrap();
    assert_eq!(fx.run_effects().await, 1);
    let rewrites = fx.rewrites();
    assert_eq!(rewrites.len(), 1, "{rewrites:?}");
    assert!(!rewrites[0].contains("Source:"), "{rewrites:?}");
    assert!(source_findings(&rewrites[0]).is_empty(), "{rewrites:?}");
    fx.run_with(&handler, &key(2)).await.unwrap();
    assert_eq!(fx.rewrite_jobs().await, 0);
    assert!(fx.sources().await.is_empty());
}

#[tokio::test]
async fn an_already_neutralised_body_gets_no_write() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), &format!("Follows {DROP_MARKER}.")));
    fx.tracker
        .add_issue(with_body(trusted(2), "No source here, only o/r#4."));
    let handler = fx.sourced_handler();
    for issue in [1, 2] {
        fx.run_with(&handler, &key(issue)).await.unwrap();
    }
    assert_eq!(fx.rewrite_jobs().await, 0);
    assert_eq!(fx.rewrites(), Vec::<String>::new());
}

#[tokio::test]
async fn a_handler_without_sources_plans_no_rewrite() {
    let fx = Fixture::new().await;
    fx.tracker
        .add_issue(with_body(trusted(1), "Follows up/stream#5 closely."));
    fx.run(1).await.unwrap();
    assert!(fx.row(&key(1)).await.is_some());
    assert_eq!(fx.rewrite_jobs().await, 0);
}

#[tokio::test]
async fn an_oversized_rewrite_is_not_planned() {
    let fx = Fixture::new().await;
    let body = vec!["up/stream#5"; 5_000].join(" ");
    assert!(body.chars().count() < 65_536);
    fx.tracker.add_issue(with_body(trusted(1), &body));
    fx.run_with(&fx.sourced_handler(), &key(1)).await.unwrap();
    assert_eq!(fx.row(&key(1)).await.unwrap().item.row.depth, Depth::Full);
    assert_eq!(fx.rewrite_jobs().await, 0);
}

/// The settings whose shared kinds map `Task`, classifying by tracker: [`REPO`]'s mapping maps
/// `Task` when `repo_maps_task`, and [`ELSEWHERE`]'s when it does not.
fn by_tracker(repo_maps_task: bool) -> AdmissionSettings {
    let task = || Kinds::issue_types([(IssueType::Implementation, "Task".to_owned())]);
    let none = || Kinds::issue_types([]);
    let (repo, elsewhere) = if repo_maps_task {
        (task(), none())
    } else {
        (none(), task())
    };
    let entry = |locator: &str, kinds: Kinds| TrackerKinds {
        host: Host::Github,
        locator: locator.to_owned(),
        kinds,
    };
    AdmissionSettings {
        item_kinds: ItemKinds::ByTracker(vec![entry(REPO, repo), entry(ELSEWHERE, elsewhere)]),
        ..settings(task())
    }
}

#[tokio::test]
async fn admission_follows_the_item_s_tracker_mapping() {
    let fx = Fixture::new().await;
    fx.admission.set(&project(), by_tracker(false));
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.expect("a row");
    let row = &stored.item.row;
    assert_eq!(row.issue_type.as_deref(), Some("Task"));
    assert_eq!(row.kind, None, "the item's tracker maps no Task");
    assert!(!row.admissible);
    assert!(!row.admitted);
    assert!(fx.replans().await.is_empty());

    let fx = Fixture::new().await;
    fx.admission.set(&project(), by_tracker(true));
    fx.tracker.add_issue(trusted(1));
    fx.run(1).await.unwrap();
    let stored = fx.row(&key(1)).await.expect("a row");
    let row = &stored.item.row;
    assert_eq!(row.kind, Some(NodeKind::Implementation));
    assert!(row.admissible);
    assert_eq!(
        fx.replans().await,
        [(
            "replan:p:o/r#1".to_owned(),
            causes([ReplanCause::Admissible])
        )]
    );
}
