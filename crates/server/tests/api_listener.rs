//! The API listener of `serve`: the built binary refuses the flag the API listener replaced and
//! an allowed origin that is none, and, with `--features pg-tests`, an end-to-end read over gRPC and HTTP JSON. That test sets
//! up its own world: a test database holding one project, core's fake tracker as its GitHub, and
//! the real `reconcile` and `reconcile_pull` handlers on a plane executor, which fill the
//! work-item DAG from jobs the test enqueues itself. It then serves the API with `serve::host`
//! and lists the items, gets one, and lists the open pull requests, over the generated tonic
//! client and over HTTP JSON, through clients that hold nothing but the listener's address,
//! and, since no login provider is served, gets the watch's `GetServerInfo` without a session.
//! A second test hosts a Postgres watch log on the same database, subscribes over gRPC until
//! caught up, fills the DAG, and receives the `plane.item_changed` and `plane.pull_changed`
//! events the handlers appended, through the head follower alone. A third hosts the Control
//! API's services `api_services` builds over a database holding one offered job, and
//! acknowledges it over gRPC, renews it over HTTP JSON and releases it over HTTP JSON, each
//! naming its client in `x-mintswarm-client`. A fourth hosts the same services, creates a ticket
//! draft over gRPC and over HTTP JSON, updates and validates it over HTTP JSON, searches a
//! ticket it wrote into the work-item DAG over gRPC and over HTTP JSON, and submits the invalid
//! draft over gRPC and over HTTP JSON, which is refused with its findings. A fifth hosts the
//! same services with a token login provider and shows, over gRPC on the bound socket, that
//! `AuthService`'s `ListProviders` answers without a session and its `GetSession` without one is
//! `UNAUTHENTICATED`, as are the watch's `GetServerInfo`, `ListWatchEvents` and `Subscribe`. A
//! sixth fills the DAG, hosts the same services with the availability loader on, and gets an
//! item and a pull request over gRPC and over HTTP JSON with the same Bearer token, for a token
//! login's session and an unlinked github session, which answer the same non-empty availability.

use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");

#[test]
fn serve_refuses_watch_listen() {
    let status = Command::new(BIN)
        .args(["serve", "--watch-listen", "127.0.0.1:0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("mintswarm-server runs");
    assert_eq!(status.code(), Some(2), "a usage error");
}

/// A well-formed `--api-origin` gets `serve` as far as its settings file, which is absent here; a
/// malformed one is a usage error.
#[test]
fn serve_takes_an_origin_and_refuses_other_text() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    for (origin, code) in [("http://localhost:5173", 1), ("localhost:5173", 2)] {
        let status = Command::new(BIN)
            .args(["serve", "--api-origin", origin, "--config"])
            .arg(dir.path().join("absent.yaml"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("mintswarm-server runs");
        assert_eq!(status.code(), Some(code), "{origin}");
    }
}

#[cfg(feature = "pg-tests")]
mod pg_tests {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use mintswarm_config::{
        GitHubAdmission, PLANNING, ProviderKind, ProviderSettings, REQUIRED_OPTIONS, StateOption,
        StateSettings, StatusMode, Trust, TrustPermission,
    };
    use mintswarm_core::auth_service::repo_roles::{RepoRoleCache, RoleRead, RoleReader};
    use mintswarm_core::auth_service::{GitHubLogin, system_clock};
    use mintswarm_core::auth_store::{identities, login_tokens, sessions};
    use mintswarm_core::availability::load::{Availability, AvailabilityParts, AvailabilityRest};
    use mintswarm_core::availability::never_confirm;
    use mintswarm_core::availability::ownership::NoAcceptedState;
    use mintswarm_core::executor::reconcile::pull::{ReconcilePull, reconcile_pull_job};
    use mintswarm_core::executor::reconcile::{Reconcile, TrackerReads};
    use mintswarm_core::executor::replan::Replan;
    use mintswarm_core::executor::{ExecutorReport, Handlers, PlaneExecutor, Timings};
    use mintswarm_core::ext::PgTx;
    use mintswarm_core::intake::KeeperFilers;
    use mintswarm_core::item_dag::PgItemDag;
    use mintswarm_core::item_dag::trigger::reconcile_job;
    use mintswarm_core::migrations;
    use mintswarm_core::plane;
    use mintswarm_core::probe::ProbeVerdict;
    use mintswarm_core::projects::ProjectRoutes;
    use mintswarm_core::queue::PgJobQueue;
    use mintswarm_core::testing::pg::{self, TestDatabase};
    use mintswarm_core::testing::project::record;
    use mintswarm_core::testing::tracker::FakeTracker;
    use mintswarm_core::watch::ProjectActions;
    use mintswarm_core::watch::{
        AdmissionSettings, ITEM_CHANGED_KIND, MemoryWatchLog, PULL_CHANGED_KIND, ProjectAdmission,
        ProjectSenders, Retention, Senders,
    };
    use mintswarm_domain::auth::{
        ClientKindName, GitHubSessionFacts, Identity, LoginToken, Session, SessionLimits, TokenHash,
    };
    use mintswarm_domain::field::FieldSource;
    use mintswarm_domain::hosting::GitHost;
    use mintswarm_domain::ids::{
        GitHubUserId, IdentityId, IssueNumber, PrNumber, ProjectId, ProviderId, RevId, SessionId,
    };
    use mintswarm_domain::item_dag::ItemKey;
    use mintswarm_domain::item_dag::pull::PullKey;
    use mintswarm_domain::tracker::{
        Dependency, Direction, Issue, IssueType, Kinds, Login, PullDetail, RepoRole,
    };
    use mintswarm_domain::vcs::BranchName;
    use mintswarm_github::{RetryPolicy, UserTokenClient};
    use mintswarm_proto::auth::v1::auth_service_client::AuthServiceClient;
    use mintswarm_proto::auth::v1::complete_login_request::Credentials;
    use mintswarm_proto::auth::v1::{
        AvailabilityReason, AvailabilityState, ClientKind, CompleteLoginRequest, GetSessionRequest,
        ListProvidersRequest,
    };
    use mintswarm_proto::common::v1::Secret as ProtoSecret;
    use mintswarm_proto::control::v1::attention_service_client::AttentionServiceClient;
    use mintswarm_proto::control::v1::control_service_client::ControlServiceClient;
    use mintswarm_proto::control::v1::intake_service_client::IntakeServiceClient;
    use mintswarm_proto::control::v1::observe_service_client::ObserveServiceClient;
    use mintswarm_proto::control::v1::{
        AcknowledgeDirectiveRequest, AnswerPermissionRequest, AttentionView, DirectiveState,
        DraftTicketRequest, GetItemAttentionRequest, GetItemAttentionResponse, GetItemRequest,
        GetPullRequest, Item, ItemDraft, ListAttentionRequest, ListAttentionResponse,
        ListDraftsRequest, ListDraftsResponse, ListItemsRequest, ListItemsResponse,
        ListPullsRequest, ListPullsResponse, Pull, PullPhase, ReleaseDirectiveResponse,
        RenewDirectivesResponse, Reply as AttentionReply, RespondRequest, RespondResponse,
        SaveDraftRequest, SearchTicketsRequest, SearchTicketsResponse, SubmitTicketRequest,
        TicketDraft, ValidateTicketResponse, attention_row::Subject as AttentionSubject,
        lease_state,
    };
    use mintswarm_proto::job::interaction::{InteractionPull, NewInteraction, RecordedJob};
    use mintswarm_proto::job::kind::Kind;
    use mintswarm_proto::job::queue::{
        AffinityGraces, AssignSettings, JobQueue, NewJob, NewJobScope, NewWorkItem, RetrySettings,
        ServiceScope,
    };
    use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, JobStatus, WorkItemKind};
    use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
    use mintswarm_proto::watch::v1::{
        GetServerInfoRequest, ListWatchEventsRequest, MarkKind, SubscribeRequest, WatchFilter,
        subscribe_response,
    };
    use mintswarm_server::serve::{ApiListener, api_services, host};
    use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind};
    use prost_reflect::DynamicMessage;
    use tokio::time::Instant;
    use tokio_postgres::NoTls;
    use tonic::Code;
    use tonic::transport::Channel;

    const PROJECT: &str = "widgets";
    /// The project's tracker and code repository, in lower case as the DAG keys it.
    const REPO: &str = "acme/widgets";
    const MAINTAINER: &str = "maintainer";
    /// The person assignee of issue [`BLOCKED`].
    const PERSON: &str = "alice";
    /// The bot assignee of issue [`BLOCKED`], which `waiting_on` leaves out.
    const BOT: &str = "helper[bot]";
    const BEE: &str = "mintswarm-dev-bee[bot]";
    /// The issue with an `msw-state`, two assignees and a blocker.
    const BLOCKED: u64 = 1;
    /// The issue that blocks [`BLOCKED`].
    const BLOCKER: u64 = 2;
    /// The open pull request, whose head branch names [`BLOCKED`].
    const PULL: u64 = 40;
    const UPDATED: &str = "2026-12-01T10:00:00Z";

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

    fn project() -> ProjectId {
        ProjectId(PROJECT.to_owned())
    }

    fn login(name: &str) -> Login {
        Login(name.to_owned())
    }

    fn state_field() -> FieldSource {
        FieldSource::Field {
            name: "msw-state".to_owned(),
        }
    }

    fn trust() -> Trust {
        Trust {
            labels: vec!["mintswarm".to_owned()],
            authors: vec![login(MAINTAINER)],
            ..Trust::default()
        }
    }

    /// The project's loaded settings: trusting the maintainer, `msw-state` in field mode.
    fn settings() -> AdmissionSettings {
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
            components: None,
            component_names: BTreeSet::new(),
            settings_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
            definitions_commit: RevId("0123456789abcdef0123456789abcdef01234567".to_owned()),
            short_title: None,
        }
    }

    /// Open issue `number` by the maintainer, updated at [`UPDATED`], with `blockers` listed.
    fn issue(number: u64, blockers: u64) -> Issue {
        Issue {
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
            blocked_by: blockers,
            assignees: Vec::new(),
            updated_at: Some(UPDATED.to_owned()),
            closed_at: None,
        }
    }

    /// Open pull request [`PULL`] on a branch naming [`BLOCKED`], not a draft.
    fn pull() -> PullDetail {
        PullDetail {
            number: PrNumber(PULL),
            url: format!("https://github.com/{REPO}/pull/{PULL}"),
            title: format!("Pull {PULL}"),
            state: "open".to_owned(),
            draft: false,
            base: BranchName("main".to_owned()),
            branch: BranchName(format!("feat/{BLOCKED}-widgets")),
            head: RevId("89abcdef0123456789abcdef0123456789abcdef".to_owned()),
            head_repo: Some(REPO.to_owned()),
            labels: Vec::new(),
            mergeable: None,
            mergeable_state: None,
            merged: false,
            merge_commit: None,
            changed_files: 1,
            author: Some(login(PERSON)),
            body: String::new(),
            created_at: "2026-12-01T08:00:00Z".to_owned(),
            merged_at: None,
            merged_by: None,
            updated_at: Some("2026-12-01T09:00:00Z".to_owned()),
            closed_at: None,
        }
    }

    /// The fake GitHub: issue [`BLOCKED`] with its `msw-state`, its person and bot assignees and
    /// its blocker [`BLOCKER`], issue [`BLOCKER`], and pull request [`PULL`].
    fn tracker() -> FakeTracker {
        let fake = FakeTracker::new(login(BEE));
        fake.add_issue(issue(BLOCKED, 1));
        fake.set_dependencies(
            &IssueNumber(BLOCKED),
            Direction::BlockedBy,
            vec![Dependency {
                repository: REPO.to_owned(),
                number: IssueNumber(BLOCKER),
                open: true,
            }],
        );
        fake.put_field(&IssueNumber(BLOCKED), state_field(), PLANNING);
        fake.seed_assignee(&IssueNumber(BLOCKED), login(PERSON));
        fake.seed_assignee(&IssueNumber(BLOCKED), login(BOT));
        fake.add_issue(issue(BLOCKER, 0));
        fake.add_pull(pull());
        fake
    }

    /// A migrated test database holding [`PROJECT`], whose decision tracker and code
    /// repository are [`REPO`].
    async fn database() -> TestDatabase {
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
                 VALUES ('{PROJECT}', 'issues', 'github', '{REPO}', 'tracking', 'default'); \
                 INSERT INTO mintswarm.project_repositories \
                 (project_id, repo_key, host, repository) \
                 VALUES ('{PROJECT}', 'code', 'github', '{REPO}');"
            ))
            .await
            .expect("the test database answers");
        db
    }

    /// A job queue on `db`, whose schema is ready.
    async fn queue_on(db: &TestDatabase) -> PgJobQueue {
        plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
            .expect("the pool settings are valid")
            .await
    }

    /// Enqueues `reconcile` for both issues and `reconcile_pull` for the pull request, and runs
    /// a plane executor with the real handlers over `tracker` until no job of either kind is
    /// left. The executor ends when this returns.
    async fn fill(
        db: &TestDatabase,
        tracker: FakeTracker,
        admission: &ProjectAdmission,
        senders: &ProjectSenders,
    ) {
        let queue = queue_on(db).await;
        for number in [BLOCKED, BLOCKER] {
            let key = ItemKey::new(project(), REPO, IssueNumber(number));
            queue
                .coalesce(reconcile_job(&key, 0))
                .await
                .expect("the reconcile job is enqueued");
        }
        let pull = PullKey::new(project(), REPO, PrNumber(PULL));
        queue
            .coalesce(reconcile_pull_job(&pull, 0))
            .await
            .expect("the reconcile_pull job is enqueued");

        let reads = Arc::new(TrackerReads::new(Arc::new(tracker)));
        let repositories = HashMap::from([(project(), REPO.to_owned())]);
        let mut handlers = Handlers::new();
        handlers.insert(
            Kind::Job(JobKind::Reconcile),
            Arc::new(Reconcile::new(
                queue.clone(),
                PgItemDag::new(queue.pool().clone()),
                Arc::clone(&reads),
                admission.clone(),
                senders.clone(),
                repositories.clone(),
            )),
        );
        handlers.insert(
            Kind::Job(JobKind::ReconcilePull),
            Arc::new(ReconcilePull::new(
                queue.clone(),
                reads,
                admission.clone(),
                repositories,
            )),
        );
        handlers.insert(Kind::Job(JobKind::Replan), Arc::new(Replan));
        let executor = PlaneExecutor::start(
            queue_on(db).await,
            db.config().clone(),
            handlers,
            Vec::new(),
            RetrySettings::default(),
            TIMINGS,
            |_: &ExecutorReport<'_>| {},
        );

        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let started = Instant::now();
        loop {
            let left: i64 = admin
                .query_one(
                    "SELECT count(*) FROM mintswarm.jobs \
                     WHERE kind IN ('JOB_KIND_RECONCILE', 'JOB_KIND_RECONCILE_PULL')",
                    &[],
                )
                .await
                .expect("the test database answers")
                .get(0);
            if left == 0 {
                break;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "{left} reconcile jobs are left after {DEADLINE:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        drop(executor);
    }

    /// A gRPC client on the API listener at `addr`.
    async fn grpc(addr: SocketAddr) -> ObserveServiceClient<Channel> {
        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        ObserveServiceClient::new(channel)
    }

    /// `GET path` on the API listener at `addr`, decoded from ProtoJSON as the Control API
    /// message `name`.
    async fn http(addr: SocketAddr, path: &str, name: &str) -> DynamicMessage {
        let response = reqwest::get(format!("http://{addr}{path}"))
            .await
            .expect("the API listener answers HTTP");
        let status = response.status().as_u16();
        let body = response.text().await.expect("a body");
        assert_eq!(status, 200, "GET {path}: {body}");
        let descriptor = mintswarm_proto::descriptor_pool()
            .expect("the descriptors decode")
            .get_message_by_name(&format!("mintswarm.control.v1.{name}"))
            .expect("a Control API message");
        let mut json = serde_json::Deserializer::from_str(&body);
        DynamicMessage::deserialize(descriptor, &mut json).expect("ProtoJSON")
    }

    /// The items, item [`BLOCKED`] and the open pull requests, over gRPC.
    async fn over_grpc(addr: SocketAddr) -> (ListItemsResponse, Item, ListPullsResponse) {
        let mut client = grpc(addr).await;
        let items = client
            .list_items(ListItemsRequest {
                project: PROJECT.to_owned(),
                ..ListItemsRequest::default()
            })
            .await
            .expect("ListItems is answered")
            .into_inner();
        let item = client
            .get_item(GetItemRequest {
                project: PROJECT.to_owned(),
                number: BLOCKED,
                view: 0,
            })
            .await
            .expect("GetItem is answered")
            .into_inner();
        let pulls = client
            .list_pulls(ListPullsRequest {
                project: PROJECT.to_owned(),
                open: Some(true),
                ..ListPullsRequest::default()
            })
            .await
            .expect("ListPulls is answered")
            .into_inner();
        (items, item, pulls)
    }

    /// The same three reads over HTTP JSON at their annotated routes.
    async fn over_http(addr: SocketAddr) -> (ListItemsResponse, Item, ListPullsResponse) {
        let items = http(
            addr,
            &format!("/v1/projects/{PROJECT}/items"),
            "ListItemsResponse",
        )
        .await;
        let item = http(
            addr,
            &format!("/v1/projects/{PROJECT}/items/{BLOCKED}"),
            "Item",
        )
        .await;
        let pulls = http(
            addr,
            &format!("/v1/projects/{PROJECT}/pulls?open=true"),
            "ListPullsResponse",
        )
        .await;
        (
            items.transcode_to().expect("a ListItemsResponse"),
            item.transcode_to().expect("an Item"),
            pulls.transcode_to().expect("a ListPullsResponse"),
        )
    }

    /// Asserts what both protocols must answer for the world [`tracker`] seeds.
    fn assert_world(items: &ListItemsResponse, item: &Item, pulls: &ListPullsResponse) {
        let numbers: BTreeSet<u64> = items.items.iter().map(|item| item.number).collect();
        assert_eq!(numbers, BTreeSet::from([BLOCKED, BLOCKER]), "{items:?}");
        let listed = items
            .items
            .iter()
            .find(|listed| listed.number == BLOCKED)
            .expect("the blocked item is listed");
        for item in [listed, item] {
            assert_eq!(
                item.state.as_ref().map(|state| state.value.as_str()),
                Some(PLANNING),
                "{item:?}"
            );
            assert_eq!(item.waiting_on, [PERSON], "{item:?}");
            assert!(item.updated_at.is_some(), "{item:?}");
        }
        let [pull] = pulls.pulls.as_slice() else {
            panic!("one open pull request: {pulls:?}");
        };
        assert_eq!(pull.number, PULL);
        assert_ne!(pull.phase, PullPhase::Unspecified as i32, "{pull:?}");
        assert!(pull.updated_at.is_some(), "{pull:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lists_items_and_open_pulls_the_same_over_grpc_and_http_json() {
        let db = database().await;
        let (admission, senders) = admission_and_senders();
        fill(&db, tracker(), &admission, &senders).await;

        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let reads = queue_on(&db).await;
        let services = async move {
            api_services(
                reads,
                admission,
                GitHost::default(),
                no_filers(),
                &BTreeMap::new(),
                None,
            )
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let (grpc_items, grpc_item, grpc_pulls) = over_grpc(addr).await;
        let (http_items, http_item, http_pulls) = over_http(addr).await;
        // No login provider is served, so the watch needs no session.
        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        WatchServiceClient::new(channel)
            .get_server_info(GetServerInfoRequest {})
            .await
            .expect("GetServerInfo is answered without a session");
        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");

        assert_eq!(http_items, grpc_items);
        assert_eq!(http_item, grpc_item);
        assert_eq!(http_pulls, grpc_pulls);
        assert_world(&grpc_items, &grpc_item, &grpc_pulls);
    }

    /// How long after `fill` returns a caught-up stream may take to receive the reconcile
    /// events: serve's private `HEAD_POLL` of 1 s (`crates/server/src/serve.rs`) plus a 1 s
    /// margin. `fill` returns up to one 100 ms poll after the last reconcile job's commit.
    const EVENT_BOUND: Duration = Duration::from_secs(2);

    /// The project's loaded settings and senders.
    fn admission_and_senders() -> (ProjectAdmission, ProjectSenders) {
        let admission = ProjectAdmission::default();
        admission.set(&project(), settings());
        admission.record_verdict(&project(), ProbeVerdict::Passed);
        let routes = ProjectRoutes::new(&[record(PROJECT, &[(REPO, "main")], REPO)])
            .expect("no repository is shared");
        let senders =
            ProjectSenders::new(Senders::new(&Trust::default(), vec![login(BEE)]), routes);
        senders.set(&project(), &trust(), TrustPermission::Off);
        (admission, senders)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_caught_up_subscribe_stream_gets_the_reconcile_events_within_head_poll() {
        let db = database().await;
        let (admission, senders) = admission_and_senders();
        let store = plane::open_watch_log(db.config(), Duration::from_millis(50), |_| {})
            .expect("the pool settings are valid")
            .await;

        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let hosted = tokio::spawn(host(
            Arc::new(store),
            senders.clone(),
            deliveries,
            ApiListener::watch_only(listener),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let mut stream = WatchServiceClient::new(channel)
            .subscribe(SubscribeRequest {
                filter: Some(WatchFilter {
                    kinds: vec![ITEM_CHANGED_KIND.to_owned(), PULL_CHANGED_KIND.to_owned()],
                    ..WatchFilter::default()
                }),
                ..SubscribeRequest::default()
            })
            .await
            .expect("Subscribe is answered")
            .into_inner();
        loop {
            let message = tokio::time::timeout(DEADLINE, stream.message())
                .await
                .expect("a message in time")
                .expect("the stream is healthy")
                .expect("the stream is open");
            if let Some(subscribe_response::Message::Mark(mark)) = message.message
                && mark.kind == i32::from(MarkKind::CaughtUp)
            {
                break;
            }
        }

        // No webhook is delivered: the events reach the stream through the head follower.
        fill(&db, tracker(), &admission, &senders).await;
        let filled = Instant::now();
        let expected = BTreeSet::from([
            (ITEM_CHANGED_KIND.to_owned(), BLOCKED),
            (ITEM_CHANGED_KIND.to_owned(), BLOCKER),
            (PULL_CHANGED_KIND.to_owned(), PULL),
        ]);
        let mut seen = BTreeSet::new();
        while !expected.is_subset(&seen) {
            let left = EVENT_BOUND.saturating_sub(filled.elapsed());
            let message = tokio::time::timeout(left, stream.message())
                .await
                .unwrap_or_else(|_| panic!("only {seen:?} within {EVENT_BOUND:?} of the fill"))
                .expect("the stream is healthy")
                .expect("the stream is open");
            if let Some(subscribe_response::Message::Event(event)) = message.message {
                let number = event.subject.as_ref().map_or(0, |subject| subject.number);
                seen.insert((event.kind, number));
            }
        }

        receiver.close_queue();
        drop(stream);
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");
    }

    /// Filers with no keeper and no project: a valid submit is `TRACKER_FAILED`, and nothing is
    /// sent anywhere.
    fn no_filers() -> KeeperFilers {
        KeeperFilers::new(
            "http://127.0.0.1:9",
            RetryPolicy::default(),
            BTreeMap::new(),
        )
    }

    /// `POST path` on the API listener at `addr` with the ProtoJSON `body` and the client
    /// header, answering its HTTP status and its JSON body.
    async fn post_refused(addr: SocketAddr, path: &str, body: String) -> (u16, serde_json::Value) {
        let response = reqwest::Client::new()
            .post(format!("http://{addr}{path}"))
            .header("content-type", "application/json")
            .header("x-mintswarm-client", CLIENT)
            .body(body)
            .send()
            .await
            .expect("the API listener answers HTTP");
        let status = response.status().as_u16();
        let text = response.text().await.expect("a body");
        (status, serde_json::from_str(&text).expect("a JSON body"))
    }

    /// Checks that `details`, a refused submit's in ProtoJSON, are an `ErrorInfo` of
    /// `TICKET_INVALID` and a `ValidateTicketResponse` whose first finding is `KIND_INVALID`.
    fn ticket_invalid(details: &serde_json::Value, transport: &str) {
        assert_eq!(
            details[0]["@type"], "type.googleapis.com/google.rpc.ErrorInfo",
            "{transport}: {details}"
        );
        assert_eq!(
            details[0]["reason"], "TICKET_INVALID",
            "{transport}: {details}"
        );
        assert_eq!(
            details[1]["@type"], "type.googleapis.com/mintswarm.control.v1.ValidateTicketResponse",
            "{transport}: {details}"
        );
        assert_eq!(
            details[1]["findings"][0]["reason"], "KIND_INVALID",
            "{transport}: {details}"
        );
    }

    /// The console session of the directive test.
    const SESSION: &str = "0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d";

    /// The client the directive test names.
    const CLIENT: &str = "console-mcp";

    /// The issue of the offered job.
    const OFFERED: u64 = 7;

    /// The issue the intake test's search finds.
    const SEARCHED: u64 = 11;

    /// The issue the intake test's search passes over.
    const UNSEARCHED: u64 = 12;

    /// An implement job of issue [`OFFERED`], held back by the `capacity` job an assign pass
    /// with no runner raises.
    async fn offered_job(db: &TestDatabase) -> String {
        let queue = queue_on(db).await;
        let job = queue
            .insert(
                vec![NewJob {
                    scope: NewJobScope::Item(NewWorkItem {
                        project: project(),
                        issue: IssueNumber(OFFERED),
                        kind: WorkItemKind::Implementation,
                        parent: None,
                    }),
                    kind: Kind::Job(JobKind::Implement),
                    executor: Executor::Runner,
                    requirements: serde_json::json!({}),
                    payload: serde_json::json!({}),
                    priority: 1,
                    delay: Duration::ZERO,
                    coalesce_key: None,
                }],
                Vec::new(),
            )
            .await
            .expect("the job is inserted")
            .remove(0);
        let assigned = queue
            .assign(AssignSettings {
                assignment_timeout: Duration::from_secs(300),
                liveness: Duration::from_secs(60),
                retries: RetrySettings::default(),
                affinity_grace: AffinityGraces::default(),
            })
            .await
            .expect("the assigner pass runs");
        assert_eq!(
            assigned.capacity_raised,
            std::slice::from_ref(&job),
            "the job is offered"
        );
        job.0
    }

    /// `POST path` on the API listener at `addr` with the ProtoJSON `body` and the client
    /// header, decoded from ProtoJSON as the Control API message `name`.
    async fn post(addr: SocketAddr, path: &str, body: String, name: &str) -> DynamicMessage {
        let response = reqwest::Client::new()
            .post(format!("http://{addr}{path}"))
            .header("content-type", "application/json")
            .header("x-mintswarm-client", CLIENT)
            .body(body)
            .send()
            .await
            .expect("the API listener answers HTTP");
        let status = response.status().as_u16();
        let text = response.text().await.expect("a body");
        assert_eq!(status, 200, "POST {path}: {text}");
        let descriptor = mintswarm_proto::descriptor_pool()
            .expect("the descriptors decode")
            .get_message_by_name(&format!("mintswarm.control.v1.{name}"))
            .expect("a Control API message");
        let mut json = serde_json::Deserializer::from_str(&text);
        DynamicMessage::deserialize(descriptor, &mut json).expect("ProtoJSON")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn auth_service_lists_providers_without_a_session_and_guards_get_session() {
        let db = database().await;
        let (_admission, senders) = admission_and_senders();
        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let queue = queue_on(&db).await;
        let providers = BTreeMap::from([(
            ProviderId("token".to_owned()),
            ProviderSettings {
                kind: ProviderKind::Token,
                session_limits: SessionLimits::default(),
            },
        )]);
        let services = async move {
            api_services(
                queue,
                ProjectAdmission::default(),
                GitHost::default(),
                no_filers(),
                &providers,
                None,
            )
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let mut watch = WatchServiceClient::new(channel.clone());
        let mut client = AuthServiceClient::new(channel);
        let providers = client
            .list_providers(ListProvidersRequest {})
            .await
            .expect("ListProviders is answered without a session")
            .into_inner()
            .providers;
        let ids: Vec<&str> = providers
            .iter()
            .map(|provider| provider.id.as_str())
            .collect();
        assert_eq!(ids, ["token"]);
        let refused = client
            .get_session(GetSessionRequest {})
            .await
            .expect_err("GetSession needs a session");
        assert_eq!(refused.code(), Code::Unauthenticated);
        // A login provider is served, so every watch RPC needs a session too.
        let refused = [
            watch.get_server_info(GetServerInfoRequest {}).await.err(),
            watch
                .list_watch_events(ListWatchEventsRequest::default())
                .await
                .err(),
            watch.subscribe(SubscribeRequest::default()).await.err(),
        ];
        for status in refused {
            let status = status.expect("the watch RPC needs a session");
            assert_eq!(status.code(), Code::Unauthenticated, "{status:?}");
        }

        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn control_service_answers_over_grpc_and_http_json() {
        let db = database().await;
        let job = offered_job(&db).await;
        let (admission, senders) = admission_and_senders();
        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let queue = queue_on(&db).await;
        let services = async move {
            api_services(
                queue,
                admission,
                GitHost::default(),
                no_filers(),
                &BTreeMap::new(),
                None,
            )
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let mut request = tonic::Request::new(AcknowledgeDirectiveRequest {
            job: job.clone(),
            session: SESSION.to_owned(),
            request_id: "0193b6f0-7c3e-7a52-9c1d-00000000000a".to_owned(),
        });
        request.metadata_mut().insert(
            "x-mintswarm-client",
            CLIENT.parse().expect("a header value"),
        );
        let held = ControlServiceClient::new(channel)
            .acknowledge_directive(request)
            .await
            .expect("AcknowledgeDirective is answered")
            .into_inner();
        assert_eq!(held.state(), DirectiveState::Held);
        assert_eq!(
            held.url,
            format!("https://github.com/{REPO}/issues/{OFFERED}")
        );

        let renewed: RenewDirectivesResponse = post(
            addr,
            "/v1/directives:renew",
            serde_json::json!({
                "session": SESSION,
                "fences": [{
                    "job": job,
                    "attempt": held.attempt,
                    "leaseEpoch": held.lease_epoch.to_string(),
                }],
            })
            .to_string(),
            "RenewDirectivesResponse",
        )
        .await
        .transcode_to()
        .expect("a RenewDirectivesResponse");
        assert!(
            matches!(
                renewed
                    .leases
                    .first()
                    .and_then(|lease| lease.state.as_ref()),
                Some(lease_state::State::Renewed(_))
            ),
            "{renewed:?}"
        );
        assert_eq!(renewed.renew_after_seconds, 20, "a third of the 60 s lease");

        let released: ReleaseDirectiveResponse = post(
            addr,
            &format!("/v1/directives/{job}:release"),
            serde_json::json!({
                "session": SESSION,
                "attempt": held.attempt,
                "leaseEpoch": held.lease_epoch.to_string(),
                "requestId": "0193b6f0-7c3e-7a52-9c1d-00000000000b",
                "abandoned": {},
            })
            .to_string(),
            "ReleaseDirectiveResponse",
        )
        .await
        .transcode_to()
        .expect("a ReleaseDirectiveResponse");
        let after = released
            .directive
            .and_then(|directive| directive.job)
            .expect("the job after the release");
        assert_eq!(after.status, JobStatus::Failed as i32);

        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let clients: Vec<(String, Option<String>)> = admin
            .query("SELECT rpc, client FROM mintswarm.actions ORDER BY id", &[])
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        assert_eq!(
            clients,
            [
                (
                    "/mintswarm.control.v1.ControlService/AcknowledgeDirective".to_owned(),
                    Some(CLIENT.to_owned())
                ),
                (
                    "/mintswarm.control.v1.ControlService/ReleaseDirective".to_owned(),
                    Some(CLIENT.to_owned())
                ),
            ],
            "both transports record the client"
        );

        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn intake_service_drafts_validates_and_searches_over_grpc_and_http_json() {
        let db = database().await;
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        admin
            .batch_execute(&format!(
                "INSERT INTO mintswarm.item_dag_nodes \
                 (project_id, repository, issue, depth, state, title, row_version) VALUES \
                 ('{PROJECT}', '{REPO}', {SEARCHED}, 'full', 'open', 'Widget Search Works', 1), \
                 ('{PROJECT}', '{REPO}', {UNSEARCHED}, 'full', 'open', 'Something else', 1);"
            ))
            .await
            .expect("the DAG rows are written");
        let (admission, senders) = admission_and_senders();
        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let queue = queue_on(&db).await;
        let services = async move {
            api_services(
                queue,
                admission,
                GitHost::default(),
                no_filers(),
                &BTreeMap::new(),
                None,
            )
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let mut grpc = IntakeServiceClient::new(channel);
        let mut request = tonic::Request::new(DraftTicketRequest {
            parent: format!("projects/{PROJECT}"),
            session: SESSION.to_owned(),
            request_id: "0193b6f0-7c3e-7a52-9c1d-00000000000a".to_owned(),
            title: "Over gRPC".to_owned(),
            ..DraftTicketRequest::default()
        });
        request.metadata_mut().insert(
            "x-mintswarm-client",
            CLIENT.parse().expect("a header value"),
        );
        let first = grpc
            .draft_ticket(request)
            .await
            .expect("DraftTicket is answered")
            .into_inner();
        assert_eq!(
            first.title.map(|title| title.text).as_deref(),
            Some("Over gRPC")
        );

        let second: TicketDraft = post(
            addr,
            &format!("/v1/projects/{PROJECT}/ticketDrafts"),
            serde_json::json!({
                "session": SESSION,
                "requestId": "0193b6f0-7c3e-7a52-9c1d-00000000000b",
                "title": "Over HTTP JSON",
            })
            .to_string(),
            "TicketDraft",
        )
        .await
        .transcode_to()
        .expect("a TicketDraft");
        assert_ne!(second.name, first.name);
        let updated: TicketDraft = post(
            addr,
            &format!("/v1/{}:update", second.name),
            serde_json::json!({
                "session": SESSION,
                "requestId": "0193b6f0-7c3e-7a52-9c1d-00000000000c",
                "etag": second.etag,
                "title": "Over HTTP JSON again",
                "kind": "idea",
            })
            .to_string(),
            "TicketDraft",
        )
        .await
        .transcode_to()
        .expect("a TicketDraft");
        assert_eq!(updated.name, second.name);
        assert_ne!(updated.etag, second.etag);

        let validated: ValidateTicketResponse = http(
            addr,
            &format!("/v1/{}:validate", second.name),
            "ValidateTicketResponse",
        )
        .await
        .transcode_to()
        .expect("a ValidateTicketResponse");
        assert_eq!(
            validated
                .findings
                .first()
                .map(|finding| (finding.field.as_str(), finding.reason.as_str())),
            Some(("kind", "KIND_INVALID"))
        );
        assert_eq!(validated.draft, Some(updated.clone()));

        let searched = grpc
            .search_tickets(SearchTicketsRequest {
                parent: format!("projects/{PROJECT}"),
                query: "search WORKS".to_owned(),
                ..SearchTicketsRequest::default()
            })
            .await
            .expect("SearchTickets is answered")
            .into_inner();
        let over_http: SearchTicketsResponse = http(
            addr,
            &format!("/v1/projects/{PROJECT}/tickets:search?query=SEARCH%20works"),
            "SearchTicketsResponse",
        )
        .await
        .transcode_to()
        .expect("a SearchTicketsResponse");
        for (transport, answer) in [("gRPC", &searched), ("HTTP JSON", &over_http)] {
            let found: Vec<_> = answer
                .tickets
                .iter()
                .map(|ticket| {
                    (
                        ticket.number,
                        ticket.title.as_ref().map(|title| title.text.clone()),
                        ticket.url.clone(),
                    )
                })
                .collect();
            assert_eq!(
                found,
                [(
                    SEARCHED,
                    Some("Widget Search Works".to_owned()),
                    format!("https://github.com/{REPO}/issues/{SEARCHED}"),
                )],
                "{transport}"
            );
            assert_eq!(answer.next_page_token, "", "{transport}");
        }
        let refused = grpc
            .submit_ticket(SubmitTicketRequest {
                name: updated.name.clone(),
                etag: updated.etag.clone(),
                request_id: "0193b6f0-7c3e-7a52-9c1d-00000000000d".to_owned(),
                session: SESSION.to_owned(),
            })
            .await
            .expect_err("an invalid draft is refused");
        assert_eq!(refused.code(), Code::FailedPrecondition);
        let status = mintswarm_proto::descriptor_pool()
            .expect("the descriptors decode")
            .get_message_by_name("google.rpc.Status")
            .expect("the pool holds google.rpc.Status");
        let status = DynamicMessage::decode(status, refused.details()).expect("a Status");
        let status = serde_json::to_value(&status).expect("ProtoJSON");
        ticket_invalid(&status["details"], "gRPC");
        let (code, body) = post_refused(
            addr,
            &format!("/v1/{}:submit", updated.name),
            serde_json::json!({
                "session": SESSION,
                "requestId": "0193b6f0-7c3e-7a52-9c1d-00000000000e",
                "etag": updated.etag,
            })
            .to_string(),
        )
        .await;
        assert_eq!(code, 400, "{body}");
        ticket_invalid(&body["details"], "HTTP JSON");

        let recorded: Vec<(String, Option<String>)> = admin
            .query(
                "SELECT target, client FROM mintswarm.actions ORDER BY id",
                &[],
            )
            .await
            .expect("the test database answers")
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let project = format!("projects/{PROJECT}");
        assert_eq!(
            recorded,
            [project.clone(), project, updated.name]
                .map(|target| (target, Some(CLIENT.to_owned()))),
            "the three writes record the client, and the validation and the searches nothing"
        );

        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");
    }

    /// The sessions criterion 10's test reads with: a token login named `ci` and an unlinked
    /// github session of [`MAINTAINER`], whose Bearer token is answered.
    const CI_TOKEN: &str = "a-static-token-for-the-availability-test";
    const UNLINKED_TOKEN: &str = "an-unlinked-github-session-token";

    async fn availability_sessions(queue: &PgJobQueue) {
        let now = SystemTime::now();
        let tx = PgTx::begin(queue.pool()).await.expect("a transaction");
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: "ci".to_owned(),
                provider: ProviderId("token".to_owned()),
                token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
                created_at: now,
                expires_at: now + Duration::from_secs(86_400),
                revoked_at: None,
            },
        )
        .await
        .expect("the login token is stored");
        identities::insert(
            &tx,
            &Identity {
                id: IdentityId("unlinked".to_owned()),
                display_name: MAINTAINER.to_owned(),
                created_at: now,
                disabled: false,
            },
        )
        .await
        .expect("the identity is stored");
        sessions::insert(
            &tx,
            &Session {
                id: SessionId("session-unlinked".to_owned()),
                token_hash: TokenHash::of(UNLINKED_TOKEN.as_bytes()),
                identity: IdentityId("unlinked".to_owned()),
                provider: ProviderId("github".to_owned()),
                client_kind: ClientKindName("CLIENT_KIND_WEB".to_owned()),
                host: None,
                created_at: now,
                last_seen: now,
                idle_limit: Duration::from_secs(86_400),
                absolute_expiry: now + Duration::from_secs(7 * 86_400),
                revoked_at: None,
                login_fresh_at: Some(now),
                admin_window_at: None,
                admin_purpose: None,
                admin_window_opener: None,
                admitted_at: Some(now),
                interactive: true,
                github: Some(GitHubSessionFacts {
                    user: GitHubUserId(1_001),
                    login: MAINTAINER.to_owned(),
                    organisation: None,
                }),
            },
        )
        .await
        .expect("the session is stored");
        tx.commit().await.expect("the sessions commit");
    }

    /// A role reader that gives every person `admin`; criterion 10's test never reads a role.
    struct Admins;

    impl RoleReader for Admins {
        fn read_role<'a>(
            &'a self,
            _repository: &'a str,
            _login: &'a Login,
            _user: &'a GitHubUserId,
        ) -> RoleRead<'a> {
            Box::pin(async { Ok(RepoRole::Admin) })
        }
    }

    /// The github login provider's clients, at an address nothing listens on.
    fn github_login(queue: &PgJobQueue) -> GitHubLogin {
        GitHubLogin {
            users: Arc::new(
                UserTokenClient::new("http://127.0.0.1:9", "http://127.0.0.1:9", "Iv23liTest")
                    .expect("the client builds"),
            ),
            roles: RepoRoleCache::new(
                queue.pool().clone(),
                Arc::new(Admins),
                vec![REPO.to_owned()],
                system_clock(),
            ),
        }
    }

    /// Item [`BLOCKED`] and pull request [`PULL`] over gRPC with `token` as the Bearer token.
    async fn availability_over_grpc(addr: SocketAddr, token: &str) -> (Item, Pull) {
        let mut client = grpc(addr).await;
        let bearer: tonic::metadata::MetadataValue<_> =
            format!("Bearer {token}").parse().expect("a header value");
        let mut request = tonic::Request::new(GetItemRequest {
            project: PROJECT.to_owned(),
            number: BLOCKED,
            view: 0,
        });
        request
            .metadata_mut()
            .insert("authorization", bearer.clone());
        let item = client
            .get_item(request)
            .await
            .expect("GetItem is answered")
            .into_inner();
        let (owner, repo) = REPO.split_once('/').expect("owner/name");
        let mut request = tonic::Request::new(GetPullRequest {
            project: PROJECT.to_owned(),
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number: PULL,
        });
        request.metadata_mut().insert("authorization", bearer);
        let pull = client
            .get_pull(request)
            .await
            .expect("GetPull is answered")
            .into_inner();
        (item, pull)
    }

    /// `GET path` over HTTP JSON with `token` as the Bearer token, decoded as `name`.
    async fn http_with_bearer(
        addr: SocketAddr,
        path: &str,
        name: &str,
        token: &str,
    ) -> DynamicMessage {
        let response = reqwest::Client::new()
            .get(format!("http://{addr}{path}"))
            .bearer_auth(token)
            .send()
            .await
            .expect("the API listener answers HTTP");
        let status = response.status().as_u16();
        let body = response.text().await.expect("a body");
        assert_eq!(status, 200, "GET {path}: {body}");
        let descriptor = mintswarm_proto::descriptor_pool()
            .expect("the descriptors decode")
            .get_message_by_name(&format!("mintswarm.control.v1.{name}"))
            .expect("a Control API message");
        let mut json = serde_json::Deserializer::from_str(&body);
        DynamicMessage::deserialize(descriptor, &mut json).expect("ProtoJSON")
    }

    /// The same two reads over HTTP JSON.
    async fn availability_over_http(addr: SocketAddr, token: &str) -> (Item, Pull) {
        let item = http_with_bearer(
            addr,
            &format!("/v1/projects/{PROJECT}/items/{BLOCKED}"),
            "Item",
            token,
        )
        .await;
        let pull = http_with_bearer(
            addr,
            &format!("/v1/projects/{PROJECT}/pulls/{REPO}/{PULL}"),
            "Pull",
            token,
        )
        .await;
        (
            item.transcode_to().expect("an Item"),
            pull.transcode_to().expect("a Pull"),
        )
    }

    /// Criterion 10: `GetItem` and `GetPull` over gRPC and over HTTP JSON, with the same
    /// Bearer token, answer the same non-empty availability: a token session's hidden for every
    /// action, and an unlinked session's every write opened on GitHub.
    #[tokio::test(flavor = "multi_thread")]
    async fn availability_is_the_same_over_grpc_and_http_json() {
        let db = database().await;
        let (admission, senders) = admission_and_senders();
        fill(&db, tracker(), &admission, &senders).await;
        let queue = queue_on(&db).await;
        availability_sessions(&queue).await;
        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let providers = BTreeMap::from([
            (
                ProviderId("token".to_owned()),
                ProviderSettings {
                    kind: ProviderKind::Token,
                    session_limits: SessionLimits::default(),
                },
            ),
            (
                ProviderId("github".to_owned()),
                ProviderSettings {
                    kind: ProviderKind::GitHub(GitHubAdmission {
                        organisations: Vec::new(),
                        logins: vec![MAINTAINER.to_owned()],
                        role: None,
                    }),
                    session_limits: SessionLimits::default(),
                },
            ),
        ]);
        let services = async move {
            let pool = queue.pool().clone();
            let github = github_login(&queue);
            let mut services = api_services(
                queue,
                admission,
                GitHost::default(),
                no_filers(),
                &providers,
                Some(github),
            );
            let availability = Availability::new(AvailabilityParts::of(
                pool,
                &services.auth,
                AvailabilityRest {
                    grants: None,
                    act_as_user: true,
                    accepted: Arc::new(NoAcceptedState),
                    codeowners: BTreeMap::new(),
                    confirm: never_confirm(),
                    git: GitHost::default(),
                },
            ));
            services.observe = services.observe.with_availability(Arc::new(availability));
            services
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let ci = AuthServiceClient::new(channel)
            .complete_login(CompleteLoginRequest {
                provider: "token".to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: "ci".to_owned(),
                credentials: Some(Credentials::Token(ProtoSecret {
                    value: CI_TOKEN.to_owned(),
                })),
            })
            .await
            .expect("the token login opens a session")
            .into_inner()
            .session
            .and_then(|grant| grant.token)
            .expect("the grant carries its token")
            .value;
        let expected = [
            (
                ci.as_str(),
                AvailabilityState::Hidden,
                AvailabilityReason::NonInteractiveSession,
            ),
            (
                UNLINKED_TOKEN,
                AvailabilityState::OpenOnGithub,
                AvailabilityReason::NoLink,
            ),
        ];
        for (token, state, reason) in expected {
            let (grpc_item, grpc_pull) = availability_over_grpc(addr, token).await;
            let (http_item, http_pull) = availability_over_http(addr, token).await;
            assert_eq!(http_item.availability, grpc_item.availability);
            assert_eq!(http_pull.availability, grpc_pull.availability);
            for list in [&grpc_item.availability, &grpc_pull.availability] {
                assert!(!list.is_empty(), "{token}");
                for availability in list {
                    assert_eq!(availability.state, state as i32, "{availability:?}");
                    assert_eq!(availability.reason, reason as i32, "{availability:?}");
                }
            }
        }
        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");
    }

    /// Opens an assumption on item [`BLOCKED`] and an escalation on pull request [`PULL`], both
    /// assigned to someone other than any caller.
    async fn open_attention(queue: &PgJobQueue) {
        let job = |scope, kind| NewJob {
            scope,
            kind: Kind::Interaction(kind),
            executor: Executor::Interactive,
            requirements: serde_json::json!({}),
            payload: serde_json::json!({}),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let assigned = vec![MAINTAINER.to_owned()];
        queue
            .insert(
                vec![
                    RecordedJob {
                        job: job(
                            NewJobScope::Item(NewWorkItem {
                                project: project(),
                                issue: IssueNumber(BLOCKED),
                                kind: WorkItemKind::Implementation,
                                parent: None,
                            }),
                            InteractionKind::Assumption,
                        ),
                        record: Some(NewInteraction {
                            assigned_logins: assigned.clone(),
                            subject: serde_json::json!({ "question": "keep the old reader?" }),
                            ..NewInteraction::default()
                        }),
                    },
                    RecordedJob {
                        job: job(
                            NewJobScope::Service(ServiceScope {
                                project: project(),
                                issue: Some(IssueNumber(PULL)),
                            }),
                            InteractionKind::Escalation,
                        ),
                        record: Some(NewInteraction {
                            pull: Some(InteractionPull {
                                repository: REPO.to_owned(),
                                number: PrNumber(PULL),
                            }),
                            assigned_logins: assigned,
                            subject: serde_json::json!({ "reason": "the retries ran out" }),
                            ..NewInteraction::default()
                        }),
                    },
                ],
                Vec::new(),
            )
            .await
            .expect("the interactions are stored");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_attention_reads_are_the_same_over_grpc_and_http_json() {
        let db = database().await;
        let (admission, senders) = admission_and_senders();
        fill(&db, tracker(), &admission, &senders).await;
        let queue = queue_on(&db).await;
        open_attention(&queue).await;

        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let services = async move {
            let pool = queue.pool().clone();
            let mut services = api_services(
                queue,
                admission,
                GitHost::default(),
                no_filers(),
                &BTreeMap::new(),
                None,
            );
            let availability = Availability::new(AvailabilityParts::of(
                pool,
                &services.auth,
                AvailabilityRest {
                    grants: None,
                    act_as_user: true,
                    accepted: Arc::new(NoAcceptedState),
                    codeowners: BTreeMap::new(),
                    confirm: never_confirm(),
                    git: GitHost::default(),
                },
            ));
            services.attention = services.attention.with_caller(Arc::new(availability));
            services
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));

        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let mut client = AttentionServiceClient::new(channel);
        let mut grpc_lists = Vec::new();
        for view in [AttentionView::Default, AttentionView::Full] {
            grpc_lists.push(
                client
                    .list_attention(ListAttentionRequest {
                        project: PROJECT.to_owned(),
                        view: view as i32,
                        ..ListAttentionRequest::default()
                    })
                    .await
                    .expect("ListAttention is answered")
                    .into_inner(),
            );
        }
        let mut grpc_item = client
            .get_item_attention(GetItemAttentionRequest {
                project: PROJECT.to_owned(),
                number: BLOCKED,
            })
            .await
            .expect("GetItemAttention is answered")
            .into_inner();
        let mut http_lists: Vec<ListAttentionResponse> = Vec::new();
        for view in ["ATTENTION_VIEW_DEFAULT", "ATTENTION_VIEW_FULL"] {
            http_lists.push(
                http(
                    addr,
                    &format!("/v1/projects/{PROJECT}/attention?view={view}"),
                    "ListAttentionResponse",
                )
                .await
                .transcode_to()
                .expect("a ListAttentionResponse"),
            );
        }
        let mut http_item: GetItemAttentionResponse = http(
            addr,
            &format!("/v1/projects/{PROJECT}/items/{BLOCKED}/attention"),
            "GetItemAttentionResponse",
        )
        .await
        .transcode_to()
        .expect("a GetItemAttentionResponse");
        let body = reqwest::get(format!("http://{addr}/openapi.json"))
            .await
            .expect("the API listener answers HTTP")
            .text()
            .await
            .expect("a body");
        let document: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");

        // Each read serves the plane time of its own snapshot, so it is checked set and then
        // cleared before the two bindings are compared.
        for list in http_lists.iter_mut().chain(grpc_lists.iter_mut()) {
            assert!(list.plane_time.take().is_some(), "{list:?}");
        }
        for item in [&mut http_item, &mut grpc_item] {
            assert!(item.plane_time.take().is_some(), "{item:?}");
        }
        assert_eq!(http_lists, grpc_lists);
        assert_eq!(http_item, grpc_item);
        let [default, full] = grpc_lists.as_slice() else {
            panic!("two lists: {grpc_lists:?}");
        };
        let rows = |list: &ListAttentionResponse| -> Vec<String> {
            list.rows.iter().map(|row| row.row.clone()).collect()
        };
        assert_eq!(
            rows(full),
            [format!("{REPO}#{PULL}"), BLOCKED.to_string()],
            "{full:?}"
        );
        let Some(AttentionSubject::Pull(pull)) = &full.rows[0].subject else {
            panic!("a pull row: {full:?}");
        };
        assert_ne!(
            pull.pull.as_ref().map(|pull| pull.phase),
            Some(PullPhase::Unspecified as i32),
            "the row holds the pull row's phase: {pull:?}"
        );
        assert!(!pull.head_sha.is_empty(), "{pull:?}");
        // A request without `authorization` names no caller, so the default view holds every
        // entry the full view does.
        assert_eq!(default.rows, full.rows, "{default:?}");
        assert_eq!(grpc_item.entries.len(), 1, "{grpc_item:?}");
        for path in [
            "/v1/projects/{project}/attention",
            "/v1/projects/{project}/items/{number}/attention",
        ] {
            assert!(
                document["paths"][path]["get"].is_object(),
                "{path} is in the OpenAPI document"
            );
        }
    }

    /// `request` with the client header, as a gRPC client sends it.
    fn with_client<T>(request: T) -> tonic::Request<T> {
        let mut request = tonic::Request::new(request);
        request
            .metadata_mut()
            .insert("x-mintswarm-client", CLIENT.parse().expect("a value"));
        request
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_attention_writes_answer_the_same_over_grpc_and_http_json() {
        let db = database().await;
        let (admission, senders) = admission_and_senders();
        let queue = queue_on(&db).await;
        open_attention(&queue).await;
        let escalation: uuid::Uuid = queue
            .pool()
            .get()
            .await
            .expect("a connection")
            .query_one(
                "SELECT interaction_id FROM mintswarm.interactions \
                 WHERE kind = 'INTERACTION_KIND_ESCALATION'",
                &[],
            )
            .await
            .expect("the escalation is stored")
            .get(0);

        let secret = Secret::new(b"an API listener test secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let addr = listener.local_addr().expect("bound");
        let services = async move {
            api_services(
                queue,
                admission,
                GitHost::default(),
                no_filers(),
                &BTreeMap::new(),
                None,
            )
        };
        let hosted = tokio::spawn(host(
            Arc::new(MemoryWatchLog::new()),
            senders,
            deliveries,
            ApiListener::with_api(listener, services),
            Retention::new(Duration::from_secs(86_400), 100).expect("valid retention"),
            None,
            |_| {},
        ));
        let channel = Channel::from_shared(format!("http://{addr}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let mut client = AttentionServiceClient::new(channel);

        // Each write is sent over gRPC, then over HTTP JSON with the same request id, which
        // replays the first answer only when the route names the same target.
        let reply = || AttentionReply {
            message: Some("Noted.".to_owned()),
            ..AttentionReply::default()
        };
        let respond_id = "0193b6f0-7c3e-7a52-9c1d-000000000101";
        let grpc_respond = client
            .respond(with_client(RespondRequest {
                project: PROJECT.to_owned(),
                number: BLOCKED,
                session: SESSION.to_owned(),
                request_id: respond_id.to_owned(),
                reply: Some(reply()),
                ..RespondRequest::default()
            }))
            .await
            .expect("Respond is answered")
            .into_inner();
        assert!(grpc_respond.message.is_some(), "{grpc_respond:?}");
        let http_respond: RespondResponse = post(
            addr,
            &format!("/v1/projects/{PROJECT}/items/{BLOCKED}:respond"),
            serde_json::json!({
                "session": SESSION,
                "requestId": respond_id,
                "reply": { "message": "Noted." },
            })
            .to_string(),
            "RespondResponse",
        )
        .await
        .transcode_to()
        .expect("a RespondResponse");

        let (owner, name) = REPO.split_once('/').expect("owner/name");
        let pull_id = "0193b6f0-7c3e-7a52-9c1d-000000000102";
        let grpc_pull = client
            .respond(with_client(RespondRequest {
                project: PROJECT.to_owned(),
                number: PULL,
                owner: owner.to_owned(),
                repo: name.to_owned(),
                session: SESSION.to_owned(),
                request_id: pull_id.to_owned(),
                reply: Some(reply()),
            }))
            .await
            .expect("Respond on a pull request is answered")
            .into_inner();
        let http_pull: RespondResponse = post(
            addr,
            &format!("/v1/projects/{PROJECT}/pulls/{REPO}/{PULL}:respond"),
            serde_json::json!({
                "session": SESSION,
                "requestId": pull_id,
                "reply": { "message": "Noted." },
            })
            .to_string(),
            "RespondResponse",
        )
        .await
        .transcode_to()
        .expect("a RespondResponse");

        let save_id = "0193b6f0-7c3e-7a52-9c1d-000000000103";
        let grpc_draft = client
            .save_draft(with_client(SaveDraftRequest {
                project: PROJECT.to_owned(),
                number: BLOCKED,
                session: SESSION.to_owned(),
                request_id: save_id.to_owned(),
                etag: String::new(),
                reply: Some(reply()),
            }))
            .await
            .expect("SaveDraft is answered")
            .into_inner();
        let http_draft: ItemDraft = post(
            addr,
            &format!("/v1/projects/{PROJECT}/items/{BLOCKED}/draft:save"),
            serde_json::json!({
                "session": SESSION,
                "requestId": save_id,
                "reply": { "message": "Noted." },
            })
            .to_string(),
            "ItemDraft",
        )
        .await
        .transcode_to()
        .expect("an ItemDraft");

        let grpc_drafts = client
            .list_drafts(ListDraftsRequest {
                project: PROJECT.to_owned(),
                session: SESSION.to_owned(),
                ..ListDraftsRequest::default()
            })
            .await
            .expect("ListDrafts is answered")
            .into_inner();
        let http_drafts: ListDraftsResponse = http(
            addr,
            &format!("/v1/projects/{PROJECT}/drafts?session={SESSION}"),
            "ListDraftsResponse",
        )
        .await
        .transcode_to()
        .expect("a ListDraftsResponse");

        // The escalation is no permission request: both transports refuse it alike.
        let answer = AnswerPermissionRequest {
            project: PROJECT.to_owned(),
            interaction: escalation.to_string(),
            subject_sha256: "0".repeat(64),
            session: SESSION.to_owned(),
            request_id: "0193b6f0-7c3e-7a52-9c1d-000000000104".to_owned(),
            decision: mintswarm_proto::job::v1::PermissionDecision::Allow as i32,
            ..AnswerPermissionRequest::default()
        };
        let grpc_refusal = client
            .answer_permission(with_client(answer.clone()))
            .await
            .expect_err("AnswerPermission refuses an escalation");
        let (http_code, http_refusal) = post_refused(
            addr,
            &format!(
                "/v1/projects/{PROJECT}/interactions/{}:answerPermission",
                answer.interaction
            ),
            serde_json::json!({
                "subjectSha256": answer.subject_sha256,
                "session": SESSION,
                "requestId": answer.request_id,
                "decision": "PERMISSION_DECISION_ALLOW",
            })
            .to_string(),
        )
        .await;

        let body = reqwest::get(format!("http://{addr}/openapi.json"))
            .await
            .expect("the API listener answers HTTP")
            .text()
            .await
            .expect("a body");
        let document: serde_json::Value = serde_json::from_str(&body).expect("a JSON document");
        receiver.close_queue();
        tokio::time::timeout(DEADLINE, hosted)
            .await
            .expect("the host stops in time")
            .expect("the host task ends")
            .expect("the host stops cleanly");

        assert_eq!(http_respond, grpc_respond);
        assert_eq!(http_pull, grpc_pull);
        assert_eq!(http_draft, grpc_draft);
        assert!(!grpc_draft.etag.is_empty(), "{grpc_draft:?}");
        assert_eq!(http_drafts, grpc_drafts);
        assert_eq!(grpc_drafts.drafts, [grpc_draft]);
        assert_eq!(grpc_refusal.code(), Code::FailedPrecondition);
        assert_eq!(http_code, 400, "{http_refusal}");
        assert_eq!(
            http_refusal["details"][0]["reason"], "NOT_PERMISSION_REQUEST",
            "{http_refusal}"
        );
        for (path, verb) in [
            ("/v1/projects/{project}/items/{number}:respond", "post"),
            (
                "/v1/projects/{project}/pulls/{owner}/{repo}/{number}:respond",
                "post",
            ),
            ("/v1/projects/{project}/items/{number}/draft:save", "post"),
            ("/v1/projects/{project}/drafts", "get"),
            (
                "/v1/projects/{project}/interactions/{interaction}:answerPermission",
                "post",
            ),
        ] {
            assert!(
                document["paths"][path][verb].is_object(),
                "{verb} {path} is in the OpenAPI document"
            );
        }
    }
}
