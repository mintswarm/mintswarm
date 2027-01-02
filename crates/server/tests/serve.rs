//! Drives the health routes of `serve` in-process, its refusal of projects sharing a
//! repository, and its watch: `serve::routes` served by axum and `serve::host` over a
//! `MemoryWatchLog` or a scripted store, each on its own loopback socket, with a gRPC client. With `--features pg-tests`, the built binary's `serve` reconciles
//! a `mintswarm.yaml` in the project record's shape into a test database, and its `migrate` writes a
//! migration's warning to stderr.

mod support;

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::{TrustPermission, load_plane_config};
use mintswarm_core::app_keys::AppKeyError;
use mintswarm_core::keeper_client::KeeperClient;
use mintswarm_core::plane::Readiness;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::permissions::FakePermissions;
use mintswarm_core::testing::project::record;
use mintswarm_core::totals::{Polls, Totals};
use mintswarm_core::tracker::github::GitHubTracker;
use mintswarm_core::watch::{
    AppendOutcome, Cursor, Filter, MemoryWatchLog, Page, ProjectAdmission, ProjectSenders, Pruned,
    Retention, Senders, SettingsMarks, StoreFailure, WEBHOOK_KIND, WatchLog,
};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{LabelWrites, Permissions, TokenClient, TokenError};
use mintswarm_proto::watch::v1::ActorClass;
use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
use mintswarm_proto::watch::v1::{
    GetServerInfoRequest, StartAt, SubscribeRequest, SubscribeResponse, WatchEvent, WatchFilter,
    subscribe_request, subscribe_response,
};
use mintswarm_server::serve::{
    ApiListener, GitHubLoginError, IngestHooks, Keeper, Lost, Report, ServeError, ServeSettings,
    app_key_roles, build_keeper, check_development_runner, check_github_login, development_listen,
    github_login, host, host_when_open, load_keeper, needs_keeper, router, routes, run,
    spawn_trust, web_sign_in_warning,
};
use mintswarm_server::state_sync::LoadedOnce;
use mintswarm_server::webhooks::{Limits, Receiver, Secret, SecretSource, bind};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Streaming};
use tower::ServiceExt;
use uuid::Uuid;

/// Every combination of the three checks.
fn every_state() -> Vec<Readiness> {
    let mut states = Vec::new();
    for leader in [false, true] {
        for database in [false, true] {
            for migrations in [false, true] {
                states.push(Readiness {
                    leader,
                    database,
                    migrations,
                });
            }
        }
    }
    states
}

/// The status and body of `GET <path>` with `state`.
async fn get(state: Readiness, path: &str) -> (StatusCode, String) {
    let (_tx, rx) = watch::channel(state);
    let response = router(rx)
        .oneshot(
            Request::get(path)
                .body(Body::empty())
                .expect("the request builds"),
        )
        .await
        .expect("the router answers");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .expect("the body reads");
    (
        status,
        String::from_utf8(body.to_vec()).expect("the body is UTF-8"),
    )
}

#[tokio::test]
async fn healthz_answers_200_in_every_state() {
    for state in every_state() {
        let (status, _) = get(state, "/healthz").await;
        assert_eq!(status, StatusCode::OK, "{state:?}");
    }
}

#[tokio::test]
async fn readyz_answers_503_naming_each_failing_check() {
    for state in every_state() {
        let (status, body) = get(state, "/readyz").await;
        if state.is_ready() {
            assert_eq!(status, StatusCode::OK, "{state:?}");
            continue;
        }
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{state:?}");
        for (name, holds) in [
            ("leader", state.leader),
            ("database", state.database),
            ("migrations", state.migrations),
        ] {
            assert_eq!(body.contains(name), !holds, "{state:?}: {body}");
        }
    }
}

/// A minimal project entry `widgets` with one code repository, under `projects:`.
const WIDGETS: &str = "projects:
  - project_id: widgets
    repositories:
      - repo_key: acme--widgets
        repo: acme/widgets
        work_branch: main
    trackers:
      - tracker_key: acme--widgets
        repo: acme/widgets
        mapping: default
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
";

/// Settings listening on loopback with an unreachable database, the project [`WIDGETS`] and
/// `extra` appended.
fn widgets_config(extra: &str) -> mintswarm_config::PlaneConfig {
    load_plane_config(
        &format!(
            "listen: 127.0.0.1:0\ndatabase:\n  url: postgres://127.0.0.1:1/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n{WIDGETS}{extra}"
        ),
        |_| None,
    )
    .expect("the settings load")
}

/// A github provider entry, under `providers:`.
const GITHUB_PROVIDER: &str = "providers:
  github:
    kind: github
    admission:
      organisations: [acme]
";

/// The sign-in App with a client id, under `apps:`.
const SIGN_IN_APP: &str = "apps:
  sign-in:
    slug: acme
    id: 103
    client_id: Iv23liAcme
";

#[test]
fn github_login_is_none_without_a_github_provider() {
    let config = widgets_config("providers:\n  ci:\n    kind: token\n");
    assert!(
        github_login(&config, None)
            .expect("nothing to refuse")
            .is_none()
    );
    let with_app = widgets_config(SIGN_IN_APP);
    assert!(
        github_login(&with_app, None)
            .expect("nothing to refuse")
            .is_none()
    );
}

#[test]
fn a_github_provider_without_the_sign_in_client_id_is_refused_naming_it() {
    let config = widgets_config(GITHUB_PROVIDER);
    let checked = check_github_login(&config).expect_err("no client id");
    let built = github_login(&config, None).expect_err("no client id");
    for error in [checked, built] {
        assert!(
            matches!(error, ServeError::GitHubLogin(GitHubLoginError::NoClientId)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("apps.sign-in.client_id"),
            "{error}"
        );
    }
    let with_app = widgets_config(&format!("{GITHUB_PROVIDER}{SIGN_IN_APP}"));
    assert_eq!(
        check_github_login(&with_app).expect("a client id"),
        Some("Iv23liAcme")
    );
}

#[test]
fn a_github_provider_with_the_sign_in_client_id_builds() {
    let config = widgets_config(&format!("{GITHUB_PROVIDER}{SIGN_IN_APP}"));
    let without_keeper = github_login(&config, None)
        .expect("it builds")
        .expect("a github provider is served");
    assert_eq!(without_keeper.users().client_id(), "Iv23liAcme");
    assert!(
        without_keeper.served().is_empty(),
        "without the keeper no role is read"
    );
    let tokens = Arc::new(
        TokenClient::with_app_key(
            "https://api.github.com",
            102,
            mintswarm_github::SecretBytes::new(b"never parsed here".to_vec()),
            mintswarm_github::Clock::system(),
            mintswarm_github::Sources::from_records([]),
        )
        .expect("the client builds"),
    );
    let with_keeper = github_login(&config, Some(&tokens))
        .expect("it builds")
        .expect("a github provider is served");
    assert_eq!(with_keeper.served(), ["acme/widgets".to_owned()]);
}

#[test]
fn the_insecure_origin_warning_covers_github_and_oidc_providers() {
    let insecure = "installation:\n  public_origin: http://plane.example.test\n";
    let oidc = "providers:\n  sso:\n    kind: oidc\n    issuer: https://id.example.test\n    client_id: mintswarm\n    admission:\n      claims:\n        groups: [staff]\n";
    let token = "providers:\n  cli:\n    kind: token\n";
    for (case, extra, warns) in [
        ("a github provider", GITHUB_PROVIDER, true),
        ("an oidc provider", oidc, true),
        ("a token provider", token, false),
    ] {
        let config = widgets_config(&format!("{insecure}{extra}"));
        let warning = web_sign_in_warning(&config);
        assert_eq!(warning.is_some(), warns, "{case}: {warning:?}");
        assert_eq!(
            warning,
            warns
                .then(|| config.installation.insecure_origin_warning())
                .flatten(),
            "{case}"
        );
    }
}

#[test]
fn no_development_listener_when_the_setting_is_unset() {
    let unset = widgets_config("");
    assert_eq!(development_listen(&unset), None);
    assert!(check_development_runner(&unset).is_ok());
    let set =
        widgets_config("development_runner:\n  listen: 127.0.0.1:7443\n  project_id: widgets\n");
    assert_eq!(
        development_listen(&set),
        Some("127.0.0.1:7443".parse().expect("an address"))
    );
    assert!(check_development_runner(&set).is_ok());
}

#[test]
fn the_unavailable_development_runner_tokens_are_reported_in_one_json_line() {
    let line = Report::RunnerTokensUnavailable("no home directory".to_owned()).line();
    assert!(!line.contains('\n'), "{line}");
    let mut value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
    let at = value
        .as_object_mut()
        .and_then(|object| object.remove("at"))
        .expect("an at key");
    assert!(at.is_string(), "{line}");
    assert_eq!(
        value,
        serde_json::json!({
            "development_runner": "tokens_unavailable",
            "error": "no home directory",
        })
    );
}

const SECRET: &[u8] = b"it's a secret to everybody";

fn retention() -> Retention {
    Retention::new(Duration::from_secs(86_400), 100).expect("valid retention")
}

fn secret() -> Secret {
    Secret::new(SECRET.to_vec()).expect("the test secret is not empty")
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

/// The reports a host made.
type Reports = Arc<Mutex<Vec<Report>>>;

fn collect(reports: &Reports) -> impl Fn(&Report) + Send + Sync + 'static {
    let reports = Arc::clone(reports);
    move |report| {
        reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(report.clone());
    }
}

/// The undrained deliveries among `reports`.
fn undrained(reports: &Reports) -> Vec<String> {
    reports
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(|report| match report {
            Report::Lost {
                delivery,
                why: Lost::Undrained,
                ..
            } => delivery.clone(),
            _ => None,
        })
        .collect()
}

/// `serve::routes` and `serve::host` over `store`, each on its own loopback socket.
struct Plane {
    webhook: SocketAddr,
    watch: SocketAddr,
    receiver: Receiver,
    host: JoinHandle<Result<(), ServeError>>,
    reports: Reports,
}

async fn plane<S: WatchLog + 'static>(store: Arc<S>, limits: Limits) -> Plane {
    routed_plane(store, limits, ProjectRoutes::default(), Senders::default()).await
}

/// [`plane`], routing deliveries with `routes` and classing their senders with `senders`.
async fn routed_plane<S: WatchLog + 'static>(
    store: Arc<S>,
    limits: Limits,
    project_routes: ProjectRoutes,
    senders: Senders,
) -> Plane {
    senders_plane(store, limits, ProjectSenders::new(senders, project_routes)).await
}

/// [`plane`], routing and classing deliveries with `senders`.
async fn senders_plane<S: WatchLog + 'static>(
    store: Arc<S>,
    limits: Limits,
    senders: ProjectSenders,
) -> Plane {
    let (receiver, deliveries) = Receiver::channel(secret(), limits);
    let webhook_listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let api_listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let webhook = webhook_listener.local_addr().expect("bound");
    let watch = api_listener.local_addr().expect("bound");
    let (_readiness, readiness) = watch::channel(Readiness::default());
    tokio::spawn(axum::serve(webhook_listener, routes(readiness, receiver.clone())).into_future());
    let reports = Reports::default();
    let host = tokio::spawn(host(
        store,
        senders,
        deliveries,
        ApiListener::watch_only(api_listener),
        retention(),
        None,
        collect(&reports),
    ));
    Plane {
        webhook,
        watch,
        receiver,
        host,
        reports,
    }
}

/// Posts a delivery over TCP to `path` with `signature`, and gives the status code.
async fn post(addr: SocketAddr, path: &str, delivery: &str, signature: &str) -> u16 {
    let body = br#"{"action":"opened","sender":{"login":"someone","type":"User"}}"#;
    post_body(addr, path, delivery, body, signature).await
}

/// Posts the `issues` delivery `delivery` with `body` over TCP to `path` with `signature`, and
/// gives the status code.
async fn post_body(
    addr: SocketAddr,
    path: &str,
    delivery: &str,
    body: &[u8],
    signature: &str,
) -> u16 {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("the receiver accepts");
    let head = format!(
        "POST {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n\
         x-github-event: issues\r\nx-github-delivery: {delivery}\r\n\
         x-hub-signature-256: {signature}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.expect("sent");
    stream.write_all(body).await.expect("sent");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.expect("read");
    let text = String::from_utf8_lossy(&response);
    text.split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("an HTTP status line")
}

async fn post_signed(addr: SocketAddr, path: &str, delivery: &str) -> u16 {
    let body = br#"{"action":"opened","sender":{"login":"someone","type":"User"}}"#;
    post(addr, path, delivery, &signature(body)).await
}

async fn client(addr: SocketAddr) -> Result<WatchServiceClient<Channel>, tonic::transport::Error> {
    let channel = Endpoint::from_shared(format!("http://{addr}"))
        .expect("a URI")
        .connect()
        .await?;
    Ok(WatchServiceClient::new(channel))
}

/// A `Subscribe` stream of `github.webhook` events from the oldest, read up to its first mark.
async fn subscribe(addr: SocketAddr) -> Streaming<SubscribeResponse> {
    let mut client = client(addr).await.expect("the API listener accepts");
    let request = SubscribeRequest {
        filter: Some(WatchFilter {
            kinds: vec![WEBHOOK_KIND.to_owned()],
            ..WatchFilter::default()
        }),
        start: Some(subscribe_request::Start::StartAt(StartAt::Oldest.into())),
        ..SubscribeRequest::default()
    };
    let mut stream = client
        .subscribe(request)
        .await
        .expect("subscribed")
        .into_inner();
    let first = stream.message().await.expect("healthy").expect("open");
    assert!(
        matches!(first.message, Some(subscribe_response::Message::Mark(_))),
        "the empty store is caught up at once"
    );
    stream
}

/// The next event on `stream`, within 2 seconds, past any mark.
async fn next_event(stream: &mut Streaming<SubscribeResponse>) -> WatchEvent {
    timeout(Duration::from_secs(2), async {
        loop {
            let message = stream.message().await.expect("healthy").expect("open");
            if let Some(subscribe_response::Message::Event(event)) = message.message {
                return event;
            }
        }
    })
    .await
    .expect("an event within 2 seconds")
}

fn delivery_of(event: &WatchEvent) -> String {
    match &event.body {
        Some(mintswarm_proto::watch::v1::watch_event::Body::GithubWebhook(webhook)) => {
            webhook.delivery.clone()
        }
        _ => panic!("a webhook event"),
    }
}

#[tokio::test]
async fn a_signed_delivery_reaches_a_subscriber_within_two_seconds() {
    let plane = plane(Arc::new(MemoryWatchLog::new()), Limits::default()).await;
    let mut stream = subscribe(plane.watch).await;
    for (path, delivery) in [
        ("/github/webhook/keeper", "d-1"),
        ("/github/webhook", "d-2"),
    ] {
        assert_eq!(post_signed(plane.webhook, path, delivery).await, 202);
        let event = next_event(&mut stream).await;
        assert_eq!(event.kind, WEBHOOK_KIND);
        assert_eq!(delivery_of(&event), delivery);
    }
}

#[tokio::test]
async fn a_bad_signature_gets_401_and_stores_nothing() {
    let store = Arc::new(MemoryWatchLog::new());
    let plane = plane(Arc::clone(&store), Limits::default()).await;
    let mut stream = subscribe(plane.watch).await;
    let wrong = format!("sha256={}", "0".repeat(64));
    assert_eq!(
        post(plane.webhook, "/github/webhook/keeper", "bad", &wrong).await,
        401
    );
    assert_eq!(
        post_signed(plane.webhook, "/github/webhook/keeper", "good").await,
        202
    );
    let event = next_event(&mut stream).await;
    assert_eq!(
        delivery_of(&event),
        "good",
        "the signed one is the first event"
    );
    let head = store.head().await.expect("the store reads");
    assert_eq!(head.map(|cursor| cursor.to_string()), Some(event.cursor));
}

#[tokio::test]
async fn grpc_fails_on_the_webhook_port_and_works_on_the_watch_port() {
    let plane = plane(Arc::new(MemoryWatchLog::new()), Limits::default()).await;
    assert_ne!(plane.webhook, plane.watch);
    let on_webhook = match client(plane.webhook).await {
        Ok(mut client) => client
            .get_server_info(GetServerInfoRequest::default())
            .await
            .is_ok(),
        Err(_) => false,
    };
    assert!(!on_webhook, "gRPC fails on the webhook port");
    let mut watch = client(plane.watch).await.expect("the API listener accepts");
    watch
        .get_server_info(GetServerInfoRequest::default())
        .await
        .expect("gRPC works on the watch port");
}

#[tokio::test]
async fn after_close_queue_the_host_ends_in_time_and_streams_end_unavailable() {
    let limits = Limits {
        read_timeout: Duration::from_secs(1),
        ..Limits::default()
    };
    let plane = plane(Arc::new(MemoryWatchLog::new()), limits).await;
    let mut stream = subscribe(plane.watch).await;
    plane.receiver.close_queue();
    timeout(limits.stop_deadline(), plane.host)
        .await
        .expect("the host ends within the stop deadline")
        .expect("the host task completes")
        .expect("the host stops cleanly");
    let ended = timeout(Duration::from_secs(2), stream.message())
        .await
        .expect("the stream ends");
    assert_eq!(
        ended.expect_err("the stream fails").code(),
        Code::Unavailable
    );
}

/// A store error classed as a recreated store.
#[derive(Debug, thiserror::Error)]
#[error("the store was recreated")]
struct Recreated;

/// A [`MemoryWatchLog`] whose appends wait for a permit of `gate` and then fail as a recreated
/// store.
struct Recreating {
    inner: MemoryWatchLog,
    gate: Semaphore,
}

fn same<T>(result: Result<T, mintswarm_core::watch::WatchError>) -> Result<T, Recreated> {
    result.map_err(|_| Recreated)
}

impl WatchLog for Recreating {
    type Error = Recreated;

    fn failure(_: &Recreated) -> StoreFailure {
        StoreFailure::Recreated
    }

    async fn append(
        &self,
        _: WatchEvent,
        _: Vec<u8>,
        _: Option<String>,
        _: SystemTime,
    ) -> Result<AppendOutcome, Recreated> {
        let _ = self.gate.acquire().await;
        Err(Recreated)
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
    ) -> Result<Page, Recreated> {
        same(
            self.inner
                .read_after(after, filter, limit, include_payload)
                .await,
        )
    }

    async fn head(&self) -> Result<Option<Cursor>, Recreated> {
        same(self.inner.head().await)
    }

    async fn oldest(&self) -> Result<Option<Cursor>, Recreated> {
        same(self.inner.oldest().await)
    }

    async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, Recreated> {
        same(self.inner.prune(retention, now).await)
    }
}

#[tokio::test]
async fn a_recreated_store_ends_the_host_and_reports_what_was_left_as_undrained() {
    let store = Arc::new(Recreating {
        inner: MemoryWatchLog::new(),
        gate: Semaphore::new(0),
    });
    let plane = plane(Arc::clone(&store), Limits::default()).await;
    assert_eq!(
        post_signed(plane.webhook, "/github/webhook/keeper", "d-1").await,
        202
    );
    assert_eq!(
        post_signed(plane.webhook, "/github/webhook/keeper", "d-2").await,
        202
    );
    store.gate.add_permits(10);
    let hosted = timeout(Duration::from_secs(5), plane.host)
        .await
        .expect("the host ends")
        .expect("the host task completes");
    assert!(
        matches!(hosted, Err(ServeError::StoreRecreated)),
        "{hosted:?}"
    );
    assert_eq!(undrained(&plane.reports), ["d-1", "d-2"]);
}

#[tokio::test]
async fn a_close_before_the_store_opens_reports_the_queue_as_undrained() {
    let limits = Limits {
        queued: 1,
        ..Limits::default()
    };
    let (receiver, deliveries) = Receiver::channel(secret(), limits);
    let reports = Reports::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let task = tokio::spawn(host_when_open(
        std::future::pending::<MemoryWatchLog>(),
        ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
        deliveries,
        ApiListener::watch_only(listener),
        retention(),
        IngestHooks::default(),
        collect(&reports),
    ));
    let body = br#"{"zen":"Keep it simple."}"#;
    let request = Request::post("/github/webhook/keeper")
        .header("x-github-event", "ping")
        .header("x-github-delivery", "d-1")
        .header("x-hub-signature-256", signature(body))
        .body(Body::from(body.to_vec()))
        .expect("a request");
    let response = mintswarm_server::webhooks::router(receiver.clone())
        .oneshot(request)
        .await
        .expect("the router answers");
    assert_eq!(response.status(), StatusCode::ACCEPTED);

    let closing = std::time::Instant::now();
    receiver.close_queue();
    assert!(
        closing.elapsed() < Duration::from_millis(100),
        "it never blocks"
    );
    timeout(Duration::from_secs(2), task)
        .await
        .expect("the task ends")
        .expect("the task completes")
        .expect("it ends cleanly");
    assert_eq!(undrained(&reports), ["d-1"]);
}

/// Project `id` whose one code repository, `acme/<id>`, has the work branch `trunk`.
fn project(id: &str) -> ProjectRecord {
    let repository = format!("acme/{id}");
    record(id, &[(&repository, "trunk")], &repository)
}

/// A loopback API base whose port was bound and then closed, so nothing answers it.
fn closed_api_base() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let addr = listener.local_addr().expect("an address");
    drop(listener);
    format!("http://{addr}")
}

/// The `apps` of settings with the project [`WIDGETS`] and [`support::apps_yaml`] of `bee`.
fn apps(bee: bool) -> std::collections::BTreeMap<AppRole, mintswarm_config::AppSettings> {
    widgets_config(&support::apps_yaml(bee)).apps
}

/// `load_keeper` on `api_base` over the `apps` of `bee`, with the keeper's entry holding the
/// fixture key.
fn load_with(api_base: &str, bee: bool) -> Result<Keeper, AppKeyError> {
    load_keeper(
        api_base,
        &apps(bee),
        Ok(support::secret_entry(support::private_key())),
        mintswarm_github::Sources::from_records([]),
    )
}

/// The claims of the App JWT a `Bearer` header `authorization` carries.
fn jwt_claims(authorization: &str) -> serde_json::Value {
    let jwt = authorization
        .strip_prefix("Bearer ")
        .expect("a bearer header");
    let payload = jwt.split('.').nth(1).expect("a JWT payload");
    serde_json::from_slice(&base64url(payload)).expect("JSON claims")
}

/// The bytes of the unpadded base64url `text`.
fn base64url(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = Vec::new();
    let (mut bits, mut held) = (0u32, 0u32);
    for c in text.bytes() {
        let value = ALPHABET
            .iter()
            .position(|&a| a == c)
            .expect("a base64url character");
        bits = (bits << 6) | u32::try_from(value).expect("under 64");
        held += 6;
        if held >= 8 {
            held -= 8;
            bytes.push(u8::try_from((bits >> held) & 0xff).expect("a byte"));
        }
    }
    bytes
}

#[test]
fn without_apps_keeper_the_keeper_is_absent() {
    let error = load_keeper(
        &closed_api_base(),
        &widgets_config("").apps,
        Ok(support::secret_entry(support::private_key())),
        mintswarm_github::Sources::from_records([]),
    )
    .expect_err("no apps.keeper");
    assert!(
        matches!(
            error,
            AppKeyError::Absent {
                role: AppRole::Keeper
            }
        ),
        "{error:?}"
    );
    assert!(error.to_string().contains("apps.keeper"), "{error}");
}

#[test]
fn an_entry_with_no_version_is_passed_through() {
    let error = load_keeper(
        &closed_api_base(),
        &apps(false),
        Err(AppKeyError::NoVersion {
            role: AppRole::Keeper,
            entry: SecretRef(support::KEEPER_ENTRY.to_owned()),
        }),
        mintswarm_github::Sources::from_records([]),
    )
    .expect_err("no version");
    assert!(
        matches!(&error, AppKeyError::NoVersion { entry, .. } if entry.0 == support::KEEPER_ENTRY),
        "{error:?}"
    );
}

#[test]
fn a_keeper_key_that_is_not_an_rsa_pem_is_key_check_and_not_echoed() {
    let error = load_keeper(
        &closed_api_base(),
        &apps(false),
        Ok(support::secret_entry(b"not a private key")),
        mintswarm_github::Sources::from_records([]),
    )
    .expect_err("a key that does not sign is refused");
    assert!(
        matches!(&error, AppKeyError::KeyCheck { entry, .. } if entry.0 == support::KEEPER_ENTRY),
        "{error:?}"
    );
    assert!(!format!("{error} {error:?}").contains("not a private key"));
}

#[test]
fn the_keepers_bees_are_the_apps_bee_slug_and_none_without_it() {
    let api = closed_api_base();
    let keeper = load_with(&api, true).expect("the keeper loads");
    assert_eq!(keeper.bees, [Login(format!("{}[bot]", support::BEE_SLUG))]);
    let keeper = load_with(&api, false).expect("the keeper loads");
    assert!(keeper.bees.is_empty(), "{:?}", keeper.bees);
}

#[tokio::test]
async fn a_keeper_of_its_own_loads_without_a_request_and_starts_one_loop_per_project() {
    let server = Responder::start().await;
    let keeper = load_with(&server.base, false).expect("the keeper loads");
    assert_eq!(keeper.bot, Login("mintswarm-dev-keeper[bot]".to_owned()));
    assert_eq!(keeper.app_id, support::KEEPER_APP_ID);
    assert!(server.requests().is_empty(), "loading sends no request");

    let projects = [project("widgets"), project("gadgets")];
    let senders = ProjectSenders::new(
        Senders::new(
            &mintswarm_config::Trust::default(),
            vec![Login("plane[bot]".to_owned())],
        ),
        ProjectRoutes::new(&projects).expect("no repository is shared"),
    );
    let mut loops = spawn_trust(
        &closed_api_base(),
        &projects,
        &[("mintswarm-dev-keeper".to_owned(), AppRole::Keeper)],
        &senders,
        &ProjectAdmission::default(),
        &SettingsMarks::default(),
        &LoadedOnce::new(
            tokio::sync::mpsc::unbounded_channel().0,
            ProjectAdmission::default(),
        ),
        &Polls::new(Arc::new(Totals::new())),
        &keeper.tokens,
        &keeper.bot,
        &keeper.bees,
        |_: &Report| {},
    );
    assert_eq!(loops.len(), 2);
    loops.abort_all();
    while loops.join_next().await.is_some() {}
}

#[tokio::test]
async fn the_loaded_keeper_carries_the_configs_sources_and_refuses_issues_write_on_one() {
    let server = Responder::start().await;
    let source = "      - tracker_key: upstream
        repo: up/widgets
        mapping: default
        role: source
        target: acme--widgets
";
    let mut text = String::from(WIDGETS);
    let at = text
        .find("    locations:")
        .expect("the fixture has locations");
    text.insert_str(at, source);
    let with_source = load_plane_config(
        &format!(
            "listen: 127.0.0.1:0\ndatabase:\n  url: postgres://127.0.0.1:1/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n{text}"
        ),
        |_| None,
    )
    .expect("the settings load");
    let keeper = load_keeper(
        &server.base,
        &apps(false),
        Ok(support::secret_entry(support::private_key())),
        mintswarm_core::tracker::sources::token_sources_of(&with_source.projects),
    )
    .expect("the keeper loads");
    let error = keeper
        .tokens
        .token("up", "widgets", &Permissions::write(["issues"]))
        .await
        .expect_err("issues write on a source is refused");
    assert!(
        matches!(&error, TokenError::SourceRead { repository, name }
            if repository == "up/widgets" && name == "issues"),
        "{error:?}"
    );
    assert!(server.requests().is_empty(), "refused before any request");
    // Within the plane permission set elsewhere, the mint reaches GitHub, which answers 404.
    server.reply(404, r#"{"message": "Not Found"}"#);
    let error = keeper
        .tokens
        .token(
            "acme",
            "widgets",
            &GitHubTracker::<TokenClient>::permissions(),
        )
        .await
        .expect_err("the lookup is answered 404");
    assert!(matches!(error, TokenError::Status { .. }), "{error:?}");
}

#[tokio::test]
async fn the_loaded_keeper_mints_only_within_the_plane_permission_set_as_its_app_id() {
    let server = Responder::start().await;
    let keeper = load_with(&server.base, false).expect("the keeper loads");

    let error = keeper
        .tokens
        .token(
            "acme",
            "widgets",
            &Permissions::write(["administration"]).and(Permissions::read(["metadata"])),
        )
        .await
        .expect_err("administration is outside the limit");
    assert!(
        matches!(error, TokenError::OutsideLimit { .. }),
        "{error:?}"
    );
    assert!(server.requests().is_empty(), "refused before any request");

    // Every set the plane mints passes the limit and fails only on reaching GitHub, which
    // answers the installation lookup with a 404.
    let sets = [
        GitHubTracker::<TokenClient>::permissions(),
        GitHubTracker::<TokenClient>::read_permissions(),
        KeeperClient::write_permissions(),
        LabelWrites::permissions(),
    ];
    for permissions in &sets {
        server.reply(404, r#"{"message": "Not Found"}"#);
        let error = keeper
            .tokens
            .token("acme", "widgets", permissions)
            .await
            .expect_err("the lookup is answered 404");
        assert!(
            matches!(error, TokenError::Status { .. }),
            "{permissions:?}: {error:?}"
        );
    }
    let requests = server.requests();
    assert_eq!(requests.len(), sets.len());
    let claims = jwt_claims(requests[0].header("authorization").expect("a bearer"));
    assert_eq!(
        claims["iss"],
        serde_json::Value::from(support::KEEPER_APP_ID.to_string())
    );
}

/// A project entry `gadgets` that tracks `acme/gadgets` and has no code repository, under
/// `projects:`.
const TRACKER_ONLY: &str = "projects:
  - project_id: gadgets
    repositories: []
    trackers:
      - tracker_key: acme--gadgets
        repo: acme/gadgets
        mapping: default
    locations:
      definitions:
        repo: acme/gadgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--gadgets
";

/// Settings with an unreachable database, `projects` and `extra` appended.
fn config_with(projects: &str, extra: &str) -> mintswarm_config::PlaneConfig {
    load_plane_config(
        &format!(
            "listen: 127.0.0.1:0\ndatabase:\n  url: postgres://127.0.0.1:1/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n{projects}{extra}"
        ),
        |_| None,
    )
    .expect("the settings load")
}

#[test]
fn the_keepers_entry_is_read_with_projects_that_need_it_or_name_it() {
    assert!(app_key_roles(&config_with("", &support::apps_yaml(true))).is_empty());
    assert_eq!(app_key_roles(&widgets_config("")), [AppRole::Keeper]);
    assert!(app_key_roles(&config_with(TRACKER_ONLY, "")).is_empty());
    assert_eq!(
        app_key_roles(&config_with(TRACKER_ONLY, &support::apps_yaml(false))),
        [AppRole::Keeper]
    );
    assert_eq!(
        app_key_roles(&widgets_config(&format!(
            "{}development_runner:\n  listen: 127.0.0.1:7443\n  project_id: widgets\n",
            support::apps_yaml(true)
        ))),
        [AppRole::Keeper, AppRole::Bee]
    );
}

#[test]
fn a_tracker_only_project_gets_the_keeper_from_a_good_entry_and_starts_without_a_bad_one() {
    let config = config_with(TRACKER_ONLY, &support::apps_yaml(false));
    let keeper = build_keeper(
        &config,
        Some(Ok(support::secret_entry(support::private_key()))),
    )
    .expect("nothing to refuse")
    .expect("the keeper is built");
    assert_eq!(keeper.app_id, support::KEEPER_APP_ID);
    assert_eq!(keeper.bot, Login("mintswarm-dev-keeper[bot]".to_owned()));
    let without = build_keeper(
        &config,
        Some(Ok(support::secret_entry(b"not a private key"))),
    )
    .expect("no project needs the keeper");
    assert!(without.is_none());
    assert!(build_keeper(&config, None).expect("nothing read").is_none());

    let needed = widgets_config(&support::apps_yaml(false));
    let error = build_keeper(
        &needed,
        Some(Ok(support::secret_entry(b"not a private key"))),
    )
    .expect_err("a project needs the keeper");
    assert!(
        matches!(error, ServeError::Keeper(AppKeyError::KeyCheck { .. })),
        "{error:?}"
    );
}

#[test]
fn the_keeper_is_needed_only_with_a_project_that_has_a_code_repository() {
    assert!(!needs_keeper(&[]));
    assert!(needs_keeper(&[project("widgets")]));
}

#[tokio::test]
async fn a_delivery_from_either_self_login_is_classed_self() {
    let routes = ProjectRoutes::new(&[project("widgets")]).expect("one project");
    let senders = Senders::new(
        &mintswarm_config::Trust::default(),
        vec![
            Login("mintswarm-dev-keeper[bot]".to_owned()),
            Login("mintswarm-dev-bee[bot]".to_owned()),
        ],
    );
    let plane = routed_plane(
        Arc::new(MemoryWatchLog::new()),
        Limits::default(),
        routes,
        senders,
    )
    .await;
    let mut stream = subscribe(plane.watch).await;
    for (delivery, login) in [
        ("d-keeper", "mintswarm-dev-keeper[bot]"),
        ("d-bee", "mintswarm-dev-bee[bot]"),
    ] {
        let body = serde_json::to_vec(&serde_json::json!({
            "action": "opened",
            "sender": { "login": login, "type": "Bot" },
            "repository": { "full_name": "acme/widgets" },
        }))
        .expect("the body serialises");
        let signed = signature(&body);
        assert_eq!(
            post_body(
                plane.webhook,
                "/github/webhook/keeper",
                delivery,
                &body,
                &signed
            )
            .await,
            202
        );
        let event = next_event(&mut stream).await;
        assert_eq!(delivery_of(&event), delivery);
        let actor = event.actor.expect("an actor");
        assert_eq!(actor.login, login);
        assert_eq!(actor.class(), ActorClass::Self_, "{login}");
    }
}

#[tokio::test]
async fn a_delivery_whose_lookup_a_stop_cuts_is_stored_and_not_undrained() {
    let widgets = project("widgets");
    let records = [widgets.clone()];
    let source = FakePermissions::new()
        .with("writer", Some(RepoRole::Write))
        .delayed(Duration::from_secs(60));
    let senders = ProjectSenders::new(
        Senders::default(),
        ProjectRoutes::new(&records).expect("one project"),
    )
    .with_permissions(source.shared(), &records);
    senders.set(
        widgets.id(),
        &mintswarm_config::Trust::default(),
        TrustPermission::Write,
    );
    let limits = Limits {
        read_timeout: Duration::from_millis(1500),
        ..Limits::default()
    };
    let store = Arc::new(MemoryWatchLog::new());
    let plane = senders_plane(Arc::clone(&store), limits, senders).await;
    let body = serde_json::to_vec(&serde_json::json!({
        "action": "opened",
        "sender": { "login": "writer", "type": "User" },
        "repository": { "full_name": "acme/widgets" },
    }))
    .expect("the body serialises");
    let signed = signature(&body);
    assert_eq!(
        post_body(
            plane.webhook,
            "/github/webhook/keeper",
            "d-1",
            &body,
            &signed
        )
        .await,
        202
    );
    timeout(Duration::from_secs(5), async {
        while source.calls() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the lookup starts");
    plane.receiver.close_queue();
    timeout(limits.stop_deadline() + Duration::from_secs(1), plane.host)
        .await
        .expect("the host ends by the stop's deadline")
        .expect("the host task completes")
        .expect("the host stops cleanly");
    assert!(undrained(&plane.reports).is_empty(), "nothing is undrained");
    let page = store
        .read_after(
            None,
            &Filter::new(WatchFilter {
                kinds: vec![WEBHOOK_KIND.to_owned()],
                ..WatchFilter::default()
            })
            .expect("a filter"),
            10,
            false,
        )
        .await
        .expect("the store reads");
    let classes: Vec<ActorClass> = page
        .events
        .iter()
        .map(|event| event.actor.as_ref().expect("an actor").class())
        .collect();
    assert_eq!(
        classes,
        [ActorClass::Person],
        "stored with the sender unknown"
    );
}

/// A signed `issues` delivery body on `repository`.
fn on_repository(repository: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "action": "opened",
        "sender": { "login": "someone", "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises")
}

/// The dropped deliveries among `reports`, as their report lines.
fn dropped(reports: &Reports) -> Vec<String> {
    reports
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|report| matches!(report, Report::Dropped { .. }))
        .map(Report::line)
        .collect()
}

#[tokio::test]
async fn a_delivery_from_an_unknown_repository_is_reported_and_not_stored() {
    let store = Arc::new(MemoryWatchLog::new());
    let routes = ProjectRoutes::new(&[project("widgets")]).expect("one project");
    let plane = routed_plane(
        Arc::clone(&store),
        Limits::default(),
        routes,
        Senders::default(),
    )
    .await;
    let mut stream = subscribe(plane.watch).await;
    for (delivery, repository) in [("d-1", "acme/unknown"), ("d-2", "acme/widgets")] {
        let body = on_repository(repository);
        let signed = signature(&body);
        assert_eq!(
            post_body(
                plane.webhook,
                "/github/webhook/keeper",
                delivery,
                &body,
                &signed
            )
            .await,
            202
        );
    }
    let event = next_event(&mut stream).await;
    assert_eq!(
        delivery_of(&event),
        "d-2",
        "only the routed delivery is stored"
    );
    let page = store
        .read_after(
            None,
            &Filter::new(WatchFilter {
                kinds: vec![WEBHOOK_KIND.to_owned()],
                ..WatchFilter::default()
            })
            .expect("a filter"),
            10,
            false,
        )
        .await
        .expect("the store reads");
    assert_eq!(page.events.len(), 1);

    let lines = dropped(&plane.reports);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let mut line: serde_json::Value = serde_json::from_str(&lines[0]).expect("JSON");
    let received = line
        .as_object_mut()
        .and_then(|object| object.remove("received_at"))
        .expect("a received_at key");
    assert!(received.is_string(), "{line}");
    assert_eq!(
        line,
        serde_json::json!({
            "dropped": "unknown_repository",
            "repository": "acme/unknown",
            "app": "keeper",
            "delivery": "d-1",
            "event": "issues",
        })
    );
    assert!(undrained(&plane.reports).is_empty());
}

#[tokio::test]
async fn run_refuses_projects_that_share_a_repository_before_binding() {
    let entry = |id: &str| {
        format!(
            "  - project_id: {id}
    repositories:
      - repo_key: shared
        repo: acme/shared
        work_branch: main
    trackers:
      - tracker_key: {id}
        repo: acme/{id}
        mapping: default
    locations:
      definitions:
        repo: acme/{id}
        ref: main
        path: .mintswarm
      settings:
        repo: acme/{id}
        ref: mintswarm-settings
        path: ''
    decision_tracker: {id}
"
        )
    };
    let text = format!(
        "listen: 127.0.0.1:0\ndatabase:\n  url: postgres://127.0.0.1:1/mintswarm\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\nprojects:\n{}{}",
        entry("widgets"),
        entry("gadgets")
    );
    let config = load_plane_config(&text, |_| None).expect("each entry is valid on its own");
    let settings = ServeSettings {
        api_listen: "127.0.0.1:0".parse().expect("an address"),
        api_origins: Vec::new(),
        retention: retention(),
        secret: SecretSource::Env {
            var: "MSW_TEST_UNSET_SECRET".to_owned(),
        },
        limits: Limits::default(),
        self_logins: Vec::new(),
        log: None,
        strict_code_floors: false,
    };
    let result = run(config, settings, std::future::pending()).await;
    let Err(ServeError::Projects(shared)) = &result else {
        panic!("{result:?}");
    };
    assert_eq!(
        (shared.first.0.as_str(), shared.second.0.as_str()),
        ("widgets", "gadgets")
    );
}

#[cfg(feature = "pg-tests")]
mod pg_tests {
    use std::net::SocketAddr;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    use mintswarm_core::queue::JOB_QUEUE_LOCK_KEY;
    use mintswarm_core::testing::pg;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio_postgres::config::Host;
    use tokio_postgres::{Config, NoTls};

    const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");

    /// Every variable that overrides a key of `mintswarm.yaml`, in both forms.
    const OVERRIDES: [&str; 6] = [
        "MINTSWARM_LISTEN",
        "MINTSWARM_LISTEN_FILE",
        "MINTSWARM_DATABASE_URL",
        "MINTSWARM_DATABASE_URL_FILE",
        "MINTSWARM_DATABASE_PASSWORD",
        "MINTSWARM_DATABASE_PASSWORD_FILE",
    ];

    /// The SecretStore key `serve` is given: the base64 of 32 bytes.
    const SECRET_STORE_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    /// How long `serve` may take to report ready.
    const READY_WITHIN: Duration = Duration::from_secs(30);

    /// A `serve` child, killed when dropped, and the thread that collects its stderr.
    struct Serving {
        child: Child,
        stderr: Option<std::thread::JoinHandle<String>>,
    }

    impl Serving {
        /// Spawns `command`, its stderr piped and drained by a thread so that it never blocks.
        fn spawn(command: &mut Command) -> Self {
            let mut child = command
                .stderr(Stdio::piped())
                .spawn()
                .expect("serve starts");
            let mut pipe = child.stderr.take().expect("stderr is piped");
            let stderr = std::thread::spawn(move || {
                let mut text = String::new();
                let _ = std::io::Read::read_to_string(&mut pipe, &mut text);
                text
            });
            Self {
                child,
                stderr: Some(stderr),
            }
        }

        /// The exit status and stderr when the child has exited, or `None` while it runs.
        fn exited(&mut self) -> Option<(ExitStatus, String)> {
            let status = self.child.try_wait().expect("the child's status is read")?;
            Some((status, self.stderr()))
        }

        /// Kills the child and returns what it wrote to stderr.
        fn kill(&mut self) -> String {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.stderr()
        }

        /// The exit status and stderr once the child exits within [`READY_WITHIN`].
        async fn exit(&mut self) -> (ExitStatus, String) {
            let started = Instant::now();
            loop {
                if let Some(exited) = self.exited() {
                    return exited;
                }
                if started.elapsed() >= READY_WITHIN {
                    let stderr = self.kill();
                    panic!("serve did not exit within {READY_WITHIN:?}; stderr:\n{stderr}");
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        /// All the child's stderr, once it has exited.
        fn stderr(&mut self) -> String {
            self.stderr
                .take()
                .map(|thread| thread.join().unwrap_or_default())
                .unwrap_or_default()
        }
    }

    impl Drop for Serving {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Another SecretStore key, which the entries `serve` reads were not written under.
    const OTHER_STORE_KEY: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

    /// A SecretStore entry's name and value, as a test loads it.
    type Entry = (&'static str, &'static [u8]);

    /// A value that is not a key, which no output may show.
    const MARKER: &[u8] = b"not-a-pem-key-marker-0123456789";

    /// Migrates `db` and writes each `(entry, value)` of `entries` as a SecretStore entry under
    /// the store key `store_key`, as `mintswarm-server secret set` does.
    async fn load_keys_under(db: &pg::TestDatabase, store_key: &str, entries: &[Entry]) {
        use mintswarm_config::{KeySource, Secret, SecretStoreSettings};
        use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore};
        use mintswarm_domain::auth::SecretRef;

        mintswarm_core::plane::migrate(
            db.config(),
            &mintswarm_core::testing::merge_reads::unscripted_floors(),
        )
        .await
        .expect("the test database is migrated");
        let settings = SecretStoreSettings {
            key: KeySource::Given(Secret::new(store_key)),
        };
        let store = PgSecretStore::open(
            &settings,
            &mintswarm_github::Tools::default(),
            Err(mintswarm_github::KeyStoreError::NoHome),
        )
        .await
        .expect("a given key opens the store");
        let pool = mintswarm_core::plane::open_pool(db.config()).expect("a pool");
        for (name, value) in entries {
            let tx = PgTx::begin(&pool).await.expect("a transaction begins");
            store
                .write(&tx, &SecretRef((*name).to_owned()), value)
                .await
                .expect("the entry is written");
            tx.commit().await.expect("the write commits");
        }
    }

    /// [`load_keys_under`] the store key `serve` is given.
    async fn load_keys(db: &pg::TestDatabase, entries: &[Entry]) {
        load_keys_under(db, SECRET_STORE_KEY, entries).await;
    }

    /// The keeper's entry, holding the fixture key.
    fn keeper_key() -> Entry {
        (super::support::KEEPER_ENTRY, super::support::private_key())
    }

    /// The bee's entry, holding the fixture key.
    fn bee_key() -> Entry {
        (super::support::BEE_ENTRY, super::support::private_key())
    }

    /// A `serve` command in `dir`, which can read no App key but the SecretStore's:
    /// its `HOME` is an empty directory, with no App configs and no key store, and
    /// `MSW_APP_CONFIG` and `MSW_KEEPER_CONFIG` name files that do not exist.
    fn serve_command(dir: &tempfile::TempDir) -> Command {
        let home = dir.path().join("empty-home");
        std::fs::create_dir_all(&home).expect("the empty home is created");
        let mut command = Command::new(BIN);
        command
            .current_dir(dir.path())
            .arg("serve")
            .env("HOME", &home)
            .env("MSW_APP_CONFIG", home.join("absent-bee.json"))
            .env("MSW_KEEPER_CONFIG", home.join("absent-keeper.json"))
            .env("MSW_WEBHOOK_SECRET", "it's a secret to everybody")
            .env("MINTSWARM_SECRET_STORE_KEY", SECRET_STORE_KEY)
            .env_remove("MINTSWARM_SECRET_STORE_KEY_FILE")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        for name in OVERRIDES {
            command.env_remove(name);
        }
        command
    }

    /// A loopback port nothing listens on.
    fn free_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        listener.local_addr().expect("bound").port()
    }

    /// `config` as a key-value connection string, every value quoted.
    fn connection_string(config: &Config) -> String {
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

    /// The status of `GET <path>` on `addr`, or `None` when nothing answers.
    async fn status(addr: SocketAddr, path: &str) -> Option<u16> {
        let mut stream = TcpStream::connect(addr).await.ok()?;
        let request = format!("GET {path} HTTP/1.1\r\nhost: {addr}\r\nconnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.ok()?;
        String::from_utf8_lossy(&response)
            .split(' ')
            .nth(1)?
            .parse()
            .ok()
    }

    #[tokio::test]
    async fn serve_reconciles_a_mintswarm_yaml_in_the_project_record_shape() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let text = format!(
            "listen: {listen}
database:
  url: \"{url}\"
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
github_status:
  endpoint: http://127.0.0.1:{closed}/components.json
github:
  api: http://127.0.0.1:1
installation:
  config_repository: acme/widgets
{apps}projects:
  - project_id: widgets
    repositories:
      - repo_key: acme--widgets
        repo: acme/widgets
        work_branch: main
      - repo_key: acme--widgets-cli
        repo: acme/widgets-cli
        work_branch: trunk
    trackers:
      - tracker_key: acme--widgets
        repo: acme/widgets
        mapping: default
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
",
            url = connection_string(db.config()).replace('"', "\\\""),
            closed = free_port(),
            apps = super::support::apps_yaml(false),
        );
        let config = dir.path().join("mintswarm.yaml");
        std::fs::write(&config, text).expect("the settings are written");
        load_keys(&db, &[keeper_key()]).await;
        let mut command = serve_command(&dir);
        command
            .args(["--api-listen", "127.0.0.1:0", "--config"])
            .arg(&config);
        let mut serving = Serving::spawn(&mut command);

        let started = Instant::now();
        loop {
            if status(listen, "/readyz").await == Some(200) {
                break;
            }
            if let Some((status, stderr)) = serving.exited() {
                panic!("serve exited with {status} before it was ready; stderr:\n{stderr}");
            }
            if started.elapsed() >= READY_WITHIN {
                let stderr = serving.kill();
                panic!("serve is not ready within {READY_WITHIN:?}; stderr:\n{stderr}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let mut counts = Vec::new();
        for table in ["projects", "project_repositories", "project_trackers"] {
            let count: i64 = client
                .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
                .await
                .expect("the table reads")
                .get(0);
            counts.push((table, count));
        }
        assert_eq!(
            counts,
            [
                ("projects", 1),
                ("project_repositories", 2),
                ("project_trackers", 1)
            ]
        );
    }

    /// The origin [`spawn_serve`] allows.
    const UI_ORIGIN: &str = "http://localhost:5173";

    /// Loads the keeper's entry into `db` and spawns `serve` on it as [`spawn_serve_with`] does,
    /// with `apps` naming the keeper only.
    async fn spawn_serve(
        db: &pg::TestDatabase,
        dir: &tempfile::TempDir,
        listen: SocketAddr,
        api: SocketAddr,
        extra: &str,
    ) -> Serving {
        load_keys(db, &[keeper_key()]).await;
        spawn_serve_with(
            db,
            dir,
            listen,
            api,
            &super::support::apps_yaml(false),
            extra,
        )
    }

    /// Writes a `mintswarm.yaml` for the test database `db` listening on `listen`, with `apps`,
    /// the project `widgets` and `extra` appended, and spawns `serve` on it in `dir` with
    /// [`serve_command`], its API listener on `api`, allowing [`UI_ORIGIN`]. It loads no entry.
    fn spawn_serve_with(
        db: &pg::TestDatabase,
        dir: &tempfile::TempDir,
        listen: SocketAddr,
        api: SocketAddr,
        apps: &str,
        extra: &str,
    ) -> Serving {
        let text = format!(
            "listen: {listen}
database:
  url: \"{url}\"
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
github_status:
  endpoint: http://127.0.0.1:{closed}/components.json
github:
  api: http://127.0.0.1:1
{apps}{projects}{extra}",
            url = connection_string(db.config()).replace('"', "\\\""),
            closed = free_port(),
            projects = super::WIDGETS,
        );
        let config = dir.path().join("mintswarm.yaml");
        std::fs::write(&config, text).expect("the settings are written");
        let mut command = serve_command(dir);
        command
            .arg("--api-listen")
            .arg(api.to_string())
            .arg("--api-origin")
            .arg(UI_ORIGIN)
            .arg("--config")
            .arg(&config);
        Serving::spawn(&mut command)
    }

    /// Waits until `serve` on `listen` answers `/readyz` with `200`.
    async fn wait_ready(serving: &mut Serving, listen: SocketAddr) {
        let started = Instant::now();
        loop {
            if status(listen, "/readyz").await == Some(200) {
                return;
            }
            if let Some((status, stderr)) = serving.exited() {
                panic!("serve exited with {status} before it was ready; stderr:\n{stderr}");
            }
            if started.elapsed() >= READY_WITHIN {
                let stderr = serving.kill();
                panic!("serve is not ready within {READY_WITHIN:?}; stderr:\n{stderr}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The lines of `stderr` that name an address `serve` bound.
    fn bound_lines(stderr: &str) -> Vec<&str> {
        stderr
            .lines()
            .filter(|line| line.contains(" on http://"))
            .collect()
    }

    #[tokio::test]
    async fn serve_without_development_runner_binds_no_runner_listener() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;
        let stderr = serving.kill();
        assert!(!stderr.contains("development RunnerService"), "{stderr}");
        let bound = bound_lines(&stderr);
        assert_eq!(bound.len(), 2, "{stderr}");
        assert!(bound[0].contains("listening on http://"), "{stderr}");
        assert!(
            bound[1].contains(&format!("serving the API on http://{api}")),
            "{stderr}"
        );
    }

    /// A foreign instance's counter row whose last flush is an hour old is deleted by `serve`'s
    /// first totals flush, which runs at start.
    #[tokio::test]
    async fn serve_flushes_its_totals_and_deletes_an_expired_series() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        // Migrates the database too.
        load_keys(&db, &[keeper_key()]).await;
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let foreign = uuid::Uuid::now_v7();
        client
            .execute(
                "INSERT INTO mintswarm.totals \
                 (instance_id, started_at, name, labels, kind, value, last_flush) \
                 VALUES ($1, now() - interval '2 hours', 'polls', '{}'::jsonb, 'counter', 3, \
                 now() - interval '1 hour')",
                &[&foreign],
            )
            .await
            .expect("the foreign row is written");
        let mut serving = spawn_serve_with(
            &db,
            &dir,
            listen,
            api,
            &super::support::apps_yaml(false),
            "",
        );
        let started = Instant::now();
        loop {
            let left: i64 = client
                .query_one(
                    "SELECT count(*) FROM mintswarm.totals WHERE instance_id = $1",
                    &[&foreign],
                )
                .await
                .expect("the table reads")
                .get(0);
            if left == 0 {
                break;
            }
            if let Some((status, stderr)) = serving.exited() {
                panic!("serve exited with {status} before it flushed; stderr:\n{stderr}");
            }
            if started.elapsed() >= READY_WITHIN {
                let stderr = serving.kill();
                panic!("serve did not flush within {READY_WITHIN:?}; stderr:\n{stderr}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let stderr = serving.kill();
        assert!(!stderr.contains("\"totals\""), "{stderr}");
    }

    #[tokio::test]
    async fn serve_answers_observe_and_watch_on_api_listen() {
        use super::support::split_warnings;
        use mintswarm_proto::control::v1::observe_service_client::ObserveServiceClient;
        use mintswarm_proto::control::v1::{ListProjectsRequest, ListProjectsResponse};
        use mintswarm_proto::watch::v1::GetServerInfoRequest;
        use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
        use prost_reflect::DynamicMessage;
        use tonic::transport::Endpoint;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;

        let channel = Endpoint::from_shared(format!("http://{api}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        WatchServiceClient::new(channel.clone())
            .get_server_info(GetServerInfoRequest::default())
            .await
            .expect("the watch answers GetServerInfo on the API listener");
        let over_grpc = ObserveServiceClient::new(channel)
            .list_projects(ListProjectsRequest::default())
            .await
            .expect("ObserveService answers ListProjects over gRPC")
            .into_inner();

        let response = reqwest::get(format!("http://{api}/v1/projects"))
            .await
            .expect("the API listener answers HTTP");
        let status = response.status().as_u16();
        let body = response.text().await.expect("a body");
        assert_eq!(status, 200, "{body}");
        for (origin, answered, readable_by) in [
            (UI_ORIGIN, 200, Some(UI_ORIGIN)),
            ("http://evil.example", 403, None),
        ] {
            let response = reqwest::Client::new()
                .get(format!("http://{api}/v1/projects"))
                .header("origin", origin)
                .send()
                .await
                .expect("the API listener answers HTTP");
            assert_eq!(response.status().as_u16(), answered, "{origin}");
            let allowed = response.headers().get("access-control-allow-origin");
            let allowed = allowed.map(|value| value.to_str().expect("an ASCII origin"));
            assert_eq!(allowed, readable_by, "{origin}");
        }
        let descriptor = mintswarm_proto::descriptor_pool()
            .expect("the descriptors decode")
            .get_message_by_name("mintswarm.control.v1.ListProjectsResponse")
            .expect("a ListProjectsResponse descriptor");
        let mut json = serde_json::Deserializer::from_str(&body);
        let over_http: ListProjectsResponse = DynamicMessage::deserialize(descriptor, &mut json)
            .expect("ProtoJSON")
            .transcode_to()
            .expect("a ListProjectsResponse");
        let stderr = serving.kill();

        let (warnings, _) = split_warnings(&stderr);
        let of_the_transcoder = |warning: &serde_json::Value| {
            let target = warning["target"].as_str();
            target.is_some_and(|target| target.starts_with("structured_proxy"))
        };
        assert!(!warnings.iter().any(of_the_transcoder), "{stderr}");

        assert_eq!(over_http, over_grpc);
        let projects: Vec<&str> = over_grpc
            .projects
            .iter()
            .map(|project| project.project.as_str())
            .collect();
        assert_eq!(projects, ["widgets"]);
    }

    #[tokio::test]
    async fn serve_writes_a_core_warning_to_stderr_without_a_secret() {
        use super::support::{assert_no_leak, pem_body, private_key, split_warnings, windows};
        use mintswarm_proto::control::v1::ListProjectsRequest;
        use mintswarm_proto::control::v1::observe_service_client::ObserveServiceClient;
        use tonic::transport::Endpoint;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;

        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        client
            .batch_execute("ALTER TABLE mintswarm.projects RENAME TO projects_gone")
            .await
            .expect("the table is renamed");
        let channel = Endpoint::from_shared(format!("http://{api}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the API listener accepts connections");
        let refused = ObserveServiceClient::new(channel)
            .list_projects(ListProjectsRequest::default())
            .await
            .expect_err("a read of a missing table fails");
        assert_eq!(refused.code(), tonic::Code::Internal, "{refused}");
        let stderr = serving.kill();

        let (warnings, _) = split_warnings(&stderr);
        let warning = warnings
            .iter()
            .find(|warning| warning["target"] == "mintswarm_core::observe")
            .unwrap_or_else(|| panic!("no warning of the failed read; stderr:\n{stderr}"));
        assert_eq!(warning["message"], "a Control API read failed");
        assert!(
            warning["error"].as_str().is_some_and(|e| !e.is_empty()),
            "{stderr}"
        );
        let mut needles = windows(&pem_body(private_key()));
        needles.push("it's a secret to everybody".to_owned());
        if let Some(password) = db.config().get_password() {
            needles.push(String::from_utf8(password.to_vec()).expect("a UTF-8 password"));
        }
        assert_no_leak("stderr", &stderr, &needles);
    }

    #[tokio::test]
    async fn migrate_writes_a_migration_warning_to_stderr() {
        use super::support::split_warnings;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let url = connection_string(db.config()).replace('"', "\\\"");
        let config = dir.path().join("mintswarm.yaml");
        std::fs::write(
            &config,
            format!("listen: 127.0.0.1:0\ndatabase:\n  url: \"{url}\"\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n"),
        )
        .expect("the settings are written");
        let migrate = || {
            let mut command = Command::new(BIN);
            command
                .current_dir(dir.path())
                .args(["migrate", "--config"])
                .arg(&config)
                .stdin(Stdio::null());
            for name in OVERRIDES {
                command.env_remove(name);
            }
            let output = command.output().expect("migrate runs");
            let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
            assert_eq!(output.status.code(), Some(0), "{stderr}");
            stderr
        };
        migrate();

        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        client
            .execute(
                "INSERT INTO mintswarm_migrations.ledger (schema, version, name, kind, sha256) \
                 SELECT schema, '20990101000000', 'ghost', kind, sha256 \
                 FROM mintswarm_migrations.ledger LIMIT 1",
                &[],
            )
            .await
            .expect("the ledger takes a row whose version has no file");

        let stderr = migrate();
        let (warnings, rest) = split_warnings(&stderr);
        assert!(rest.is_empty(), "{stderr}");
        assert_eq!(warnings.len(), 1, "{stderr}");
        assert_eq!(warnings[0]["target"], "mintswarm_core::migrations::apply");
        assert!(
            warnings[0]["warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("20990101000000_ghost")),
            "{stderr}"
        );
    }

    #[tokio::test]
    async fn migrate_with_strict_code_floors_applies_the_embedded_tree() {
        use super::support::split_warnings;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let url = connection_string(db.config()).replace('"', "\\\"");
        let config = dir.path().join("mintswarm.yaml");
        std::fs::write(
            &config,
            format!("listen: 127.0.0.1:0\ndatabase:\n  url: \"{url}\"\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n"),
        )
        .expect("the settings are written");
        let mut command = Command::new(BIN);
        command
            .current_dir(dir.path())
            .args(["migrate", "--strict-code-floors", "--config"])
            .arg(&config)
            .stdin(Stdio::null());
        for name in OVERRIDES {
            command.env_remove(name);
        }
        let output = command.output().expect("migrate runs");
        let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
        assert_eq!(output.status.code(), Some(0), "{stderr}");
        let stdout = String::from_utf8(output.stdout).expect("stdout is UTF-8");
        assert!(stdout.starts_with("applied "), "{stdout}");
        let (warnings, _) = split_warnings(&stderr);
        assert!(
            !warnings.iter().any(|warning| warning["warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("code-floor"))),
            "{stderr}"
        );
    }

    /// The version of the code floor row [`insert_code_floor_row`] adds, with no file.
    const FLOORED_VERSION: &str = "20990101000000";

    /// Adds a code floor row to the migrated ledger of `db`: change 7 at a commit on
    /// `acme/fork`, with no file of its version. Gives a client and the ledger's row count.
    async fn insert_code_floor_row(db: &pg::TestDatabase) -> (tokio_postgres::Client, i64) {
        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        client
            .execute(
                "INSERT INTO mintswarm_migrations.ledger \
                 (schema, version, name, kind, sha256, floor_change, floor_commit, floor_source) \
                 SELECT schema, $1, 'floored', kind, sha256, 7, $2, 'acme/fork' \
                 FROM mintswarm_migrations.ledger LIMIT 1",
                &[&FLOORED_VERSION, &"a".repeat(40)],
            )
            .await
            .expect("the ledger takes a code floor row");
        let rows = ledger_rows(&client).await;
        (client, rows)
    }

    /// How many rows the migration ledger holds.
    async fn ledger_rows(client: &tokio_postgres::Client) -> i64 {
        client
            .query_one("SELECT count(*) FROM mintswarm_migrations.ledger", &[])
            .await
            .expect("the ledger is read")
            .get(0)
    }

    /// Asserts that `stderr` is the descent gate's refusal of [`insert_code_floor_row`]'s row.
    fn assert_refused_by_the_gate(stderr: &str) {
        assert!(stderr.contains("descent gate"), "{stderr}");
        assert!(stderr.contains(FLOORED_VERSION), "{stderr}");
        assert!(stderr.contains("acme/fork"), "{stderr}");
    }

    #[tokio::test]
    async fn migrate_refuses_a_code_floor_row_it_cannot_show_it_descends_from() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let url = connection_string(db.config()).replace('"', "\\\"");
        let config = dir.path().join("mintswarm.yaml");
        // Only the database and the source repository, at a port nothing listens on: without a
        // build commit the gate refuses before any read, and with one its read fails there.
        std::fs::write(
            &config,
            format!(
                "listen: 127.0.0.1:0\ndatabase:\n  url: \"{url}\"\ngithub:\n  api: http://127.0.0.1:1\n\
                 source_repository:\n  repo: acme/fork\n"
            ),
        )
        .expect("the settings are written");
        let migrate = || {
            let mut command = Command::new(BIN);
            command
                .current_dir(dir.path())
                .args(["migrate", "--config"])
                .arg(&config)
                .env("MINTSWARM_SECRET_STORE_KEY", SECRET_STORE_KEY)
                .env_remove("MINTSWARM_SECRET_STORE_KEY_FILE")
                .env_remove("MINTSWARM_SOURCE_TOKEN")
                .env_remove("MINTSWARM_SOURCE_TOKEN_FILE")
                .stdin(Stdio::null());
            for name in OVERRIDES {
                command.env_remove(name);
            }
            let output = command.output().expect("migrate runs");
            let stderr = String::from_utf8(output.stderr).expect("stderr is UTF-8");
            (output.status.code(), stderr)
        };
        let (code, stderr) = migrate();
        assert_eq!(code, Some(0), "{stderr}");

        let (client, rows) = insert_code_floor_row(&db).await;
        let (code, stderr) = migrate();
        assert_eq!(code, Some(1), "{stderr}");
        assert_refused_by_the_gate(&stderr);
        assert_eq!(ledger_rows(&client).await, rows, "nothing was applied");
    }

    #[tokio::test]
    async fn serve_as_a_standby_refuses_a_code_floor_row_before_it_leads() {
        use mintswarm_core::plane::LEADER_LOCK_KEY;

        let db = pg::database().await.expect("a test database");
        mintswarm_core::plane::migrate(
            db.config(),
            &mintswarm_core::testing::merge_reads::unscripted_floors(),
        )
        .await
        .expect("the test database is migrated");
        let (client, rows) = insert_code_floor_row(&db).await;
        // Another instance leads, so only the gate's first check can refuse this one.
        client
            .execute("SELECT pg_advisory_lock($1)", &[&LEADER_LOCK_KEY])
            .await
            .expect("the leader lock is free");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let text = format!(
            "listen: 127.0.0.1:0
database:
  url: \"{url}\"
secret_store:
  key:
    store: file
    service: mintswarm-secret-store
    account: plane
github_status:
  endpoint: http://127.0.0.1:{closed}/components.json
github:
  api: http://127.0.0.1:1
source_repository:
  repo: acme/fork
",
            url = connection_string(db.config()).replace('"', "\\\""),
            closed = free_port(),
        );
        let config = dir.path().join("mintswarm.yaml");
        std::fs::write(&config, text).expect("the settings are written");
        let mut command = serve_command(&dir);
        command
            .env_remove("MINTSWARM_SOURCE_TOKEN")
            .env_remove("MINTSWARM_SOURCE_TOKEN_FILE")
            .args(["--api-listen", "127.0.0.1:0", "--config"])
            .arg(&config);
        let mut serving = Serving::spawn(&mut command);
        let (status, stderr) = serving.exit().await;
        assert_eq!(status.code(), Some(1), "{stderr}");
        assert_refused_by_the_gate(&stderr);
        assert_eq!(ledger_rows(&client).await, rows, "nothing was applied");
    }

    #[tokio::test]
    async fn serve_leaves_ready_calls_untaken() {
        use mintswarm_domain::ids::{IssueNumber, ProjectId};
        use mintswarm_proto::job::interaction::{NewInteraction, RecordedJob};
        use mintswarm_proto::job::kind::Kind;
        use mintswarm_proto::job::queue::{
            JobQueue, NewJob, NewJobScope, NewWorkItem, ServiceScope,
        };
        use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind, WorkItemKind};

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;
        let queue =
            mintswarm_core::plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
                .expect("the pool settings are valid")
                .await;

        let project = ProjectId("widgets".to_owned());
        let plane_job = |kind, scope| NewJob {
            scope,
            kind,
            executor: Executor::Plane,
            requirements: serde_json::json!({}),
            payload: serde_json::json!({}),
            priority: 0,
            delay: Duration::ZERO,
            coalesce_key: None,
        };
        let mut jobs: Vec<NewJob> = [
            Kind::Job(JobKind::BuiltinCall),
            Kind::Job(JobKind::AgentCall),
            Kind::Job(JobKind::CommandCall),
            Kind::Interaction(InteractionKind::HumanCall),
        ]
        .into_iter()
        .zip(9001..)
        .map(|(kind, issue)| {
            let item = NewWorkItem {
                project: project.clone(),
                issue: IssueNumber(issue),
                kind: WorkItemKind::Implementation,
                parent: None,
            };
            plane_job(kind, NewJobScope::Item(item))
        })
        .collect();
        // A take goes by priority, `open_since` and id, so a call with a handler would be taken
        // no later than this job, which `serve` always has a handler for.
        jobs.push(plane_job(
            Kind::Job(JobKind::Replan),
            NewJobScope::Service(ServiceScope {
                project: project.clone(),
                issue: Some(IssueNumber(9001)),
            }),
        ));
        let jobs: Vec<RecordedJob> = jobs
            .into_iter()
            .map(|job| {
                let record = job.kind.has_record().then(NewInteraction::default);
                RecordedJob { job, record }
            })
            .collect();
        let mut calls: Vec<i64> = queue
            .insert(jobs, Vec::new())
            .await
            .expect("the jobs are stored")
            .iter()
            .map(|id| id.0.parse().expect("a decimal id"))
            .collect();
        let replan = calls.pop().expect("the replan job");

        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        let started = Instant::now();
        while client
            .query_opt("SELECT 1 FROM mintswarm.jobs WHERE id = $1", &[&replan])
            .await
            .expect("the jobs read")
            .is_some()
        {
            assert!(
                started.elapsed() < READY_WITHIN,
                "serve completes the replan job within {READY_WITHIN:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        for call in calls {
            let row = client
                .query_one(
                    "SELECT kind, status, attempts, lease_epoch FROM mintswarm.jobs WHERE id = $1",
                    &[&call],
                )
                .await
                .expect("the call is still stored");
            let kind: &str = row.get(0);
            assert_eq!(
                (
                    row.get::<_, &str>(1),
                    row.get::<_, i32>(2),
                    row.get::<_, i64>(3)
                ),
                ("JOB_STATUS_OPEN", 0, 0),
                "{kind} is left untaken"
            );
        }
    }

    /// Stores a job-log row of the plane job `job`, which the queue does not hold, and gives its
    /// `item_seq`.
    async fn append_job_row(db: &pg::TestDatabase, job: i64) -> String {
        use mintswarm_core::job_log::{NewEvent, PgJobLog, Source};

        let queue =
            mintswarm_core::plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
                .expect("the pool settings are valid")
                .await;
        PgJobLog::new(queue.pool().clone())
            .append(NewEvent {
                job_id: Some(job),
                project_id: None,
                issue: None,
                attempt: None,
                lease_epoch: None,
                source: Source::Plane { runner: None },
                at: None,
                kind: "priority_changed".to_owned(),
                body: Vec::new(),
                runner_job: None,
            })
            .await
            .expect("the job log answers")
            .item_seq()
            .to_string()
    }

    /// The `item_seq`s of the stored `plane.job_changed` events of `job`, in log order.
    async fn job_changes(client: &tokio_postgres::Client, job: i64) -> Vec<String> {
        use mintswarm_proto::watch::v1::WatchEvent;
        use mintswarm_proto::watch::v1::watch_event::Body;
        use prost_reflect::prost::Message;

        client
            .query(
                "SELECT envelope FROM mintswarm.watch_log \
                 WHERE kind = 'plane.job_changed' ORDER BY id",
                &[],
            )
            .await
            .expect("the watch log reads")
            .iter()
            .map(|row| WatchEvent::decode(row.get::<_, &[u8]>(0)).expect("an event"))
            .filter_map(|event| match event.body {
                Some(Body::PlaneJobChanged(body)) if body.job_id == job.to_string() => {
                    Some(body.item_seq)
                }
                _ => None,
            })
            .collect()
    }

    /// Waits until the watch log holds `count` changes of `job`, and gives them.
    async fn wait_job_changes(
        client: &tokio_postgres::Client,
        job: i64,
        count: usize,
    ) -> Vec<String> {
        let started = Instant::now();
        loop {
            let changes = job_changes(client, job).await;
            if changes.len() >= count {
                return changes;
            }
            assert!(
                started.elapsed() < READY_WITHIN,
                "{count} changes within {READY_WITHIN:?}, not {changes:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[tokio::test]
    async fn serve_appends_the_job_rows_stored_while_it_was_down_once() {
        const JOB: i64 = 987_654;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(async move {
            let _ = connection.await;
        });

        let first = append_job_row(&db, JOB).await;
        assert_eq!(
            wait_job_changes(&client, JOB, 1).await,
            std::slice::from_ref(&first)
        );
        drop(serving.kill());
        drop(serving);

        let second = append_job_row(&db, JOB).await;
        assert_eq!(
            job_changes(&client, JOB).await,
            std::slice::from_ref(&first),
            "nothing follows the job log while serve is down"
        );
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;
        assert_eq!(
            wait_job_changes(&client, JOB, 2).await,
            [first.clone(), second.clone()]
        );
        // A row stored after the restart comes last, so nothing before it was appended twice.
        let third = append_job_row(&db, JOB).await;
        assert_eq!(
            wait_job_changes(&client, JOB, 3).await,
            [first, second, third]
        );
        drop(serving.kill());
    }

    #[tokio::test]
    async fn serve_with_development_runner_answers_register_on_its_port() {
        use mintswarm_proto::runner::v1::RegisterRequest;
        use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
        use tonic::transport::Endpoint;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let runner = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(
            &db,
            &dir,
            listen,
            api,
            &format!("development_runner:\n  listen: {runner}\n  project_id: widgets\n"),
        )
        .await;
        wait_ready(&mut serving, listen).await;
        let channel = Endpoint::from_shared(format!("http://{runner}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the development RunnerService accepts connections");
        let answer = RunnerServiceClient::new(channel)
            .register(RegisterRequest::default())
            .await
            .expect("an empty Register is answered")
            .into_inner();
        assert_eq!(answer.project, "widgets");
        let stderr = serving.kill();
        assert!(
            stderr.contains(&format!(
                "serving the development RunnerService on http://{runner}"
            )),
            "{stderr}"
        );
        assert_eq!(bound_lines(&stderr).len(), 3, "{stderr}");
    }

    /// Waits within [`READY_WITHIN`] until some session of `client`'s database waits for the job
    /// queue's lock, or until none does, as `waiting` says.
    async fn wait_for_lock_waiter(client: &tokio_postgres::Client, waiting: bool) {
        let started = Instant::now();
        loop {
            let found: bool = client
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' \
                     AND NOT granted AND objsubid = 1 \
                     AND ((classid::bigint << 32) | objid::bigint) = $1 \
                     AND database = (SELECT oid FROM pg_database \
                     WHERE datname = current_database()))",
                    &[&JOB_QUEUE_LOCK_KEY],
                )
                .await
                .expect("the test database answers")
                .get(0);
            if found == waiting {
                return;
            }
            assert!(
                started.elapsed() < READY_WITHIN,
                "a waiter for the lock is {found}, not {waiting}, after {READY_WITHIN:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[tokio::test]
    async fn serve_writes_a_lock_wait_line_only_for_a_long_wait() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;
        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        // The executor plans its `prune_attempts` job in a locked transaction.
        let started = Instant::now();
        loop {
            let planned: i64 = client
                .query_one(
                    "SELECT count(*) FROM mintswarm.jobs WHERE kind = 'JOB_KIND_PRUNE_ATTEMPTS'",
                    &[],
                )
                .await
                .expect("the test database answers")
                .get(0);
            if planned > 0 {
                break;
            }
            if started.elapsed() >= READY_WITHIN {
                let stderr = serving.kill();
                panic!("no prune_attempts job within {READY_WITHIN:?}; stderr:\n{stderr}");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // The executor takes on the notification and waits for the lock held here.
        client
            .execute("SELECT pg_advisory_lock($1)", &[&JOB_QUEUE_LOCK_KEY])
            .await
            .expect("the lock is granted");
        client
            .batch_execute("NOTIFY msw_jobs")
            .await
            .expect("the test database answers");
        wait_for_lock_waiter(&client, true).await;
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        client
            .execute("SELECT pg_advisory_unlock($1)", &[&JOB_QUEUE_LOCK_KEY])
            .await
            .expect("the lock is released");
        wait_for_lock_waiter(&client, false).await;
        // The writer task writes the line after the transaction hands its wait over.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let stderr = serving.kill();
        let waits: Vec<serde_json::Value> = stderr
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|line| line["job_queue"] == "lock_wait")
            .collect();
        assert!(!waits.is_empty(), "{stderr}");
        assert!(
            waits
                .iter()
                .all(|line| line["wait_ms"].as_u64().is_some_and(|ms| ms >= 1_000)),
            "{stderr}"
        );
    }

    /// The JSON lines of `stderr`.
    fn json_lines(stderr: &str) -> Vec<serde_json::Value> {
        stderr
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .collect()
    }

    /// The `development_runner` line of `serve`: its runner settings for the project `widgets`
    /// on `runner`.
    fn development_runner(runner: SocketAddr) -> String {
        format!("development_runner:\n  listen: {runner}\n  project_id: widgets\n")
    }

    #[tokio::test]
    async fn serve_with_a_project_starts_with_the_keeper_entry_apps_names() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let mut serving = spawn_serve(&db, &dir, listen, api, "").await;
        wait_ready(&mut serving, listen).await;
        assert_eq!(status(listen, "/readyz").await, Some(200));
        let stderr = serving.kill();
        assert!(stderr.contains("listening on http://"), "{stderr}");
    }

    #[tokio::test]
    async fn serve_listens_on_any_address() {
        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let any_port = || {
            let listener = std::net::TcpListener::bind("0.0.0.0:0").expect("a free port");
            listener.local_addr().expect("bound").port()
        };
        let (listen, api, runner) = (any_port(), any_port(), any_port());
        load_keys(&db, &[keeper_key(), bee_key()]).await;
        let mut serving = spawn_serve_with(
            &db,
            &dir,
            SocketAddr::from(([0, 0, 0, 0], listen)),
            SocketAddr::from(([0, 0, 0, 0], api)),
            &super::support::apps_yaml(true),
            &format!(
                "installation:\n  public_origin: https://plane.example.test\n{}",
                development_runner(SocketAddr::from(([0, 0, 0, 0], runner)))
            ),
        );
        wait_ready(&mut serving, SocketAddr::from(([127, 0, 0, 1], listen))).await;
        for port in [listen, api, runner] {
            assert!(
                TcpStream::connect(("127.0.0.1", port)).await.is_ok(),
                "something listens on {port}"
            );
        }
        let stderr = serving.kill();
        for line in [
            format!("listening on http://0.0.0.0:{listen}"),
            format!("serving the API on http://0.0.0.0:{api}"),
            format!("serving the development RunnerService on http://0.0.0.0:{runner}"),
        ] {
            assert!(stderr.contains(&line), "{line}: {stderr}");
        }
    }

    #[tokio::test]
    async fn serve_with_a_project_refuses_to_start_without_a_usable_keeper_entry() {
        let pem: &[u8] = super::support::private_key();
        let cases: [(&str, &str, Vec<Entry>); 3] = [
            ("no version", SECRET_STORE_KEY, Vec::new()),
            (
                "a value that is not PEM",
                SECRET_STORE_KEY,
                vec![(super::support::KEEPER_ENTRY, MARKER)],
            ),
            (
                "an entry under another store key",
                OTHER_STORE_KEY,
                vec![(super::support::KEEPER_ENTRY, pem)],
            ),
        ];
        for (case, store_key, entries) in cases {
            let db = pg::database().await.expect("a test database");
            let dir = tempfile::TempDir::new().expect("a temporary directory");
            let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
            let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
            load_keys_under(&db, store_key, &entries).await;
            let mut serving = spawn_serve_with(
                &db,
                &dir,
                listen,
                api,
                &super::support::apps_yaml(false),
                "",
            );
            let (status, stderr) = serving.exit().await;
            assert_eq!(status.code(), Some(1), "{case}: {stderr}");
            let (warnings, rest) = super::support::split_warnings(&stderr);
            assert!(warnings.is_empty(), "{case}: {stderr}");
            assert_eq!(rest.len(), 1, "{case}: {stderr}");
            assert!(
                rest[0].starts_with("mintswarm-server serve: ")
                    && rest[0].contains("so serve needs the keeper App")
                    && rest[0].contains(super::support::KEEPER_ENTRY)
                    && rest[0].contains("apps.keeper"),
                "{case}: {stderr}"
            );
            assert!(!stderr.contains("listening on"), "{case}: {stderr}");
            assert!(
                !stderr.contains(std::str::from_utf8(MARKER).expect("UTF-8")),
                "{case}: {stderr}"
            );
            assert!(
                TcpStream::connect(listen).await.is_err(),
                "{case}: nothing listens on {listen}"
            );
        }
    }

    #[tokio::test]
    async fn serve_with_development_runner_and_no_usable_bee_entry_starts_and_reports_tokens_unavailable()
     {
        let cases: [(&str, bool, Vec<Entry>); 3] = [
            ("apps.bee absent", false, vec![keeper_key()]),
            ("a bee entry with no version", true, vec![keeper_key()]),
            (
                "a value that is not PEM beside a good keeper key",
                true,
                vec![keeper_key(), (super::support::BEE_ENTRY, MARKER)],
            ),
        ];
        for (case, bee, entries) in cases {
            let db = pg::database().await.expect("a test database");
            let dir = tempfile::TempDir::new().expect("a temporary directory");
            let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
            let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
            let runner = SocketAddr::from(([127, 0, 0, 1], free_port()));
            load_keys(&db, &entries).await;
            let mut serving = spawn_serve_with(
                &db,
                &dir,
                listen,
                api,
                &super::support::apps_yaml(bee),
                &development_runner(runner),
            );
            wait_ready(&mut serving, listen).await;
            assert!(
                TcpStream::connect(runner).await.is_ok(),
                "{case}: the runner listener is bound"
            );
            let stderr = serving.kill();
            let unavailable: Vec<serde_json::Value> = json_lines(&stderr)
                .into_iter()
                .filter(|line| line["development_runner"] == "tokens_unavailable")
                .collect();
            assert_eq!(unavailable.len(), 1, "{case}: {stderr}");
            assert!(
                unavailable[0]["error"]
                    .as_str()
                    .is_some_and(|error| error.contains("apps.bee")),
                "{case}: {stderr}"
            );
            assert!(
                !stderr.contains(std::str::from_utf8(MARKER).expect("UTF-8")),
                "{case}: {stderr}"
            );
        }
    }

    /// Every row of every table in `db`'s own schemas as JSON text, one row a line, with each
    /// `bytea` column rendered as text (`encode(.., 'escape')`), so that bytes such as a PEM key
    /// in an event payload, a job-log body or a blob show as themselves, and with
    /// `secret_versions` read without its `ciphertext`.
    async fn every_row(client: &tokio_postgres::Client) -> String {
        let tables = client
            .query(
                "SELECT table_schema, table_name FROM information_schema.tables \
                 WHERE table_type = 'BASE TABLE' \
                 AND table_schema NOT IN ('pg_catalog', 'information_schema') \
                 ORDER BY 1, 2",
                &[],
            )
            .await
            .expect("the tables are listed");
        let mut text = String::new();
        let mut scanned_secrets = false;
        for table in &tables {
            let (schema, name): (String, String) = (table.get(0), table.get(1));
            let secrets = schema == "mintswarm" && name == "secret_versions";
            scanned_secrets |= secrets;
            let columns = client
                .query(
                    "SELECT column_name, data_type FROM information_schema.columns \
                     WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
                    &[&schema, &name],
                )
                .await
                .expect("the columns are listed");
            let select: Vec<String> = columns
                .iter()
                .filter_map(|column| {
                    let (column, kind): (String, String) = (column.get(0), column.get(1));
                    if secrets && column == "ciphertext" {
                        return None;
                    }
                    let quoted = format!("\"{}\"", column.replace('"', "\"\""));
                    Some(if kind == "bytea" {
                        format!("encode({quoted}, 'escape') AS {quoted}")
                    } else {
                        quoted
                    })
                })
                .collect();
            if select.is_empty() {
                continue;
            }
            let query = format!(
                "SELECT row_to_json(t)::text FROM (SELECT {} FROM \"{schema}\".\"{name}\") t",
                select.join(", ")
            );
            let rows = client
                .query(&query, &[])
                .await
                .unwrap_or_else(|error| panic!("{schema}.{name} reads: {error}"));
            for row in rows {
                text.push_str(&row.get::<_, String>(0));
                text.push('\n');
            }
        }
        assert!(scanned_secrets, "the secret_versions table is scanned");
        text
    }

    #[tokio::test]
    async fn the_row_scan_shows_a_key_in_a_bytea_column() {
        use super::support::{pem_body, private_key, windows};

        let db = pg::database().await.expect("a test database");
        load_keys(&db, &[keeper_key()]).await;
        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        let rows = every_row(&client).await;
        let needles = windows(&pem_body(private_key()));
        assert!(
            !needles.iter().any(|needle| rows.contains(needle.as_str())),
            "the ciphertext is left out"
        );
        client
            .batch_execute("CREATE TABLE public.leak_probe (payload bytea)")
            .await
            .expect("the probe table is made");
        client
            .execute(
                "INSERT INTO public.leak_probe (payload) VALUES ($1)",
                &[&private_key()],
            )
            .await
            .expect("the probe row is written");
        let rows = every_row(&client).await;
        assert!(
            needles.iter().any(|needle| rows.contains(needle.as_str())),
            "a key in a bytea column is seen"
        );
    }

    #[tokio::test]
    async fn no_key_bytes_leave_the_secret_store() {
        use super::support::{assert_no_leak, pem_body, private_key, windows};
        use mintswarm_proto::runner::v1::RegisterRequest;
        use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
        use tonic::transport::Endpoint;

        let db = pg::database().await.expect("a test database");
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let listen = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let api = SocketAddr::from(([127, 0, 0, 1], free_port()));
        let runner = SocketAddr::from(([127, 0, 0, 1], free_port()));
        load_keys(&db, &[keeper_key(), bee_key()]).await;
        let mut serving = spawn_serve_with(
            &db,
            &dir,
            listen,
            api,
            &super::support::apps_yaml(true),
            &development_runner(runner),
        );
        wait_ready(&mut serving, listen).await;
        let channel = Endpoint::from_shared(format!("http://{runner}"))
            .expect("a URL")
            .connect()
            .await
            .expect("the development RunnerService accepts connections");
        RunnerServiceClient::new(channel)
            .register(RegisterRequest::default())
            .await
            .expect("an empty Register is answered");
        let stderr = serving.kill();
        assert!(!stderr.contains("tokens_unavailable"), "{stderr}");

        let (client, connection) = db.config().connect(NoTls).await.expect("a connection");
        tokio::spawn(connection);
        let rows = every_row(&client).await;
        let needles = windows(&pem_body(private_key()));
        assert_no_leak("the tables", &rows, &needles);
        assert_no_leak("stderr", &stderr, &needles);
    }

    /// The settings of [`super::widgets_config`] with the oidc providers `providers`, each of
    /// issuer `http://127.0.0.1:9`, which no test reaches.
    fn oidc_config(providers: &[(&str, Option<&str>)]) -> mintswarm_config::PlaneConfig {
        let entries: String = providers
            .iter()
            .map(|(id, secret)| {
                let secret = secret.map_or_else(String::new, |secret| {
                    format!("    client_secret: {secret}\n")
                });
                format!(
                    "  {id}:\n    kind: oidc\n    issuer: http://127.0.0.1:9\n    client_id: mintswarm\n{secret}    admission:\n      claims:\n        groups: [staff]\n"
                )
            })
            .collect();
        super::widgets_config(&format!("providers:\n{entries}"))
    }

    /// The providers `AuthService` lists when `serve`'s [`oidc_login`] builds its oidc
    /// providers from `config`, over a test database holding the store entries `entries`.
    async fn listed_providers(
        config: &mintswarm_config::PlaneConfig,
        entries: &[Entry],
    ) -> Vec<(String, i32)> {
        use mintswarm_config::{KeySource, Secret, SecretStoreSettings};
        use mintswarm_core::auth_service::{AuthServiceImpl, system_clock};
        use mintswarm_core::ext::PgSecretStore;
        use mintswarm_proto::auth::v1::ListProvidersRequest;
        use mintswarm_proto::auth::v1::auth_service_server::AuthService as _;
        use mintswarm_server::serve::oidc_login;

        let db = pg::database().await.expect("a test database");
        load_keys(&db, entries).await;
        let store = PgSecretStore::open(
            &SecretStoreSettings {
                key: KeySource::Given(Secret::new(SECRET_STORE_KEY)),
            },
            &mintswarm_github::Tools::default(),
            Err(mintswarm_github::KeyStoreError::NoHome),
        )
        .await
        .expect("a given key opens the store");
        let queue =
            mintswarm_core::plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
                .expect("the pool settings are valid")
                .await;
        let login = oidc_login(config, &store, &queue)
            .await
            .expect("the settings hold an oidc provider");
        AuthServiceImpl::serving_oidc(
            queue.pool().clone(),
            &config.providers,
            None,
            login,
            system_clock(),
        )
        .list_providers(tonic::Request::new(ListProvidersRequest {}))
        .await
        .expect("the providers list")
        .into_inner()
        .providers
        .into_iter()
        .map(|provider| (provider.id, provider.kind))
        .collect()
    }

    #[tokio::test]
    async fn an_oidc_provider_without_its_client_secret_entry_is_not_served() {
        use mintswarm_proto::auth::v1::ProviderKind;

        let config = oidc_config(&[
            ("kept", Some("oidc-kept")),
            ("missing", Some("oidc-missing")),
            ("empty", Some("oidc-empty")),
        ]);
        let listed =
            listed_providers(&config, &[("oidc-kept", b"a-secret"), ("oidc-empty", b"")]).await;
        assert_eq!(listed, [("kept".to_owned(), ProviderKind::Oidc as i32)]);
    }

    #[tokio::test]
    async fn a_public_oidc_client_is_served() {
        use mintswarm_proto::auth::v1::ProviderKind;

        let config = oidc_config(&[("sso", None)]);
        let listed = listed_providers(&config, &[]).await;
        assert_eq!(listed, [("sso".to_owned(), ProviderKind::Oidc as i32)]);
    }
}
