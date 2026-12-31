//! State-sync in `serve`, over the in-memory tracker and a real database: each delivery the host
//! ingests reaches the project's hand-off and its evaluation, a project is swept once its trust
//! loads and again after a lost delivery, a held evaluation holds back no delivery, a pull
//! request delivery in a code repository plans its `reconcile_pull`, a project without
//! `tracker.state` is swept and gets `reconcile` and `reconcile_pull` jobs and no `evaluate`, a
//! project whose builder fails is not swept and its mark clears with no sweep, and the built
//! binary's
//! `state-sync` subcommand plans the pairs a running plane applies.
//!
//! Every wait polls with a bounded deadline. Runs only with `--features pg-tests` and a local
//! Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::{
    BLOCKED, DONE, PLANNING, QUEUED, REQUIRED_OPTIONS, StateOption, StateSettings, StatusMode,
    Trust, TrustPermission,
};
use mintswarm_core::blob::MemoryBlobs;
use mintswarm_core::executor::{
    Done, ExecutorReport, HandlerFuture, Handlers, PlaneExecutor, PlaneJobHandler, Timings,
};
use mintswarm_core::facts::plane::plane_origin;
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::item_dag::sweep::sweep_key;
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::state_sync::store::MemoryCheckpoints;
use mintswarm_core::state_sync::{EvaluateHandler, Served};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project::{parts, record};
use mintswarm_core::testing::tracker::{FakePulls, FakeTracker, FakeWrite};
use mintswarm_core::totals::{Polls, Totals};
use mintswarm_core::tracker::handles::TrackingError;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::watch::{
    AdmissionLookup, AdmissionSettings, AppendOutcome, ComponentNames, Cursor, Filter,
    MemoryWatchLog, Page, ProjectActions, ProjectAdmission, ProjectSenders, Pruned, Retention,
    Senders, SettingsAdmission, StoreFailure, TrustError, TrustSource, WEBHOOK_KIND, WatchLog,
};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::ids::{InstallationId, IssueNumber, ProjectId, RevId, TrackerKey};
use mintswarm_domain::project::{ProjectRecord, Tracker, TrackerRole};
use mintswarm_domain::source_ref::SourceRefs;
use mintswarm_domain::tracker::{Dependency, Direction, Issue, IssueType, Kinds, Login};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{
    AttemptFailure, Job, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings, Successors,
};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, WorkItemKind};
use mintswarm_proto::watch::v1::{WatchEvent, WatchFilter};
use mintswarm_server::serve::{ApiListener, Report, host, trust_task};
use mintswarm_server::state_sync::{
    Built, DeliveryRelay, LoadSetup, LoadedOnce, PrioritySetup, ProjectBuilder, Tables, Tracked,
    load_projects,
};
use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind, router};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;
use tokio_postgres::NoTls;
use tower::ServiceExt;
use uuid::Uuid;

const PROJECT: &str = "widgets";
const REPO: &str = "acme/widgets";
const MAINTAINER: &str = "maintainer";
const BEE: &str = "bee[bot]";
const KEEPER: &str = "keeper[bot]";
const SECRET: &[u8] = b"a state-sync test secret";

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
type Lines = Arc<Mutex<Vec<Value>>>;
type Reports = Arc<Mutex<Vec<Report>>>;

fn project() -> ProjectId {
    ProjectId(PROJECT.to_owned())
}

fn field_source() -> FieldSource {
    FieldSource::Field {
        name: "msw-state".to_owned(),
    }
}

/// The settings `widgets` loads from its work branch: trusting the maintainer, in field mode.
fn admission_settings() -> AdmissionSettings {
    AdmissionSettings {
        trust: Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![Login(MAINTAINER.to_owned())],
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
                .map(|name| StateOption {
                    name: (*name).to_owned(),
                    status: None,
                })
                .collect(),
        }),
        actions: ProjectActions::default(),
        components: None,
        component_names: BTreeSet::new(),
        settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        short_title: None,
    }
}

/// Seeds trusted issue `number` with `value` and its listed blockers.
fn seed(fake: &FakeTracker, number: u64, open: bool, value: &str, blockers: &[(u64, bool)]) {
    let listed: Vec<Dependency> = blockers
        .iter()
        .map(|(blocker, open)| Dependency {
            repository: REPO.to_owned(),
            number: IssueNumber(*blocker),
            open: *open,
        })
        .collect();
    fake.add_issue(Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: if open { "open" } else { "closed" }.to_owned(),
        labels: vec!["mintswarm".to_owned()],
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

/// Builds every project over the one fake tracker.
struct FakeBuilder {
    fake: Arc<FakeTracker>,
    /// Whether every build fails, as a tracker that cannot be built does.
    fail: bool,
    /// The repository whose build fails, when one does.
    failing: Option<String>,
    /// Each build's repository, with the target repository of a build through
    /// [`ProjectBuilder::build_source`].
    builds: Builds,
}

/// The builds a [`FakeBuilder`] was asked for, in order.
type Builds = Arc<Mutex<Vec<(String, Option<String>)>>>;

impl ProjectBuilder for FakeBuilder {
    type Tracker = FakeTracker;
    type Blobs = MemoryBlobs;
    type Store = MemoryCheckpoints;

    fn build(
        &self,
        repository: &str,
        _: &AdmissionSettings,
        _: &ResolvedSources,
    ) -> Result<Built<FakeTracker, MemoryBlobs, MemoryCheckpoints>, String> {
        self.builds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((repository.to_owned(), None));
        self.built(repository)
    }

    fn build_source(
        &self,
        repository: &str,
        target: &str,
        _: &AdmissionSettings,
        _: &ResolvedSources,
    ) -> Result<Built<FakeTracker, MemoryBlobs, MemoryCheckpoints>, String> {
        self.builds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((repository.to_owned(), Some(target.to_owned())));
        self.built(repository)
    }
}

impl FakeBuilder {
    /// What a build of `repository` gives, the same through either method.
    fn built(
        &self,
        repository: &str,
    ) -> Result<Built<FakeTracker, MemoryBlobs, MemoryCheckpoints>, String> {
        if self.fail || self.failing.as_deref() == Some(repository) {
            return Err("the tracker cannot be built".to_owned());
        }
        Ok(Built {
            tracker: Arc::clone(&self.fake),
            blobs: Arc::new(MemoryBlobs::new()),
            store: Arc::new(MemoryCheckpoints::new()),
            keeper: Login(KEEPER.to_owned()),
            peers: vec![Login(BEE.to_owned())],
            // The builder loads no bee config, so the skipped poster is off.
            bees: Vec::new(),
        })
    }
}

/// A trust source that loads [`admission_settings`] at once.
struct Loads;

impl TrustSource for Loads {
    async fn settings_head(&self) -> Result<RevId, TrustError> {
        Ok(admission_settings().settings_commit)
    }

    async fn read_settings(&self, _commit: &RevId) -> Result<SettingsAdmission, TrustError> {
        let settings = admission_settings();
        Ok(SettingsAdmission {
            trust: settings.trust,
            permission: TrustPermission::Off,
            kinds: settings.kinds,
            item_kinds: settings.item_kinds,
            grace: settings.grace,
            state: settings.state,
            short_title: settings.short_title,
            actions: settings.actions,
            components: settings.components,
            commit: settings.settings_commit,
        })
    }

    async fn read_components(&self) -> Result<ComponentNames, TrustError> {
        let settings = admission_settings();
        Ok(ComponentNames {
            names: settings.component_names,
            commit: settings.definitions_commit,
        })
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
    /// Whether the loader's builder fails.
    fail_build: bool,
    /// The project's trackers, the decision tracker on [`REPO`] first.
    trackers: Vec<Tracker>,
    /// The repository whose build alone fails, when one does.
    failing_build: Option<String>,
    /// The project's sources as serve resolved them.
    sources: Result<ResolvedSources, String>,
    /// The builds the loader's builder was asked for.
    builds: Builds,
    lines: Lines,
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
    let fake = FakeTracker::new(Login(KEEPER.to_owned()));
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
        fail_build: false,
        trackers: record(PROJECT, &[(REPO, "main")], REPO).trackers().to_vec(),
        failing_build: None,
        sources: Ok(ResolvedSources::fixture(SourceRefs::empty())),
        builds: Builds::default(),
        lines: Lines::default(),
        reports,
        tasks: vec![drained],
    }
}

impl World {
    /// Puts each line in the world's.
    fn sink(&self) -> mintswarm_core::state_sync::queue::Sink {
        let lines = Arc::clone(&self.lines);
        Arc::new(move |line: &str| {
            lines
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(serde_json::from_str(line).expect("a line is JSON"));
        })
    }

    /// Starts the loader on `loaded`, building over the world's fake tracker, and releasing the
    /// marks of `announced`, which announces on `loaded`.
    fn start_loader(&mut self, announced: LoadedOnce, loaded: mpsc::UnboundedReceiver<ProjectId>) {
        self.start_loader_with(announced, loaded, None);
    }

    /// Starts the loader on `loaded`, filling `priority` when given.
    fn start_loader_with(
        &mut self,
        announced: LoadedOnce,
        loaded: mpsc::UnboundedReceiver<ProjectId>,
        priority: Option<PrioritySetup<FakeTracker>>,
    ) {
        let setup = LoadSetup {
            builder: FakeBuilder {
                fake: Arc::clone(&self.fake),
                fail: self.fail_build,
                failing: self.failing_build.clone(),
                builds: Arc::clone(&self.builds),
            },
            queue: self.queue.clone(),
            admission: self.admission.clone(),
            announced,
            senders: ProjectSenders::default(),
            sources: HashMap::from([(project(), self.sources.clone())]),
            repositories: HashMap::from([(
                project(),
                Tracked {
                    repository: REPO.to_owned(),
                    work_branch: BranchName("main".to_owned()),
                    required_ci: vec!["gates".to_owned()],
                    code_repositories: vec![REPO.to_owned()],
                    decision_tracker: decision_tracker(),
                    trackers: self.trackers.clone(),
                },
            )]),
            commands_since: None,
            tables: self.tables.clone(),
            relay: self.relay.clone(),
            sink: self.sink(),
            origin: plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host"),
            priority,
        };
        let reports = collect(&self.reports);
        self.tasks.push(tokio::spawn(async move {
            load_projects(loaded, setup, reports).await;
        }));
    }

    /// Loads `widgets` with [`admission_settings`], as [`World::load_with`] does.
    async fn load(&mut self) {
        self.load_with(admission_settings()).await;
    }

    /// Loads `widgets` as its trust loop would: its `settings` set, then its id sent to the
    /// loader, and waits until its hand-off is in the tables.
    async fn load_with(&mut self, settings: AdmissionSettings) {
        self.admission.set(&project(), settings);
        self.admission
            .record_verdict(&project(), ProbeVerdict::Passed);
        let (loaded, ids) = mpsc::unbounded_channel();
        let announced = LoadedOnce::new(loaded, self.admission.clone());
        announced.offer(&project());
        self.start_loader(announced, ids);
        until("the project to load", async || {
            self.tables.hand_offs.get(&project()).is_some()
        })
        .await;
    }

    /// An executor with the state-sync handlers of `kinds`, `evaluate` wrapped by `wrap`, and,
    /// with `evaluate`, a `reconcile` handler that completes at once, so each evaluation a
    /// delivery blocks on its number's `reconcile` runs.
    async fn executor(
        &self,
        kinds: &[JobKind],
        wrap: impl FnOnce(Arc<dyn PlaneJobHandler>) -> Arc<dyn PlaneJobHandler>,
    ) -> PlaneExecutor {
        let mut all = Handlers::new();
        self.tables.register(
            &mut all,
            &self.queue,
            PgItemDag::new(self.queue.pool().clone()),
            Arc::clone(&self.pulls),
            self.admission.clone(),
            ProjectSenders::default(),
            self.sink(),
        );
        let mut handlers = Handlers::new();
        for kind in kinds {
            handlers.insert(Kind::Job(*kind), Arc::clone(&all[&Kind::Job(*kind)]));
        }
        if kinds.contains(&JobKind::Evaluate) {
            handlers.insert(
                Kind::Job(JobKind::Evaluate),
                wrap(Arc::new(EvaluateHandler::shared(
                    self.queue.clone(),
                    self.tables.evaluators.clone(),
                ))),
            );
            handlers.insert(Kind::Job(JobKind::Reconcile), Arc::new(Reconciled));
        }
        PlaneExecutor::start(
            queue_on(&self.db).await,
            self.db.config().clone(),
            handlers,
            Vec::new(),
            RetrySettings::default(),
            TIMINGS,
            |_: &ExecutorReport<'_>| {},
        )
    }

    /// The state-sync lines of `number`, in order.
    fn approvals_lines(&self) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|line| line["evaluator"] == "approvals")
            .cloned()
            .collect()
    }

    fn lines_of(&self, number: u64) -> Vec<Value> {
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|line| line["evaluator"] == "state_sync" && line["issue"] == number)
            .cloned()
            .collect()
    }

    /// How many jobs hold the coalesce key `key`.
    async fn jobs_keyed(&self, key: &str) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.jobs WHERE coalesce_key = $1",
                &[&key],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// How many jobs of `kind` are on the queue.
    async fn jobs(&self, kind: &str) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.jobs WHERE kind = $1",
                &[&kind],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    fn field(&self, number: u64) -> Option<String> {
        self.fake.field(&IssueNumber(number), &field_source())
    }

    fn state_sync_reports(&self) -> Vec<(String, &'static str)> {
        self.reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|report| match report {
                Report::StateSync { project, event, .. } => Some((project.clone(), *event)),
                _ => None,
            })
            .collect()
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

/// A host task over `store` with the world's relay, and the receiver it ingests from.
struct Hosted {
    receiver: Receiver,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Hosted {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn hosted<S: WatchLog + 'static>(world: &World, store: Arc<S>) -> Hosted {
    let secret = Secret::new(SECRET.to_vec()).expect("the secret is not empty");
    let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    // The project's record with the world's trackers, so each tracker's deliveries route to it.
    let mut parts = parts(PROJECT, &[(REPO, "main")], REPO);
    parts.trackers.clone_from(&world.trackers);
    let routes = ProjectRoutes::new(&[ProjectRecord::new(parts).expect("a valid project record")])
        .expect("one project");
    let reports = collect(&world.reports);
    let relay = world.relay.clone();
    let task = tokio::spawn(async move {
        let _ = host(
            store,
            ProjectSenders::new(Senders::new(&Trust::default(), Vec::new()), routes),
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

fn repository(name: &str) -> Value {
    json!({ "full_name": name })
}

fn sender(login: &str) -> Value {
    let kind = if login.ends_with("[bot]") {
        "Bot"
    } else {
        "User"
    };
    json!({ "login": login, "type": kind })
}

fn closed(number: u64) -> Value {
    json!({
        "action": "closed",
        "issue": { "number": number },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    })
}

fn blocked_by_added(blocked: u64, blocking: u64) -> Value {
    json!({
        "action": "blocked_by_added",
        "blocked_issue": { "number": blocked },
        "blocking_issue": {
            "number": blocking,
            "repository_url": format!("https://api.github.com/repos/{REPO}"),
        },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    })
}

fn set_to(number: u64, option: &str, by: &str) -> Value {
    json!({
        "action": "field_added",
        "issue": { "number": number },
        "issue_field": { "field_type": "single_select", "id": 1, "name": "msw-state" },
        "issue_field_value": { "id": 2, "option": { "id": 3, "name": option }, "value_id": 3 },
        "repository": repository(REPO),
        "sender": sender(by),
    })
}

fn evaluate_key(number: u64) -> String {
    format!("evaluate:{PROJECT}:{number}")
}

fn reconcile_key(number: u64) -> String {
    format!("reconcile:{PROJECT}:{REPO}#{number}")
}

fn reconcile_pull_key(number: u64) -> String {
    format!("reconcile_pull:{PROJECT}:{REPO}#{number}")
}

/// A `pull_request` delivery of `action` on pull request `number` of [`REPO`].
fn pull_request(action: &str, number: u64) -> Value {
    json!({
        "action": action,
        "number": number,
        "pull_request": {
            "number": number,
            "draft": false,
            "head": { "ref": "feat/1-thing", "sha": "0123456789abcdef0123456789abcdef01234567" },
        },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    })
}

/// A `pull_request_review` delivery of `action` on pull request `number` of [`REPO`].
fn pull_request_review(action: &str, number: u64) -> Value {
    json!({
        "action": action,
        "review": { "id": 1, "state": "approved" },
        "pull_request": {
            "number": number,
            "head": { "ref": "feat/1-thing", "sha": "0123456789abcdef0123456789abcdef01234567" },
        },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    })
}

/// Every webhook event `store` holds.
async fn stored(store: &MemoryWatchLog) -> usize {
    let filter = Filter::new(WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    let page: Page = store
        .read_after(None, &filter, 1000, false)
        .await
        .expect("the store reads");
    page.events.len()
}

// ---------------------------------------------------------------------------------------------
// The acceptance tests.

#[tokio::test]
async fn each_ingested_delivery_reaches_the_hand_off() {
    let mut world = world().await;
    seed(&world.fake, 3, false, PLANNING, &[]);
    seed(&world.fake, 7, true, QUEUED, &[(4, true)]);
    seed(&world.fake, 4, true, PLANNING, &[]);
    seed(&world.fake, 5, true, QUEUED, &[(6, true)]);
    seed(&world.fake, 6, true, PLANNING, &[]);
    world.load().await;
    let _executor = world
        .executor(&[JobKind::Evaluate], |handler| handler)
        .await;
    let store = Arc::new(MemoryWatchLog::new());
    let host = hosted(&world, Arc::clone(&store)).await;

    for (event, delivery, body) in [
        ("issues", "d-closed", closed(3)),
        ("issue_dependencies", "d-linked", blocked_by_added(7, 4)),
        ("issues", "d-queued", set_to(5, QUEUED, BEE)),
        ("issues", "d-elsewhere", {
            let mut body = closed(9);
            body["repository"] = repository("other/repo");
            body
        }),
        ("ping", "d-ping", json!({ "zen": "Keep it simple." })),
    ] {
        assert_eq!(
            post(&host.receiver, event, delivery, &body).await,
            StatusCode::ACCEPTED
        );
    }
    until("each delivery's evaluation", async || {
        world.field(3).as_deref() == Some(DONE)
            && world.field(7).as_deref() == Some(BLOCKED)
            && world.field(5).as_deref() == Some(BLOCKED)
    })
    .await;
    for number in [3, 7, 5] {
        let lines = world.lines_of(number);
        assert!(!lines.is_empty(), "#{number} was evaluated");
        assert_eq!(lines[0]["cause"], "triggered", "{lines:?}");
        // A triggered evaluation's job waits for its settle repeat.
        assert_eq!(
            world.jobs_keyed(&evaluate_key(number)).await,
            1,
            "#{number}"
        );
    }
    // The unrouted delivery and the ping plan nothing.
    assert_eq!(world.jobs_keyed(&evaluate_key(9)).await, 0);
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 3);
    assert_eq!(
        world.state_sync_reports(),
        [
            (PROJECT.to_owned(), "skipped_poster_off"),
            (PROJECT.to_owned(), "loaded")
        ],
        "nothing failed, and the builder gives no bee logins"
    );
    let approvals = world.approvals_lines();
    assert!(
        approvals.iter().any(|line| line["issue"] == 3),
        "the close is judged by approvals: {approvals:?}"
    );
    assert!(
        approvals.iter().all(|line| line["outcome"] != "failed"),
        "{approvals:?}"
    );
}

#[tokio::test]
async fn a_project_is_swept_when_its_trust_loads() {
    let mut world = world().await;
    seed(&world.fake, 3, true, QUEUED, &[]);
    let (sender, ids) = mpsc::unbounded_channel();
    let loaded = LoadedOnce::new(sender, world.admission.clone());
    // The probe has passed, so the trust load announces the project.
    world
        .admission
        .record_verdict(&project(), ProbeVerdict::Passed);
    // The trust task loads and sends its id before the loader starts, as before the queue opens.
    // It keeps running, so it is spawned and its load waited for.
    let trust = tokio::spawn(trust_task(
        Loads,
        project(),
        Arc::new(Notify::new()),
        ProjectSenders::new(
            Senders::new(&Trust::default(), Vec::new()),
            ProjectRoutes::default(),
        ),
        world.admission.clone(),
        loaded.clone(),
        Polls::new(Arc::new(Totals::new())),
        |_| {},
    ));
    until("the trust load", async || {
        matches!(world.admission.get(&project()), AdmissionLookup::Loaded(_))
    })
    .await;
    world.start_loader(loaded, ids);
    let _executor = world
        .executor(
            &[JobKind::Evaluate, JobKind::Sweep, JobKind::SweepCommit],
            |handler| handler,
        )
        .await;
    until("the start sweep's listings", async || {
        !world.fake.listings().is_empty() && !world.lines_of(3).is_empty()
    })
    .await;
    assert_eq!(world.lines_of(3)[0]["cause"], "sweep");
    let swept = world
        .lines
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .any(|line| line["evaluator"] == "sweep" && line["issues"] == 1);
    assert!(swept, "the sweep gave its line");
    assert_eq!(
        world.state_sync_reports(),
        [
            (PROJECT.to_owned(), "skipped_poster_off"),
            (PROJECT.to_owned(), "loaded")
        ]
    );
    trust.abort();
}

/// A [`MemoryWatchLog`] whose appends fail permanently.
struct Failing {
    inner: MemoryWatchLog,
}

#[derive(Debug, thiserror::Error)]
#[error("the append failed")]
struct AppendFailed;

fn same<T>(result: Result<T, mintswarm_core::watch::WatchError>) -> Result<T, AppendFailed> {
    result.map_err(|_| AppendFailed)
}

impl WatchLog for Failing {
    type Error = AppendFailed;

    fn failure(_: &AppendFailed) -> StoreFailure {
        StoreFailure::Permanent
    }

    async fn append(
        &self,
        _: WatchEvent,
        _: Vec<u8>,
        _: Option<String>,
        _: SystemTime,
    ) -> Result<AppendOutcome, AppendFailed> {
        Err(AppendFailed)
    }

    fn epoch(&self) -> Uuid {
        self.inner.epoch()
    }

    async fn read_after(
        &self,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, AppendFailed> {
        same(
            self.inner
                .read_after(after, filter, limit, include_payload)
                .await,
        )
    }

    async fn head(&self) -> Result<Option<Cursor>, AppendFailed> {
        same(self.inner.head().await)
    }

    async fn oldest(&self) -> Result<Option<Cursor>, AppendFailed> {
        same(self.inner.oldest().await)
    }

    async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, AppendFailed> {
        same(self.inner.prune(retention, now).await)
    }
}

#[tokio::test]
async fn a_lost_delivery_triggers_a_sweep() {
    let mut world = world().await;
    seed(&world.fake, 3, true, QUEUED, &[]);
    world.load().await;
    let _executor = world
        .executor(&[JobKind::Sweep, JobKind::SweepCommit], |handler| handler)
        .await;
    until("the start sweep", async || {
        !world.fake.listings().is_empty()
    })
    .await;
    let started = world.fake.listings().len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.fake.listings().len(), started, "one sweep at start");

    let host = hosted(
        &world,
        Arc::new(Failing {
            inner: MemoryWatchLog::new(),
        }),
    )
    .await;
    assert_eq!(
        post(&host.receiver, "issues", "d-lost", &closed(3)).await,
        StatusCode::ACCEPTED
    );
    until("a second sweep", async || {
        world.fake.listings().len() > started
    })
    .await;
    assert!(world.relay.marked().is_empty(), "the mark is cleared");
}

/// Wraps a handler: each run waits until `released` holds, counting the runs held.
struct Held {
    inner: Arc<dyn PlaneJobHandler>,
    released: watch::Receiver<bool>,
    held: Arc<AtomicUsize>,
}

impl PlaneJobHandler for Held {
    fn run(&self, job: Job) -> HandlerFuture {
        let inner = Arc::clone(&self.inner);
        let mut released = self.released.clone();
        let held = Arc::clone(&self.held);
        Box::pin(async move {
            held.fetch_add(1, Ordering::SeqCst);
            if released.wait_for(|released| *released).await.is_err() {
                return Err(AttemptFailure::failed().into());
            }
            inner.run(job).await
        })
    }
}

#[tokio::test]
async fn a_held_evaluation_holds_back_no_delivery() {
    let mut world = world().await;
    seed(&world.fake, 3, false, PLANNING, &[]);
    world.load().await;
    let (release, released) = watch::channel(false);
    let held = Arc::new(AtomicUsize::new(0));
    let _executor = world
        .executor(&[JobKind::Evaluate], |inner| {
            Arc::new(Held {
                inner,
                released,
                held: Arc::clone(&held),
            })
        })
        .await;
    let store = Arc::new(MemoryWatchLog::new());
    let host = hosted(&world, Arc::clone(&store)).await;

    assert_eq!(
        post(&host.receiver, "issues", "d-0", &closed(3)).await,
        StatusCode::ACCEPTED
    );
    until("the held evaluation", async || {
        held.load(Ordering::SeqCst) >= 1
    })
    .await;
    for number in 10..15 {
        let delivery = format!("d-{number}");
        assert_eq!(
            post(&host.receiver, "issues", &delivery, &closed(number)).await,
            StatusCode::ACCEPTED
        );
    }
    until("every delivery stored", async || stored(&store).await == 6).await;
    assert!(world.lines_of(3).is_empty(), "the evaluation is still held");

    release.send_replace(true);
    until("the held evaluation to complete", async || {
        world.field(3).as_deref() == Some(DONE)
    })
    .await;
    assert_eq!(world.lines_of(3)[0]["outcome"], "written");
}

#[tokio::test]
async fn state_sync_subcommand_blocks_a_queued_issue_and_leaves_an_unchanged_one() {
    let mut world = world().await;
    seed(&world.fake, 7, true, QUEUED, &[(4, true)]);
    seed(&world.fake, 4, true, PLANNING, &[]);
    seed(&world.fake, 8, true, QUEUED, &[]);
    world.load().await;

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
        work_branch: main
    trackers:
      - tracker_key: acme--widgets
        repo: {REPO}
        mapping: default
    locations:
      definitions:
        repo: {REPO}
        ref: main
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
        .args(["state-sync", "--config"])
        .arg(&config)
        .args(["--repo", REPO, "7", "8"])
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
    assert_eq!(planned.len(), 4, "{stdout}");
    for (index, key) in [
        reconcile_key(7),
        evaluate_key(7),
        reconcile_key(8),
        evaluate_key(8),
    ]
    .iter()
    .enumerate()
    {
        assert!(
            planned[index].starts_with(&format!("planned {key} ")),
            "{stdout}"
        );
    }
    // Each pair is at the priority of triggered evaluations, its evaluate blocked by its
    // reconcile.
    for number in [7, 8] {
        let row = world
            .admin
            .query_one(
                "SELECT r.priority, e.priority, \
                 (SELECT count(*) FROM mintswarm.job_blocks b \
                  WHERE b.blocked_id = e.id AND b.blocker_id = r.id \
                  AND b.reason = 'BLOCK_REASON_PIPELINE') \
                 FROM mintswarm.jobs r, mintswarm.jobs e \
                 WHERE r.coalesce_key = $1 AND e.coalesce_key = $2",
                &[&reconcile_key(number), &evaluate_key(number)],
            )
            .await
            .expect("both jobs are on the queue");
        assert_eq!(row.get::<_, i32>(0), 0, "#{number}");
        assert_eq!(row.get::<_, i32>(1), 0, "#{number}");
        assert_eq!(row.get::<_, i64>(2), 1, "#{number}");
    }

    // The running plane's executor applies them.
    let _executor = world
        .executor(&[JobKind::Evaluate], |handler| handler)
        .await;
    until("both evaluations", async || {
        !world.lines_of(7).is_empty()
            && !world.lines_of(8).is_empty()
            && world.jobs("JOB_KIND_EVALUATE").await == 0
    })
    .await;
    assert_eq!(world.field(7).as_deref(), Some(BLOCKED));
    assert_eq!(world.lines_of(8)[0]["outcome"], "unchanged");
    let wrote_8 = world.fake.writes().into_iter().any(|write| match write {
        FakeWrite::SetField { issue, .. }
        | FakeWrite::SetStatus { issue, .. }
        | FakeWrite::PostComment { issue, .. } => issue == IssueNumber(8),
        _ => false,
    });
    assert!(!wrote_8, "nothing is written for #8");
}

#[tokio::test]
async fn an_ingested_pull_request_delivery_plans_its_reconcile_pull() {
    let mut world = world().await;
    world.load().await;
    let store = Arc::new(MemoryWatchLog::new());
    let host = hosted(&world, Arc::clone(&store)).await;
    assert_eq!(
        post(
            &host.receiver,
            "pull_request",
            "d-opened",
            &pull_request("opened", 11)
        )
        .await,
        StatusCode::ACCEPTED
    );
    until("the pull request's reconcile_pull", async || {
        world.jobs_keyed(&reconcile_pull_key(11)).await == 1
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_RECONCILE_PULL").await, 1);
}

#[tokio::test]
async fn a_project_without_tracker_state_gets_reconcile_jobs_only() {
    let mut world = world().await;
    world
        .load_with(AdmissionSettings {
            state: None,
            ..admission_settings()
        })
        .await;
    let store = Arc::new(MemoryWatchLog::new());
    let host = hosted(&world, Arc::clone(&store)).await;
    for (event, delivery, body) in [
        ("issues", "d-closed", closed(3)),
        ("issue_dependencies", "d-linked", blocked_by_added(7, 4)),
        (
            "pull_request_review",
            "d-reviewed",
            pull_request_review("submitted", 12),
        ),
    ] {
        assert_eq!(
            post(&host.receiver, event, delivery, &body).await,
            StatusCode::ACCEPTED
        );
    }
    until("the reconcile jobs", async || {
        world.jobs("JOB_KIND_RECONCILE").await == 3
            && world.jobs("JOB_KIND_RECONCILE_PULL").await == 1
    })
    .await;
    assert_eq!(world.jobs_keyed(&reconcile_pull_key(12)).await, 1);
    for number in [3, 7, 4] {
        assert_eq!(
            world.jobs_keyed(&reconcile_key(number)).await,
            1,
            "#{number}"
        );
    }
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 0);
    assert_eq!(world.jobs("JOB_KIND_SWEEP").await, 1);
    assert_eq!(world.jobs_keyed(&sweep_key(&project())).await, 1);
    assert_eq!(world.state_sync_reports(), [(PROJECT.to_owned(), "off")]);
}

#[tokio::test]
async fn a_project_without_tracker_state_gets_its_assignments() {
    let mut world = world().await;
    seed(&world.fake, 3, true, QUEUED, &[]);
    world
        .load_with(AdmissionSettings {
            state: None,
            ..admission_settings()
        })
        .await;
    let question = RecordedJob {
        job: NewJob {
            scope: NewJobScope::Item(NewWorkItem {
                project: project(),
                issue: IssueNumber(3),
                kind: WorkItemKind::Implementation,
                parent: None,
            }),
            kind: Kind::Interaction(InteractionKind::Answer),
            executor: Executor::Interactive,
            requirements: Value::Null,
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
    let _executor = world.executor(&[JobKind::Effect], |handler| handler).await;
    until("the assignment", async || {
        world.jobs("JOB_KIND_EFFECT").await == 0
    })
    .await;
    assert_eq!(
        world.fake.assignees(&IssueNumber(3)),
        [Login("ann".to_owned())]
    );
}

#[tokio::test]
async fn a_mark_on_a_reconcile_only_project_plans_its_sweep() {
    let mut world = world().await;
    world
        .load_with(AdmissionSettings {
            state: None,
            ..admission_settings()
        })
        .await;
    let hand_off = world.tables.hand_offs.get(&project());
    assert!(
        hand_off.is_some_and(|hand_off| !hand_off.evaluates()),
        "a reconcile-only hand-off is loaded"
    );
    let _executor = world
        .executor(&[JobKind::Sweep, JobKind::SweepCommit], |handler| handler)
        .await;
    until("the start sweep", async || {
        !world.fake.listings().is_empty()
    })
    .await;
    let started = world.fake.listings().len();
    world.relay.mark(&project());
    until("a second sweep", async || {
        world.fake.listings().len() > started
    })
    .await;
    assert!(world.relay.marked().is_empty(), "the mark is cleared");
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 0);
    assert_eq!(world.state_sync_reports(), [(PROJECT.to_owned(), "off")]);
}

/// The key of the project's decision tracker, on [`REPO`].
fn decision_tracker() -> TrackerKey {
    TrackerKey::new("acme--widgets").expect("a tracker key")
}

#[tokio::test]
async fn a_source_whose_build_fails_loses_its_handle_and_the_project_still_loads() {
    let mut world = world().await;
    let mut source = world.trackers[0].clone();
    source.tracker_key = TrackerKey::new("upstream").expect("a tracker key");
    source.locator = "up/widgets".to_owned();
    source.role = TrackerRole::Source;
    source.target = Some(decision_tracker());
    world.trackers.push(source);
    world.failing_build = Some("up/widgets".to_owned());
    world.load().await;
    until("the project's loaded line", async || {
        world
            .state_sync_reports()
            .contains(&(PROJECT.to_owned(), "loaded"))
    })
    .await;
    assert_eq!(
        world.state_sync_reports(),
        [
            (PROJECT.to_owned(), "handle_off"),
            (PROJECT.to_owned(), "skipped_poster_off"),
            (PROJECT.to_owned(), "loaded")
        ]
    );
    let errors: Vec<String> = world
        .reports
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(|report| match report {
            Report::StateSync {
                event: "handle_off",
                error,
                ..
            } => error.clone(),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("`upstream`"), "{errors:?}");
    let effect = world
        .tables
        .effects
        .get(&project())
        .expect("an effect entry");
    assert!(
        effect
            .trackers
            .source(&TrackerKey::new("upstream").unwrap())
            .is_none()
    );
    assert!(matches!(
        effect
            .trackers
            .tracking(&TrackerKey::new("upstream").unwrap()),
        Err(TrackingError::Refused(_))
    ));
    assert!(effect.trackers.tracking(&decision_tracker()).is_ok());
    assert!(world.tables.evaluators.get(&project()).is_some());
}

/// The source tracker `upstream` on [`SOURCE`], whose target is the decision tracker.
fn source_tracker(world: &World) -> Tracker {
    let mut source = world.trackers[0].clone();
    source.tracker_key = TrackerKey::new("upstream").expect("a tracker key");
    source.locator = SOURCE.to_owned();
    source.role = TrackerRole::Source;
    source.target = Some(decision_tracker());
    source
}

/// A source tracker's locator.
const SOURCE: &str = "up/widgets";

#[tokio::test]
async fn a_public_source_is_built_through_its_target_and_one_with_an_installation_as_usual() {
    let mut world = world().await;
    let public = source_tracker(&world);
    let mut installed = source_tracker(&world);
    installed.tracker_key = TrackerKey::new("installed").expect("a tracker key");
    installed.locator = "up/installed".to_owned();
    installed.installation_id = Some(InstallationId(77));
    world.trackers.push(public);
    world.trackers.push(installed);
    world.load().await;
    until("the project's loaded line", async || {
        world
            .state_sync_reports()
            .contains(&(PROJECT.to_owned(), "loaded"))
    })
    .await;
    let builds = world
        .builds
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(
        builds,
        [
            (REPO.to_owned(), None),
            (SOURCE.to_owned(), Some(REPO.to_owned())),
            ("up/installed".to_owned(), None),
        ]
    );
    let effect = world
        .tables
        .effects
        .get(&project())
        .expect("an effect entry");
    assert!(
        effect
            .trackers
            .source(&TrackerKey::new("upstream").unwrap())
            .is_some()
    );
}

#[tokio::test]
async fn a_source_trackers_label_and_comment_plan_no_evaluation_and_the_tracked_repository_still_does()
 {
    let mut world = world().await;
    let source = source_tracker(&world);
    world.trackers.push(source);
    world.load().await;
    let store = Arc::new(MemoryWatchLog::new());
    let host = hosted(&world, Arc::clone(&store)).await;
    let on_source = |mut body: Value| {
        body["repository"] = repository(SOURCE);
        body
    };
    let labeled = json!({
        "action": "labeled",
        "issue": { "number": 7 },
        "label": { "name": "mintswarm" },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    });
    let comment = json!({
        "action": "created",
        "issue": { "number": 7, "user": sender(MAINTAINER) },
        "comment": { "id": 11, "body": "Approve", "user": sender(MAINTAINER) },
        "repository": repository(REPO),
        "sender": sender(MAINTAINER),
    });
    for (event, delivery, body) in [
        ("issues", "d-source-labeled", on_source(labeled)),
        ("issue_comment", "d-source-comment", on_source(comment)),
        (
            "issues",
            "d-source-queued",
            on_source(set_to(7, QUEUED, BEE)),
        ),
        ("issues", "d-tracked-queued", set_to(8, QUEUED, BEE)),
    ] {
        assert_eq!(
            post(&host.receiver, event, delivery, &body).await,
            StatusCode::ACCEPTED
        );
    }
    // The tracked repository's pick-up plans its evaluation as before; the deliveries are
    // handed off in order, so the source's are handed off by then.
    until("the tracked issue's evaluation", async || {
        world.jobs_keyed(&evaluate_key(8)).await == 1
    })
    .await;
    // The source's deliveries are stored, and plan nothing.
    assert_eq!(stored(&store).await, 4);
    assert_eq!(world.jobs_keyed(&evaluate_key(7)).await, 0);
    assert_eq!(
        world
            .jobs_keyed(&format!("reconcile:{PROJECT}:{SOURCE}#7"))
            .await,
        0
    );
    assert_eq!(world.jobs("JOB_KIND_EVALUATE").await, 1);
    assert_eq!(world.jobs_keyed(&reconcile_key(8)).await, 1);
    let sweep = world.tables.sweeps.get(&project()).expect("a sweep entry");
    assert_eq!(sweep.repository, REPO);
}

#[tokio::test]
async fn a_project_held_before_the_loader_reads_it_is_built_at_its_next_pass() {
    let mut world = world().await;
    world.admission.set(&project(), admission_settings());
    world
        .admission
        .record_verdict(&project(), ProbeVerdict::Passed);
    let (sender, ids) = mpsc::unbounded_channel();
    let announced = LoadedOnce::new(sender, world.admission.clone());
    announced.offer(&project());
    // A failing rerun holds the project before the loader reads its announcement.
    world
        .admission
        .record_verdict(&project(), ProbeVerdict::Held);
    world.start_loader(announced.clone(), ids);
    until("the off line", async || {
        world.state_sync_reports() == [(PROJECT.to_owned(), "off")]
    })
    .await;
    assert!(world.tables.hand_offs.get(&project()).is_none());

    world
        .admission
        .record_verdict(&project(), ProbeVerdict::Passed);
    announced.offer(&project());
    until("the project to load", async || {
        world.tables.hand_offs.get(&project()).is_some()
    })
    .await;
    assert_eq!(
        world.state_sync_reports(),
        [
            (PROJECT.to_owned(), "off"),
            (PROJECT.to_owned(), "skipped_poster_off"),
            (PROJECT.to_owned(), "loaded")
        ]
    );
}

#[tokio::test]
async fn a_project_whose_builder_fails_is_not_swept_and_its_mark_clears() {
    let mut world = world().await;
    world.fail_build = true;
    world.load().await;
    assert_eq!(world.state_sync_reports(), [(PROJECT.to_owned(), "off")]);
    let hand_off = world.tables.hand_offs.get(&project());
    assert!(
        hand_off.is_some_and(|hand_off| !hand_off.evaluates()),
        "a reconcile-only hand-off is loaded"
    );
    assert!(world.tables.sweeps.get(&project()).is_none());
    assert!(world.tables.commits.get(&project()).is_none());
    assert!(world.tables.swept.get(&project()).is_none());
    assert_eq!(world.jobs("JOB_KIND_SWEEP").await, 0);
    world.relay.mark(&project());
    until("the project's mark to clear", async || {
        world.relay.marked().is_empty()
    })
    .await;
    assert_eq!(world.jobs("JOB_KIND_SWEEP").await, 0);
    assert_eq!(world.state_sync_reports(), [(PROJECT.to_owned(), "off")]);
}

#[tokio::test]
async fn a_project_whose_sources_failed_gets_a_sources_off_line_and_no_build() {
    let mut world = world().await;
    world.sources = Err("the parent of octo/code could not be read".to_owned());
    world.load().await;
    assert_eq!(
        world.state_sync_reports(),
        [(PROJECT.to_owned(), "sources_off")]
    );
    let hand_off = world.tables.hand_offs.get(&project());
    assert!(
        hand_off.is_some_and(|hand_off| !hand_off.evaluates()),
        "a reconcile-only hand-off is loaded"
    );
    assert!(world.tables.evaluators.get(&project()).is_none());
    assert!(world.tables.sweeps.get(&project()).is_none());
    assert!(world.tables.effects.get(&project()).is_none());
    assert_eq!(world.jobs("JOB_KIND_SWEEP").await, 0);
}

/// `config` as a libpq key-value connection string.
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

/// A priority setup holding the record of `widgets`.
fn priority_setup() -> PrioritySetup<FakeTracker> {
    PrioritySetup {
        records: HashMap::from([(project(), record(PROJECT, &[(REPO, "main")], REPO))]),
        projects: Served::default(),
    }
}

#[tokio::test]
async fn a_loaded_project_gets_one_priority_read_with_the_setup_only() {
    for (with, state) in [(true, Some(())), (true, None), (false, Some(()))] {
        let mut world = world().await;
        let settings = AdmissionSettings {
            state: state.and(admission_settings().state),
            ..admission_settings()
        };
        world.admission.set(&project(), settings);
        world
            .admission
            .record_verdict(&project(), ProbeVerdict::Passed);
        let (loaded, ids) = mpsc::unbounded_channel();
        let announced = LoadedOnce::new(loaded, world.admission.clone());
        announced.offer(&project());
        let setup = with.then(priority_setup);
        let served = setup.as_ref().map(|setup| setup.projects.clone());
        world.start_loader_with(announced, ids, setup);
        until("the project to load", async || {
            world.tables.hand_offs.get(&project()).is_some()
        })
        .await;
        if with {
            until("the priority read", async || {
                world.jobs("JOB_KIND_PRIORITY_READ").await == 1
            })
            .await;
            let served = served.expect("a table");
            let entry = served.get(&project()).expect("an entry");
            assert_eq!(entry.repository, REPO);
        } else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(world.jobs("JOB_KIND_PRIORITY_READ").await, 0);
        }
    }
}
