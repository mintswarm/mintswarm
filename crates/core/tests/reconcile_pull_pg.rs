//! The `reconcile_pull` handler against Postgres: the pull row it writes from a [`FakeTracker`],
//! its link to the full row its head branch names, its stamps, its deletion of a pull request
//! the tracker does not find, a rate-limited read, the re-opening of an exhausted job, the
//! `plane.pull_changed` event a write that raised the row's version appends, and the review
//! request jobs it opens and ends.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::executor::reconcile::TrackerReads;
use mintswarm_core::executor::reconcile::pull::{PullReads, ReconcilePull, reconcile_pull_job};
use mintswarm_core::executor::{Done, PlaneJobHandler};
use mintswarm_core::item_dag::{
    ItemDag, ItemWrite, LockedItems, PgItemDag, StoredPull, TrackedItems,
};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::queue::PENDING_RETRY;
use mintswarm_core::testing::item_dag::{self as spec, PROJECT, full_row};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::FakeTracker;
use mintswarm_core::tracker::{ReadFailure, ReadFailureKind};
use mintswarm_core::watch::{
    AdmissionSettings, PULL_CHANGED_KIND, ProjectActions, ProjectAdmission,
};
use mintswarm_domain::engine::DeletionReason;
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::interaction::{EndingRule, Extent};
use mintswarm_domain::item_dag::RowWrite;
use mintswarm_domain::item_dag::pull::{PullKey, PullPhase, PullState};
use mintswarm_domain::queue::RetryClass;
use mintswarm_domain::tracker::{
    ChangedFile, Kinds, Login, PullDetail, RepoRole, RequestedReviewers, Review,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Coalesced, Holder, JobQueue, LoggedOutcome, RetrySettings, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use mintswarm_proto::watch::v1::{WatchEvent, watch_event};
use prost::Message;
use serde_json::Value;
use tokio_postgres::{Client, NoTls};

/// The project's tracker repository, as `testing::item_dag` keys its rows.
const REPO: &str = "o/r";
/// A code repository of the project other than the tracker's.
const CODE: &str = "o/code";
const BEE: &str = "mintswarm-dev-bee[bot]";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const HEAD: &str = "89abcdef0123456789abcdef0123456789abcdef";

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

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn pull_key(repository: &str, number: u64) -> PullKey {
    PullKey::new(project(), repository, PrNumber(number))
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

/// Open pull request `number` on `branch`, not a draft.
fn pull(number: u64, branch: &str) -> PullDetail {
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
        author: Some(login("alice")),
        body: String::new(),
        created_at: "2027-01-15T08:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: Some("2027-01-15T09:00:00Z".to_owned()),
        closed_at: None,
    }
}

fn review(id: u64, author: &str, state: &str) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: Some("2027-01-15T10:00:00Z".to_owned()),
        commit: Some(RevId(HEAD.to_owned())),
        url: String::new(),
        author_is_bot: author.ends_with("[bot]"),
        body: String::new(),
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

/// A migrated database holding project [`PROJECT`], the queue and DAG on it, a fake tracker,
/// and the project's loaded settings.
struct Fixture {
    _db: TestDatabase,
    admin: Client,
    queue: PgJobQueue,
    dag: PgItemDag,
    tracker: Arc<FakeTracker>,
    admission: ProjectAdmission,
}

impl Fixture {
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
        let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
            .max_size(8)
            .wait_timeout(Some(Duration::from_secs(5)))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        let admission = ProjectAdmission::default();
        admission.set(&project(), settings());
        admission.record_verdict(&project(), ProbeVerdict::Passed);
        Self {
            _db: db,
            admin,
            queue: PgJobQueue::new(pool.clone()),
            dag: PgItemDag::new(pool),
            tracker: Arc::new(FakeTracker::new(login(BEE))),
            admission,
        }
    }

    /// The handler over `reads`.
    fn handler_with<R: PullReads + 'static>(&self, reads: R) -> ReconcilePull<R> {
        ReconcilePull::new(
            self.queue.clone(),
            Arc::new(reads),
            self.admission.clone(),
            HashMap::from([(project(), "O/R".to_owned())]),
        )
    }

    /// The handler over `tracker`.
    fn handler_on(&self, tracker: &Arc<FakeTracker>) -> ReconcilePull<TrackerReads<FakeTracker>> {
        self.handler_with(TrackerReads::new(Arc::clone(tracker)))
    }

    fn handler(&self) -> ReconcilePull<TrackerReads<FakeTracker>> {
        self.handler_on(&self.tracker)
    }

    /// Writes a full row of tracker issue `issue`.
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

    async fn plan(&self, key: &PullKey) -> Coalesced {
        self.queue
            .coalesce(reconcile_pull_job(key, 0))
            .await
            .expect("the test store answers")
    }

    async fn take(&self) -> Taken {
        let filter = TakeFilter {
            executor: Executor::Plane,
            runner: None,
            kinds: Some(vec![Kind::Job(JobKind::ReconcilePull)]),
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
        assert_eq!(taken.len(), 1, "one ready reconcile_pull job");
        taken.remove(0)
    }

    /// Plans, takes and runs the `reconcile_pull` job of `key` under `handler`, then completes
    /// it on success and deletes it on failure.
    async fn run_with<R: PullReads + 'static>(
        &self,
        handler: &ReconcilePull<R>,
        key: &PullKey,
    ) -> Result<Done, AttemptFailure> {
        // The kept clock moves on between runs.
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.plan(key).await;
        let taken = self.take().await;
        let id = taken.job.id.clone();
        let result = handler
            .run(taken.job)
            .await
            .map_err(|failed| failed.failure);
        match &result {
            Ok(done) => {
                self.queue
                    .complete(
                        taken.fence,
                        LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                        done.usage.clone(),
                        done.successors.clone(),
                        None,
                    )
                    .await
                    .expect("the test store answers");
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

    async fn run(&self, key: &PullKey) -> Result<Done, AttemptFailure> {
        self.run_with(&self.handler(), key).await
    }

    async fn pull_row(&self, key: &PullKey) -> Option<StoredPull> {
        let mut tx = self.dag.begin().await.expect("the test store answers");
        let pull = tx.pull(key).await.expect("the test store answers");
        tx.rollback().await.expect("the test store answers");
        pull
    }

    async fn stored(&self, key: &PullKey) -> StoredPull {
        self.pull_row(key).await.expect("the pull row is written")
    }

    /// Every event in the watch log, in log order, as its kind, its subject's repository and
    /// number, and the linked item its `plane.pull_changed` body names.
    async fn events(&self) -> Vec<(String, String, u64, Option<(String, u64)>)> {
        self.admin
            .query("SELECT envelope FROM mintswarm.watch_log ORDER BY id", &[])
            .await
            .expect("the test store answers")
            .iter()
            .map(|row| {
                let event =
                    WatchEvent::decode(row.get::<_, &[u8]>(0)).expect("a stored envelope decodes");
                let subject = event.subject.clone().unwrap_or_default();
                let item = match event.body {
                    Some(watch_event::Body::PlanePullChanged(body)) => {
                        body.item.map(|item| (item.repository, item.number))
                    }
                    _ => None,
                };
                (event.kind, subject.repository, subject.number, item)
            })
            .collect()
    }
}

#[tokio::test]
async fn an_open_pull_naming_a_full_row_is_linked_with_its_latest_reviews() {
    let fx = Fixture::new().await;
    fx.full(12).await;
    let pr = PrNumber(40);
    fx.tracker.add_pull(pull(40, "feat/12-x"));
    fx.tracker.set_reviews(
        &pr,
        vec![
            review(1, "alice", "APPROVED"),
            review(2, "alice", "CHANGES_REQUESTED"),
            review(3, "bob", "CHANGES_REQUESTED"),
            review(4, "bob", "DISMISSED"),
            review(5, "carol", "APPROVED"),
            review(6, "carol", "COMMENTED"),
            review(7, BEE, "APPROVED"),
        ],
    );
    let key = pull_key(CODE, 40);
    fx.run(&key).await.expect("the run succeeds");

    let stored = fx.stored(&key).await;
    let row = &stored.row;
    // The link names the tracker repository's row, whatever the pull's code repository.
    assert_eq!(row.item, Some(spec::key(12)));
    assert_eq!(row.head_item, Some(IssueNumber(12)));
    assert_eq!(row.facts.approved_by, vec![login("carol")]);
    assert_eq!(row.facts.changes_requested_by, vec![login("alice")]);
    assert_eq!(row.facts.state, PullState::Open);
    assert_eq!(row.facts.head_sha, HEAD);
    assert_eq!(row.phase, PullPhase::ChangesRequested);
    assert_eq!(stored.phase_since, stored.reconciled_at);
    assert_eq!(stored.ready_at, Some(stored.reconciled_at));
    let jobs: i64 = fx
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind <> 'JOB_KIND_RECONCILE_PULL'",
            &[],
        )
        .await
        .expect("the test store answers")
        .get(0);
    assert_eq!(jobs, 0, "a reconcile_pull plans no job");
}

#[tokio::test]
async fn a_pull_naming_no_full_row_is_stored_unlinked_with_its_head_item() {
    let fx = Fixture::new().await;
    fx.tracker.add_pull(pull(41, "feat/12-x"));
    fx.tracker.add_pull(pull(42, "desing/frontend"));
    let named = pull_key(REPO, 41);
    let unnamed = pull_key(REPO, 42);
    fx.run(&named).await.expect("the run succeeds");
    fx.run(&unnamed).await.expect("the run succeeds");
    let named = fx.stored(&named).await;
    assert_eq!(named.row.head_item, Some(IssueNumber(12)));
    assert_eq!(named.row.item, None);
    let unnamed = fx.stored(&unnamed).await;
    assert_eq!(unnamed.row.head_item, None);
    assert_eq!(unnamed.row.item, None);
    let head_item: Option<i64> = fx
        .admin
        .query_one(
            "SELECT head_item FROM mintswarm.item_dag_pulls WHERE number = 42",
            &[],
        )
        .await
        .expect("the test store answers")
        .get(0);
    assert_eq!(head_item, None);
}

#[tokio::test]
async fn phase_since_moves_only_with_the_phase_and_ready_at_is_stamped_once() {
    let fx = Fixture::new().await;
    let key = pull_key(REPO, 43);
    let draft = PullDetail {
        draft: true,
        ..pull(43, "feat/12-x")
    };
    fx.tracker.add_pull(draft.clone());
    fx.run(&key).await.expect("the draft run");
    let first = fx.stored(&key).await;
    assert_eq!(first.row.phase, PullPhase::Draft);
    assert_eq!(first.ready_at, None, "a draft is not ready");

    fx.tracker.add_pull(pull(43, "feat/12-x"));
    fx.run(&key).await.expect("the ready run");
    let ready = fx.stored(&key).await;
    assert_eq!(ready.row.phase, PullPhase::Ready);
    assert!(ready.phase_since > first.phase_since);
    assert_eq!(ready.ready_at, Some(ready.reconciled_at));

    fx.tracker.add_pull(PullDetail {
        title: "Retitled".to_owned(),
        ..pull(43, "feat/12-x")
    });
    fx.run(&key).await.expect("the retitled run");
    let retitled = fx.stored(&key).await;
    assert_eq!(retitled.row.facts.title, "Retitled");
    assert_eq!(retitled.version, ready.version.next());
    assert_eq!(retitled.phase_since, ready.phase_since);
    assert_eq!(retitled.ready_at, ready.ready_at);

    fx.run(&key).await.expect("the unchanged run");
    let unchanged = fx.stored(&key).await;
    assert_eq!(unchanged.version, retitled.version);
    assert!(unchanged.reconciled_at > retitled.reconciled_at);

    fx.tracker
        .set_reviews(&PrNumber(43), vec![review(1, "carol", "APPROVED")]);
    fx.run(&key).await.expect("the approved run");
    let approved = fx.stored(&key).await;
    assert_eq!(approved.row.phase, PullPhase::Approved);
    assert!(approved.phase_since > retitled.phase_since);
    assert_eq!(approved.ready_at, ready.ready_at);

    fx.tracker.add_pull(PullDetail {
        title: "Retitled".to_owned(),
        ..draft
    });
    fx.run(&key).await.expect("the draft again");
    let again = fx.stored(&key).await;
    assert_eq!(again.row.phase, PullPhase::Draft);
    assert!(again.phase_since > approved.phase_since);
    assert_eq!(again.ready_at, ready.ready_at, "ready_at is never moved");
}

#[tokio::test]
async fn a_pull_not_found_deletes_its_row() {
    let fx = Fixture::new().await;
    let key = pull_key(REPO, 44);
    fx.tracker.add_pull(pull(44, "feat/12-x"));
    fx.run(&key).await.expect("the first run");
    assert!(fx.pull_row(&key).await.is_some());
    let empty = Arc::new(FakeTracker::new(login(BEE)));
    let handler = fx.handler_on(&empty);
    fx.run_with(&handler, &key)
        .await
        .expect("a pull request not found is a success");
    assert_eq!(fx.pull_row(&key).await, None);
    fx.run_with(&handler, &key)
        .await
        .expect("a pull request with no row is a success");
}

/// Pull reads that each hit a rate limit with the host's wait.
struct Limited;

#[derive(Debug)]
struct LimitedError;

impl std::fmt::Display for LimitedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("rate limited")
    }
}

impl std::error::Error for LimitedError {}

impl ReadFailure for LimitedError {
    fn read_failure(&self) -> ReadFailureKind {
        ReadFailureKind::RateLimited {
            retry_after: Some(Duration::from_secs(90)),
        }
    }

    fn may_clear(&self) -> bool {
        true
    }
}

impl PullReads for Limited {
    type Error = LimitedError;

    async fn read_pull(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _pr: PrNumber,
    ) -> Result<PullDetail, LimitedError> {
        Err(LimitedError)
    }

    async fn read_reviews(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _pr: PrNumber,
    ) -> Result<Vec<Review>, LimitedError> {
        Err(LimitedError)
    }

    async fn read_requested_reviewers(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _pr: PrNumber,
    ) -> Result<RequestedReviewers, LimitedError> {
        Err(LimitedError)
    }

    async fn read_branch_head(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _branch: BranchName,
    ) -> Result<RevId, LimitedError> {
        Err(LimitedError)
    }

    async fn read_codeowners(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _rev: RevId,
    ) -> Result<Option<CodeOwnersFile>, LimitedError> {
        Err(LimitedError)
    }

    async fn read_changed_files(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _pr: PrNumber,
    ) -> Result<Vec<ChangedFile>, LimitedError> {
        Err(LimitedError)
    }

    async fn read_permission(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _login: Login,
    ) -> Result<RepoRole, LimitedError> {
        Err(LimitedError)
    }

    async fn read_team_members(
        &self,
        _repository: &str,
        _settings: &AdmissionSettings,
        _slug: &str,
    ) -> Result<Vec<Login>, LimitedError> {
        Err(LimitedError)
    }
}

#[tokio::test]
async fn a_rate_limited_read_fails_throttled_with_retry_after() {
    let fx = Fixture::new().await;
    let key = pull_key(REPO, 45);
    let failed = fx
        .run_with(&fx.handler_with(Limited), &key)
        .await
        .expect_err("a rate limit fails the attempt");
    assert_eq!(failed.outcome, AttemptOutcomeKind::Throttled);
    assert_eq!(failed.retry_after, Some(Duration::from_secs(90)));
    assert_eq!(fx.pull_row(&key).await, None);
}

#[tokio::test]
async fn a_reconcile_pull_names_no_issue_for_its_failure_facts() {
    let fx = Fixture::new().await;
    fx.plan(&pull_key(REPO, 47)).await;
    let taken = fx.take().await;
    assert!(mintswarm_core::facts::plane::job_issue(&taken.job).is_some());
    assert_eq!(fx.handler_with(Limited).fact_issue(&taken.job), None);
}

#[tokio::test]
async fn an_exhausted_reconcile_pull_reopens_after_pending_retry() {
    let fx = Fixture::new().await;
    let handler = fx.handler();
    assert_eq!(handler.reopen_exhausted(), Some(PENDING_RETRY));
    let planned = fx.plan(&pull_key(REPO, 46)).await;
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
        let taken = fx.take().await;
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
        .repeat_exhausted_kind(Kind::Job(JobKind::ReconcilePull), retries, PENDING_RETRY)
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
        .expect("the reconcile_pull is there");
    assert_eq!(row.get::<_, i32>(0), 0);
    let wait: f64 = row.get(1);
    let pending = PENDING_RETRY.as_secs_f64();
    assert!(wait >= pending - 5.0 && wait <= pending + 5.0, "{wait}");
}

#[tokio::test]
async fn a_raised_pull_version_appends_one_pull_changed_naming_its_item() {
    let fx = Fixture::new().await;
    fx.full(12).await;
    fx.tracker.add_pull(pull(40, "feat/12-x"));
    fx.tracker.add_pull(pull(41, "desing/frontend"));
    let linked = pull_key(CODE, 40);
    let unlinked = pull_key(CODE, 41);
    fx.run(&linked).await.expect("the run succeeds");
    assert_eq!(
        fx.events().await,
        [(
            PULL_CHANGED_KIND.to_owned(),
            CODE.to_owned(),
            40,
            Some((REPO.to_owned(), 12))
        )]
    );
    fx.run(&unlinked).await.expect("the run succeeds");
    let events = fx.events().await;
    assert_eq!(events.len(), 2);
    assert_eq!(
        events[1],
        (PULL_CHANGED_KIND.to_owned(), CODE.to_owned(), 41, None),
        "a pull naming no full row has an unset item"
    );

    fx.tracker.add_pull(PullDetail {
        title: "Retitled".to_owned(),
        ..pull(40, "feat/12-x")
    });
    fx.run(&linked).await.expect("the retitled run");
    let events = fx.events().await;
    assert_eq!(events.len(), 3);
    assert_eq!(events[2], events[0], "the update appends one more");
}

#[tokio::test]
async fn an_unchanged_or_deleted_pull_appends_no_event() {
    let fx = Fixture::new().await;
    let key = pull_key(REPO, 44);
    fx.tracker.add_pull(pull(44, "feat/12-x"));
    fx.run(&key).await.expect("the first run");
    assert_eq!(fx.events().await.len(), 1);
    fx.run(&key).await.expect("the unchanged run");
    assert_eq!(fx.events().await.len(), 1, "a stamp appends nothing");

    let empty = Arc::new(FakeTracker::new(login(BEE)));
    let handler = fx.handler_on(&empty);
    fx.run_with(&handler, &key).await.expect("the deletion");
    assert_eq!(fx.pull_row(&key).await, None);
    fx.run_with(&handler, &key).await.expect("the absent run");
    assert_eq!(fx.events().await.len(), 1, "a deletion appends nothing");
}

/// The team a review is requested from in these tests, and its name as a review request keeps
/// it: the code repository's owner and the slug.
const TEAM: &str = "core";
const TEAM_NAME: &str = "o/core";

fn requested(users: &[&str], teams: &[&str], bots: &[&str]) -> RequestedReviewers {
    RequestedReviewers {
        users: users.iter().map(|user| login(user)).collect(),
        teams: teams.iter().map(|team| (*team).to_owned()).collect(),
        bots: bots.iter().map(|bot| login(bot)).collect(),
    }
}

/// A submitted review with a URL and a body.
fn verdict_review(id: u64, author: &str, state: &str) -> Review {
    Review {
        url: format!("https://github.com/{CODE}/pull/50#pullrequestreview-{id}"),
        body: format!("review {id}"),
        ..review(id, author, state)
    }
}

/// One review request job, as the queue holds it.
#[derive(Debug, PartialEq, Eq)]
struct RequestJob {
    id: i64,
    key: String,
    no_work_item: bool,
}

/// One review request record, with its ending once its job is gone.
#[derive(Debug, PartialEq)]
struct RequestRecord {
    id: String,
    job: i64,
    issue: Option<i64>,
    repository: Option<String>,
    pull: Option<i64>,
    subject: Value,
    ending: Option<String>,
    outcome: Option<String>,
    reason: Option<String>,
    login: Option<String>,
    client: Option<String>,
    source_url: Option<String>,
    answer: Option<Value>,
}

impl Fixture {
    /// The review request jobs, in order.
    async fn request_jobs(&self) -> Vec<RequestJob> {
        self.admin
            .query(
                "SELECT id, coalesce_key, work_item_id IS NULL FROM mintswarm.jobs \
                 WHERE kind = 'INTERACTION_KIND_REVIEW_REQUEST' ORDER BY id",
                &[],
            )
            .await
            .expect("the test store answers")
            .iter()
            .map(|row| RequestJob {
                id: row.get(0),
                key: row.get(1),
                no_work_item: row.get(2),
            })
            .collect()
    }

    /// The review request records, in the order of their jobs.
    async fn request_records(&self) -> Vec<RequestRecord> {
        self.admin
            .query(
                "SELECT i.interaction_id::text, i.job_id, i.issue, i.repository, i.pull, \
                 i.subject::text, o.ending, o.outcome, o.reason, o.login, o.client, \
                 o.source_url, o.answer::text \
                 FROM mintswarm.interactions i \
                 LEFT JOIN mintswarm.interaction_outcomes o \
                 ON o.interaction_id = i.interaction_id \
                 WHERE i.kind = 'INTERACTION_KIND_REVIEW_REQUEST' ORDER BY i.job_id",
                &[],
            )
            .await
            .expect("the test store answers")
            .iter()
            .map(|row| RequestRecord {
                id: row.get(0),
                job: row.get(1),
                issue: row.get(2),
                repository: row.get(3),
                pull: row.get(4),
                subject: serde_json::from_str(row.get(5)).expect("a stored subject is JSON"),
                ending: row.get(6),
                outcome: row.get(7),
                reason: row.get(8),
                login: row.get(9),
                client: row.get(10),
                source_url: row.get(11),
                answer: row
                    .get::<_, Option<&str>>(12)
                    .map(|answer| serde_json::from_str(answer).expect("a stored answer is JSON")),
            })
            .collect()
    }

    /// The one record of `reviewer`'s review request opened last.
    async fn record_of(&self, reviewer: &str) -> RequestRecord {
        let mut records = self.request_records().await;
        let index = records
            .iter()
            .rposition(|record| record.subject["reviewer"] == reviewer)
            .unwrap_or_else(|| panic!("a record of {reviewer}"));
        records.swap_remove(index)
    }
}

/// The review requests usage of a run.
fn request_usage(done: &Done) -> Value {
    done.usage["review_requests"].clone()
}

#[tokio::test]
async fn two_people_and_a_team_open_three_review_requests_once() {
    for branch in ["desing/frontend", "feat/12-x"] {
        let fx = Fixture::new().await;
        fx.full(12).await;
        let pr = PrNumber(50);
        fx.tracker.add_pull(pull(50, branch));
        fx.tracker
            .set_reviews(&pr, vec![verdict_review(1, "Ada", "COMMENTED")]);
        fx.tracker
            .set_requested_reviewers(&pr, requested(&["Ada", "grace"], &[TEAM], &[]));
        let key = pull_key(CODE, 50);
        let done = fx.run(&key).await.expect("the run succeeds");
        assert_eq!(
            request_usage(&done),
            serde_json::json!({"opened": 3, "observed": 0, "withdrawn": 0}),
            "{branch}"
        );
        let jobs = fx.request_jobs().await;
        let keys: Vec<&str> = jobs.iter().map(|job| job.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "review_request:o/code#50:ada",
                "review_request:o/code#50:grace",
                "review_request:o/code#50:o/core",
            ],
            "{branch}"
        );
        assert!(
            jobs.iter().all(|job| job.no_work_item),
            "{branch}: {jobs:?}"
        );
        let records = fx.request_records().await;
        assert_eq!(records.len(), 3, "{branch}");
        for (record, job) in records.iter().zip(&jobs) {
            assert_eq!(record.job, job.id);
            assert_eq!(record.issue, None);
            assert_eq!(record.repository.as_deref(), Some(CODE));
            assert_eq!(record.pull, Some(50));
            assert_eq!(record.ending, None);
        }
        assert_eq!(
            records[0].subject,
            serde_json::json!({"reviewer": "ada", "known_reviews": [1]})
        );
        assert_eq!(
            records[1].subject,
            serde_json::json!({"reviewer": "grace", "known_reviews": []})
        );
        assert_eq!(
            records[2].subject,
            serde_json::json!({"reviewer": TEAM_NAME, "known_reviews": [1]})
        );

        let again = fx.run(&key).await.expect("the second run succeeds");
        assert_eq!(
            request_usage(&again),
            serde_json::json!({"opened": 0, "observed": 0, "withdrawn": 0})
        );
        assert_eq!(fx.request_jobs().await, jobs, "{branch}");
        assert_eq!(fx.request_records().await, records, "{branch}");
    }
}

#[tokio::test]
async fn a_bot_request_opens_no_review_request() {
    let fx = Fixture::new().await;
    let pr = PrNumber(50);
    fx.tracker.add_pull(pull(50, "feat/12-x"));
    fx.tracker
        .set_requested_reviewers(&pr, requested(&[BEE], &[], &[BEE]));
    fx.run(&pull_key(CODE, 50)).await.expect("the run succeeds");
    assert_eq!(fx.request_jobs().await, []);
    assert_eq!(fx.request_records().await, []);
}

#[tokio::test]
async fn each_verdict_ends_the_review_request_observed() {
    for (state, outcome) in [
        ("APPROVED", "approved"),
        ("CHANGES_REQUESTED", "changes_requested"),
        ("COMMENTED", "commented"),
    ] {
        let fx = Fixture::new().await;
        let pr = PrNumber(50);
        let key = pull_key(CODE, 50);
        fx.tracker.add_pull(pull(50, "feat/12-x"));
        fx.tracker
            .set_requested_reviewers(&pr, requested(&["ada"], &[], &[]));
        fx.run(&key).await.expect("the opening run");
        let [job] = fx.request_jobs().await.try_into().expect("one job");

        // A review while the request is still listed keeps the job open.
        fx.tracker
            .set_reviews(&pr, vec![verdict_review(1, "ada", "COMMENTED")]);
        fx.run(&key).await.expect("the listed run");
        assert_eq!(fx.request_jobs().await, [job], "{state}");

        fx.tracker
            .set_requested_reviewers(&pr, requested(&[], &[], &[]));
        fx.tracker.set_reviews(
            &pr,
            vec![
                verdict_review(1, "ada", "COMMENTED"),
                verdict_review(2, "Ada", state),
            ],
        );
        let done = fx.run(&key).await.expect("the ending run");
        assert_eq!(
            request_usage(&done),
            serde_json::json!({"opened": 0, "observed": 1, "withdrawn": 0}),
            "{state}"
        );
        assert_eq!(fx.request_jobs().await, [], "{state}");
        let record = fx.record_of("ada").await;
        assert_eq!(record.ending.as_deref(), Some("observed"), "{state}");
        assert_eq!(record.outcome.as_deref(), Some(outcome), "{state}");
        assert_eq!(record.login.as_deref(), Some("Ada"), "{state}");
        assert_eq!(record.client.as_deref(), Some("tracker"), "{state}");
        assert_eq!(
            record.source_url.as_deref(),
            Some("https://github.com/o/code/pull/50#pullrequestreview-2"),
            "{state}"
        );
        assert_eq!(
            record.answer,
            Some(serde_json::json!({"text": "review 2"})),
            "{state}"
        );
        assert_eq!(record.reason, None, "{state}");
    }
}

#[tokio::test]
async fn a_removed_request_without_a_new_review_is_withdrawn() {
    let fx = Fixture::new().await;
    let pr = PrNumber(50);
    let key = pull_key(CODE, 50);
    fx.tracker.add_pull(pull(50, "feat/12-x"));
    fx.tracker
        .set_reviews(&pr, vec![verdict_review(1, "ada", "APPROVED")]);
    fx.tracker
        .set_requested_reviewers(&pr, requested(&["ada"], &[], &[]));
    fx.run(&key).await.expect("the opening run");
    assert_eq!(
        fx.record_of("ada").await.subject,
        serde_json::json!({"reviewer": "ada", "known_reviews": [1]})
    );

    fx.tracker
        .set_requested_reviewers(&pr, requested(&[], &[], &[]));
    let done = fx.run(&key).await.expect("the removing run");
    assert_eq!(
        request_usage(&done),
        serde_json::json!({"opened": 0, "observed": 0, "withdrawn": 1})
    );
    assert_eq!(fx.request_jobs().await, []);
    let record = fx.record_of("ada").await;
    assert_eq!(record.ending.as_deref(), Some("withdrawn"));
    assert_eq!(
        record.reason.as_deref(),
        Some("the review request was removed")
    );
    assert_eq!(record.outcome, None);
}

#[tokio::test]
async fn a_new_request_after_a_review_opens_a_new_job_and_record() {
    let fx = Fixture::new().await;
    let pr = PrNumber(50);
    let key = pull_key(CODE, 50);
    fx.tracker.add_pull(pull(50, "feat/12-x"));
    fx.tracker
        .set_requested_reviewers(&pr, requested(&["ada"], &[], &[]));
    fx.run(&key).await.expect("the opening run");
    let [first] = fx.request_jobs().await.try_into().expect("one job");
    fx.tracker
        .set_requested_reviewers(&pr, requested(&[], &[], &[]));
    fx.tracker
        .set_reviews(&pr, vec![verdict_review(7, "ada", "APPROVED")]);
    fx.run(&key).await.expect("the ending run");
    let ended = fx.record_of("ada").await;
    assert_eq!(ended.outcome.as_deref(), Some("approved"));

    fx.tracker
        .set_requested_reviewers(&pr, requested(&["ada"], &[], &[]));
    fx.run(&key).await.expect("the re-requesting run");
    let [second] = fx.request_jobs().await.try_into().expect("one job");
    assert_ne!(second.id, first.id);
    assert_eq!(second.key, first.key);
    let records = fx.request_records().await;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0], ended, "the first record keeps its outcome");
    assert_ne!(records[1].id, ended.id);
    assert_eq!(records[1].job, second.id);
    assert_eq!(
        records[1].subject,
        serde_json::json!({"reviewer": "ada", "known_reviews": [7]})
    );
    assert_eq!(records[1].ending, None);
}

#[tokio::test]
async fn a_team_member_s_review_ends_the_team_job_and_an_outsider_s_does_not() {
    for (author, ending, outcome) in [
        ("linus", "withdrawn", None),
        ("Grace", "observed", Some("changes_requested")),
    ] {
        let fx = Fixture::new().await;
        let pr = PrNumber(50);
        let key = pull_key(CODE, 50);
        fx.tracker.add_pull(pull(50, "feat/12-x"));
        fx.tracker
            .set_requested_reviewers(&pr, requested(&[], &[TEAM], &[]));
        fx.run(&key).await.expect("the opening run");
        assert_eq!(
            fx.tracker.team_member_reads(),
            0,
            "no members are read to open"
        );
        fx.tracker
            .set_team_members(TEAM, vec![login("grace"), login("helper[bot]")]);
        fx.tracker
            .set_requested_reviewers(&pr, requested(&[], &[], &[]));
        fx.tracker
            .set_reviews(&pr, vec![verdict_review(3, author, "CHANGES_REQUESTED")]);
        fx.run(&key).await.expect("the ending run");
        assert_eq!(fx.tracker.team_member_reads(), 1);
        assert_eq!(fx.request_jobs().await, [], "{author}");
        let record = fx.record_of(TEAM_NAME).await;
        assert_eq!(record.ending.as_deref(), Some(ending), "{author}");
        assert_eq!(record.outcome.as_deref(), outcome, "{author}");
        if outcome.is_some() {
            assert_eq!(record.login.as_deref(), Some("Grace"));
        }
    }
}

#[tokio::test]
async fn closing_merging_or_drafting_withdraws_open_review_requests() {
    let closed = PullDetail {
        state: "closed".to_owned(),
        closed_at: Some("2027-01-16T09:00:00Z".to_owned()),
        ..pull(50, "feat/12-x")
    };
    let merged = PullDetail {
        state: "closed".to_owned(),
        merged: true,
        merged_at: Some("2027-01-16T09:00:00Z".to_owned()),
        closed_at: Some("2027-01-16T09:00:00Z".to_owned()),
        ..pull(50, "feat/12-x")
    };
    let draft = PullDetail {
        draft: true,
        ..pull(50, "feat/12-x")
    };
    for (detail, reason) in [
        (Some(closed), "the pull request was closed"),
        (Some(merged), "the pull request was merged"),
        (Some(draft), "the pull request is a draft"),
        (None, "the tracker no longer finds the pull request"),
    ] {
        let fx = Fixture::new().await;
        let pr = PrNumber(50);
        let key = pull_key(CODE, 50);
        fx.tracker.add_pull(pull(50, "feat/12-x"));
        fx.tracker
            .set_requested_reviewers(&pr, requested(&["ada"], &[TEAM], &[]));
        fx.run(&key).await.expect("the opening run");
        assert_eq!(fx.request_jobs().await.len(), 2, "{reason}");
        let done = match detail {
            Some(detail) => {
                fx.tracker.add_pull(detail);
                fx.run(&key).await
            }
            None => {
                let empty = Arc::new(FakeTracker::new(login(BEE)));
                fx.run_with(&fx.handler_on(&empty), &key).await
            }
        }
        .expect("the withdrawing run");
        assert_eq!(
            request_usage(&done),
            serde_json::json!({"opened": 0, "observed": 0, "withdrawn": 2}),
            "{reason}"
        );
        assert_eq!(fx.request_jobs().await, [], "{reason}");
        assert_eq!(fx.tracker.team_member_reads(), 0, "{reason}");
        for record in fx.request_records().await {
            assert_eq!(record.ending.as_deref(), Some("withdrawn"), "{reason}");
            assert_eq!(record.reason.as_deref(), Some(reason));
        }
    }
}

#[tokio::test]
async fn unreadable_team_members_fail_retryable_and_leave_the_team_job_open() {
    let wait = Some(Duration::from_secs(42));
    for kind in [
        ReadFailureKind::Other,
        ReadFailureKind::NotFound,
        ReadFailureKind::RateLimited { retry_after: wait },
    ] {
        let fx = Fixture::new().await;
        let pr = PrNumber(50);
        let key = pull_key(CODE, 50);
        fx.tracker.add_pull(pull(50, "feat/12-x"));
        fx.tracker
            .set_requested_reviewers(&pr, requested(&["ada"], &[TEAM], &[]));
        fx.run(&key).await.expect("the opening run");
        let jobs = fx.request_jobs().await;
        assert_eq!(jobs.len(), 2);
        let team_job = jobs[1].id;

        fx.tracker.fail_team_members(TEAM, kind);
        fx.tracker
            .set_requested_reviewers(&pr, requested(&[], &[], &[]));
        fx.tracker.add_pull(PullDetail {
            title: "Retitled".to_owned(),
            ..pull(50, "feat/12-x")
        });
        let failed = fx
            .run(&key)
            .await
            .expect_err("an unreadable team fails the run");
        assert_eq!(failed.class, RetryClass::Retryable, "{kind:?}");
        if let ReadFailureKind::RateLimited { .. } = kind {
            assert_eq!(failed.outcome, AttemptOutcomeKind::Throttled);
            assert_eq!(failed.retry_after, wait, "the host's wait");
        } else {
            assert_eq!(failed.outcome, AttemptOutcomeKind::Failed, "{kind:?}");
        }
        // The team's job stays open with no outcome; the rest is written all the same, and a
        // team the host does not find is never a pull request that is gone.
        let left = fx.request_jobs().await;
        assert_eq!(left.len(), 1, "{kind:?}: {left:?}");
        assert_eq!(left[0].id, team_job, "{kind:?}");
        assert_eq!(fx.record_of(TEAM_NAME).await.ending, None, "{kind:?}");
        let person = fx.record_of("ada").await;
        assert_eq!(person.ending.as_deref(), Some("withdrawn"), "{kind:?}");
        assert_eq!(
            person.reason.as_deref(),
            Some("the review request was removed")
        );
        assert_eq!(
            fx.stored(&key).await.row.facts.title,
            "Retitled",
            "the pull row is written"
        );

        // Once the members read again, the team's job ends and the run succeeds.
        fx.tracker.set_team_members(TEAM, vec![login("grace")]);
        let done = fx.run(&key).await.expect("the readable run");
        assert_eq!(
            request_usage(&done),
            serde_json::json!({"opened": 0, "observed": 0, "withdrawn": 1}),
            "{kind:?}"
        );
        assert_eq!(fx.request_jobs().await, [], "{kind:?}");
    }
}

#[tokio::test]
async fn a_rate_limited_team_read_wins_over_an_earlier_plain_failure() {
    let fx = Fixture::new().await;
    let pr = PrNumber(50);
    let key = pull_key(CODE, 50);
    fx.tracker.add_pull(pull(50, "feat/12-x"));
    fx.tracker
        .set_requested_reviewers(&pr, requested(&[], &[TEAM, "docs"], &[]));
    fx.run(&key).await.expect("the opening run");
    let jobs = fx.request_jobs().await;
    assert_eq!(jobs.len(), 2);

    let wait = Some(Duration::from_secs(42));
    fx.tracker.fail_team_members(TEAM, ReadFailureKind::Other);
    fx.tracker
        .fail_team_members("docs", ReadFailureKind::RateLimited { retry_after: wait });
    fx.tracker
        .set_requested_reviewers(&pr, requested(&[], &[], &[]));
    fx.tracker.add_pull(PullDetail {
        title: "Retitled".to_owned(),
        ..pull(50, "feat/12-x")
    });
    let failed = fx
        .run(&key)
        .await
        .expect_err("unreadable teams fail the run");
    assert_eq!(failed.outcome, AttemptOutcomeKind::Throttled);
    assert_eq!(failed.retry_after, wait);
    assert_eq!(fx.tracker.team_member_reads(), 2);
    assert_eq!(fx.request_jobs().await, jobs, "both team jobs stay open");
    assert_eq!(fx.stored(&key).await.row.facts.title, "Retitled");
}
