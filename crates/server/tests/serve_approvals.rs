//! Approvals and the keeper in `serve`, over the in-memory tracker and a real database, with no
//! session involved: an `Approve` issue comment the host ingests is recorded by the plane, an
//! approving review on a ready factory pull request gets `mintswarm/landing` set to `success`
//! and is squash-merged, a refusal on one that is not ready is appended to the watch log the
//! loader opened as a `plane.merge_refused` plane event, a refused pull request is merged once the
//! bee resolves its last open review thread, a person the approval's release took off an issue is
//! assigned again while an open interaction lists them, a command posted while `serve` was down is judged by
//! the start sweep, and the built binary's `approvals` subcommand plans an issue's pair and a pull
//! request's evaluation.
//!
//! Every wait polls with a bounded deadline. Runs only with `--features pg-tests` and a local
//! Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::{
    AWAITING_APPROVAL, AWAITING_MERGE, Action, ActionTable, ActionTrust, PLAN_APPROVED, People,
    REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode, Trust, TrustPermission,
};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::executor::{
    Done, ExecutorReport, HandlerFuture, Handlers, PlaneExecutor, PlaneJobHandler, Timings,
};
use mintswarm_core::facts::plane::plane_origin;
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::store::MemoryCheckpoints;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::record;
use mintswarm_core::testing::tracker::{FakeCall, FakePulls, FakeTracker, FakeWrite};
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::watch::{
    AdmissionSettings, Filter, MERGE_REFUSED_KIND, MemoryWatchLog, ProjectActions,
    ProjectAdmission, ProjectSenders, Retention, Senders, WatchLog,
};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId, RevId};
use mintswarm_domain::queue::Retries;
use mintswarm_domain::records::Json;
use mintswarm_domain::source_ref::SourceRefs;
use mintswarm_domain::tracker::{
    Artifact, ChangedFile, CheckRun, CheckSuite, CombinedStatus, Comment, Issue, IssueType, Kinds,
    Login, PullDetail, RepoRole, RequestedReviewers, Review, ReviewThread,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    Job, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings, Successors,
};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, WorkItemKind};
use mintswarm_proto::watch::v1::{WatchFilter, watch_event};
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{BindingEntry, PackageKind, binding_list};
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::decision::{Marker, Ruling, answer_of, read};
use mintswarm_server::serve::{ApiListener, Report, host};
use mintswarm_server::state_sync::{
    Built, DeliveryRelay, LoadSetup, LoadedOnce, ProjectBuilder, Tables, Tracked,
    load_projects_after,
};
use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind, router};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_postgres::NoTls;
use tower::ServiceExt;

const PROJECT: &str = "widgets";
const REPO: &str = "acme/widgets";
const MAINTAINER: &str = "maintainer";
const BEE: &str = "bee[bot]";
const KEEPER: &str = "keeper[bot]";
const KEEPER_APP: &str = "keeper";
const WORK_BRANCH: &str = "main";
const SECRET: &[u8] = b"an approvals test secret";

/// The plan artefact's body, which the package binds.
const PLAN_BODY: &str = "# Main\n";
/// The sha256 of [`PLAN_BODY`].
const SHA: &str = "3f81d490fecff0e6614b0e887b18b80cca52a9c51b6ddbb8557d4d416fabc909";
/// The plan's artefact number.
const PLAN_ARTIFACT: u64 = 2;
/// The decision artefact's number.
const DECISION_ARTIFACT: u64 = 3;

/// Short timings: a 1 s lease renewed every 200 ms, a 200 ms expiry tick and a 100 ms poll.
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

type FakeTables = Tables<FakeTracker, MemoryBlobs, MemoryCheckpoints>;
type Reports = Arc<Mutex<Vec<Report>>>;

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// The settings `widgets` loads: trusting the maintainer, in field mode, with the issue's owner
/// approving plans, code owners approving pull requests and the keeper App merging on [`REPO`].
/// Any other repository trusts no one, so the approvals and merges below are judged by the table
/// of the repository the evaluator serves.
fn admission_settings() -> AdmissionSettings {
    let owner = ActionTrust {
        people: People::IssueOwner,
        apps: Vec::new(),
        required_checks: Vec::new(),
    };
    AdmissionSettings {
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![login(MAINTAINER)],
            ..Trust::default()
        },
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: Some(StateSettings {
            source: field_source(),
            status: StatusMode::Off,
            options: REQUIRED_OPTIONS
                .iter()
                .chain(&[PLAN_APPROVED])
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        }),
        actions: ProjectActions::default().with_repository(
            REPO,
            ActionTable::default()
                .with(Action::ApprovePlan, owner)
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
                        apps: vec![KEEPER_APP.to_owned()],
                        required_checks: Vec::new(),
                    },
                ),
        ),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        short_title: None,
    }
}

/// Seeds the maintainer's trusted issue `number` with `value`.
fn seed_issue(fake: &FakeTracker, number: u64, value: &str) {
    fake.add_issue(Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".to_owned(),
        labels: vec!["mintswarm".to_owned()],
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: login(MAINTAINER),
        author_is_bot: false,
        url: format!("https://github.com/{REPO}/issues/{number}"),
        state_reason: None,
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    });
    fake.put_field(&IssueNumber(number), field_source(), value);
    fake.set_role(login(MAINTAINER), RepoRole::Write);
}

/// A comment on `number` by `author`, at `time`.
fn comment(id: u64, number: u64, author: &str, time: &str, body: &str) -> Comment {
    Comment {
        id,
        author: login(author),
        author_is_bot: author.ends_with("[bot]"),
        body: body.to_owned(),
        created_at: time.to_owned(),
        updated_at: time.to_owned(),
        url: format!("https://github.com/{REPO}/issues/{number}#issuecomment-{id}"),
    }
}

/// Seeds issue `number` waiting on the approval of a plan: `awaiting approval`, the bee's plan
/// package binding the plan artefact, and the artefact.
fn seed_awaiting_plan(fake: &FakeTracker, number: u64) {
    seed_plan_package(fake, number, &[], "Please approve.");
}

/// [`seed_awaiting_plan`] with a judged decision: the package's Mode line links the `decision`
/// artefact, which the evaluation writes the approval into after its release.
fn seed_awaiting_judged_plan(fake: &FakeTracker, number: u64) {
    let tree = Json::Object(vec![(
        "decision".to_owned(),
        Json::String("human".to_owned()),
    )]);
    let body = json::to_file_text(&tree, Style::DISK);
    let entry = BindingEntry {
        kind: ArtefactKind::Decision,
        sha256: digest(canonical(&body).as_bytes()),
        number: DECISION_ARTIFACT,
    };
    let url = format!("https://github.com/{REPO}/issues/{number}");
    let mode = format!(
        "- **Mode `shadow`:** decision **human**, `judged_decision` **auto** \
         ([decision]({url}/artifacts/{DECISION_ARTIFACT}), [shadow record]({url}#issuecomment-9)).\n"
    );
    seed_plan_package(fake, number, &[entry], &mode);
    let name = "Plan approval decision".to_owned();
    fake.add_artifact(
        &IssueNumber(number),
        DECISION_ARTIFACT,
        Artifact { name, body },
    );
}

/// Seeds issue `number` waiting on the approval of a plan whose package binds the plan and
/// `more`, with `tail` after its binding list.
fn seed_plan_package(fake: &FakeTracker, number: u64, more: &[BindingEntry], tail: &str) {
    seed_issue(fake, number, AWAITING_APPROVAL);
    let mut entries = vec![BindingEntry {
        kind: ArtefactKind::Plan,
        sha256: SHA.to_owned(),
        number: PLAN_ARTIFACT,
    }];
    entries.extend_from_slice(more);
    let package = format!(
        "{}\n{}\n{}{tail}",
        PackageKind::Plan.marker(),
        PackageKind::Plan.digest_line(SHA),
        binding_list(&entries)
    );
    fake.add_comment(
        &IssueNumber(number),
        comment(10, number, BEE, "2026-12-12T09:00:00Z", &package),
    );
    fake.add_artifact(
        &IssueNumber(number),
        PLAN_ARTIFACT,
        Artifact {
            name: "Plan".to_owned(),
            body: PLAN_BODY.to_owned(),
        },
    );
}

/// Seeds a ready factory pull request `pr` on the branch of issue `issue`, which is
/// `awaiting merge`: open, mergeable, approved at its head by the maintainer, its one code
/// owner, every thread resolved and its checks green. Gives the head.
fn seed_ready_pull(fake: &FakeTracker, pr: u64, issue: u64) -> RevId {
    let head = RevId("a".repeat(40));
    let base = RevId("f".repeat(40));
    let number = PrNumber(pr);
    seed_issue(fake, issue, AWAITING_MERGE);
    fake.add_issue(Issue {
        number: IssueNumber(pr),
        title: "feat(core): a change".to_owned(),
        body: String::new(),
        state: "open".to_owned(),
        labels: Vec::new(),
        issue_type: None,
        type_name: None,
        author: login(BEE),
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
        base: BranchName(WORK_BRANCH.to_owned()),
        branch: BranchName(format!("mintswarm/{issue}-a-change")),
        head: head.clone(),
        head_repo: Some(REPO.to_owned()),
        labels: Vec::new(),
        mergeable: Some(true),
        mergeable_state: Some("clean".to_owned()),
        merged: false,
        merge_commit: None,
        changed_files: 1,
        // The bee's `mintswarm/` head: a pipeline pull request, which the keeper merges.
        author: Some(login(BEE)),
        body: String::new(),
        created_at: "2026-12-12T08:00:00Z".to_owned(),
        merged_at: None,
        merged_by: None,
        updated_at: None,
        closed_at: None,
    });
    fake.put_file(&base, ".github/CODEOWNERS", &format!("* @{MAINTAINER}\n"));
    fake.set_branch_head(&BranchName(WORK_BRANCH.to_owned()), base);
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
            author: login(MAINTAINER),
            state: "APPROVED".to_owned(),
            submitted_at: Some("2026-12-12T09:30:00Z".to_owned()),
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
    head
}

/// Builds every project over the one fake tracker.
struct FakeBuilder {
    fake: Arc<FakeTracker>,
}

impl ProjectBuilder for FakeBuilder {
    type Tracker = FakeTracker;
    type Blobs = MemoryBlobs;
    type Store = MemoryCheckpoints;

    fn build(
        &self,
        _: &str,
        _: &AdmissionSettings,
        _: &ResolvedSources,
    ) -> Result<Built<FakeTracker, MemoryBlobs, MemoryCheckpoints>, String> {
        Ok(Built {
            tracker: Arc::clone(&self.fake),
            blobs: Arc::new(MemoryBlobs::new()),
            store: Arc::new(MemoryCheckpoints::new()),
            keeper: login(KEEPER),
            peers: vec![login(BEE)],
            // As `serve` gives them from the bee's config.
            bees: vec![login(BEE)],
        })
    }

    fn build_source(
        &self,
        repository: &str,
        _: &str,
        settings: &AdmissionSettings,
        sources: &ResolvedSources,
    ) -> Result<Built<FakeTracker, MemoryBlobs, MemoryCheckpoints>, String> {
        self.build(repository, settings, sources)
    }
}

struct World {
    db: TestDatabase,
    admin: tokio_postgres::Client,
    queue: PgJobQueue,
    fake: Arc<FakeTracker>,
    tables: FakeTables,
    relay: DeliveryRelay,
    pulls: Arc<FakePulls>,
    admission: ProjectAdmission,
    reports: Reports,
    // Held for the world's life: dropping them stops the tasks.
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for World {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// A job queue on `db`, whose schema is ready.
async fn queue_on(db: &TestDatabase) -> PgJobQueue {
    mintswarm_core::plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
        .expect("the pool settings are valid")
        .await
}

fn collect(reports: &Reports) -> impl Fn(&Report) + Send + Sync + 'static {
    let reports = Arc::clone(reports);
    move |report: &Report| {
        reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(report.clone());
    }
}

/// A migrated database holding the project `widgets`, the tables and relay, and the relay's
/// drain running; nothing is loaded yet.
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
    let queue = queue_on(&db).await;
    let fake = FakeTracker::new(login(KEEPER)).with_own_logins(vec![login(KEEPER), login(BEE)]);
    fake.set_now("2026-12-12T10:00:00Z");
    let tables = FakeTables::default();
    let (relay, drain) = DeliveryRelay::new(tables.hand_offs.clone(), tables.swept.clone(), 64);
    let reports = Reports::default();
    let drained = tokio::spawn(drain.run(queue.clone(), collect(&reports)));
    World {
        db,
        admin,
        queue,
        fake: Arc::new(fake),
        tables,
        relay,
        pulls: Arc::new(FakePulls::new()),
        admission: ProjectAdmission::default(),
        reports,
        tasks: vec![drained],
    }
}

impl World {
    /// Loads `widgets` as its trust loop would, its work branch `main`, and waits until its
    /// hand-off is in the tables. Its start sweep is planned.
    async fn load(&mut self) {
        self.load_with(None, Arc::new(|_: &str| {})).await;
    }

    /// [`World::load`] as `serve`'s loader runs it: after `watch_log`, when given, has opened,
    /// with each evaluation's line going to `sink`.
    async fn load_with(
        &mut self,
        watch_log: Option<Arc<MemoryWatchLog>>,
        sink: mintswarm_core::state_sync::queue::Sink,
    ) {
        self.admission.set(&project(), admission_settings());
        self.admission
            .record_verdict(&project(), ProbeVerdict::Passed);
        let (loaded, ids) = mpsc::unbounded_channel();
        loaded.send(project()).expect("the loader listens");
        let setup = LoadSetup {
            builder: FakeBuilder {
                fake: Arc::clone(&self.fake),
            },
            queue: self.queue.clone(),
            admission: self.admission.clone(),
            announced: LoadedOnce::new(loaded.clone(), self.admission.clone()),
            senders: ProjectSenders::default(),
            sources: HashMap::from([(
                project(),
                Ok(ResolvedSources::fixture(SourceRefs::empty())),
            )]),
            repositories: HashMap::from([(
                project(),
                Tracked {
                    repository: REPO.to_owned(),
                    work_branch: BranchName(WORK_BRANCH.to_owned()),
                    required_ci: vec!["gates".to_owned()],
                    code_repositories: vec![],
                    decision_tracker: record(PROJECT, &[(REPO, WORK_BRANCH)], REPO)
                        .decision_tracker()
                        .clone(),
                    trackers: record(PROJECT, &[(REPO, WORK_BRANCH)], REPO)
                        .trackers()
                        .to_vec(),
                },
            )]),
            commands_since: None,
            tables: self.tables.clone(),
            relay: self.relay.clone(),
            sink,
            origin: plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host"),
            priority: None,
        };
        let reports = collect(&self.reports);
        let open = watch_log.map(|store| async move {
            // The open finishes only after the loader has started waiting on it.
            tokio::time::sleep(Duration::from_millis(50)).await;
            store
        });
        self.tasks.push(tokio::spawn(async move {
            load_projects_after(open, ids, setup, reports).await;
        }));
        until("the project to load", async || {
            self.tables.hand_offs.get(&project()).is_some()
        })
        .await;
    }

    /// An executor with `serve`'s `evaluate`, `sweep` and `sweep_commit` handlers over the
    /// world's tables, and a `reconcile` handler that completes at once, so each evaluation a
    /// delivery blocks on its number's `reconcile` runs. Without `sweep`, the start sweep is
    /// left on the queue.
    async fn executor(&self, sweep: bool) -> PlaneExecutor {
        let mut kinds = vec![JobKind::Evaluate];
        if sweep {
            kinds.extend([JobKind::Sweep, JobKind::SweepCommit]);
        }
        self.executor_of(&kinds, RetrySettings::default()).await
    }

    /// [`World::executor`] with the handlers of `kinds` beside `reconcile`'s, under `retries`.
    async fn executor_of(&self, kinds: &[JobKind], retries: RetrySettings) -> PlaneExecutor {
        let mut all = Handlers::new();
        self.tables.register(
            &mut all,
            &self.queue,
            PgItemDag::new(self.queue.pool().clone()),
            Arc::clone(&self.pulls),
            self.admission.clone(),
            ProjectSenders::default(),
            Arc::new(|_: &str| {}),
        );
        let mut handlers = Handlers::new();
        for kind in kinds {
            handlers.insert(Kind::Job(*kind), Arc::clone(&all[&Kind::Job(*kind)]));
        }
        handlers.insert(Kind::Job(JobKind::Reconcile), Arc::new(Reconciled));
        PlaneExecutor::start(
            queue_on(&self.db).await,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            retries,
            TIMINGS,
            |_: &ExecutorReport<'_>| {},
        )
    }

    /// The comments the plane posted on `number`.
    fn posted_on(&self, number: u64) -> Vec<String> {
        self.fake
            .writes()
            .into_iter()
            .filter_map(|write| match write {
                FakeWrite::PostComment { issue, body } if issue.0 == number => Some(body),
                _ => None,
            })
            .collect()
    }

    /// The `plan approved` record on `number` that answers comment `answered`, if posted.
    fn plan_record(&self, number: u64, answered: u64) -> Option<String> {
        self.posted_on(number).into_iter().find(|body| {
            body.starts_with("<!-- mintswarm: plan approved -->")
                && answer_of(body) == Some(answered)
        })
    }

    /// How many jobs of `kind` are on the queue.
    async fn jobs(&self, kind: &str) -> i64 {
        self.count("SELECT count(*) FROM mintswarm.jobs WHERE kind = $1", kind)
            .await
    }

    /// How many attempts of jobs of `kind` have ended.
    async fn attempts(&self, kind: &str) -> i64 {
        self.count(
            "SELECT count(*) FROM mintswarm.job_attempts WHERE kind = $1",
            kind,
        )
        .await
    }

    async fn count(&self, sql: &str, kind: &str) -> i64 {
        self.admin
            .query_one(sql, &[&kind])
            .await
            .expect("the test database answers")
            .get(0)
    }

    fn field(&self, number: u64) -> Option<String> {
        self.fake.field(&IssueNumber(number), &field_source())
    }
}

/// A `reconcile` handler that completes at once.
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
// The host.

/// A host task over an in-memory watch log with the world's relay, and the receiver it ingests
/// from.
struct Hosted {
    receiver: Receiver,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn hosted(world: &World) -> Hosted {
    let secret = Secret::new(SECRET.to_vec()).expect("the secret is not empty");
    let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let routes =
        ProjectRoutes::new(&[record(PROJECT, &[(REPO, WORK_BRANCH)], REPO)]).expect("one project");
    let reports = collect(&world.reports);
    let relay = world.relay.clone();
    let task = tokio::spawn(async move {
        let _ = host(
            Arc::new(MemoryWatchLog::new()),
            ProjectSenders::new(
                Senders::new(&Trust::default(), vec![login(KEEPER), login(BEE)]),
                routes,
            ),
            deliveries,
            ApiListener::watch_only(listener),
            Retention::new(Duration::from_secs(86_400), 1000).expect("valid retention"),
            Some(relay),
            reports,
        )
        .await;
    });
    Hosted { receiver, task }
}

fn signature(body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET).expect("HMAC takes keys of any length");
    mac.update(body);
    let hex: String = mac
        .finalize()
        .into_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256={hex}")
}

/// Posts the signed delivery `delivery` of `event` with `body` to the keeper's path, and gives
/// the status.
async fn post(receiver: &Receiver, event: &str, delivery: &str, body: &Value) -> StatusCode {
    let body = serde_json::to_vec(body).expect("the body serialises");
    let request = Request::post("/github/webhook/keeper")
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", signature(&body))
        .body(Body::from(body))
        .expect("a request");
    router(receiver.clone())
        .oneshot(request)
        .await
        .expect("the router answers")
        .status()
}

fn user(name: &str) -> Value {
    let kind = if name.ends_with("[bot]") {
        "Bot"
    } else {
        "User"
    };
    json!({ "login": name, "type": kind })
}

// ---------------------------------------------------------------------------------------------
// The acceptance tests.

#[tokio::test]
async fn an_issue_comment_approve_is_recorded_by_the_plane() {
    let mut world = world().await;
    seed_awaiting_plan(&world.fake, 4);
    world.fake.add_comment(
        &IssueNumber(4),
        comment(11, 4, MAINTAINER, "2026-12-12T09:10:00Z", "Approve"),
    );
    world.load().await;
    // The start sweep stays on the queue: only the delivery's evaluation runs.
    let _executor = world.executor(false).await;
    let host = hosted(&world).await;
    let body = json!({
        "action": "created",
        "issue": { "number": 4, "user": user(MAINTAINER) },
        "comment": { "id": 11, "body": "Approve", "user": user(MAINTAINER) },
        "repository": { "full_name": REPO },
        "sender": user(MAINTAINER),
    });
    assert_eq!(
        post(&host.receiver, "issue_comment", "d-approve", &body).await,
        StatusCode::ACCEPTED
    );
    until("the plan approved record and value", async || {
        world.plan_record(4, 11).is_some() && world.field(4).as_deref() == Some(PLAN_APPROVED)
    })
    .await;
    assert!(world.fake.reacted(11));
    let records = world
        .posted_on(4)
        .iter()
        .filter(|body| {
            matches!(
                read(body),
                Some(Marker::Decision {
                    kind: PackageKind::Plan,
                    ruling: Ruling::Approved,
                    answer: Some(11),
                })
            )
        })
        .count();
    assert_eq!(records, 1, "{:?}", world.posted_on(4));
}

/// The maintainer's `Approve` of issue 4, seeded and delivered to `host`.
async fn approve(world: &World, host: &Hosted) {
    world.fake.add_comment(
        &IssueNumber(4),
        comment(11, 4, MAINTAINER, "2026-12-12T09:10:00Z", "Approve"),
    );
    let body = json!({
        "action": "created",
        "issue": { "number": 4, "user": user(MAINTAINER) },
        "comment": { "id": 11, "body": "Approve", "user": user(MAINTAINER) },
        "repository": { "full_name": REPO },
        "sender": user(MAINTAINER),
    });
    assert_eq!(
        post(&host.receiver, "issue_comment", "d-approve", &body).await,
        StatusCode::ACCEPTED
    );
}

/// Retries that come at once.
fn quick_retries() -> RetrySettings {
    RetrySettings {
        default: Retries {
            max_attempts: 5,
            backoff_seconds: 0,
        },
        ..RetrySettings::default()
    }
}

#[tokio::test]
async fn a_person_an_open_interaction_lists_is_assigned_again_after_the_release() {
    for decision_write_fails in [false, true] {
        let mut world = world().await;
        seed_awaiting_judged_plan(&world.fake, 4);
        world.load().await;
        let kinds = [JobKind::Evaluate, JobKind::Effect];
        let _executor = world.executor_of(&kinds, quick_retries()).await;
        let host = hosted(&world).await;
        let question = RecordedJob {
            job: NewJob {
                scope: NewJobScope::Item(NewWorkItem {
                    project: project(),
                    issue: IssueNumber(4),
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
                assigned_logins: vec!["ann".to_owned()],
                ..NewInteraction::default()
            }),
        };
        world
            .queue
            .insert(vec![question], Vec::new())
            .await
            .expect("the question is stored");
        until("the opening's assignment", async || {
            world.jobs("JOB_KIND_EFFECT").await == 0
        })
        .await;
        assert_eq!(world.fake.assignees(&IssueNumber(4)), [login("ann")]);

        if decision_write_fails {
            world.fake.fail_next_call(FakeCall::UpdateArtifact);
        }
        approve(&world, &host).await;
        until("the approval to be written down", async || {
            world
                .fake
                .writes()
                .iter()
                .any(|write| matches!(write, FakeWrite::UpdateArtifact { .. }))
        })
        .await;
        until("the assignment after the release", async || {
            world.fake.assignees(&IssueNumber(4)) == [login("ann")]
                && world.jobs("JOB_KIND_EFFECT").await == 0
        })
        .await;
        let writes = world.fake.writes();
        let released = writes
            .iter()
            .position(|write| matches!(write, FakeWrite::Release { logins, .. } if *logins == [login("ann")]))
            .expect("the decision released ann");
        assert!(
            writes[released..].iter().any(
                |write| matches!(write, FakeWrite::Assign { logins, .. } if *logins == [login("ann")])
            ),
            "{writes:?}"
        );
        let runs = world.attempts("JOB_KIND_EVALUATE").await;
        assert_eq!(runs > 1, decision_write_fails, "{runs} evaluations");
    }
}

#[tokio::test]
async fn an_evaluation_without_an_open_interaction_plans_no_assignment() {
    let mut world = world().await;
    seed_awaiting_plan(&world.fake, 4);
    world.load().await;
    // The `effect` jobs stay on the queue, so one that was planned is still there.
    let _executor = world
        .executor_of(&[JobKind::Evaluate], quick_retries())
        .await;
    let host = hosted(&world).await;
    approve(&world, &host).await;
    until("the approval's evaluation", async || {
        world.plan_record(4, 11).is_some() && world.attempts("JOB_KIND_EVALUATE").await == 1
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_EFFECT").await, 0);
}

#[tokio::test]
async fn an_approving_review_on_a_ready_pr_is_squash_merged() {
    let mut world = world().await;
    let head = seed_ready_pull(&world.fake, 40, 7);
    world.load().await;
    let _executor = world.executor(false).await;
    let host = hosted(&world).await;
    let body = json!({
        "action": "submitted",
        "review": { "id": 1, "state": "approved", "body": "", "user": user(MAINTAINER) },
        "pull_request": {
            "number": 40,
            "user": user(BEE),
            "head": { "ref": "mintswarm/7-a-change", "sha": head.0 },
        },
        "repository": { "full_name": REPO },
        "sender": user(MAINTAINER),
    });
    assert_eq!(
        post(&host.receiver, "pull_request_review", "d-review", &body).await,
        StatusCode::ACCEPTED
    );
    let merged = async || {
        world
            .fake
            .writes()
            .into_iter()
            .find_map(|write| match write {
                FakeWrite::Merge { sha, title, .. } => Some((sha, title)),
                _ => None,
            })
    };
    until("the squash merge", async || merged().await.is_some()).await;
    assert_eq!(
        merged().await,
        Some((head.clone(), "feat(core): a change (#40)".to_owned()))
    );
    // The merge-ready record came first, naming the head.
    let writes = world.fake.writes();
    let record = writes
        .iter()
        .position(|write| {
            matches!(write, FakeWrite::PostComment { issue, body }
            if issue.0 == 40 && read(body) == Some(Marker::MergeReady))
        })
        .expect("the merge-ready record");
    let merge = writes
        .iter()
        .position(|write| matches!(write, FakeWrite::Merge { .. }))
        .expect("the merge");
    assert!(record < merge, "{writes:?}");
    // A pipeline pull request gets no skipped post, but the success post on its head, before
    // the merge.
    let posts = world.fake.posted_check_runs();
    assert_eq!(posts.len(), 1, "{posts:?}");
    assert_eq!(posts[0].sha, head);
    assert_eq!(posts[0].name, "mintswarm/landing");
    assert_eq!(posts[0].state, mintswarm_github::CheckRunState::Success);
    assert!(posts[0].writes_before <= merge, "{posts:?}");
    // The review planned the pull request's evaluate alone: no reconcile for it.
    let reconciles: i64 = world
        .admin
        .query_one(
            "SELECT count(*) FROM mintswarm.jobs WHERE coalesce_key = $1",
            &[&format!("reconcile:{PROJECT}:{REPO}#40")],
        )
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(reconciles, 0);
}

#[tokio::test]
async fn a_refusal_is_appended_through_the_watch_log_the_loader_opened() {
    let mut world = world().await;
    let head = seed_ready_pull(&world.fake, 40, 7);
    world.fake.set_review_threads(
        &PrNumber(40),
        vec![ReviewThread {
            id: "T1".to_owned(),
            resolved: false,
            first_author: None,
            first_body: None,
            later_authors: Vec::new(),
        }],
    );
    let store = Arc::new(MemoryWatchLog::new());
    let lines = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink_lines = Arc::clone(&lines);
    world
        .load_with(
            Some(Arc::clone(&store)),
            Arc::new(move |line: &str| {
                sink_lines
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(serde_json::from_str(line).expect("a JSON line"));
            }),
        )
        .await;
    assert!(
        world.tables.plane_events.get().is_some(),
        "the loader set the appender before loading"
    );
    let _executor = world.executor(false).await;
    let host = hosted(&world).await;
    let body = json!({
        "action": "submitted",
        "review": { "id": 1, "state": "approved", "body": "", "user": user(MAINTAINER) },
        "pull_request": {
            "number": 40,
            "user": user(BEE),
            "head": { "ref": "mintswarm/7-a-change", "sha": head.0 },
        },
        "repository": { "full_name": REPO },
        "sender": user(MAINTAINER),
    });
    assert_eq!(
        post(&host.receiver, "pull_request_review", "d-refused", &body).await,
        StatusCode::ACCEPTED
    );
    let filter = Filter::new(WatchFilter {
        kinds: vec![MERGE_REFUSED_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    let refusals = async || {
        store
            .read_after(None, &filter, 10, false)
            .await
            .expect("the memory store reads")
            .events
    };
    until("the plane event", async || !refusals().await.is_empty()).await;
    let events = refusals().await;
    assert_eq!(events.len(), 1, "{events:?}");
    let Some(watch_event::Body::MergeRefused(refused)) = &events[0].body else {
        panic!("a merge refusal body: {events:?}");
    };
    assert_eq!(refused.head_sha, head.0);
    assert_eq!(refused.reasons, ["UnresolvedThreads"]);
    assert_eq!(refused.issue, 7);
    let appended = lines
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|line| line["evaluator"] == "keeper-merge" && line["plane_event"] == "appended");
    assert!(
        appended,
        "{:?}",
        lines.lock().unwrap_or_else(PoisonError::into_inner)
    );
    assert!(world.posted_on(40).iter().any(|body| matches!(
        read(body),
        Some(Marker::MergeRefused(at)) if at == head
    )));
}

#[tokio::test]
async fn resolving_the_last_thread_of_an_approved_pr_merges_it_without_a_sweep() {
    let mut world = world().await;
    let head = seed_ready_pull(&world.fake, 40, 7);
    let thread = |resolved: bool| ReviewThread {
        id: "T1".to_owned(),
        resolved,
        first_author: Some(login(BEE)),
        first_body: Some("**F1 · major** (round 1): It breaks.".to_owned()),
        later_authors: Vec::new(),
    };
    world
        .fake
        .set_review_threads(&PrNumber(40), vec![thread(false)]);
    world.load().await;
    // No sweep runs: only the two deliveries plan an evaluation.
    let _executor = world.executor(false).await;
    let host = hosted(&world).await;
    let pull_request = json!({
        "number": 40,
        "user": user(BEE),
        "head": { "ref": "mintswarm/7-a-change", "sha": head.0 },
    });
    let review = json!({
        "action": "submitted",
        "review": { "id": 1, "state": "approved", "body": "", "user": user(MAINTAINER) },
        "pull_request": pull_request,
        "repository": { "full_name": REPO },
        "sender": user(MAINTAINER),
    });
    assert_eq!(
        post(&host.receiver, "pull_request_review", "d-review", &review).await,
        StatusCode::ACCEPTED
    );
    until("the refusal at the head", async || {
        world
            .posted_on(40)
            .iter()
            .any(|body| matches!(read(body), Some(Marker::MergeRefused(at)) if at == head))
    })
    .await;
    let merges = async || {
        world
            .fake
            .writes()
            .into_iter()
            .filter_map(|write| match write {
                FakeWrite::Merge { sha, .. } => Some(sha),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(merges().await.is_empty());
    // The bee resolves the thread, as an address round does, so it sends the delivery.
    world
        .fake
        .set_review_threads(&PrNumber(40), vec![thread(true)]);
    let resolved = json!({
        "action": "resolved",
        "thread": { "node_id": "T1", "comments": [] },
        "pull_request": pull_request,
        "repository": { "full_name": REPO },
        "sender": user(BEE),
    });
    assert_eq!(
        post(
            &host.receiver,
            "pull_request_review_thread",
            "d-resolved",
            &resolved
        )
        .await,
        StatusCode::ACCEPTED
    );
    until("the squash merge", async || !merges().await.is_empty()).await;
    assert_eq!(merges().await, [head]);
    // Neither evaluation wrote to a thread, so neither sent a delivery that plans another.
    assert!(
        !world
            .fake
            .writes()
            .iter()
            .any(|write| matches!(write, FakeWrite::ResolveThread { .. }))
    );
}

#[tokio::test]
async fn a_command_posted_while_serve_was_down_is_judged_by_the_start_sweep() {
    let mut world = world().await;
    seed_awaiting_plan(&world.fake, 4);
    world.fake.add_comment(
        &IssueNumber(4),
        comment(11, 4, MAINTAINER, "2026-12-12T09:10:00Z", "Approve"),
    );
    // No delivery is posted: only the start sweep can find the command.
    world.load().await;
    let _executor = world.executor(true).await;
    until("the start sweep's record", async || {
        world.plan_record(4, 11).is_some() && world.field(4).as_deref() == Some(PLAN_APPROVED)
    })
    .await;
}

/// The libpq key-value connection string of `config`, each value quoted.
fn connection_string(config: &tokio_postgres::Config) -> String {
    use tokio_postgres::config::Host;
    let quote = |value: &str| format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"));
    let mut parts = Vec::new();
    for host in config.get_hosts() {
        let host = match host {
            Host::Tcp(name) => name.clone(),
            Host::Unix(path) => path.display().to_string(),
        };
        parts.push(format!("host={}", quote(&host)));
    }
    for port in config.get_ports() {
        parts.push(format!("port={port}"));
    }
    if let Some(user) = config.get_user() {
        parts.push(format!("user={}", quote(user)));
    }
    if let Some(password) = config.get_password() {
        let password = std::str::from_utf8(password).expect("a UTF-8 password");
        parts.push(format!("password={}", quote(password)));
    }
    if let Some(dbname) = config.get_dbname() {
        parts.push(format!("dbname={}", quote(dbname)));
    }
    parts.join(" ")
}

#[tokio::test]
async fn the_approvals_subcommand_plans_an_issues_pair_and_a_pull_requests_evaluation() {
    let world = world().await;
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let config = dir.path().join("mintswarm.yaml");
    std::fs::write(
        &config,
        format!(
            "listen: 127.0.0.1:0
database:
  url: \"{url}\"
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
projects:
  - project_id: {PROJECT}
    repositories:
      - repo_key: acme--widgets
        repo: {REPO}
        work_branch: {WORK_BRANCH}
    trackers:
      - tracker_key: acme--widgets
        repo: {REPO}
        mapping: default
    locations:
      definitions:
        repo: {REPO}
        ref: {WORK_BRANCH}
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
",
            url = connection_string(world.db.config()).replace('"', "\\\""),
        ),
    )
    .expect("the settings are written");
    let mut command = Command::new(env!("CARGO_BIN_EXE_mintswarm-server"));
    command
        .args(["approvals", "--config"])
        .arg(&config)
        .args(["--repo", REPO, "7", "--pr", "40"])
        .env("HOME", dir.path())
        .stdin(Stdio::null());
    for name in [
        "MINTSWARM_DATABASE_URL",
        "MINTSWARM_DATABASE_URL_FILE",
        "MINTSWARM_DATABASE_PASSWORD",
        "MINTSWARM_DATABASE_PASSWORD_FILE",
    ] {
        command.env_remove(name);
    }
    let output = command.output().expect("the binary runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let planned: Vec<&str> = stdout.lines().collect();
    let keys = [
        format!("reconcile:{PROJECT}:{REPO}#7"),
        format!("evaluate:{PROJECT}:7"),
        format!("evaluate:{PROJECT}:40"),
    ];
    assert_eq!(planned.len(), keys.len(), "{stdout}");
    for (line, key) in planned.iter().zip(&keys) {
        assert!(line.starts_with(&format!("planned {key} ")), "{stdout}");
    }
    let payload = async |key: &str| -> Vec<String> {
        let text: String = world
            .admin
            .query_one(
                "SELECT payload::text FROM mintswarm.jobs WHERE coalesce_key = $1",
                &[&key],
            )
            .await
            .expect("the job is on the queue")
            .get(0);
        let payload: Value = serde_json::from_str(&text).expect("a payload is JSON");
        payload
            .as_object()
            .expect("an object")
            .keys()
            .cloned()
            .collect()
    };
    assert_eq!(payload(&keys[1]).await, ["approvals_triggered", "sweep"]);
    assert_eq!(payload(&keys[2]).await, ["pull"]);
}
