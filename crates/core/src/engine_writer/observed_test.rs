//! Reviews that end an `approve_pr` call, on Postgres: the `reconcile_pull` handler runs through
//! [`ReconcilePull::run_observing`] with the writer as its hook, over a scripted run that reaches
//! an `approve_pr`-like call `r` after `f` outputs the candidate of pull request 45.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mintswarm_config::{Action, ActionTable, ActionTrust, People, Trust, TrustPermission};
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::item_dag::pull::{self, PullKey};
use mintswarm_domain::item_dag::{ItemKey, RowWrite};
use mintswarm_domain::tracker::{
    ChangedFile, Kinds, Login, PullDetail, RepoRole, RequestedReviewers, Review,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Holder, JobQueue, LoggedOutcome, RetrySettings, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{Executor, JobKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};

use super::harness_test::{Script, World, project};
use crate::executor::reconcile::TrackerReads;
use crate::executor::reconcile::pull::{PullReads, ReconcilePull, reconcile_pull_job};
use crate::executor::{Done, PlaneJobHandler};
use crate::item_dag::postgres::PgTrackedItems;
use crate::item_dag::{ItemWrite, TrackedItems};
use crate::probe::ProbeVerdict;
use crate::testing::item_dag::full_row;
use crate::testing::tracker::FakeTracker;
use crate::watch::{AdmissionSettings, ProjectActions, ProjectAdmission};

/// The project's tracker repository.
const TRACKER: &str = "o/r";
/// The code repository of the pull request.
const CODE: &str = "o/code";
/// The pull request's number.
const PR: u64 = 45;
/// The candidate's head.
const HEAD: &str = "1111111111111111111111111111111111111111";
/// The candidate's base.
const BASE: &str = "2222222222222222222222222222222222222222";
/// Another commit.
const OTHER: &str = "3333333333333333333333333333333333333333";
/// The head of the base branch, `master`, ahead of the candidate's base.
const TIP: &str = "4444444444444444444444444444444444444444";
/// The CODEOWNERS file at [`TIP`]: `ann` owns `src/`, `bob` owns `docs/`.
const CODEOWNERS: &str = "/src/ @ann\n/docs/ @bob\n";
/// The CODEOWNERS file at the candidate's base, which the keeper does not merge by: `bob` owns
/// `src/`.
const BASE_CODEOWNERS: &str = "/src/ @bob\n";
/// A time before any call opens.
const EARLIER: &str = "2001-01-01T00:00:00Z";
/// A time after every call opens.
const LATER: &str = "2099-01-01T00:00:00Z";

/// `f` outputs the candidate; `r` is like the pack's `approve_pr`, with no `before` hook, and
/// takes a `steer` output it never gets from a review; `review_cap`-like calls are in
/// [`CAPPED`].
const OPENED: &str = r#"
actions:
  f:
    impl: { kind: agent, agent: coder }
    outputs: { candidate: candidate }
  r:
    impl: { kind: human, who: { action: approve_pr }, approves: [approve], prompt: "Review?" }
    inputs: { candidate: candidate }
    outputs: { steer: { kind: steer, optional: true } }
    outcomes: [approve, change_request]
  a:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: f
      - call: r
        with: { candidate: f:candidate }
      - call: a
        as: last
"#;

/// As [`OPENED`], with an assignment before `r`.
const HOOKED: &str = r#"
actions:
  f:
    impl: { kind: agent, agent: coder }
    outputs: { candidate: candidate }
  r:
    impl: { kind: human, who: { action: approve_pr }, approves: [approve], prompt: "Review?" }
    inputs: { candidate: candidate }
    outcomes: [approve, change_request]
    before: [{ call: assign, params: { reason: pr } }]
  a:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: f
      - call: r
        with: { candidate: f:candidate }
      - call: a
        as: last
"#;

/// A call like the pack's `review_cap`: it names the `approve_pr` row but declares no
/// `approves`.
const CAPPED: &str = r#"
actions:
  f:
    impl: { kind: agent, agent: coder }
    outputs: { candidate: candidate }
  cap:
    impl: { kind: human, who: { action: approve_pr }, prompt: "Go on?" }
    inputs: { candidate: candidate }
    outcomes: [continue, stop]
  a:
    impl: { kind: agent, agent: coder }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: f
      - call: cap
        with: { candidate: f:candidate }
      - call: a
        as: last
"#;

/// The candidate document of pull request [`PR`].
fn candidate() -> String {
    json!({
        "pr": PR,
        "head": HEAD,
        "base": BASE,
        "diff": "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1 @@\n-old\n+new\n",
        "diff_sha256": "a".repeat(64),
        "plan_sha256": "b".repeat(64),
    })
    .to_string()
}

fn script() -> Script {
    Script::default().document("p/f", "candidate", &candidate())
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn key() -> PullKey {
    PullKey::new(project(), CODE, PrNumber(PR))
}

/// A table whose `approve_pr` row trusts `people`, and whose other rows trust no one.
fn approve_pr(people: People) -> ActionTable {
    ActionTable::default().with(
        Action::ApprovePr,
        ActionTrust {
            people,
            apps: Vec::new(),
            required_checks: Vec::new(),
        },
    )
}

/// The actions in which only [`CODE`], the pull request's repository, has an `approve_pr` row,
/// trusting `people`.
fn actions(people: People) -> ProjectActions {
    ProjectActions::default().with_repository(CODE, approve_pr(people))
}

fn settings(actions: ProjectActions) -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust::default(),
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        actions,
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("c".repeat(40)),
        definitions_commit: RevId("c".repeat(40)),
        short_title: None,
    }
}

/// Open pull request [`PR`] on the branch of issue 7, at `head`.
fn pull_at(head: &str) -> PullDetail {
    PullDetail {
        number: PrNumber(PR),
        url: format!("https://github.com/{CODE}/pull/{PR}"),
        title: "Pull 45".to_owned(),
        state: "open".to_owned(),
        draft: false,
        base: BranchName("master".to_owned()),
        branch: BranchName("feat/7-x".to_owned()),
        head: RevId(head.to_owned()),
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

/// `author`'s review `id` in `state` on `commit`, submitted at `at`.
fn review(id: u64, author: &str, state: &str, commit: &str, at: &str) -> Review {
    Review {
        id,
        author: login(author),
        state: state.to_owned(),
        submitted_at: Some(at.to_owned()),
        commit: Some(RevId(commit.to_owned())),
        url: format!("https://github.com/{CODE}/pull/{PR}#pullrequestreview-{id}"),
        author_is_bot: false,
        body: String::new(),
    }
}

fn changed(paths: &[&str]) -> Vec<ChangedFile> {
    paths
        .iter()
        .map(|path| ChangedFile {
            path: (*path).to_owned(),
            previous_path: None,
            status: "modified".to_owned(),
        })
        .collect()
}

/// The tracker reads, counting the reads only an open call makes.
struct Counting {
    reads: TrackerReads<FakeTracker>,
    heads: AtomicUsize,
    codeowners: AtomicUsize,
    changed: AtomicUsize,
    permissions: AtomicUsize,
}

impl Counting {
    /// How many branch-head, CODEOWNERS, changed-file and permission reads were made.
    fn extra(&self) -> usize {
        self.heads.load(Ordering::SeqCst)
            + self.codeowners.load(Ordering::SeqCst)
            + self.changed.load(Ordering::SeqCst)
            + self.permissions.load(Ordering::SeqCst)
    }
}

impl PullReads for Counting {
    type Error = <TrackerReads<FakeTracker> as PullReads>::Error;

    async fn read_pull(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<PullDetail, Self::Error> {
        self.reads.read_pull(repository, settings, pr).await
    }

    async fn read_reviews(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<Vec<Review>, Self::Error> {
        self.reads.read_reviews(repository, settings, pr).await
    }

    async fn read_requested_reviewers(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<RequestedReviewers, Self::Error> {
        self.reads
            .read_requested_reviewers(repository, settings, pr)
            .await
    }

    async fn read_branch_head(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        branch: BranchName,
    ) -> Result<RevId, Self::Error> {
        self.heads.fetch_add(1, Ordering::SeqCst);
        self.reads
            .read_branch_head(repository, settings, branch)
            .await
    }

    async fn read_codeowners(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        rev: RevId,
    ) -> Result<Option<CodeOwnersFile>, Self::Error> {
        self.codeowners.fetch_add(1, Ordering::SeqCst);
        self.reads.read_codeowners(repository, settings, rev).await
    }

    async fn read_changed_files(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<Vec<ChangedFile>, Self::Error> {
        self.changed.fetch_add(1, Ordering::SeqCst);
        self.reads
            .read_changed_files(repository, settings, pr)
            .await
    }

    async fn read_permission(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        login: Login,
    ) -> Result<RepoRole, Self::Error> {
        self.permissions.fetch_add(1, Ordering::SeqCst);
        self.reads
            .read_permission(repository, settings, login)
            .await
    }

    async fn read_team_members(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        slug: &str,
    ) -> Result<Vec<Login>, Self::Error> {
        self.reads
            .read_team_members(repository, settings, slug)
            .await
    }
}

/// The writer's world, with the item's full row, the fake tracker and the handler.
struct Observing {
    world: World,
    tracker: Arc<FakeTracker>,
    reads: Arc<Counting>,
    handler: ReconcilePull<Counting>,
}

/// What a handler run did: its usage, or its failure.
type Ran = Result<Done, mintswarm_proto::job::queue::AttemptFailure>;

impl Observing {
    /// The world of `definitions` with [`CODE`]'s `approve_pr` row's people `people`, at its
    /// first call, as [`with_actions`](Self::with_actions) builds it.
    async fn new(definitions: &str, people: People) -> Self {
        Self::with_actions(definitions, actions(people)).await
    }

    /// The world of `definitions` under `actions`, at its first call, the item's full row
    /// written and pull request [`PR`] seeded at [`HEAD`], changing `src/a.rs`, with `ann`,
    /// `bob` and `cid` as writers.
    async fn with_actions(definitions: &str, actions: ProjectActions) -> Self {
        let world = World::start(definitions).await;
        let tx = world
            .queue
            .begin_locked()
            .await
            .expect("the transaction begins");
        let item = ItemKey::new(project(), TRACKER, IssueNumber(7));
        PgTrackedItems::new(&tx)
            .write(ItemWrite::new(
                item.clone(),
                RowWrite::Insert(full_row(item)),
                None,
            ))
            .await
            .expect("the full row is written");
        tx.commit().await.expect("the transaction commits");
        let tracker = Arc::new(FakeTracker::new(login("mintswarm-dev-bee[bot]")));
        tracker.add_pull(pull_at(HEAD));
        tracker.set_branch_head(&BranchName("master".to_owned()), RevId(TIP.to_owned()));
        tracker.put_file(&RevId(TIP.to_owned()), "CODEOWNERS", CODEOWNERS);
        tracker.put_file(&RevId(BASE.to_owned()), "CODEOWNERS", BASE_CODEOWNERS);
        tracker.set_changed_files(&PrNumber(PR), changed(&["src/a.rs"]));
        for name in ["ann", "bob", "cid"] {
            tracker.set_role(login(name), RepoRole::Write);
        }
        let reads = Arc::new(Counting {
            reads: TrackerReads::new(Arc::clone(&tracker)),
            heads: AtomicUsize::new(0),
            codeowners: AtomicUsize::new(0),
            changed: AtomicUsize::new(0),
            permissions: AtomicUsize::new(0),
        });
        let admission = ProjectAdmission::default();
        admission.set(&project(), settings(actions));
        admission.record_verdict(&project(), ProbeVerdict::Passed);
        let handler = ReconcilePull::new(
            world.queue.clone(),
            Arc::clone(&reads),
            admission,
            HashMap::from([(project(), TRACKER.to_owned())]),
        );
        Self {
            world,
            tracker,
            reads,
            handler,
        }
    }

    /// The world of `definitions` at its `r`: the handler has run once while `f` ran, writing
    /// the pull row, and the job that ending `f` planned is still ready.
    async fn at_call(definitions: &str) -> Self {
        Self::at_call_with(definitions, actions(People::Codeowners)).await
    }

    /// As [`at_call`](Self::at_call), under `actions`.
    async fn at_call_with(definitions: &str, actions: ProjectActions) -> Self {
        let mut observing = Self::with_actions(definitions, actions).await;
        let first = observing.reconcile().await.expect("the first run succeeds");
        assert_eq!(first.usage["observed"], "none");
        observing
            .world
            .drive(&script(), Some("p/r"))
            .await
            .expect("r is ready");
        observing
    }

    /// Seeds the pull request's reviews.
    fn reviews(&self, reviews: Vec<Review>) {
        self.tracker.set_reviews(&PrNumber(PR), reviews);
    }

    /// The ready `reconcile_pull` jobs, by coalesce key.
    async fn ready_reconciles(&self) -> Vec<String> {
        self.world
            .admin
            .query(
                "SELECT coalesce_key FROM mintswarm.jobs WHERE coalesce_key LIKE 'reconcile_pull:%' \
                 AND status = 'JOB_STATUS_OPEN' ORDER BY id",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| row.get(0))
            .collect()
    }

    /// Coalesces the pull request's `reconcile_pull`, takes it, runs it with the writer as its
    /// hook, and completes it on success or deletes it on failure.
    async fn reconcile(&self) -> Ran {
        // The kept clock moves on between runs.
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.world
            .queue
            .coalesce(reconcile_pull_job(&key(), 0))
            .await
            .expect("the job is planned");
        let taken = self.take().await;
        let result = self
            .handler
            .run_observing(&taken.job, &self.world.writer)
            .await;
        match &result {
            Ok(done) => {
                self.world
                    .queue
                    .complete(
                        taken.fence,
                        LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded),
                        done.usage.clone(),
                        done.successors.clone(),
                        None,
                    )
                    .await
                    .expect("the job completes");
            }
            Err(_) => {
                let rule = mintswarm_domain::interaction::EndingRule {
                    ending: mintswarm_domain::engine::DeletionReason::Withdrawn,
                    reason: "the test deletes it".to_owned(),
                    extent: mintswarm_domain::interaction::Extent::Run,
                };
                drop(
                    self.world
                        .queue
                        .delete(vec![taken.job.id], rule)
                        .await
                        .expect("the job is deleted"),
                );
            }
        }
        result.map_err(|failed| failed.failure)
    }

    /// The one ready `reconcile_pull`, leased.
    async fn take(&self) -> Taken {
        let filter = TakeFilter {
            executor: Executor::Plane,
            runner: None,
            kinds: Some(vec![Kind::Job(JobKind::ReconcilePull)]),
            limit: 1,
            retries: RetrySettings::default(),
        };
        let mut taken = self
            .world
            .queue
            .take(
                filter,
                Holder::Plane("test".to_owned()),
                Duration::from_secs(60),
            )
            .await
            .expect("the queue answers");
        assert_eq!(taken.len(), 1, "one ready reconcile_pull job");
        taken.remove(0)
    }

    /// The live job of `r`.
    async fn call(&self) -> Option<mintswarm_proto::job::queue::Job> {
        self.world.live_path("p/r").await
    }

    /// The outcome rows: each one's ending, outcome, answer, login, client and source URL.
    async fn outcomes(&self) -> Vec<(String, String, Value, String, String, Option<String>)> {
        self.world
            .admin
            .query(
                "SELECT ending, outcome, answer::text, login, client, source_url \
                 FROM mintswarm.interaction_outcomes ORDER BY at",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| {
                let answer: String = row.get(2);
                (
                    row.get(0),
                    row.get(1),
                    serde_json::from_str(&answer).expect("the answer is JSON"),
                    row.get(3),
                    row.get(4),
                    row.get(5),
                )
            })
            .collect()
    }

    /// The stored pull row, as JSON, without its `reconciled_at` stamp.
    async fn pull_row(&self) -> Value {
        let row = self
            .world
            .admin
            .query_one(
                "SELECT (to_jsonb(p) - 'reconciled_at')::text FROM mintswarm.item_dag_pulls p",
                &[],
            )
            .await
            .expect("one pull row");
        serde_json::from_str(row.get(0)).expect("the row is JSON")
    }
}

/// The URL of review `id`.
fn url(id: u64) -> String {
    format!("https://github.com/{CODE}/pull/{PR}#pullrequestreview-{id}")
}

#[tokio::test]
async fn an_approval_completing_the_cover_ends_the_call_as_approve() {
    let observing = Observing::at_call(OPENED).await;
    let call = observing.call().await.expect("r waits");
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);

    let done = observing.reconcile().await.expect("the run succeeds");

    assert_eq!(done.usage["observed"], "approve");
    assert_eq!(
        observing.outcomes().await,
        [(
            "observed".to_owned(),
            "approve".to_owned(),
            Value::Null,
            "ann".to_owned(),
            "tracker".to_owned(),
            Some(url(1)),
        )]
    );
    assert!(
        observing.world.job(&call.id).await.is_none(),
        "the call's job is gone"
    );
    assert!(
        observing.world.ready_path("p/last").await.is_some(),
        "the run's next call is planned"
    );
}

#[tokio::test]
async fn two_groups_record_the_latest_approval() {
    let observing = Observing::at_call(OPENED).await;
    observing
        .tracker
        .set_changed_files(&PrNumber(PR), changed(&["src/a.rs", "docs/a.md"]));
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
    let one = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(one.usage["observed"], "none", "docs/ waits for bob");
    assert!(observing.call().await.is_some());

    observing.reviews(vec![
        review(2, "bob", "APPROVED", HEAD, "2099-01-01T00:00:09Z"),
        review(1, "ann", "APPROVED", HEAD, LATER),
    ]);
    let both = observing.reconcile().await.expect("the run succeeds");

    assert_eq!(both.usage["observed"], "approve");
    let outcomes = observing.outcomes().await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].3, "bob");
    assert_eq!(outcomes[0].5, Some(url(2)));
}

/// The call stays open and no outcome row is written.
async fn stays_open(observing: &Observing, done: &Done) {
    assert_eq!(done.usage["observed"], "none");
    assert!(observing.call().await.is_some(), "the call's job stays");
    assert!(observing.outcomes().await.is_empty(), "no outcome row");
}

#[tokio::test]
async fn the_pull_requests_own_repository_row_decides_the_approval() {
    // Only the pull request's repository, named in another ASCII case, trusts the code owners;
    // another repository and the fallback trust no one.
    let own = ProjectActions::default()
        .with_repository("O/Code", approve_pr(People::Codeowners))
        .with_repository("o/other", ActionTable::default());
    let observing = Observing::at_call_with(OPENED, own).await;
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(done.usage["observed"], "approve");
    assert_eq!(observing.outcomes().await.len(), 1);
}

#[tokio::test]
async fn another_repositorys_row_leaves_the_call_open() {
    // The row that trusts the code owners belongs to another repository, or is the fallback,
    // and the pull request's own repository trusts no one.
    let elsewhere = [
        ProjectActions::default()
            .with_repository("o/other", approve_pr(People::Codeowners))
            .with_repository(CODE, ActionTable::default()),
        ProjectActions::uniform(approve_pr(People::Codeowners))
            .with_repository(CODE, ActionTable::default()),
    ];
    for actions in elsewhere {
        let observing = Observing::at_call_with(OPENED, actions).await;
        observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
        let done = observing.reconcile().await.expect("the run succeeds");
        stays_open(&observing, &done).await;
    }
}

#[tokio::test]
async fn an_approval_on_another_head_leaves_the_call_open() {
    let observing = Observing::at_call(OPENED).await;
    observing.reviews(vec![review(1, "ann", "APPROVED", OTHER, LATER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    stays_open(&observing, &done).await;
}

#[tokio::test]
async fn an_approval_leaving_a_group_open_leaves_the_call_open() {
    let observing = Observing::at_call(OPENED).await;
    observing
        .tracker
        .set_changed_files(&PrNumber(PR), changed(&["src/a.rs", "docs/a.md"]));
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    stays_open(&observing, &done).await;
}

#[tokio::test]
async fn the_codeowners_file_at_the_base_branch_head_decides() {
    let observing = Observing::at_call(OPENED).await;
    observing.reviews(vec![review(1, "bob", "APPROVED", HEAD, LATER)]);
    let stale = observing.reconcile().await.expect("the run succeeds");
    stays_open(&observing, &stale).await;

    let moved = "5555555555555555555555555555555555555555";
    observing
        .tracker
        .put_file(&RevId(moved.to_owned()), "CODEOWNERS", BASE_CODEOWNERS);
    observing
        .tracker
        .set_branch_head(&BranchName("master".to_owned()), RevId(moved.to_owned()));
    let done = observing.reconcile().await.expect("the run succeeds");

    assert_eq!(done.usage["observed"], "approve");
    let outcomes = observing.outcomes().await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].3, "bob");
}

#[tokio::test]
async fn an_approval_after_the_head_moved_leaves_the_call_open() {
    let observing = Observing::at_call(OPENED).await;
    observing
        .tracker
        .move_head(&PrNumber(PR), RevId(OTHER.to_owned()));
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    stays_open(&observing, &done).await;
}

#[tokio::test]
async fn a_change_request_after_planning_ends_the_call() {
    let observing = Observing::at_call(OPENED).await;
    let body = "Rename the reader.";
    observing.reviews(vec![Review {
        body: body.to_owned(),
        ..review(1, "ann", "CHANGES_REQUESTED", HEAD, LATER)
    }]);

    let done = observing.reconcile().await.expect("the run succeeds");

    assert_eq!(done.usage["observed"], "change_request");
    assert_eq!(
        observing.outcomes().await,
        [(
            "observed".to_owned(),
            "change_request".to_owned(),
            json!({ "text": body }),
            "ann".to_owned(),
            "tracker".to_owned(),
            Some(url(1)),
        )]
    );
    assert!(observing.call().await.is_none(), "the call has ended");
}

#[tokio::test]
async fn an_earlier_change_request_ends_nothing() {
    let observing = Observing::at_call(OPENED).await;
    observing.reviews(vec![review(1, "ann", "CHANGES_REQUESTED", HEAD, EARLIER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    stays_open(&observing, &done).await;
}

#[tokio::test]
async fn a_change_request_by_a_non_holder_ends_nothing() {
    let observing = Observing::at_call(OPENED).await;
    // `cid` may write but owns no changed path.
    observing.reviews(vec![review(1, "cid", "CHANGES_REQUESTED", HEAD, LATER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    stays_open(&observing, &done).await;
}

#[tokio::test]
async fn a_review_during_the_before_hooks_ends_the_call_once_answerable() {
    let mut observing = Observing::new(HOOKED, People::Codeowners).await;
    observing.reconcile().await.expect("the first run succeeds");
    let script = script();
    let assign = observing
        .world
        .drive_to(&script, |_, path| {
            path.is_some_and(|path| path.ends_with("/assign"))
        })
        .await
        .expect("the assignment is ready");
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);

    let blocked = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(
        blocked.usage["pull"], "updated",
        "the row takes the approval"
    );
    assert_eq!(blocked.usage["observed"], "none");
    assert_eq!(
        observing.reads.codeowners.load(Ordering::SeqCst),
        0,
        "no CODEOWNERS file is read"
    );
    assert!(observing.outcomes().await.is_empty());
    assert!(observing.ready_reconciles().await.is_empty());

    let path = observing.world.paths().await.get(&assign.id).cloned();
    observing
        .world
        .end_scripted(&assign, path.as_deref(), &script)
        .await;
    assert_eq!(
        observing.ready_reconciles().await,
        [pull::reconcile_pull_key(&key())],
        "ending the hook plans one reconcile_pull for the PR"
    );

    let done = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(done.usage["observed"], "approve");
    assert_eq!(observing.outcomes().await.len(), 1);
    assert!(observing.call().await.is_none(), "the call has ended");
}

#[tokio::test]
async fn a_call_opened_with_no_hooks_plans_a_reconcile() {
    let mut observing = Observing::new(OPENED, People::Codeowners).await;
    let first = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(
        first.usage["pull"], "inserted",
        "the row is written and linked"
    );
    assert_eq!(first.usage["observed"], "none");
    assert!(observing.ready_reconciles().await.is_empty());

    observing
        .world
        .drive(&script(), Some("p/r"))
        .await
        .expect("r is ready");
    assert_eq!(
        observing.ready_reconciles().await,
        [pull::reconcile_pull_key(&key())],
        "opening r plans one reconcile_pull for the PR"
    );

    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
    let done = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(done.usage["observed"], "approve");
    assert!(observing.call().await.is_none(), "the call has ended");
}

#[tokio::test]
async fn a_second_reconcile_ends_nothing_more() {
    let observing = Observing::at_call(OPENED).await;
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);
    let first = observing.reconcile().await.expect("the run succeeds");
    assert_eq!(first.usage["observed"], "approve");
    let row = observing.pull_row().await;

    let second = observing.reconcile().await.expect("the run succeeds");

    assert_eq!(second.usage["pull"], "unchanged");
    assert_eq!(second.usage["observed"], "none");
    assert_eq!(observing.outcomes().await.len(), 1, "one outcome row");
    assert_eq!(observing.pull_row().await, row, "the pull row is unchanged");
}

#[tokio::test]
async fn a_pull_without_a_call_is_reconciled_as_before() {
    let mut observing = Observing::new(CAPPED, People::Codeowners).await;
    observing.reconcile().await.expect("the first run succeeds");
    let cap = observing
        .world
        .drive(&script(), Some("p/cap"))
        .await
        .expect("cap is ready");
    assert!(
        observing.ready_reconciles().await.is_empty(),
        "a call without approves plans no reconcile_pull"
    );
    observing.reviews(vec![review(1, "ann", "APPROVED", HEAD, LATER)]);

    let done = observing.reconcile().await.expect("the run succeeds");

    assert_eq!(done.usage["pull"], "updated");
    assert_eq!(done.usage["observed"], "none");
    assert_eq!(observing.reads.extra(), 0, "no extra read");
    assert!(
        observing.world.job(&cap.id).await.is_some(),
        "cap stays open"
    );
    assert!(observing.outcomes().await.is_empty());

    // The same reads without the hook find the row as the hooked run wrote it.
    tokio::time::sleep(Duration::from_millis(5)).await;
    observing
        .world
        .queue
        .coalesce(reconcile_pull_job(&key(), 0))
        .await
        .expect("the job is planned");
    let taken = observing.take().await;
    let plain = observing
        .handler
        .run(taken.job)
        .await
        .expect("the run succeeds");
    assert_eq!(
        plain.usage,
        json!({
            "pull": "unchanged",
            "review_requests": { "opened": 0, "observed": 0, "withdrawn": 0 },
        })
    );
}

#[tokio::test]
async fn a_review_body_is_recorded_and_sent_nowhere() {
    for (state, outcome) in [
        ("APPROVED", "approve"),
        ("CHANGES_REQUESTED", "change_request"),
    ] {
        for body in ["Looks right, but rename the reader.", ""] {
            let observing = Observing::at_call(OPENED).await;
            observing.reviews(vec![Review {
                body: body.to_owned(),
                ..review(1, "ann", state, HEAD, LATER)
            }]);

            let done = observing.reconcile().await.expect("the run succeeds");

            assert_eq!(done.usage["observed"], outcome, "{state} {body:?}");
            let outcomes = observing.outcomes().await;
            assert_eq!(outcomes.len(), 1);
            assert_eq!(outcomes[0].0, "observed");
            assert_eq!(outcomes[0].1, outcome);
            let text = if body.is_empty() {
                Value::Null
            } else {
                json!({ "text": body })
            };
            assert_eq!(outcomes[0].2, text, "the outcome row records the body");
            assert_eq!(
                observing
                    .world
                    .count("run_revisions", "output = 'steer'")
                    .await,
                0,
                "no steer output"
            );
        }
    }
}
