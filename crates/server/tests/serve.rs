//! Drives the health routes of `serve` in-process, its refusal of a listen address that is
//! not loopback, and its watch: `serve::routes` served by axum and `serve::host` over a
//! `MemoryWatchLog` or a scripted store, each on its own loopback socket, with a gRPC client.

use std::future::IntoFuture;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::{Host, ProjectEntry, load_plane_config};
use mintswarm_core::plane::Readiness;
use mintswarm_core::watch::{
    AppendOutcome, BEE_CONFIG_VAR, Cursor, Filter, KEEPER_CONFIG_VAR, MemoryWatchLog, Page,
    ProjectAdmission, ProjectSenders, Pruned, Retention, SenderClasses, Senders, StoreFailure,
    WEBHOOK_KIND, WatchLog,
};
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{AppConfig, KeyStoreEnv};
use mintswarm_proto::watch::v1::ActorClass;
use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
use mintswarm_proto::watch::v1::{
    GetServerInfoRequest, StartAt, SubscribeRequest, SubscribeResponse, WatchEvent, WatchFilter,
    subscribe_request, subscribe_response,
};
use mintswarm_server::serve::{
    Lost, Report, ServeError, ServeSettings, check_listen, host, host_when_open, router, routes,
    run, spawn_trust,
};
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

#[test]
fn only_loopback_addresses_are_accepted() {
    for addr in ["0.0.0.0:0", "[::]:0", "203.0.113.1:0"] {
        let addr: SocketAddr = addr.parse().expect("an address");
        assert!(
            matches!(check_listen(addr), Err(ServeError::NoAuthProvider)),
            "{addr} is refused"
        );
    }
    for addr in ["127.0.0.1:0", "[::1]:0"] {
        let addr: SocketAddr = addr.parse().expect("an address");
        assert!(check_listen(addr).is_ok(), "{addr} is accepted");
    }
}

#[tokio::test]
async fn run_refuses_a_non_loopback_address_before_connecting() {
    let config = load_plane_config(
        "listen: 0.0.0.0:0\ndatabase:\n  url: postgres://127.0.0.1:1/mintswarm\n",
        |_| None,
    )
    .expect("the settings load");
    let settings = ServeSettings {
        watch_listen: "127.0.0.1:0".parse().expect("an address"),
        retention: retention(),
        secret: SecretSource::Env {
            var: "MSW_TEST_UNSET_SECRET".to_owned(),
        },
        limits: Limits::default(),
        self_logins: Vec::new(),
    };
    let result = run(config, settings, std::future::pending()).await;
    assert!(
        matches!(result, Err(ServeError::NoAuthProvider)),
        "{result:?}"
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
    let (receiver, deliveries) = Receiver::channel(secret(), limits);
    let webhook_listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let watch_listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a port");
    let webhook = webhook_listener.local_addr().expect("bound");
    let watch = watch_listener.local_addr().expect("bound");
    let (_readiness, readiness) = watch::channel(Readiness::default());
    tokio::spawn(axum::serve(webhook_listener, routes(readiness, receiver.clone())).into_future());
    let reports = Reports::default();
    let host = tokio::spawn(host(
        store,
        ProjectSenders::new(Senders::default()),
        deliveries,
        watch_listener,
        retention(),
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
    let mut client = client(addr).await.expect("the watch listener accepts");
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
    let mut watch = client(plane.watch)
        .await
        .expect("the watch listener accepts");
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
        ProjectSenders::new(Senders::default()),
        deliveries,
        listener,
        retention(),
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

/// An App config with `app_id` and `slug`, its key in the file store.
fn app_config(app_id: u64, slug: &str) -> String {
    format!(
        r#"{{"app_id": {app_id}, "slug": "{slug}", "client_id": "Iv1{slug}", "keychain_service": "{slug}", "key_store": "file"}}"#
    )
}

fn project(id: &str) -> ProjectEntry {
    ProjectEntry {
        project_id: ProjectId(id.to_owned()),
        repo: format!("acme/{id}"),
        host: Host::Github,
        installation_id: 1,
        weight: 1,
        work_branch: BranchName("trunk".to_owned()),
    }
}

/// A loopback API base whose port was bound and then closed, so nothing answers it.
fn closed_api_base() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let addr = listener.local_addr().expect("an address");
    drop(listener);
    format!("http://{addr}")
}

/// `spawn_trust` with the variables `vars`, `home` and two projects, and what it reported.
fn trust_with(
    home: &std::path::Path,
    vars: &[(&str, &std::path::Path)],
) -> (tokio::task::JoinSet<()>, ProjectSenders, Vec<Report>) {
    let vars: Vec<(String, std::ffi::OsString)> = vars
        .iter()
        .map(|(name, path)| ((*name).to_owned(), path.as_os_str().to_owned()))
        .collect();
    let senders = ProjectSenders::new(Senders::new(
        &mintswarm_config::Trust::default(),
        vec![Login("plane[bot]".to_owned())],
    ));
    let reports = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reports);
    let loops = spawn_trust(
        &closed_api_base(),
        &[project("widgets"), project("gadgets")],
        &senders,
        &ProjectAdmission::default(),
        move |name| {
            vars.iter()
                .find(|(var, _)| var == name)
                .map(|(_, value)| value.clone())
        },
        Ok(KeyStoreEnv::new(home.to_owned())),
        move |report: &Report| {
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(report.clone());
        },
    );
    let reports = reports
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    (loops, senders, reports)
}

fn unavailable(reports: &[Report]) -> usize {
    reports
        .iter()
        .filter(|report| matches!(report, Report::TrustUnavailable(_)))
        .count()
}

#[tokio::test]
async fn a_keeper_config_that_is_the_bees_is_refused_and_every_project_stays_self_only() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let home = dir.path();
    let bee = home.join("bee.json");
    std::fs::write(&bee, app_config(1, "acme-bee")).expect("the bee config is written");
    let same_slug = home.join("keeper.json");
    std::fs::write(&same_slug, app_config(1, "acme-bee")).expect("the keeper config is written");
    let absent = home.join("absent.json");
    let cases: [(&str, Vec<(&str, &std::path::Path)>); 3] = [
        (
            "the bee's path",
            vec![(KEEPER_CONFIG_VAR, &bee), (BEE_CONFIG_VAR, &bee)],
        ),
        (
            "the bee's slug",
            vec![(KEEPER_CONFIG_VAR, &same_slug), (BEE_CONFIG_VAR, &bee)],
        ),
        ("an absent config", vec![(KEEPER_CONFIG_VAR, &absent)]),
    ];
    for (case, vars) in cases {
        let (loops, senders, reports) = trust_with(home, &vars);
        assert_eq!(unavailable(&reports), 1, "{case}: {reports:?}");
        assert_eq!(reports.len(), 1, "{case}: {reports:?}");
        assert!(loops.is_empty(), "{case}");
        assert_eq!(
            senders.class_of("acme/widgets", "maintainer", false),
            ActorClass::Person,
            "{case}"
        );
        assert_eq!(
            senders.class_of("acme/widgets", "plane[bot]", true),
            ActorClass::Self_,
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_keeper_config_of_its_own_starts_one_loop_per_project() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let home = dir.path();
    let bee = AppConfig::default_path(home);
    std::fs::create_dir_all(bee.parent().expect("a parent")).expect("the directory is made");
    std::fs::write(&bee, app_config(1, "acme-bee")).expect("the bee config is written");
    let keeper = AppConfig::keeper_path(home);
    std::fs::write(&keeper, app_config(2, "acme-keeper")).expect("the keeper config is written");
    let (mut loops, _senders, reports) = trust_with(home, &[]);
    assert_eq!(unavailable(&reports), 0, "{reports:?}");
    assert_eq!(loops.len(), 2);
    loops.abort_all();
    while loops.join_next().await.is_some() {}
}
