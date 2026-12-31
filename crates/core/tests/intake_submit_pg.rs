//! `SubmitTicket` over `PgJobQueue` on a real database, filing through the in-memory tracker:
//! a valid draft is filed once with its type, labels, links and attribution line; refusals file
//! nothing; two submits, a resume, a takeover and claimers taken over in the window between their
//! fence and their create leave exactly one open issue for the draft; a replay files nothing; and
//! a create refused outright releases the draft; and an orphan or a late claimer's own issue
//! that is gone when it is closed counts as closed.
//!
//! The filers are a [`HookedFilers`] whose filer delegates to a [`FakeTracker`]. Before every
//! tracker call it runs the test's hook for that call, if any, and then checks on a connection of
//! its own that the job queue's lock is free, so every test fails when a tracker call is made
//! while a locked transaction is held. Races are driven from the hooks: another submit either
//! runs to its end inside a hook, or is spawned and parked at a hook of its own until the test
//! releases it, or the submit under test is itself spawned and parked at a hook while the test
//! runs the other one; always while the submit under test holds no locked transaction.
//!
//! Every test of a submission sets up its own database. Runs only with `--features pg-tests` and a
//! local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::{BTreeSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{Trust, TrustPermission};
use mintswarm_core::control::CLIENT_HEADER;
use mintswarm_core::intake::{IntakeService, SUBMIT_TICKET_RPC, TicketFiler, TicketFilers};
use mintswarm_core::migrations;
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::queue::{JOB_QUEUE_LOCK_KEY, PgJobQueue};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::tracker::{FakeTracker, FakeTrackerError, FakeWrite};
use mintswarm_core::tracker::Listing;
use mintswarm_core::watch::{AdmissionSettings, ComponentLabels, ProjectActions, ProjectAdmission};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, ProjectId, RevId};
use mintswarm_domain::tracker::{
    Cursor, Dependency, Direction, Issue, IssueRead, IssueState as TrackerState, IssueType, Issues,
    Kinds, Link, LinkKind, Links, Login, SubIssue, SubItem, TrackerBase,
};
use mintswarm_github::{IssueList, IssueQuery, PullSummary};
use mintswarm_proto::control::v1 as pb;
use prost::{Message, Name};
use tokio::sync::oneshot;
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;
use uuid::Uuid;

/// The project whose settings are loaded.
const PROJECT: &str = "p";
/// The console session that drafts and submits.
const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";
/// Another console session.
const OTHER_SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-000000000000";
/// The client the calls name.
const CLIENT: &str = "console-mcp";
/// The keeper's bot, which the fake files as.
const BOT: &str = "mintswarm-dev-keeper[bot]";
/// The issues the project's work-item DAG and the fake hold before a test files any.
const SEEDED: [u64; 3] = [1, 2, 3];
/// The number the first issue a test files gets.
const FIRST: u64 = 4;

/// How long one step of a test may take. A whole test took at most 29.5 s under heavy load.
const STEP_LIMIT: Duration = Duration::from_secs(60);

/// Waits for `wait`, one step of a test, and fails the test naming `what` when it takes longer
/// than [`STEP_LIMIT`]. Steps are never nested: with equal limits the outer one would be named.
async fn step<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(STEP_LIMIT, wait)
        .await
        .unwrap_or_else(|_| panic!("gave up after {STEP_LIMIT:?} waiting for {what}"))
}

/// A hook run before a tracker call.
type Hook = Box<dyn FnOnce() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// The test's hooks: one-shot async hooks by tracker call, taken in the order they were added,
/// and a one-shot synchronous hook run when the flow asks for the project's filer.
#[derive(Default)]
struct Hooks {
    calls: Mutex<VecDeque<(&'static str, Hook)>>,
    filer: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl Hooks {
    /// Runs `hook` before the next `call` a filer makes.
    fn on<F>(&self, call: &'static str, hook: impl FnOnce() -> F + Send + 'static)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let hook: Hook = Box::new(move || Box::pin(hook()));
        self.calls
            .lock()
            .expect("the hooks")
            .push_back((call, hook));
    }

    /// Parks the next `call` until the answer's sender is used or dropped; the receiver hears
    /// when it is parked.
    fn park(&self, call: &'static str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (parked, parked_rx) = oneshot::channel();
        let (release, release_rx) = oneshot::channel::<()>();
        self.on(call, async move || {
            let _ = parked.send(());
            let _ = release_rx.await;
        });
        (parked_rx, release)
    }

    /// Runs `hook` on a blocked worker thread when the flow next asks for the filer.
    fn on_filer(&self, hook: impl FnOnce() + Send + 'static) {
        *self.filer.lock().expect("the hooks") = Some(Box::new(hook));
    }

    /// The hook of the next `call`, taken.
    fn take(&self, call: &str) -> Option<Hook> {
        let mut calls = self.calls.lock().expect("the hooks");
        let at = calls.iter().position(|(name, _)| *name == call)?;
        calls.remove(at).map(|(_, hook)| hook)
    }
}

/// The fake tracker behind the hooks and the lock check.
struct HookedFiler {
    fake: Arc<FakeTracker>,
    hooks: Arc<Hooks>,
    /// A connection of its own, on which the lock is tried.
    admin: Arc<Client>,
}

impl HookedFiler {
    /// Runs `call`'s hook, then fails the test when the job queue's lock is held.
    async fn before(&self, call: &str) {
        let hook = self.hooks.take(call);
        if let Some(hook) = hook {
            hook().await;
        }
        let free: bool = self
            .admin
            .query_one("SELECT pg_try_advisory_lock($1)", &[&JOB_QUEUE_LOCK_KEY])
            .await
            .expect("the lock is tried")
            .get(0);
        assert!(
            free,
            "{call} was called while the job queue's lock was held"
        );
        self.admin
            .execute("SELECT pg_advisory_unlock($1)", &[&JOB_QUEUE_LOCK_KEY])
            .await
            .expect("the lock is released");
    }
}

impl TrackerBase for HookedFiler {
    type Error = FakeTrackerError;
}

impl Issues for HookedFiler {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, FakeTrackerError> {
        self.before("fetch_ready").await;
        self.fake.fetch_ready().await
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, FakeTrackerError> {
        self.before("read_issue").await;
        self.fake.read_issue(issue, since).await
    }

    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, FakeTrackerError> {
        self.before("create_sub_item").await;
        self.fake.create_sub_item(parent, item).await
    }

    async fn set_issue_type(
        &self,
        issue: IssueNumber,
        kind: IssueType,
    ) -> Result<(), FakeTrackerError> {
        self.before("set_issue_type").await;
        self.fake.set_issue_type(issue, kind).await
    }

    async fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: TrackerState,
    ) -> Result<(), FakeTrackerError> {
        self.before("set_issue_state").await;
        self.fake.set_issue_state(issue, state).await
    }
}

impl Links for HookedFiler {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, FakeTrackerError> {
        self.before("read_links").await;
        self.fake.read_links(issue).await
    }

    async fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> Result<(), FakeTrackerError> {
        self.before("link_sub_item").await;
        self.fake.link_sub_item(parent, child).await
    }

    async fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> Result<(), FakeTrackerError> {
        self.before("link_dependency").await;
        self.fake.link_dependency(issue, blocker).await
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, FakeTrackerError> {
        self.before("read_dependencies").await;
        self.fake.read_dependencies(issue, direction).await
    }

    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, FakeTrackerError> {
        self.before("read_sub_issues").await;
        self.fake.read_sub_issues(issue).await
    }
}

impl Listing for HookedFiler {
    type Error = FakeTrackerError;

    async fn list_issues(&self, query: &IssueQuery) -> Result<IssueList, FakeTrackerError> {
        self.before("list_issues").await;
        self.fake.list_issues(query).await
    }

    async fn list_open_pulls(&self) -> Result<Vec<PullSummary>, FakeTrackerError> {
        self.before("list_open_pulls").await;
        self.fake.list_open_pulls().await
    }
}

impl TicketFiler for HookedFiler {
    async fn create_item(&self, item: SubItem) -> Result<Issue, FakeTrackerError> {
        self.before("create_item").await;
        TicketFiler::create_item(&*self.fake, item).await
    }

    async fn add_labels(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<Vec<String>, FakeTrackerError> {
        self.before("add_labels").await;
        TicketFiler::add_labels(&*self.fake, issue, labels).await
    }

    fn refused_outright(error: &FakeTrackerError) -> bool {
        <FakeTracker as TicketFiler>::refused_outright(error)
    }

    fn filer_login(&self) -> Login {
        self.fake.filer_login()
    }

    fn fails_for_good(error: &FakeTrackerError) -> bool {
        <FakeTracker as TicketFiler>::fails_for_good(error)
    }

    fn gone(error: &FakeTrackerError) -> bool {
        <FakeTracker as TicketFiler>::gone(error)
    }
}

/// The filers of every project: the one hooked filer.
struct HookedFilers {
    filer: Arc<HookedFiler>,
    hooks: Arc<Hooks>,
}

impl TicketFilers for HookedFilers {
    type Filer = HookedFiler;

    /// Runs the filer hook, if any, on a blocked worker thread, then answers the filer.
    fn filer(
        &self,
        _project: &ProjectId,
        _kinds: Kinds,
    ) -> Result<Option<Arc<HookedFiler>>, FakeTrackerError> {
        let hook = self.hooks.filer.lock().expect("the hooks").take();
        if let Some(hook) = hook {
            tokio::task::block_in_place(hook);
        }
        Ok(Some(Arc::clone(&self.filer)))
    }
}

/// A test's world.
struct World {
    _db: TestDatabase,
    service: IntakeService<HookedFilers>,
    fake: Arc<FakeTracker>,
    hooks: Arc<Hooks>,
    admin: Arc<Client>,
    /// The waits the pause was asked for.
    waits: Arc<Mutex<Vec<Duration>>>,
}

/// A migrated database holding [`PROJECT`], with the decision tracker `O/p` and full DAG rows of
/// the [`SEEDED`] issues, which the fake holds too; the service over it, filing through hooked
/// filers on the fake, whose pause records its waits without sleeping. Its components are
/// labelled `component:{name}`.
async fn setup() -> World {
    setup_with(serde_json::json!({ "source": "labels", "label": "component:{name}" })).await
}

/// [`setup`], with the `tracker.components` block `components`.
async fn setup_with(components: serde_json::Value) -> World {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let connect = async || {
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        Arc::new(client)
    };
    let admin = step("the test's connection", connect()).await;
    let lock_check = step("the lock check's connection", connect()).await;
    let rows = format!(
        "INSERT INTO mintswarm.projects \
         (project_id, name, weight, row_version, decision_tracker) \
         VALUES ('{PROJECT}', '{PROJECT}', 1, 1, 'issues'); \
         INSERT INTO mintswarm.project_trackers \
         (project_id, tracker_key, kind, locator, role, mapping) \
         VALUES ('{PROJECT}', 'issues', 'github', 'O/{PROJECT}', 'tracking', 'default'); \
         INSERT INTO mintswarm.item_dag_nodes \
         (project_id, repository, issue, depth, state, row_version) VALUES \
         ('{PROJECT}', 'o/p', 1, 'full', 'open', 1), \
         ('{PROJECT}', 'o/p', 2, 'full', 'open', 1), \
         ('{PROJECT}', 'o/p', 3, 'full', 'open', 1);"
    );
    step("the project's rows", admin.batch_execute(&rows))
        .await
        .expect("the project is written");
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let admission = ProjectAdmission::default();
    admission.set(
        &ProjectId(PROJECT.to_owned()),
        AdmissionSettings {
            trust: Trust {
                labels: vec!["mintswarm".into()],
                ..Trust::default()
            },
            permission: TrustPermission::Off,
            kinds: Kinds::issue_types([
                (IssueType::Design, "Design".to_owned()),
                (IssueType::Plan, "Plan".to_owned()),
                (IssueType::Implementation, "Task".to_owned()),
            ]),
            item_kinds: Default::default(),
            grace: Duration::from_secs(600),
            state: None,
            short_title: None,
            actions: ProjectActions::default(),
            components: ComponentLabels::from_block(Some(&components)).ok(),
            component_names: BTreeSet::from(["core", "docs", "station"].map(str::to_owned)),
            settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
            definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
        },
    );
    admission.record_verdict(&ProjectId(PROJECT.to_owned()), ProbeVerdict::Passed);
    let fake = Arc::new(FakeTracker::new(Login(BOT.to_owned())));
    for number in SEEDED {
        fake.add_issue(seeded(number));
    }
    let hooks = Arc::new(Hooks::default());
    let filers = HookedFilers {
        filer: Arc::new(HookedFiler {
            fake: Arc::clone(&fake),
            hooks: Arc::clone(&hooks),
            admin: lock_check,
        }),
        hooks: Arc::clone(&hooks),
    };
    let waits = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&waits);
    let service = IntakeService::new(PgJobQueue::new(pool), admission, GitHost::default(), filers)
        .with_pause(move |wait| {
            recorded.lock().expect("the waits").push(wait);
            Box::pin(async {})
        });
    World {
        _db: db,
        service,
        fake,
        hooks,
        admin,
        waits,
    }
}

/// A seeded issue, opened by a person.
fn seeded(number: u64) -> Issue {
    Issue {
        number: IssueNumber(number),
        title: format!("Issue {number}"),
        body: String::new(),
        state: "open".into(),
        state_reason: None,
        labels: Vec::new(),
        issue_type: Some(IssueType::Implementation),
        type_name: None,
        author: Login("maintainer".into()),
        author_is_bot: false,
        url: String::new(),
        sub_issues: 0,
        blocked_by: 0,
        assignees: Vec::new(),
        updated_at: None,
        closed_at: None,
    }
}

fn request_id() -> String {
    Uuid::now_v7().to_string()
}

/// A complete ticket in [`PROJECT`], top-level, with no blockers or extra labels.
fn ticket() -> pb::DraftTicketRequest {
    pb::DraftTicketRequest {
        parent: format!("projects/{PROJECT}"),
        request_id: request_id(),
        session: SESSION.to_owned(),
        kind: "implementation".to_owned(),
        title: "feat(core): a title".to_owned(),
        problem: "What is wrong.".to_owned(),
        suggested_approach: "What to do.".to_owned(),
        non_goals: "What to leave.".to_owned(),
        acceptance_criteria: vec!["It works.".to_owned()],
        components: vec!["core".to_owned()],
        ..pb::DraftTicketRequest::default()
    }
}

/// `request` with [`CLIENT`] named.
fn as_client<T>(request: T) -> Request<T> {
    let mut request = Request::new(request);
    request
        .metadata_mut()
        .insert(CLIENT_HEADER, CLIENT.parse().expect("a header value"));
    request
}

/// Stores `request` as a draft and answers it.
async fn drafted(world: &World, request: pb::DraftTicketRequest) -> pb::TicketDraft {
    world
        .service
        .draft_ticket(as_client(request))
        .await
        .expect("the draft is stored")
        .into_inner()
}

/// One submit, named by its session and request id.
#[derive(Clone)]
struct Call {
    name: String,
    etag: String,
    session: String,
    request_id: String,
}

impl Call {
    /// A submit of `draft` at its etag by [`SESSION`], with a request id of its own.
    fn of(draft: &pb::TicketDraft) -> Self {
        Self {
            name: draft.name.clone(),
            etag: draft.etag.clone(),
            session: SESSION.to_owned(),
            request_id: request_id(),
        }
    }

    /// Another submit of the same draft: a new request id.
    fn another(&self) -> Self {
        Self {
            request_id: request_id(),
            ..self.clone()
        }
    }

    /// `SubmitTicket` of this call on `service`.
    async fn send(&self, service: &IntakeService<HookedFilers>) -> Result<pb::TicketDraft, Status> {
        service
            .submit_ticket(as_client(pb::SubmitTicketRequest {
                name: self.name.clone(),
                etag: self.etag.clone(),
                request_id: self.request_id.clone(),
                session: self.session.clone(),
            }))
            .await
            .map(tonic::Response::into_inner)
    }

    /// This call sent on a task of its own.
    fn spawn(
        &self,
        service: &IntakeService<HookedFilers>,
    ) -> tokio::task::JoinHandle<Result<pb::TicketDraft, Status>> {
        let (call, service) = (self.clone(), service.clone());
        tokio::spawn(async move { call.send(&service).await })
    }
}

/// A refusal's code and reason.
fn refusal(status: &Status) -> (Code, String) {
    let info = status.get_details_error_info().expect("an ErrorInfo");
    (status.code(), info.reason)
}

fn refused(code: Code, reason: &str) -> (Code, String) {
    (code, reason.to_owned())
}

/// The draft `name`'s state, issue, version and whether all its claim columns are null.
async fn row(admin: &Client, name: &str) -> (String, Option<i64>, i64, bool) {
    let id = Uuid::parse_str(name.rsplit('/').next().expect("a draft id")).expect("a UUID");
    let row = admin
        .query_one(
            "SELECT state, issue, version, claim_identity IS NULL AND claim_request_id IS NULL \
             AND claimed_at IS NULL AND claim_since IS NULL AND orphans IS NULL \
             FROM mintswarm.ticket_drafts WHERE draft_id = $1::uuid",
            &[&id],
        )
        .await
        .expect("the draft is read");
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

/// How many `actions` rows `SubmitTicket` recorded.
async fn submit_actions(admin: &Client) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.actions WHERE rpc = $1::text",
            &[&SUBMIT_TICKET_RPC],
        )
        .await
        .expect("the actions are counted")
        .get(0)
}

/// Moves draft `name`'s claim back by `minutes`.
async fn age(admin: &Client, name: &str, minutes: i32) {
    let id = Uuid::parse_str(name.rsplit('/').next().expect("a draft id")).expect("a UUID");
    let changed = admin
        .execute(
            "UPDATE mintswarm.ticket_drafts \
             SET claimed_at = now() - make_interval(mins => $2::int) WHERE draft_id = $1::uuid",
            &[&id, &minutes],
        )
        .await
        .expect("the claim is aged");
    assert_eq!(changed, 1);
}

/// Makes every commit of a submit fail until [`allow_commits`].
async fn refuse_commits(admin: &Client) {
    admin
        .batch_execute(
            "CREATE FUNCTION public.refuse_submitted() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NEW.state = 'submitted' THEN RAISE EXCEPTION 'refused by the test'; END IF; \
             RETURN NEW; END $$; \
             CREATE TRIGGER refuse_submitted BEFORE UPDATE ON mintswarm.ticket_drafts \
             FOR EACH ROW EXECUTE FUNCTION public.refuse_submitted();",
        )
        .await
        .expect("the trigger is created");
}

async fn allow_commits(admin: &Client) {
    admin
        .batch_execute(
            "DROP TRIGGER refuse_submitted ON mintswarm.ticket_drafts; \
             DROP FUNCTION public.refuse_submitted();",
        )
        .await
        .expect("the trigger is dropped");
}

/// The issues created with no parent, by number.
fn creates(fake: &FakeTracker) -> Vec<(u64, SubItem)> {
    fake.writes()
        .into_iter()
        .filter_map(|write| match write {
            FakeWrite::CreateItem {
                issue,
                title,
                body,
                labels,
                issue_type,
            } => Some((
                issue.0,
                SubItem {
                    title,
                    body,
                    labels,
                    issue_type,
                },
            )),
            _ => None,
        })
        .collect()
}

/// Issue `number` as the fake holds it.
async fn issue(fake: &FakeTracker, number: u64) -> Issue {
    fake.read_issue(IssueNumber(number), None)
        .await
        .expect("the issue is held")
        .issue
}

/// Whether issue `number` is closed as a duplicate.
async fn duplicate(fake: &FakeTracker, number: u64) -> bool {
    let read = issue(fake, number).await;
    read.state == "closed" && read.state_reason.as_deref() == Some("duplicate")
}

/// The open issues the fake filed for drafts: those carrying the steer marker.
async fn open_filed(fake: &FakeTracker) -> Vec<u64> {
    let mut open = Vec::new();
    for (number, _) in creates(fake) {
        if issue(fake, number).await.state == "open" {
            open.push(number);
        }
    }
    open
}

/// The `ValidateTicketResponse` detail of a `TICKET_INVALID` refusal.
fn detail(status: &Status) -> pb::ValidateTicketResponse {
    let decoded = tonic_types::pb::Status::decode(status.details()).expect("a Status");
    let url = format!(
        "type.googleapis.com/{}",
        pb::ValidateTicketResponse::full_name()
    );
    let any = decoded
        .details
        .iter()
        .find(|any| any.type_url == url)
        .expect("a ValidateTicketResponse detail");
    pb::ValidateTicketResponse::decode(&any.value[..]).expect("the detail decodes")
}

/// A draft made stuck in `submitting` by `call`, whose create failed with nothing filed.
async fn stuck(world: &World, call: &Call) {
    world.fake.fail_write(1);
    let failed = call
        .send(&world.service)
        .await
        .expect_err("the create fails");
    assert_eq!(
        refusal(&failed),
        refused(Code::Unavailable, "TRACKER_UNAVAILABLE")
    );
    assert_eq!(row(&world.admin, &call.name).await.0, "submitting");
    assert!(creates(&world.fake).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_valid_draft_files_one_issue() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let call = Call::of(&draft);
    let submitted = call.send(&world.service).await.expect("the draft is filed");
    assert_eq!(submitted.state(), pb::TicketDraftState::Submitted);
    assert_eq!(submitted.issue, FIRST);
    assert_eq!(submitted.etag, draft.etag, "a submit keeps the version");

    let created = creates(&world.fake);
    let [(number, item)] = created.as_slice() else {
        panic!("one create: {created:?}")
    };
    assert_eq!(*number, FIRST);
    assert_eq!(item.issue_type, Some(IssueType::Implementation));
    assert_eq!(item.labels, ["component:core"]);
    assert_eq!(item.title, "feat(core): a title");
    let tail = format!(
        "\n\n<!-- mintswarm: steer -->\nFiled by the keeper for `session:{SESSION}` from ticket \
         draft `{}` through `{CLIENT}`.\n",
        draft.name
    );
    assert!(item.body.ends_with(&tail), "{:?}", item.body);
    assert!(item.body.starts_with("## Problem\n\nWhat is wrong."));

    let rows = world
        .admin
        .query(
            "SELECT identity, client, rpc, target, answer FROM mintswarm.actions \
             WHERE rpc = $1::text",
            &[&SUBMIT_TICKET_RPC],
        )
        .await
        .expect("the actions are read");
    let [action] = rows.as_slice() else {
        panic!("one action row: {rows:?}")
    };
    assert_eq!(action.get::<_, String>(0), format!("session:{SESSION}"));
    assert_eq!(action.get::<_, Option<String>>(1).as_deref(), Some(CLIENT));
    assert_eq!(action.get::<_, String>(3), draft.name);
    let answer = pb::TicketDraft::decode(action.get::<_, &[u8]>(4)).expect("the answer");
    assert_eq!(answer, submitted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn top_level_and_sub_issue_with_blockers() {
    let world = setup().await;
    let top = drafted(
        &world,
        pb::DraftTicketRequest {
            blocked_by: vec![2, 3],
            ..ticket()
        },
    )
    .await;
    let filed = Call::of(&top).send(&world.service).await.expect("filed");
    assert_eq!(filed.issue, FIRST);
    assert!(
        !world
            .fake
            .writes()
            .iter()
            .any(|write| matches!(write, FakeWrite::LinkSubItem { .. })),
        "a top-level issue has no parent"
    );
    let blockers = |deps: Vec<Dependency>| deps.into_iter().map(|d| d.number.0).collect::<Vec<_>>();
    let deps = world
        .fake
        .read_dependencies(IssueNumber(FIRST), Direction::BlockedBy)
        .await
        .expect("the dependencies");
    assert_eq!(blockers(deps), [2, 3]);

    let child = drafted(
        &world,
        pb::DraftTicketRequest {
            parent_issue: Some(1),
            blocked_by: vec![2],
            ..ticket()
        },
    )
    .await;
    let filed = Call::of(&child).send(&world.service).await.expect("filed");
    let number = FIRST + 1;
    assert_eq!(filed.issue, number);
    let writes = world.fake.writes();
    let create = writes
        .iter()
        .position(|w| matches!(w, FakeWrite::CreateItem { issue, .. } if issue.0 == number))
        .expect("the child is created with no parent");
    let link = writes
        .iter()
        .position(|w| {
            *w == FakeWrite::LinkSubItem {
                parent: IssueNumber(1),
                child: IssueNumber(number),
            }
        })
        .expect("the child is linked under its parent");
    assert!(create < link);
    let deps = world
        .fake
        .read_dependencies(IssueNumber(number), Direction::BlockedBy)
        .await
        .expect("the dependencies");
    assert_eq!(blockers(deps), [2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn components_are_filed_under_the_labels_tracker_components_builds() {
    let world = setup_with(serde_json::json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "station": "svc:station" },
    }))
    .await;
    let draft = drafted(
        &world,
        pb::DraftTicketRequest {
            components: vec!["station".to_owned(), "core".to_owned()],
            ..ticket()
        },
    )
    .await;
    Call::of(&draft).send(&world.service).await.expect("filed");
    assert_eq!(
        issue(&world.fake, FIRST).await.labels,
        ["svc:station", "core"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_trusted_label_only_on_request() {
    let world = setup().await;
    for (asked, number) in [(false, FIRST), (true, FIRST + 1)] {
        let draft = drafted(
            &world,
            pb::DraftTicketRequest {
                labels: vec!["later".to_owned()],
                mintswarm_label: asked,
                ..ticket()
            },
        )
        .await;
        Call::of(&draft).send(&world.service).await.expect("filed");
        let labels = issue(&world.fake, number).await.labels;
        assert_eq!(
            labels.contains(&"mintswarm".to_owned()),
            asked,
            "{labels:?}"
        );
        assert!(labels.contains(&"component:core".to_owned()));
        assert!(labels.contains(&"later".to_owned()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusals_file_nothing() {
    let world = setup().await;
    let invalid = drafted(
        &world,
        pb::DraftTicketRequest {
            kind: "nonsense".to_owned(),
            ..ticket()
        },
    )
    .await;
    let status = Call::of(&invalid)
        .send(&world.service)
        .await
        .expect_err("an invalid draft is refused");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "TICKET_INVALID")
    );
    let found = detail(&status);
    assert!(found.draft.is_none());
    assert!(
        found.findings.iter().any(|f| f.reason == "KIND_INVALID"),
        "{found:?}"
    );
    assert!(world.fake.writes().is_empty());
    assert!(world.fake.listings().is_empty(), "nothing is read either");
    assert_eq!(row(&world.admin, &invalid.name).await.0, "draft");

    let draft = drafted(&world, ticket()).await;
    let stale = Call {
        etag: "999".to_owned(),
        ..Call::of(&draft)
    };
    let status = stale.send(&world.service).await.expect_err("a stale etag");
    assert_eq!(refusal(&status), refused(Code::Aborted, "ETAG_STALE"));
    assert!(world.fake.listings().is_empty());
    assert_eq!(submit_actions(&world.admin).await, 0);

    Call::of(&draft).send(&world.service).await.expect("filed");
    let writes = world.fake.writes().len();
    let status = Call::of(&draft)
        .send(&world.service)
        .await
        .expect_err("a submitted draft");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTED")
    );
    assert_eq!(world.fake.writes().len(), writes);
    assert_eq!(submit_actions(&world.admin).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_submits_file_once() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let first = Call::of(&draft);
    let second = first.another();
    let service = world.service.clone();
    let (answer, heard) = oneshot::channel();
    world.hooks.on("create_item", async move || {
        let _ = answer.send(second.send(&service).await);
    });
    let filed = first.send(&world.service).await.expect("the first files");
    let other = heard.await.expect("the second ran");
    assert_eq!(
        refusal(&other.expect_err("the second is refused")),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert_eq!(filed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claim_fence_miss_answers_submitting() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let a = Call::of(&draft);
    let b = a.another();
    let (service, hooks) = (world.service.clone(), Arc::clone(&world.hooks));
    let (spawned, handle) = oneshot::channel();
    // A's fresh-claim read: B looks at the draft, claims it and parks at its create.
    world.hooks.on("list_issues", async move || {
        let (parked, release) = hooks.park("create_item");
        let running = b.spawn(&service);
        parked.await.expect("B parks at its create");
        let _ = spawned.send((running, release));
    });
    let refused_a = a.send(&world.service).await.expect_err("A's claim misses");
    assert_eq!(
        refusal(&refused_a),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert!(creates(&world.fake).is_empty(), "A creates nothing");
    let (running, release) = handle.await.expect("B was spawned");
    drop(release);
    let filed = running.await.expect("B ends").expect("B files");
    assert_eq!(filed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn claim_fence_miss_after_commit() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let a = Call::of(&draft);
    let b = a.another();
    let service = world.service.clone();
    world.hooks.on("list_issues", async move || {
        b.send(&service).await.expect("B files");
    });
    let status = a.send(&world.service).await.expect_err("A's claim misses");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTED")
    );
    assert_eq!(creates(&world.fake).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn takeover_fence_miss_answers_submitting() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let original = Call::of(&draft);
    stuck(&world, &original).await;
    age(&world.admin, &draft.name, 16).await;
    let b = original.another();
    let c = original.another();
    let (service, hooks) = (world.service.clone(), Arc::clone(&world.hooks));
    let (spawned, handle) = std::sync::mpsc::channel();
    // B has looked at the stale claim: C takes it over and parks at its lookup.
    world.hooks.on_filer(move || {
        let (parked, release) = hooks.park("list_issues");
        let running = c.spawn(&service);
        parked.blocking_recv().expect("C parks at its lookup");
        spawned.send((running, release)).expect("the test waits");
    });
    let writes = world.fake.writes().len();
    let status = b.spawn(&world.service).await.expect("B ends");
    assert_eq!(
        refusal(&status.expect_err("B's takeover misses")),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert_eq!(world.fake.writes().len(), writes, "B writes nothing");
    let (running, release) = handle.recv().expect("C was spawned");
    drop(release);
    let filed = running.await.expect("C ends").expect("C files");
    assert_eq!(filed.issue, FIRST);
    assert_eq!(open_filed(&world.fake).await, [FIRST]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_identity_cannot_resume() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let claimer = Call::of(&draft);
    let impostor = Call {
        session: OTHER_SESSION.to_owned(),
        ..claimer.clone()
    };
    let service = world.service.clone();
    let (answer, heard) = oneshot::channel();
    world.hooks.on("create_item", async move || {
        let _ = answer.send(impostor.send(&service).await);
    });
    claimer
        .send(&world.service)
        .await
        .expect("the claimer files");
    let status = heard.await.expect("the impostor ran");
    assert_eq!(
        refusal(&status.expect_err("another identity is refused")),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert_eq!(creates(&world.fake).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_commit_fault() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let call = Call::of(&draft);
    refuse_commits(&world.admin).await;
    let status = call
        .send(&world.service)
        .await
        .expect_err("the commit fails");
    assert_eq!(refusal(&status), refused(Code::Internal, "DATABASE_FAILED"));
    assert_eq!(row(&world.admin, &draft.name).await.0, "submitting");
    allow_commits(&world.admin).await;
    let resumed = call.send(&world.service).await.expect("the resume commits");
    assert_eq!(resumed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1, "no second create");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_listing_lag() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let call = Call::of(&draft);
    world.fake.lag_listings(1);
    refuse_commits(&world.admin).await;
    call.send(&world.service)
        .await
        .expect_err("the commit fails");
    allow_commits(&world.admin).await;
    let resumed = call.send(&world.service).await.expect("the resume commits");
    assert_eq!(resumed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1, "no second create");
    assert_eq!(
        *world.waits.lock().expect("the waits"),
        [mintswarm_github::LISTING_WAITS[0]],
        "one wait before the read that shows the issue"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_link_fault() {
    let world = setup().await;
    let draft = drafted(
        &world,
        pb::DraftTicketRequest {
            parent_issue: Some(1),
            blocked_by: vec![2, 3],
            ..ticket()
        },
    )
    .await;
    let call = Call::of(&draft);
    // The create is the first filing write and the sub-issue link the second.
    world.fake.fail_write(2);
    let status = call.send(&world.service).await.expect_err("the link fails");
    assert_eq!(
        refusal(&status),
        refused(Code::Unavailable, "TRACKER_UNAVAILABLE")
    );
    assert!(
        world
            .fake
            .read_links(IssueNumber(FIRST))
            .await
            .unwrap()
            .is_empty()
    );
    let resumed = call.send(&world.service).await.expect("the resume commits");
    assert_eq!(resumed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1, "no second create");
    assert_eq!(
        world.fake.read_links(IssueNumber(FIRST)).await.unwrap(),
        [Link {
            kind: LinkKind::Parent,
            number: 1
        }]
    );
    let deps = world
        .fake
        .read_dependencies(IssueNumber(FIRST), Direction::BlockedBy)
        .await
        .unwrap();
    let numbers: Vec<u64> = deps.into_iter().map(|d| d.number.0).collect();
    assert_eq!(numbers, [2, 3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_claim_takeover() {
    let world = setup().await;
    // The issue had landed: the claimer's commit failed after its create.
    let landed = drafted(&world, ticket()).await;
    let claimer = Call::of(&landed);
    refuse_commits(&world.admin).await;
    claimer
        .send(&world.service)
        .await
        .expect_err("the commit fails");
    allow_commits(&world.admin).await;
    let taker = claimer.another();
    age(&world.admin, &landed.name, 14).await;
    let status = taker.send(&world.service).await.expect_err("a fresh claim");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    age(&world.admin, &landed.name, 16).await;
    let taken = taker.send(&world.service).await.expect("the taker commits");
    assert_eq!(taken.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1, "nothing new is filed");

    // The issue had not landed: the claimer's create failed.
    let lost = drafted(&world, ticket()).await;
    let claimer = Call::of(&lost);
    world.fake.fail_write(1);
    claimer
        .send(&world.service)
        .await
        .expect_err("the create fails");
    age(&world.admin, &lost.name, 16).await;
    let taken = claimer
        .another()
        .send(&world.service)
        .await
        .expect("the taker files");
    assert_eq!(taken.issue, FIRST + 1);
    assert_eq!(creates(&world.fake).len(), 2, "the taker files once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn taken_over_before_fence_files_nothing() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let claimer = Call::of(&draft);
    stuck(&world, &claimer).await;
    let taker = claimer.another();
    let (service, hooks, admin) = (
        world.service.clone(),
        Arc::clone(&world.hooks),
        Arc::clone(&world.admin),
    );
    let name = draft.name.clone();
    let (spawned, handle) = oneshot::channel();
    // The resume's lookup reads three times; before its last read, the taker takes the claim
    // over and parks at its own first read.
    world.hooks.on("list_issues", async || {});
    world.hooks.on("list_issues", async || {});
    world.hooks.on("list_issues", async move || {
        age(&admin, &name, 16).await;
        let (parked, release) = hooks.park("list_issues");
        let running = taker.spawn(&service);
        parked.await.expect("the taker parks at its lookup");
        let _ = spawned.send((running, release));
    });
    let status = claimer
        .send(&world.service)
        .await
        .expect_err("the fence refuses the create");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert!(creates(&world.fake).is_empty(), "the claimer files nothing");
    let (running, release) = handle.await.expect("the taker was spawned");
    drop(release);
    let filed = running.await.expect("the taker ends").expect("it files");
    assert_eq!(filed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1);
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "waiting for a step that never ends")]
async fn a_silent_step_is_named() {
    step("a step that never ends", std::future::pending::<()>()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn late_commit_changes_nothing() {
    let world = setup().await;
    let draft = step("the draft", drafted(&world, ticket())).await;
    let claimer = Call::of(&draft);
    let taker = claimer.another();
    // Past the claimer's fence, the taker takes the claim over, files and commits.
    let (parked, release) = world.hooks.park("create_item");
    let running = claimer.spawn(&world.service);
    step("the claimer to park at its create", parked)
        .await
        .expect("the claimer parks at its create");
    let aged = age(&world.admin, &draft.name, 16);
    step("the claim's ageing", aged).await;
    step("the taker's submit", taker.send(&world.service))
        .await
        .expect("the taker files");
    let read = row(&world.admin, &draft.name);
    let before = step("the draft's row after the taker's commit", read).await;
    let counted = submit_actions(&world.admin);
    let actions = step("the actions after the taker's commit", counted).await;
    drop(release);
    let status = step("the claimer's submit to end", running)
        .await
        .expect("the claimer ends")
        .expect_err("the late commit is refused");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert_eq!(before.1, Some(i64::try_from(FIRST).unwrap()));
    let read = row(&world.admin, &draft.name);
    let after = step("the draft's row after the late commit", read).await;
    assert_eq!(after, before);
    let counted = submit_actions(&world.admin);
    let after = step("the actions after the late commit", counted).await;
    assert_eq!(after, actions);
    assert_eq!(actions, 1);
    assert!(
        duplicate(&world.fake, FIRST + 1).await,
        "the late issue is closed"
    );
    assert_eq!(open_filed(&world.fake).await, [FIRST]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_orphans_closed_taker_first() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let first = Call::of(&draft);
    let second = first.another();
    let taker = first.another();
    let name = draft.name.clone();
    // Each claimer is taken over past its fence; the taker commits before either claimer's
    // refused commit.
    let (service, admin) = (world.service.clone(), Arc::clone(&world.admin));
    let (taker_name, taker_service, taker_admin) = (
        name.clone(),
        world.service.clone(),
        Arc::clone(&world.admin),
    );
    world.hooks.on("create_item", async move || {
        age(&admin, &name, 16).await;
        let status = second.send(&service).await.expect_err("refused");
        assert_eq!(
            refusal(&status),
            refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
        );
    });
    world.hooks.on("create_item", async move || {
        age(&taker_admin, &taker_name, 16).await;
        taker.send(&taker_service).await.expect("the taker files");
    });
    let status = first.send(&world.service).await.expect_err("refused");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    let committed = row(&world.admin, &draft.name).await;
    assert_eq!(committed.0, "submitted");
    assert_eq!(committed.1, Some(i64::try_from(FIRST).unwrap()));
    assert_eq!(creates(&world.fake).len(), 3);
    for late in [FIRST + 1, FIRST + 2] {
        assert!(duplicate(&world.fake, late).await, "#{late} is closed");
    }
    assert_eq!(open_filed(&world.fake).await, [FIRST]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn window_orphans_closed_taker_last() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let first = Call::of(&draft);
    let second = first.another();
    let taker = first.another();
    let name = draft.name.clone();
    let (service, admin) = (world.service.clone(), Arc::clone(&world.admin));
    let (taker_name, taker_service, taker_admin, hooks) = (
        name.clone(),
        world.service.clone(),
        Arc::clone(&world.admin),
        Arc::clone(&world.hooks),
    );
    let (spawned, handle) = oneshot::channel();
    // The second claimer takes the first's claim over past its fence; past the second's fence
    // the taker takes it over and parks at its own create, after its lookup found nothing.
    world.hooks.on("create_item", async move || {
        age(&admin, &name, 16).await;
        let status = second.send(&service).await.expect_err("refused");
        assert_eq!(
            refusal(&status),
            refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
        );
    });
    world.hooks.on("create_item", async move || {
        age(&taker_admin, &taker_name, 16).await;
        let (parked, release) = hooks.park("create_item");
        let running = taker.spawn(&taker_service);
        parked.await.expect("the taker parks at its create");
        let _ = spawned.send((running, release));
    });
    let status = first.send(&world.service).await.expect_err("refused");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    let (running, release) = handle.await.expect("the taker was spawned");
    assert_eq!(row(&world.admin, &draft.name).await.0, "submitting");
    drop(release);
    let filed = running.await.expect("the taker ends").expect("it files");
    let committed = FIRST + 2;
    assert_eq!(filed.issue, committed);
    for late in [FIRST, FIRST + 1] {
        assert!(duplicate(&world.fake, late).await, "#{late} is closed");
    }
    assert_eq!(open_filed(&world.fake).await, [committed]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn orphans_reclosed_after_commit_fault() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let claimer = Call::of(&draft);
    let taker = claimer.another();
    let resume = taker.clone();
    let name = draft.name.clone();
    let (service, admin, hooks) = (
        world.service.clone(),
        Arc::clone(&world.admin),
        Arc::clone(&world.hooks),
    );
    let (spawned, handle) = oneshot::channel();
    world.hooks.on("create_item", async move || {
        age(&admin, &name, 16).await;
        let (parked, release) = hooks.park("create_item");
        let running = taker.spawn(&service);
        parked.await.expect("the taker parks at its create");
        let _ = spawned.send((running, release));
    });
    claimer
        .send(&world.service)
        .await
        .expect_err("the claimer's commit is refused");
    let (running, release) = handle.await.expect("the taker was spawned");
    refuse_commits(&world.admin).await;
    drop(release);
    let status = running
        .await
        .expect("the taker ends")
        .expect_err("its commit fails");
    assert_eq!(refusal(&status), refused(Code::Internal, "DATABASE_FAILED"));
    assert!(duplicate(&world.fake, FIRST).await, "the orphan is closed");
    allow_commits(&world.admin).await;

    let resumed = resume
        .send(&world.service)
        .await
        .expect("the resume commits");
    assert_eq!(resumed.issue, FIRST + 1);
    let closes = world
        .fake
        .writes()
        .into_iter()
        .filter(|write| matches!(write, FakeWrite::SetIssueState { issue, .. } if issue.0 == FIRST))
        .count();
    assert_eq!(closes, 2, "the resume closes the orphan again");
    assert_eq!(creates(&world.fake).len(), 2);
    assert_eq!(open_filed(&world.fake).await, [FIRST + 1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gone_orphan_counts_as_closed() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let claimer = Call::of(&draft);
    let taker = claimer.another();
    let name = draft.name.clone();
    let (service, admin, hooks) = (
        world.service.clone(),
        Arc::clone(&world.admin),
        Arc::clone(&world.hooks),
    );
    let (spawned, handle) = oneshot::channel();
    world.hooks.on("create_item", async move || {
        age(&admin, &name, 16).await;
        let (parked, release) = hooks.park("create_item");
        let running = taker.spawn(&service);
        parked.await.expect("the taker parks at its create");
        let _ = spawned.send((running, release));
    });
    claimer
        .send(&world.service)
        .await
        .expect_err("the claimer's commit is refused");
    let (running, release) = handle.await.expect("the taker was spawned");
    world.fake.delete_issue(&IssueNumber(FIRST));
    drop(release);
    let filed = running
        .await
        .expect("the taker ends")
        .expect("it commits past the gone orphan");
    assert_eq!(filed.issue, FIRST + 1);
    let committed = row(&world.admin, &draft.name).await;
    assert_eq!(committed.0, "submitted");
    assert_eq!(committed.1, Some(i64::try_from(FIRST + 1).unwrap()));
    assert_eq!(issue(&world.fake, FIRST + 1).await.state, "open");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replay_answers_the_same_number() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let call = Call::of(&draft);
    let filed = call.send(&world.service).await.expect("filed");
    let (writes, listings) = (world.fake.writes().len(), world.fake.listings().len());
    let replayed = call.send(&world.service).await.expect("replayed");
    assert_eq!(replayed, filed);
    assert_eq!(world.fake.writes().len(), writes);
    assert_eq!(world.fake.listings().len(), listings);
    assert_eq!(submit_actions(&world.admin).await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_create_releases_the_draft() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    world.fake.refuse_create();
    let status = Call::of(&draft)
        .send(&world.service)
        .await
        .expect_err("the create is refused");
    assert_eq!(refusal(&status), refused(Code::Internal, "TRACKER_FAILED"));
    let (state, issue, version, unclaimed) = row(&world.admin, &draft.name).await;
    assert_eq!(state, "draft");
    assert_eq!(issue, None);
    assert_eq!(version.to_string(), draft.etag, "the version is kept");
    assert!(unclaimed, "every claim column is cleared");
    assert_eq!(submit_actions(&world.admin).await, 0);

    let updated = drafted(
        &world,
        pb::DraftTicketRequest {
            parent: String::new(),
            name: draft.name.clone(),
            etag: draft.etag.clone(),
            title: "feat(core): a better title".to_owned(),
            ..ticket()
        },
    )
    .await;
    let filed = Call::of(&updated)
        .send(&world.service)
        .await
        .expect("the next submit files");
    assert_eq!(filed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_create_with_orphans_stays_submitting() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    world.fake.refuse_create();
    let (admin, name) = (Arc::clone(&world.admin), draft.name.clone());
    // Past the fence, a claimer taken over adds its issue to the claim's orphans.
    world.hooks.on("create_item", async move || {
        let id = Uuid::parse_str(name.rsplit('/').next().expect("an id")).expect("a UUID");
        admin
            .execute(
                "UPDATE mintswarm.ticket_drafts SET orphans = array_append(orphans, 3) \
                 WHERE draft_id = $1::uuid",
                &[&id],
            )
            .await
            .expect("the orphan is added");
    });
    let status = Call::of(&draft)
        .send(&world.service)
        .await
        .expect_err("the create is refused");
    assert_eq!(refusal(&status), refused(Code::Internal, "TRACKER_FAILED"));
    let (state, _, _, unclaimed) = row(&world.admin, &draft.name).await;
    assert_eq!(state, "submitting");
    assert!(!unclaimed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_sub_issue_link_keeps_submitting() {
    let world = setup().await;
    let draft = drafted(
        &world,
        pb::DraftTicketRequest {
            parent_issue: Some(1),
            ..ticket()
        },
    )
    .await;
    let call = Call::of(&draft);
    world.fake.refuse_link();
    let status = call
        .send(&world.service)
        .await
        .expect_err("the link is refused");
    assert_eq!(refusal(&status), refused(Code::Internal, "TRACKER_FAILED"));
    assert_eq!(row(&world.admin, &draft.name).await.0, "submitting");
    let resumed = call.send(&world.service).await.expect("the resume commits");
    assert_eq!(resumed.issue, FIRST);
    assert_eq!(creates(&world.fake).len(), 1, "no second issue");
    assert_eq!(
        world.fake.read_links(IssueNumber(FIRST)).await.unwrap(),
        [Link {
            kind: LinkKind::Parent,
            number: 1
        }]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn released_draft_late_claimer_closes_own() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let claimer = Call::of(&draft);
    let taker = claimer.another();
    let (service, admin, fake) = (
        world.service.clone(),
        Arc::clone(&world.admin),
        Arc::clone(&world.fake),
    );
    let name = draft.name.clone();
    // Past the claimer's fence, the taker takes the claim over and its create is refused.
    world.hooks.on("create_item", async move || {
        age(&admin, &name, 16).await;
        fake.refuse_create();
        let status = taker.send(&service).await.expect_err("refused");
        assert_eq!(refusal(&status), refused(Code::Internal, "TRACKER_FAILED"));
        assert_eq!(row(&admin, &name).await.0, "draft");
    });
    let status = claimer
        .send(&world.service)
        .await
        .expect_err("the late commit is refused");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert!(
        duplicate(&world.fake, FIRST).await,
        "the claimer closes its own"
    );
    assert_eq!(row(&world.admin, &draft.name).await.0, "draft");
    assert!(open_filed(&world.fake).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn released_draft_late_claimer_own_gone() {
    let world = setup().await;
    let draft = drafted(&world, ticket()).await;
    let claimer = Call::of(&draft);
    let taker = claimer.another();
    let (service, admin, fake) = (
        world.service.clone(),
        Arc::clone(&world.admin),
        Arc::clone(&world.fake),
    );
    let name = draft.name.clone();
    // Past the claimer's fence, the taker takes the claim over and its create is refused; the
    // claimer's own issue is deleted before it closes it.
    world.hooks.on("create_item", async move || {
        age(&admin, &name, 16).await;
        fake.refuse_create();
        let status = taker.send(&service).await.expect_err("refused");
        assert_eq!(refusal(&status), refused(Code::Internal, "TRACKER_FAILED"));
    });
    let deleting = Arc::clone(&world.fake);
    world.hooks.on("set_issue_state", async move || {
        deleting.delete_issue(&IssueNumber(FIRST));
    });
    let status = claimer
        .send(&world.service)
        .await
        .expect_err("the late commit is refused");
    assert_eq!(
        refusal(&status),
        refused(Code::FailedPrecondition, "DRAFT_SUBMITTING")
    );
    assert_eq!(row(&world.admin, &draft.name).await.0, "draft");
}
