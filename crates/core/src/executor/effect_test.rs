//! The `effect` handler on a real queue and [`FakeTracker`]: what the assignment job writes after
//! each opening and ending, what it keeps while an approval is awaited, and what it does when the
//! issue changes, a call fails or its lease lapses in the middle of a run; and when the body
//! rewrite job writes a body, and when it writes nothing. A [`Scripted`] tracker
//! makes each of these happen inside a call, so no test waits for a race.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    AWAITING_APPROVAL, REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode,
};
use mintswarm_domain::field::{FieldError, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, TrackerKey};
use mintswarm_domain::interaction::InteractionEnding;
use mintswarm_domain::project::TrackerRole;
use mintswarm_domain::queue::{Retries, RetryClass, RetryDecision};
use mintswarm_domain::tracker::{
    AssignmentReason, Assignments, Fields, Issue, IssueBodies, IssueType, Login, TrackerBase,
};
use mintswarm_github::AssignedEvent;
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Edge, Fenced, Holder, JobQueue, LoggedOutcome, NewJob, NewJobScope, NewWorkItem, RetrySettings,
    ServiceScope, Successors, TakeFilter, Taken,
};
use mintswarm_proto::job::v1::{BlockReason, Executor, InteractionKind, JobKind, WorkItemKind};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_postgres::{Client, Config, NoTls};

use super::effect::{EffectHandler, EffectProject};
use super::{ExecutorReport, Handlers, PlaneExecutor, PlaneJobHandler, Timings};
use crate::migrations;
use crate::queue::{
    InteractionOutcome, PgJobQueue, PgJobQueueError, body_digest, body_rewrite_job,
};
use crate::state_sync::Served;
use crate::state_sync::queue::PENDING_RETRY;
use crate::testing::pg::silent::{Last, Relay, bounded, pool};
use crate::testing::pg::{self, TestDatabase};
use crate::testing::tracker::{FakeCall, FakeTracker, FakeTrackerError, FakeWrite};
use crate::tracker::handles::TrackerHandles;

const PROJECT: &str = "p";
const BOT: &str = "widgets-plane[bot]";
const ISSUE: IssueNumber = IssueNumber(7);
const LEASE: Duration = Duration::from_secs(60);
const RETRIES: Retries = Retries {
    max_attempts: 5,
    backoff_seconds: 0,
};

/// The key of the project's tracker.
fn tracker_key() -> TrackerKey {
    TrackerKey::new("octo--widgets").expect("a tracker key")
}

/// What only the read of the interactions that assign someone holds.
const ASSIGNING_READ: &str = "i.assigned_logins, o.interaction_id IS NULL";

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

/// Where in the handler's run a [`Hook`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum At {
    /// Before the people are assigned.
    Assign,
    /// Before the plane's own assignees are read, which comes before a removal is recorded.
    OwnAssignees,
    /// Before the people are removed, once the removal is recorded.
    Release,
    /// After the people are removed, before the handler sees the answer.
    Released,
}

/// What happens at one call; its error is the call's.
type Hook = Pin<Box<dyn Future<Output = Result<(), FakeTrackerError>> + Send>>;

/// A [`FakeTracker`] that counts its calls and runs the hooks a test puts at them, one per call.
struct Scripted {
    inner: FakeTracker,
    calls: AtomicUsize,
    hooks: Mutex<HashMap<At, VecDeque<Hook>>>,
    /// How many of the next field reads fail.
    failing_reads: AtomicUsize,
}

impl Scripted {
    fn new() -> Self {
        let inner =
            FakeTracker::new(Login(BOT.to_owned())).with_own_logins(vec![Login(BOT.to_owned())]);
        inner.add_issue(issue(ISSUE.0));
        Self {
            inner,
            calls: AtomicUsize::new(0),
            hooks: Mutex::default(),
            failing_reads: AtomicUsize::new(0),
        }
    }

    /// Puts `hook` at the next call without one at `at`.
    fn at(
        &self,
        at: At,
        hook: impl Future<Output = Result<(), FakeTrackerError>> + Send + 'static,
    ) {
        self.hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(at)
            .or_default()
            .push_back(Box::pin(hook));
    }

    async fn reach(&self, at: At) -> Result<(), FakeTrackerError> {
        let hook = self
            .hooks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(&at)
            .and_then(VecDeque::pop_front);
        match hook {
            Some(hook) => hook.await,
            None => Ok(()),
        }
    }

    fn set_state(&self, name: &str) {
        self.inner.put_field(&ISSUE, state_source(), name);
    }

    fn assignees(&self) -> Vec<String> {
        let assignees = self.inner.assignees(&ISSUE);
        assignees.into_iter().map(|login| login.0).collect()
    }

    /// Assigns `login` as a person does.
    fn assigned_by_a_person(&self, login: &str) {
        self.inner.seed_assignment(
            &ISSUE,
            AssignedEvent {
                assignee: Login(login.to_owned()),
                actor: Some(Login("maintainer".to_owned())),
                assigner: Some(Login("maintainer".to_owned())),
                app: None,
                created_at: Some("2026-11-26T12:00:00Z".to_owned()),
                id: Some(1),
            },
        );
    }
}

impl TrackerBase for Scripted {
    type Error = FakeTrackerError;
}

impl Fields for Scripted {
    async fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let failing = self
            .failing_reads
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            });
        if failing.is_ok() {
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.set_field(issue, field, option).await
    }
}

impl Assignments for Scripted {
    async fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        reason: AssignmentReason,
    ) -> Result<(), Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.reach(At::Assign).await?;
        self.inner.assign(issue, who, reason).await
    }

    async fn release(&self, issue: IssueNumber) -> Result<(), Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.release(issue).await
    }

    async fn own_assignees(&self, issue: IssueNumber) -> Result<Vec<Login>, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.reach(At::OwnAssignees).await?;
        self.inner.own_assignees(issue).await
    }

    async fn release_named(&self, issue: IssueNumber, who: Vec<Login>) -> Result<(), Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.reach(At::Release).await?;
        self.inner.release_named(issue, who).await?;
        self.reach(At::Released).await
    }
}

impl IssueBodies for Scripted {
    async fn read_issue_body(&self, issue: IssueNumber) -> Result<String, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.read_issue_body(issue).await
    }

    async fn rewrite_issue_body(
        &self,
        issue: IssueNumber,
        body: String,
    ) -> Result<String, Self::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.inner.rewrite_issue_body(issue, body).await
    }
}

fn issue(number: u64) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: Vec::new(),
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login("maintainer".to_owned()),
        author_is_bot: false,
        url: format!("https://github.com/acme/widgets/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn state_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn state_settings() -> StateSettings {
    StateSettings {
        source: state_source(),
        status: StatusMode::IssueStatus,
        options: REQUIRED_OPTIONS
            .iter()
            .map(|name| StateOption {
                name: (*name).to_owned(),
                status: None,
            })
            .collect(),
    }
}

fn logins(names: &[&str]) -> Vec<Login> {
    names.iter().map(|name| Login((*name).to_owned())).collect()
}

fn assigned(names: &[&str]) -> FakeWrite {
    FakeWrite::Assign {
        issue: ISSUE,
        logins: logins(names),
        reason: AssignmentReason::NeedsInput,
    }
}

fn released(names: &[&str]) -> FakeWrite {
    FakeWrite::Release {
        issue: ISSUE,
        logins: logins(names),
    }
}

/// An open question set of `issue` that lists `names`.
fn question(issue: u64, names: &[&str]) -> RecordedJob {
    RecordedJob {
        job: NewJob {
            scope: NewJobScope::Item(NewWorkItem {
                project: ProjectId(PROJECT.to_owned()),
                issue: IssueNumber(issue),
                kind: WorkItemKind::Implementation,
                parent: None,
            }),
            kind: Kind::Interaction(InteractionKind::Answer),
            executor: Executor::Interactive,
            requirements: json!({}),
            payload: json!({}),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        },
        record: Some(NewInteraction {
            assigned_logins: names.iter().map(|name| (*name).to_owned()).collect(),
            ..NewInteraction::default()
        }),
    }
}

async fn open(queue: &PgJobQueue, job: RecordedJob) -> JobId {
    queue
        .insert(vec![job], Vec::new())
        .await
        .expect("the interaction is stored")
        .remove(0)
}

async fn end(queue: &PgJobQueue, job: &JobId) {
    let tx = queue.begin_locked().await.expect("the queue answers");
    let outcome = InteractionOutcome::of(InteractionEnding::Answered);
    let ended = PgJobQueue::end_interaction_in(&tx, job, &outcome, Vec::new(), Vec::new()).await;
    tx.finish(ended).await.expect("the interaction ends");
}

/// Ends every lease and takes the jobs back, as after a crash.
async fn lapse(queue: &PgJobQueue, admin: &Client) {
    admin
        .execute(
            "UPDATE mintswarm.jobs SET lease_expires_at = now() - interval '1 second' \
             WHERE status = 'JOB_STATUS_LEASED'",
            &[],
        )
        .await
        .expect("the test database answers");
    let retries = RetrySettings {
        default: RETRIES,
        ..RetrySettings::default()
    };
    let expired = queue.expire(retries).await.expect("the queue answers");
    assert_eq!(expired.len(), 1);
}

/// Takes the one ready `effect` job, if there is one.
async fn take(queue: &PgJobQueue, holder: &str) -> Option<Taken> {
    let filter = TakeFilter {
        executor: Executor::Plane,
        runner: None,
        kinds: Some(vec![Kind::Job(JobKind::Effect)]),
        limit: 1,
        retries: RetrySettings {
            default: RETRIES,
            ..RetrySettings::default()
        },
    };
    queue
        .take(filter, Holder::Plane(holder.to_owned()), LEASE)
        .await
        .expect("the queue answers")
        .pop()
}

/// A queue with project [`PROJECT`], whose tracker holds issue [`ISSUE`], and the handler over
/// both.
struct World {
    db: TestDatabase,
    queue: PgJobQueue,
    admin: Arc<Client>,
    tracker: Arc<Scripted>,
    projects: Served<EffectProject<Scripted>>,
}

impl World {
    /// The world of a project with `tracker.state` when `stateful`.
    async fn new(stateful: bool) -> Self {
        Self::with_role(stateful, TrackerRole::Tracking).await
    }

    /// The world of a project with `tracker.state` when `stateful`, whose tracker key has
    /// `role` in its handle registry.
    async fn with_role(stateful: bool, role: TrackerRole) -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let config: Config = db.config().clone();
        let (admin, connection) = config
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
        let pool = Pool::builder(Manager::new(config, NoTls))
            .max_size(6)
            .wait_timeout(Some(Duration::from_secs(5)))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        let tracker = Arc::new(Scripted::new());
        let projects = Served::default();
        projects.set(
            &ProjectId(PROJECT.to_owned()),
            EffectProject {
                trackers: Arc::new(TrackerHandles::new([(
                    tracker_key(),
                    role,
                    Some(Arc::clone(&tracker)),
                )])),
                tracker_key: tracker_key(),
                state: stateful.then(state_settings),
            },
        );
        Self {
            db,
            queue: PgJobQueue::new(pool),
            admin: Arc::new(admin),
            tracker,
            projects,
        }
    }

    fn handler(&self) -> EffectHandler<Scripted> {
        self.handler_on(&self.queue)
    }

    /// The handler reading and recording on `queue`.
    fn handler_on(&self, queue: &PgJobQueue) -> EffectHandler<Scripted> {
        EffectHandler::shared(queue.clone(), self.projects.clone())
    }

    /// The world's queue behind a [`Relay`] that goes silent as `last` says on the first message
    /// with `trigger` on a connection that has sent `arming`.
    async fn silenced(
        &self,
        arming: &'static str,
        trigger: &'static str,
        last: Last,
    ) -> PgJobQueue {
        let relay = Relay::start(self.db.config(), arming, trigger, last).await;
        PgJobQueue::new(pool(relay.config())).with_silence(relay.silence())
    }

    /// How many `effect` jobs hold a payload key that begins with `prefix`.
    async fn holding(&self, prefix: &str) -> i64 {
        self.count(&format!(
            "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EFFECT' \
             AND EXISTS (SELECT 1 FROM jsonb_object_keys(payload) AS k \
             WHERE starts_with(k, '{prefix}'))"
        ))
        .await
    }

    async fn open(&self, names: &[&str]) -> JobId {
        open(&self.queue, question(ISSUE.0, names)).await
    }

    async fn end(&self, job: &JobId) {
        end(&self.queue, job).await;
    }

    async fn take(&self) -> Taken {
        take(&self.queue, "a").await.expect("the job is ready")
    }

    /// Runs the assignment job, as an executor does, until none is left, and gives whether each
    /// attempt succeeded.
    async fn settle(&self) -> Vec<bool> {
        let mut attempts = Vec::new();
        while let Some(taken) = take(&self.queue, "a").await {
            let ran = self
                .handler()
                .run(taken.job)
                .await
                .map_err(|failed| failed.failure);
            attempts.push(ran.is_ok());
            assert!(attempts.len() < 10, "the job never ends: {attempts:?}");
            match ran {
                Ok(done) => {
                    let outcome = LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded);
                    self.queue
                        .complete(taken.fence, outcome, done.usage, done.successors, None)
                        .await
                        .expect("the job completes");
                }
                Err(failure) => {
                    self.queue
                        .fail(taken.fence, failure, Value::Null, RETRIES)
                        .await
                        .expect("the job fails");
                }
            }
        }
        assert_eq!(self.effects().await, 0, "the job is gone");
        attempts
    }

    async fn count(&self, sql: &str) -> i64 {
        self.admin
            .query_one(sql, &[])
            .await
            .expect("the test database answers")
            .get(0)
    }

    async fn effects(&self) -> i64 {
        self.count("SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EFFECT'")
            .await
    }

    /// An interaction that listed `names`, whom the job has assigned, and that has ended since.
    async fn ended_after_assigning(&self, names: &[&str]) {
        let job = self.open(names).await;
        assert_eq!(self.settle().await, [true]);
        self.end(&job).await;
    }

    /// Starts an executor of short timings with the handler, under `retries`, whose failures and
    /// re-openings the returned list holds.
    fn executor(&self, retries: Retries) -> (PlaneExecutor, Arc<Mutex<Vec<RetryDecision>>>) {
        let failed = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::clone(&failed);
        let mut handlers = Handlers::new();
        handlers.insert(Kind::Job(JobKind::Effect), Arc::new(self.handler()));
        let executor = PlaneExecutor::start(
            self.queue.clone(),
            self.db.config().clone(),
            handlers,
            Vec::new(),
            RetrySettings {
                default: retries,
                ..RetrySettings::default()
            },
            Timings {
                lease: Duration::from_secs(5),
                renew: Duration::from_millis(200),
                expiry_tick: Duration::from_millis(200),
                grace: Duration::ZERO,
                poll: Duration::from_millis(50),
                max_running: 4,
            },
            move |report: &ExecutorReport<'_>| {
                if let ExecutorReport::Failed { decision, .. } = report {
                    reported
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(*decision);
                }
            },
        );
        (executor, failed)
    }

    /// Waits until the exhausted job is re-opened for later with no attempt counted.
    async fn reopened(&self) {
        until("the job to be re-opened", async || {
            self.count(
                "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_EFFECT' \
                 AND status = 'JOB_STATUS_OPEN' AND attempts = 0 \
                 AND not_before > now() + interval '1 minute'",
            )
            .await
                == 1
        })
        .await;
    }

    /// Makes every job due now.
    async fn make_due(&self) {
        self.admin
            .execute("UPDATE mintswarm.jobs SET not_before = now()", &[])
            .await
            .expect("the test database answers");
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

#[tokio::test]
async fn an_opening_assigns_and_an_ending_releases() {
    for stateful in [false, true] {
        let world = World::new(stateful).await;
        world.tracker.assigned_by_a_person("bob");
        let job = world.open(&["ann", "bob"]).await;
        assert_eq!(world.settle().await, [true]);
        assert_eq!(world.tracker.assignees(), ["bob", "ann"]);

        // A second run finds everybody assigned.
        let project = ProjectId(PROJECT.to_owned());
        world
            .queue
            .plan_assignments(&project, &ISSUE)
            .await
            .unwrap();
        assert_eq!(world.settle().await, [true]);
        assert_eq!(world.tracker.inner.writes(), [assigned(&["ann"])]);

        world.end(&job).await;
        // With `tracker.state` the recorded removal makes the job run once more.
        let runs = if stateful {
            vec![true, true]
        } else {
            vec![true]
        };
        assert_eq!(world.settle().await, runs);
        assert_eq!(world.tracker.assignees(), ["bob"], "a person assigned bob");
        let writes = [assigned(&["ann"]), released(&["ann"])];
        assert_eq!(world.tracker.inner.writes(), writes);

        // With nothing open no job is planned, and nothing is left to do.
        world
            .queue
            .plan_assignments(&project, &ISSUE)
            .await
            .unwrap();
        assert_eq!(world.settle().await, Vec::<bool>::new());
        assert_eq!(world.tracker.inner.writes(), writes);
        let items = "SELECT count(*) FROM mintswarm.work_items";
        assert_eq!(world.count(items).await, 0, "no work item is created");
    }
}

#[tokio::test]
async fn an_interaction_that_ended_before_the_first_run_assigns_nobody() {
    let world = World::new(true).await;
    let job = world.open(&["ann"]).await;
    world.end(&job).await;
    assert_eq!(world.settle().await, [true]);
    assert_eq!(world.tracker.inner.writes(), []);
}

#[tokio::test]
async fn another_open_interaction_keeps_its_people() {
    for other in ["open", "blocked", "held", "opened after the answer"] {
        let world = World::new(true).await;
        let answered = world.open(&["ann", "bob"]).await;
        let mut kept = Vec::new();
        if other != "opened after the answer" {
            kept.push(world.open(&["Ann"]).await);
        }
        match other {
            "blocked" => {
                let blocker = world.open(&[]).await;
                let edge = Edge {
                    blocked: kept[0].clone(),
                    blocker,
                    reason: BlockReason::Pipeline,
                };
                world.queue.link(edge).await.expect("the edge is written");
            }
            "held" => {
                let held =
                    "UPDATE mintswarm.jobs SET status = 'JOB_STATUS_CANCELLED' WHERE id = $1";
                let id: i64 = kept[0].0.parse().expect("a decimal id");
                world.admin.execute(held, &[&id]).await.expect("it is held");
            }
            _ => {}
        }
        world.settle().await;
        assert_eq!(world.tracker.assignees(), ["ann", "bob"], "{other}");

        world.end(&answered).await;
        if kept.is_empty() {
            world.open(&["ANN"]).await;
        }
        world.settle().await;
        assert_eq!(world.tracker.assignees(), ["ann"], "{other}");
    }
}

#[tokio::test]
async fn an_interaction_of_another_issue_keeps_nobody() {
    let world = World::new(false).await;
    world.tracker.inner.add_issue(issue(8));
    open(&world.queue, question(8, &["ann"])).await;
    let job = world.open(&["ann"]).await;
    world.settle().await;
    assert_eq!(world.tracker.assignees(), ["ann"]);
    world.end(&job).await;
    world.settle().await;
    assert_eq!(world.tracker.assignees(), Vec::<String>::new());
    assert_eq!(
        world.tracker.inner.assignees(&IssueNumber(8)),
        logins(&["ann"])
    );
}

#[tokio::test]
async fn one_opened_while_the_job_removes_its_person_assigns_them_again() {
    // Without `tracker.state` nothing is recorded, so the next run comes from the opening.
    let world = World::new(false).await;
    world.ended_after_assigning(&["ann"]).await;
    let queue = world.queue.clone();
    world.tracker.at(At::Release, async move {
        open(&queue, question(ISSUE.0, &["ann"])).await;
        Ok(())
    });
    assert_eq!(world.settle().await, [true, true]);
    assert_eq!(world.tracker.assignees(), ["ann"]);
    let writes = [assigned(&["ann"]), released(&["ann"]), assigned(&["ann"])];
    assert_eq!(world.tracker.inner.writes(), writes);
}

#[tokio::test]
async fn an_awaited_approval_keeps_everybody_assigned() {
    for conflict in [false, true] {
        let world = World::new(true).await;
        world.ended_after_assigning(&["ann"]).await;
        if conflict {
            let labels = ["queued", AWAITING_APPROVAL];
            let tracker = &world.tracker.inner;
            tracker.put_conflict(&ISSUE, state_source(), &labels);
        } else {
            world.tracker.set_state(AWAITING_APPROVAL);
        }
        world.open(&["bob"]).await;
        assert_eq!(world.settle().await, [true]);
        assert_eq!(world.tracker.assignees(), ["ann", "bob"]);
    }
}

#[tokio::test]
async fn a_state_that_awaits_no_approval_keeps_nobody() {
    for state in ["queued", "a state nobody configured"] {
        let world = World::new(true).await;
        world.ended_after_assigning(&["ann"]).await;
        world.tracker.set_state(state);
        assert_eq!(world.settle().await, [true, true], "{state}");
        assert_eq!(world.tracker.assignees(), Vec::<String>::new());
        let writes = [assigned(&["ann"]), released(&["ann"])];
        assert_eq!(world.tracker.inner.writes(), writes, "nobody comes back");
    }
}

#[tokio::test]
async fn an_unread_state_removes_nobody_and_still_assigns() {
    let world = World::new(true).await;
    world.ended_after_assigning(&["ann"]).await;
    world.open(&["bob"]).await;
    world.tracker.failing_reads.store(1, Ordering::SeqCst);
    let taken = world.take().await;
    assert!(world.handler().run(taken.job).await.is_err());
    assert_eq!(world.tracker.assignees(), ["ann", "bob"]);
}

/// How the runs around an approval that begins during a removal go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Around {
    Well,
    AssigningFails,
    StateReadFails,
    RemovalStopsHalfway,
    AttemptDropped,
}

#[tokio::test]
async fn an_approval_that_begins_during_a_removal_gets_its_person_back() {
    for around in [
        Around::Well,
        Around::AssigningFails,
        Around::StateReadFails,
        Around::RemovalStopsHalfway,
        Around::AttemptDropped,
    ] {
        let world = World::new(true).await;
        world.ended_after_assigning(&["ann", "bob", "cat"]).await;
        // Somebody took cat off since, so the job does not remove her.
        let cat = Login("cat".to_owned());
        world.tracker.inner.remove_assignee(&ISSUE, &cat);

        let tracker = Arc::clone(&world.tracker);
        world.tracker.at(At::Release, async move {
            tracker.set_state(AWAITING_APPROVAL);
            match around {
                Around::AssigningFails => tracker.inner.fail_next_call(FakeCall::Assign),
                Around::StateReadFails => tracker.failing_reads.store(1, Ordering::SeqCst),
                Around::RemovalStopsHalfway => {
                    tracker.inner.release_named(ISSUE, logins(&["ann"])).await?;
                    return Err(FakeTrackerError::Refused);
                }
                Around::Well | Around::AttemptDropped => {}
            }
            Ok(())
        });
        if around == Around::AttemptDropped {
            let (removed, on_removed) = tokio::sync::oneshot::channel();
            world.tracker.at(At::Released, async move {
                let _ = removed.send(());
                std::future::pending().await
            });
            let run = tokio::spawn(world.handler().run(world.take().await.job));
            on_removed.await.expect("the people are removed");
            run.abort();
            assert_eq!(world.tracker.assignees(), Vec::<String>::new());
            lapse(&world.queue, &world.admin).await;
        }

        let runs = world.settle().await;
        let failed = runs.iter().filter(|ok| !**ok).count();
        let fails = !matches!(around, Around::Well | Around::AttemptDropped);
        assert_eq!(failed, usize::from(fails), "{around:?}: {runs:?}");
        let mut assignees = world.tracker.assignees();
        assignees.sort();
        assert_eq!(assignees, ["ann", "bob"], "{around:?}");
        let removed = world
            .tracker
            .inner
            .writes()
            .iter()
            .any(|write| matches!(write, FakeWrite::Release { .. }));
        assert!(removed, "{around:?}: someone was removed in between");
    }
}

#[tokio::test]
async fn an_attempt_without_its_lease_removes_nobody() {
    for completed_by_another in [false, true] {
        let world = World::new(true).await;
        world.ended_after_assigning(&["ann"]).await;
        let (queue, admin) = (world.queue.clone(), Arc::clone(&world.admin));
        world.tracker.at(At::OwnAssignees, async move {
            lapse(&queue, &admin).await;
            if completed_by_another {
                let taken = take(&queue, "b").await.expect("the job is open again");
                let outcome = LoggedOutcome::Attempt(AttemptOutcomeKind::Succeeded);
                let none = Successors::default();
                queue
                    .complete(taken.fence, outcome, Value::Null, none, None)
                    .await
                    .expect("the other holder completes it");
            }
            Ok(())
        });
        let taken = world.take().await;
        assert!(world.handler().run(taken.job).await.is_err());
        assert_eq!(world.tracker.assignees(), ["ann"]);
        assert_eq!(world.tracker.inner.writes(), [assigned(&["ann"])]);
        world.settle().await;
    }
}

#[tokio::test]
async fn an_unanswered_record_of_a_removal_removes_nobody() {
    for (last, recorded) in [(Last::Passed, 1), (Last::Held, 0)] {
        let world = World::new(true).await;
        world.ended_after_assigning(&["ann"]).await;
        let queue = world.silenced("restore:ann", "COMMIT", last).await;
        let taken = world.take().await;
        let Err(failed) = bounded(world.handler_on(&queue).run(taken.job)).await else {
            panic!("the attempt fails");
        };
        let failure = failed.failure;
        assert_eq!(world.tracker.inner.writes(), [assigned(&["ann"])]);
        // It waits for the queue's lock, so for the end of the unanswered transaction.
        world
            .queue
            .fail(taken.fence, failure, Value::Null, RETRIES)
            .await
            .expect("the job fails");
        assert_eq!(world.holding("restore:ann").await, recorded, "{last:?}");
        assert!(world.settle().await.iter().all(|ok| *ok), "{last:?}");
        assert_eq!(world.tracker.assignees(), Vec::<String>::new());
    }
}

#[tokio::test]
async fn an_unanswered_read_of_the_interactions_changes_nothing() {
    let world = World::new(false).await;
    world.open(&["ann"]).await;
    let queue = world.silenced(ASSIGNING_READ, "ROLLBACK", Last::Held).await;
    let taken = world.take().await;
    let ran = bounded(world.handler_on(&queue).run(taken.job)).await;
    assert!(ran.is_err());
    assert_eq!(world.tracker.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_project_whose_tracker_is_a_source_refuses_the_job_for_good() {
    let world = World::with_role(true, TrackerRole::Source).await;
    world.open(&["ann"]).await;
    let taken = world.take().await;
    let id = taken.job.id.clone();
    let failure = world
        .handler()
        .run(taken.job)
        .await
        .expect_err("a source write is refused")
        .failure;
    assert_eq!(failure.class, RetryClass::Never);
    let decision = world
        .queue
        .fail(taken.fence, failure, Value::Null, RETRIES)
        .await
        .expect("the job fails");
    assert_eq!(decision, Fenced::Accepted(RetryDecision::Refuse));
    let job = id.0.parse::<i64>().expect("a decimal id");
    let attempts = format!("SELECT count(*) FROM mintswarm.job_attempts WHERE job_id = {job}");
    assert_eq!(world.count(&attempts).await, 1, "one attempt is logged");
    let refused =
        format!("SELECT count(*) FROM mintswarm.jobs WHERE id = {job} AND refused_at IS NOT NULL");
    assert_eq!(world.count(&refused).await, 1, "refused_at is set");
    world.make_due().await;
    assert!(take(&world.queue, "b").await.is_none(), "never taken again");
    assert_eq!(world.tracker.calls.load(Ordering::SeqCst), 0);
    assert_eq!(world.tracker.inner.writes(), []);
}

#[tokio::test]
async fn an_unanswered_plan_is_planned_again_into_the_same_job() {
    let world = World::new(false).await;
    world.open(&["ann"]).await;
    assert_eq!(world.settle().await, [true]);
    let queue = world
        .silenced("effect:sync_assignment", "COMMIT", Last::Passed)
        .await;
    let project = ProjectId(PROJECT.to_owned());
    let planned = bounded(queue.plan_assignments(&project, &ISSUE)).await;
    assert!(
        matches!(&planned, Err(PgJobQueueError::Unanswered(error)) if error.may_have_committed()),
        "{planned:?}"
    );
    bounded(queue.plan_assignments(&project, &ISSUE))
        .await
        .expect("the relay answers again");
    assert_eq!(world.effects().await, 1);
    assert_eq!(world.settle().await, [true]);
    assert_eq!(world.tracker.assignees(), ["ann"]);
}

#[tokio::test]
async fn a_failed_call_is_tried_again() {
    let world = World::new(false).await;
    let (_executor, failed) = world.executor(RETRIES);
    world.tracker.inner.fail_next_call(FakeCall::Assign);
    let job = world.open(&["ann"]).await;
    until("the assignment", async || world.effects().await == 0).await;
    assert_eq!(world.tracker.assignees(), ["ann"]);

    world.tracker.inner.fail_next_call(FakeCall::ReleaseNamed);
    world.end(&job).await;
    until("the removal", async || world.effects().await == 0).await;
    assert_eq!(world.tracker.assignees(), Vec::<String>::new());
    let failed = failed.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(failed.len(), 2, "{failed:?}");
}

#[tokio::test]
async fn a_failed_assignment_does_not_keep_a_removal_back() {
    let world = World::new(true).await;
    world.ended_after_assigning(&["ann"]).await;
    world.open(&["a login the tracker never accepts"]).await;
    for _ in 0..2 {
        let refused = async { Err(FakeTrackerError::Refused) };
        world.tracker.at(At::Assign, refused);
    }
    let taken = world.take().await;
    assert!(world.handler().run(taken.job).await.is_err());
    assert_eq!(world.tracker.assignees(), Vec::<String>::new());
}

#[tokio::test]
async fn an_exhausted_job_is_reopened_without_an_escalation() {
    let world = World::new(false).await;
    assert_eq!(world.handler().reopen_exhausted(), Some(PENDING_RETRY));
    for _ in 0..2 {
        let refused = async { Err(FakeTrackerError::Refused) };
        world.tracker.at(At::Assign, refused);
    }
    let (_executor, failed) = world.executor(Retries {
        max_attempts: 2,
        backoff_seconds: 0,
    });
    world.open(&["ann"]).await;
    world.reopened().await;
    world.make_due().await;
    until("the assignment", async || world.effects().await == 0).await;
    assert_eq!(world.tracker.assignees(), ["ann"]);
    let failed = failed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(failed.last(), Some(&RetryDecision::Escalate), "{failed:?}");
    let escalations = "SELECT count(*) FROM mintswarm.jobs \
                       WHERE kind = 'INTERACTION_KIND_ESCALATION'";
    assert_eq!(world.count(escalations).await, 0);
}

/// A handler of `effect` jobs that knows every action and does nothing.
struct KnowsAll;

impl PlaneJobHandler for KnowsAll {
    fn run(&self, _job: mintswarm_proto::job::queue::Job) -> super::HandlerFuture {
        Box::pin(async { Ok(super::Done::default()) })
    }
}

#[tokio::test]
async fn an_unknown_action_waits_for_a_plane_that_knows_it() {
    let world = World::new(true).await;
    let job = |payload: Value, issue: u64| NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: ProjectId(PROJECT.to_owned()),
            issue: Some(IssueNumber(issue)),
        }),
        kind: Kind::Job(JobKind::Effect),
        executor: Executor::Plane,
        payload,
        ..question(issue, &[]).job
    };
    for payload in [json!({ "action": "post_record" }), json!({})] {
        let (executor, failed) = world.executor(Retries {
            max_attempts: 1,
            backoff_seconds: 0,
        });
        world
            .queue
            .insert(vec![job(payload, ISSUE.0)], Vec::new())
            .await
            .expect("the job is stored");
        world.reopened().await;
        drop(executor);
        world.make_due().await;
        assert_eq!(
            *failed.lock().unwrap_or_else(PoisonError::into_inner),
            [RetryDecision::Escalate]
        );
        assert_eq!(world.tracker.calls.load(Ordering::SeqCst), 0);

        let mut handlers = Handlers::new();
        handlers.insert(Kind::Job(JobKind::Effect), Arc::new(KnowsAll));
        let _knowing = PlaneExecutor::start(
            world.queue.clone(),
            world.db.config().clone(),
            handlers,
            Vec::new(),
            RetrySettings::default(),
            Timings::default(),
            |_: &ExecutorReport<'_>| {},
        );
        until("the job to complete", async || world.effects().await == 0).await;
    }
}

#[tokio::test]
async fn a_project_the_plane_does_not_serve_fails_the_attempt() {
    let world = World::new(true).await;
    world.open(&["ann"]).await;
    let nobody: Served<EffectProject<Scripted>> = Served::default();
    let handler = EffectHandler::shared(world.queue.clone(), nobody);
    assert!(handler.run(world.take().await.job).await.is_err());
    assert_eq!(world.tracker.calls.load(Ordering::SeqCst), 0);
}

/// The body the tracker holds for [`ISSUE`] before a rewrite.
const RAW_BODY: &str = "Follows up/stream#5 closely.";
/// The body a body rewrite job asks for.
const NEUTRAL_BODY: &str = "Follows (source reference removed) closely.";

impl World {
    /// Seeds [`ISSUE`] with `body`.
    fn seed_body(&self, body: &str) {
        self.tracker.inner.add_issue(Issue {
            body: body.to_owned(),
            ..issue(ISSUE.0)
        });
    }

    /// Plans the body rewrite job of `issue` that writes [`NEUTRAL_BODY`] over a body read as
    /// `seen`.
    async fn plan_rewrite(&self, issue: IssueNumber, seen: &str) {
        self.queue
            .coalesce(body_rewrite_job(
                &ProjectId(PROJECT.to_owned()),
                &issue,
                body_digest(seen),
                NEUTRAL_BODY.to_owned(),
            ))
            .await
            .expect("the job is planned");
    }

    /// The body rewrites the tracker recorded.
    fn rewrites(&self) -> Vec<FakeWrite> {
        self.tracker
            .inner
            .writes()
            .into_iter()
            .filter(|write| matches!(write, FakeWrite::RewriteIssueBody { .. }))
            .collect()
    }
}

#[tokio::test]
async fn a_body_rewrite_writes_the_planned_body() {
    let world = World::new(false).await;
    world.seed_body(RAW_BODY);
    world.plan_rewrite(ISSUE, RAW_BODY).await;
    assert_eq!(world.settle().await, [true]);
    assert_eq!(
        world.rewrites(),
        [FakeWrite::RewriteIssueBody {
            issue: ISSUE,
            body: NEUTRAL_BODY.to_owned(),
        }]
    );
    let held = world
        .tracker
        .inner
        .read_issue_body(ISSUE)
        .await
        .expect("the issue is held");
    assert_eq!(held, NEUTRAL_BODY);
}

#[tokio::test]
async fn a_body_changed_since_the_plan_is_not_written() {
    let world = World::new(false).await;
    world.seed_body("A person rewrote it, up/stream#6 now.");
    world.plan_rewrite(ISSUE, RAW_BODY).await;
    assert_eq!(world.settle().await, [true]);
    assert_eq!(world.rewrites(), []);
}

#[tokio::test]
async fn a_body_rewrite_of_a_missing_issue_completes_with_no_write() {
    let world = World::new(false).await;
    world.plan_rewrite(IssueNumber(99), RAW_BODY).await;
    assert_eq!(world.settle().await, [true], "one attempt, no retry");
    assert_eq!(world.rewrites(), []);
}

#[tokio::test]
async fn a_failed_body_read_is_tried_again() {
    let world = World::new(false).await;
    world.seed_body(RAW_BODY);
    world.plan_rewrite(ISSUE, RAW_BODY).await;
    world.tracker.inner.fail_next_call(FakeCall::ReadIssueBody);
    assert_eq!(world.settle().await, [false, true]);
    assert_eq!(world.rewrites().len(), 1);
}

#[tokio::test]
async fn a_body_rewrite_on_a_source_key_is_refused_for_good() {
    let world = World::with_role(false, TrackerRole::Source).await;
    world.seed_body(RAW_BODY);
    world.plan_rewrite(ISSUE, RAW_BODY).await;
    let taken = world.take().await;
    let id = taken.job.id.clone();
    let failure = world
        .handler()
        .run(taken.job)
        .await
        .expect_err("a source write is refused")
        .failure;
    assert_eq!(failure.class, RetryClass::Never);
    let decision = world
        .queue
        .fail(taken.fence, failure, Value::Null, RETRIES)
        .await
        .expect("the job fails");
    assert_eq!(decision, Fenced::Accepted(RetryDecision::Refuse));
    let job = id.0.parse::<i64>().expect("a decimal id");
    let refused =
        format!("SELECT count(*) FROM mintswarm.jobs WHERE id = {job} AND refused_at IS NOT NULL");
    assert_eq!(world.count(&refused).await, 1, "refused_at is set");
    world.make_due().await;
    assert!(take(&world.queue, "b").await.is_none(), "never taken again");
    assert_eq!(world.tracker.calls.load(Ordering::SeqCst), 0);
    assert_eq!(world.tracker.inner.writes(), []);
}

#[tokio::test]
async fn a_body_rewrite_without_its_body_fails_before_any_read() {
    let world = World::new(false).await;
    world
        .queue
        .insert(
            vec![NewJob {
                scope: NewJobScope::Service(ServiceScope {
                    project: ProjectId(PROJECT.to_owned()),
                    issue: Some(ISSUE),
                }),
                kind: Kind::Job(JobKind::Effect),
                executor: Executor::Plane,
                payload: json!({ "action": "neutralise_body", "seen": "ab" }),
                ..question(ISSUE.0, &[]).job
            }],
            Vec::new(),
        )
        .await
        .expect("the job is stored");
    assert!(world.handler().run(world.take().await.job).await.is_err());
    assert_eq!(world.tracker.calls.load(Ordering::SeqCst), 0);
}
