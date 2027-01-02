//! The relaxed development `RunnerService` on a loopback port, driven through a tonic client as
//! the runner daemon drives it: the empty `Register`, the default `Authenticate` and the
//! headerless `Connect`, each answer passing the runner's receive check; and the credential
//! handler's grants and refusals, minted through a real `TokenClient` against a scripted
//! GitHub on loopback, with no token in any captured span or event; and a `HeadPushed` recorded
//! in the head shapes store, or answered not recorded for an unknown repo key or a failed write;
//! and a `Telemetry` stored as one sample of the stream's `dev-` runner, a failed write leaving
//! the stream open; and a `MemoryAssessed` answered not recorded, with nothing written.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use mintswarm_core::app_keys::AppKeyError;
use mintswarm_core::keeper::shape::{
    HeadShape, HeadShapes, HeadShapesError, MemoryHeadShapes, ShapesFuture,
};
use mintswarm_core::mint::MintError;
use mintswarm_core::runner_service::{
    BeeTokens, DEVELOPMENT_AUDIENCE, DevelopmentRunnerService, serve_grpc, stopped,
};
use mintswarm_core::telemetry_sink::{
    MemoryTelemetrySink, RunnerSample, SinkFuture, StoredSample, TelemetrySink, TelemetrySinkError,
};
use mintswarm_core::testing::project::{parts, repo_key};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::hosting::{GitHost, Host};
use mintswarm_domain::ids::{InstallationId, RepoKey, RevId};
use mintswarm_domain::project::{
    AppRole, Installation, ProjectParts, ProjectRecord, ProjectRecordError,
};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{Clock, KeyStoreError, RetryPolicy, SecretBytes, TokenClient};
use mintswarm_proto::check::Receive;
use mintswarm_proto::otlp;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::{
    AuthenticateRequest, AuthenticateResponse, Claim, ConnectRequest, ConnectResponse,
    CredentialDenialReason, CredentialFence, CredentialRequest, CredentialTarget, FetchBinding,
    Goodbye, GoodbyeReason, HeadPushed, Heartbeat, Hello, HelloAccepted, LoadSummary, LocationRole,
    LocationTarget, MemoryApprovalMode, MemoryAssessed, MemoryAssessmentOutcome, MemoryChange,
    MemoryChangeKind, MemoryProvenance, MemoryStoreTarget, OpenPullRequestBinding, ProjectLocation,
    PushBinding, RegisterRequest, RegisterResponse, RunnerMode, RunnerState, StatBlobsRequest,
    Telemetry, claim_result, connect_request, connect_response, credential_request,
    credential_response, credential_target, hello_ack, memory_provenance,
};
use mintswarm_proto::test_fixtures::metrics_export;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tonic::Code;
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::{Channel, Endpoint};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

const PROJECT: &str = "widgets";
const CODE: &str = "acme/widgets";
const STORE: &str = "acme/memories";
const BEE: i64 = 4242;
const KEEPER: i64 = 4343;
const SIGN_IN: i64 = 4444;
const DEFINITIONS: &str = "acme/definitions";
const SETTINGS: &str = "acme/settings";
const LOCATIONS_BEE: i64 = 4646;
const EXPIRES_AT: &str = "2027-01-15T09:00:00Z";
const NOW: u64 = 1_800_000_000;
const WAIT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// A capturing subscriber.

/// Every span and event, at every level: one line each, and each span's fields by its name.
#[derive(Clone, Default)]
struct Capture {
    lines: Arc<Mutex<Vec<String>>>,
    /// Each span's name and the names of the fields it recorded, by its id.
    spans: Arc<Mutex<Vec<SpanFields>>>,
}

/// A span's name and the names of the fields it recorded.
type SpanFields = (String, Vec<String>);

impl Capture {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// The field names each span named `name` recorded, one list per span.
    fn span_fields(&self, name: &str) -> Vec<Vec<String>> {
        self.spans
            .lock()
            .unwrap()
            .iter()
            .filter(|(span, _)| span == name)
            .map(|(_, fields)| fields.clone())
            .collect()
    }
}

/// A line of `name=value` pairs, and the names of its non-empty fields.
#[derive(Default)]
struct Line {
    text: String,
    names: Vec<String>,
}

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.text.push_str(&format!(" {}={value:?}", field.name()));
        self.names.push(field.name().to_owned());
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.text.push_str(&format!(" {}={value}", field.name()));
        self.names.push(field.name().to_owned());
    }
}

impl Subscriber for Capture {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut line = Line::default();
        span.record(&mut line);
        let name = span.metadata().name().to_owned();
        self.lines
            .lock()
            .unwrap()
            .push(format!("span {name}{}", line.text));
        let mut spans = self.spans.lock().unwrap();
        spans.push((name, line.names));
        Id::from_u64(spans.len() as u64)
    }

    fn record(&self, id: &Id, values: &Record<'_>) {
        let mut line = Line::default();
        values.record(&mut line);
        self.lines
            .lock()
            .unwrap()
            .push(format!("record{}", line.text));
        let index = usize::try_from(id.into_u64()).unwrap() - 1;
        if let Some((_, fields)) = self.spans.lock().unwrap().get_mut(index) {
            fields.extend(line.names);
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut line = Line::default();
        event.record(&mut line);
        self.lines.lock().unwrap().push(format!(
            "event {} {}{}",
            event.metadata().level(),
            event.metadata().target(),
            line.text
        ));
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

/// The capturing subscriber, installed as the global default before any test here logs.
fn capture() -> &'static Capture {
    static CAPTURE: OnceLock<Capture> = OnceLock::new();
    CAPTURE.get_or_init(|| {
        let capture = Capture::default();
        tracing::subscriber::set_global_default(capture.clone())
            .expect("no other subscriber is installed in this test binary");
        capture
    })
}

// ---------------------------------------------------------------------------------------------
// The record, the scripted GitHub and the running service.

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("development-runner")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).expect("the key directory is created");
        let path = dir.join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out"])
            .arg(&path)
            .arg("2048")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key, and is missing");
        assert!(status.success(), "openssl genrsa failed");
        let key = std::fs::read(&path).expect("the private key reads");
        let _ = std::fs::remove_dir_all(&dir);
        key
    })
}

fn installation(id: i64, role: AppRole) -> Installation {
    Installation {
        host: Host::Github,
        id: InstallationId(id),
        account: Login("acme".to_owned()),
        role,
    }
}

/// The project's parts: one code repository, a memory store on its own repository whose
/// installation is `store_installation`, and a bee, a keeper and a sign-in installation.
fn project_parts(store_installation: Option<i64>) -> ProjectParts {
    let mut parts = parts(PROJECT, &[(CODE, "main")], CODE);
    parts.installations = vec![
        installation(BEE, AppRole::Bee),
        installation(KEEPER, AppRole::Keeper),
        installation(SIGN_IN, AppRole::SignIn),
    ];
    parts.memories.repository = STORE.to_owned();
    parts.memories.installation_id = store_installation.map(InstallationId);
    parts
}

fn project(store_installation: Option<i64>) -> ProjectRecord {
    ProjectRecord::new(project_parts(store_installation)).expect("a valid project record")
}

/// [`project`] with the bee's memory store, and its code repository naming the installation
/// `code_installation`.
fn project_with_code(code_installation: i64) -> ProjectRecord {
    let mut parts = project_parts(Some(BEE));
    parts.repositories[0].installation_id = Some(InstallationId(code_installation));
    ProjectRecord::new(parts).expect("a valid project record")
}

/// [`project_parts`] with the bee's memory store, and the definitions and settings locations
/// each on its own repository, neither of them a code repository, both naming the installation
/// `location_installation`. A second bee installation, [`LOCATIONS_BEE`], is on its own
/// account, since one account holds one bee.
fn project_with_locations(location_installation: Option<i64>) -> ProjectRecord {
    let mut parts = project_parts(Some(BEE));
    parts.installations.push(Installation {
        account: Login("acme-locations".to_owned()),
        ..installation(LOCATIONS_BEE, AppRole::Bee)
    });
    parts.definitions.repository = DEFINITIONS.to_owned();
    parts.definitions.installation_id = location_installation.map(InstallationId);
    let settings = parts
        .settings
        .as_mut()
        .expect("the parts name a settings location");
    settings.repository = SETTINGS.to_owned();
    settings.installation_id = location_installation.map(InstallationId);
    ProjectRecord::new(parts).expect("a valid project record")
}

/// A bee token client on the scripted GitHub `github`, one attempt per request.
fn bee_client(github: &Responder) -> TokenClient {
    TokenClient::with_app_key(
        github.base.clone(),
        1,
        SecretBytes::new(private_key().to_vec()),
        Clock::from_fn(|| NOW),
        mintswarm_github::Sources::from_records([]),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    })
}

/// The bee tokens of [`bee_client`].
fn ready(github: &Responder) -> BeeTokens {
    BeeTokens::Ready(Box::new(bee_client(github)))
}

/// Scripts one access_tokens reply for `token` on the memory store's repository, granting
/// `permission` and `metadata: read`.
fn script_grant(github: &Responder, token: &str, permission: (&str, &str)) {
    script_grant_on(github, STORE, token, permission);
}

/// [`script_grant`] on the repository `repository`.
fn script_grant_on(github: &Responder, repository: &str, token: &str, permission: (&str, &str)) {
    let (name, level) = permission;
    github.reply(
        201,
        format!(
            r#"{{"token": "{token}", "expires_at": "{EXPIRES_AT}",
                "repositories": [{{"full_name": "{repository}"}}],
                "permissions": {{"{name}": "{level}", "metadata": "read"}}}}"#
        ),
    );
}

/// A running service and its client; the service stops when this is dropped.
struct Running {
    client: RunnerServiceClient<Channel>,
    /// The service's stop signal.
    stop: watch::Sender<bool>,
    /// The server's task.
    served: JoinHandle<Result<(), tonic::transport::Error>>,
    /// The head shapes the service records.
    shapes: MemoryHeadShapes,
    /// The telemetry samples the service stores.
    samples: MemoryTelemetrySink,
}

async fn start(record: ProjectRecord, tokens: BeeTokens) -> Running {
    start_on(record, &GitHost::default(), tokens).await
}

/// [`start`], with the remotes on the git host `git`.
async fn start_on(record: ProjectRecord, git: &GitHost, tokens: BeeTokens) -> Running {
    let shapes = MemoryHeadShapes::new();
    let samples = MemoryTelemetrySink::new();
    start_with(
        record,
        git,
        tokens,
        Arc::new(shapes.clone()),
        shapes,
        Arc::new(samples.clone()),
        samples,
    )
    .await
}

/// [`start_on`] recording head shapes in `store` and storing telemetry in `sink`; `shapes` and
/// `samples` are what [`Running::shapes`] and [`Running::samples`] hold.
async fn start_with(
    record: ProjectRecord,
    git: &GitHost,
    tokens: BeeTokens,
    store: Arc<dyn HeadShapes>,
    shapes: MemoryHeadShapes,
    sink: Arc<dyn TelemetrySink>,
    samples: MemoryTelemetrySink,
) -> Running {
    capture();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let (stop, stop_rx) = watch::channel(false);
    let service = DevelopmentRunnerService::new(record, git, tokens, store, sink, stop_rx.clone());
    let served = tokio::spawn(serve_grpc(listener, service, stopped(stop_rx)));
    let channel = Endpoint::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect()
        .await
        .unwrap();
    Running {
        client: RunnerServiceClient::new(channel),
        stop,
        served,
        shapes,
        samples,
    }
}

/// A headerless `Connect` stream: its sender and its responses.
struct Stream {
    out: mpsc::UnboundedSender<ConnectRequest>,
    inbound: tonic::Streaming<ConnectResponse>,
}

impl Stream {
    async fn open(running: &mut Running) -> Self {
        let (out, requests) = mpsc::unbounded_channel();
        let inbound = running
            .client
            .connect(UnboundedReceiverStream::new(requests))
            .await
            .expect("a headerless Connect is accepted")
            .into_inner();
        Self { out, inbound }
    }

    fn send(&self, body: connect_request::Body) {
        self.out
            .send(ConnectRequest { body: Some(body) })
            .expect("the stream is open");
    }

    /// The next response, checked as the runner checks it.
    async fn next(&mut self) -> connect_response::Body {
        let response = tokio::time::timeout(WAIT, self.inbound.message())
            .await
            .expect("the plane answers in time")
            .expect("the stream does not fail")
            .expect("the stream does not end");
        response
            .receive()
            .expect("the answer passes the runner's receive check")
            .body
            .expect("the answer has a body")
    }

    /// Opens a stream and sends the daemon's observer `Hello`, which is accepted.
    async fn accepted(running: &mut Running) -> Self {
        let mut stream = Self::open(running).await;
        stream.send(connect_request::Body::Hello(hello()));
        match stream.next().await {
            connect_response::Body::HelloAck(ack) => {
                assert!(matches!(ack.result, Some(hello_ack::Result::Accepted(_))));
            }
            other => panic!("not a HelloAck: {other:?}"),
        }
        stream
    }
}

/// The observer `Hello` the runner daemon opens every stream with.
fn hello() -> Hello {
    Hello {
        runner_version: "0.1.0".to_owned(),
        protocol_minor: 0,
        outbox_epoch: "epoch-1".to_owned(),
        mode: RunnerMode::Observer.into(),
        workers_total: 1,
        host: "localhost".to_owned(),
        os: "macos".to_owned(),
        arch: "aarch64".to_owned(),
        ..Hello::default()
    }
}

/// The periodic `Heartbeat` the runner daemon sends: online, its one worker free.
fn heartbeat() -> Heartbeat {
    Heartbeat {
        state: RunnerState::Online.into(),
        workers_free: 1,
        workers_total: 1,
        load: Some(LoadSummary::default()),
        capabilities_digest: "0".repeat(64),
        ..Heartbeat::default()
    }
}

fn memory_store() -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::MemoryStore(MemoryStoreTarget {})),
    }
}

fn repo_target(key: &str) -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::RepoKey(key.to_owned())),
    }
}

/// The project's location of `role`.
fn location_target(role: LocationRole) -> CredentialTarget {
    CredentialTarget {
        place: Some(credential_target::Place::Location(LocationTarget {
            role: role.into(),
        })),
    }
}

/// Both location roles, each with the repository name its location is on in
/// [`project_with_locations`].
const LOCATIONS: [(LocationRole, &str); 2] = [
    (LocationRole::Definitions, "definitions"),
    (LocationRole::Settings, "settings"),
];

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn fetch() -> credential_request::Binding {
    credential_request::Binding::Fetch(FetchBinding {})
}

fn push() -> credential_request::Binding {
    credential_request::Binding::Push(PushBinding {
        branch: "mintswarm-memories".to_owned(),
        commit: COMMIT.to_owned(),
        expected_remote_head: None,
        changes_bundle_sha256: "ab".repeat(32),
        memory_change: None,
    })
}

fn open_pull_request() -> credential_request::Binding {
    credential_request::Binding::OpenPullRequest(OpenPullRequestBinding {
        head_branch: "memory-change".to_owned(),
        base_branch: "mintswarm-memories".to_owned(),
        head_commit: COMMIT.to_owned(),
    })
}

/// Asks for a credential on `stream` and returns its answer's result.
async fn request(
    stream: &mut Stream,
    request_id: &str,
    target: CredentialTarget,
    binding: credential_request::Binding,
) -> credential_response::Result {
    stream.send(connect_request::Body::CredentialRequest(
        CredentialRequest {
            request_id: request_id.to_owned(),
            target: Some(target),
            fence: None,
            binding: Some(binding),
        },
    ));
    match stream.next().await {
        connect_response::Body::CredentialResponse(response) => {
            assert_eq!(response.request_id, request_id);
            response.result.expect("a result")
        }
        other => panic!("not a CredentialResponse: {other:?}"),
    }
}

/// The reason of a refusal, or a panic on a grant.
fn denied(result: credential_response::Result) -> CredentialDenialReason {
    match result {
        credential_response::Result::Denied(denied) => {
            CredentialDenialReason::try_from(denied.reason).expect("a known reason")
        }
        credential_response::Result::Credential(_) => panic!("granted, not refused"),
    }
}

// ---------------------------------------------------------------------------------------------
// The handshake.

#[tokio::test]
async fn an_empty_register_answers_the_projects_repositories_and_memory_store() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let first = running
        .client
        .register(RegisterRequest::default())
        .await
        .expect("an empty Register is accepted")
        .into_inner()
        .receive()
        .expect("the answer passes the runner's receive check");
    assert!(first.runner_id.starts_with("dev-"), "{}", first.runner_id);
    assert_eq!(first.project, PROJECT);
    assert_eq!(first.audience, DEVELOPMENT_AUDIENCE);
    assert!(first.default_tags.is_empty());
    assert_eq!(first.repositories.len(), 1);
    assert_eq!(first.repositories[0].repo_key, repo_key(CODE));
    assert_eq!(
        first.repositories[0].remote,
        "https://github.com/acme/widgets.git"
    );
    assert_eq!(first.repositories[0].work_branch, "main");
    let store = first.memory_store.expect("the memory store");
    assert_eq!(store.remote, "https://github.com/acme/memories.git");
    assert_eq!(store.branch, "mintswarm-memories");

    let second = running
        .client
        .register(RegisterRequest::default())
        .await
        .unwrap()
        .into_inner();
    assert_ne!(second.runner_id, first.runner_id, "each id is fresh");
}

#[tokio::test]
async fn a_configured_git_host_carries_the_remotes() {
    let git = GitHost::parse("git.example.test:8443").unwrap();
    let mut running = start_on(
        project(Some(BEE)),
        &git,
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let answer = running
        .client
        .register(RegisterRequest::default())
        .await
        .expect("an empty Register is accepted")
        .into_inner()
        .receive()
        .expect("the answer passes the runner's receive check");
    assert_eq!(
        answer.repositories[0].remote,
        "https://git.example.test:8443/acme/widgets.git"
    );
    assert_eq!(
        answer.memory_store.expect("the memory store").remote,
        "https://git.example.test:8443/acme/memories.git"
    );
    for location in [answer.definitions, answer.settings] {
        assert_eq!(
            location.expect("the location").remote,
            "https://git.example.test:8443/acme/widgets.git"
        );
    }
}

/// The checked `RegisterResponse` and `HelloAccepted` a service of `record` answers.
async fn answers(record: ProjectRecord) -> (RegisterResponse, HelloAccepted) {
    let mut running = start(
        record,
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let registered = running
        .client
        .register(RegisterRequest::default())
        .await
        .expect("an empty Register is accepted")
        .into_inner()
        .receive()
        .expect("the answer passes the runner's receive check");
    let mut stream = Stream::open(&mut running).await;
    stream.send(connect_request::Body::Hello(hello()));
    let accepted = match stream.next().await {
        connect_response::Body::HelloAck(ack) => match ack.result {
            Some(hello_ack::Result::Accepted(accepted)) => accepted,
            other => panic!("not accepted: {other:?}"),
        },
        other => panic!("not a HelloAck: {other:?}"),
    };
    (registered, accepted)
}

/// The definitions and settings locations an answer carries.
fn locations(
    definitions: Option<ProjectLocation>,
    settings: Option<ProjectLocation>,
) -> [ProjectLocation; 2] {
    [
        definitions.expect("the definitions location"),
        settings.expect("the settings location"),
    ]
}

#[tokio::test]
async fn both_answers_carry_locations_outside_the_code_repositories() {
    let (registered, accepted) = answers(project_with_locations(None)).await;
    let expected = [
        ProjectLocation {
            remote: "https://github.com/acme/definitions.git".to_owned(),
            git_ref: "main".to_owned(),
            path: ".mintswarm".to_owned(),
        },
        ProjectLocation {
            remote: "https://github.com/acme/settings.git".to_owned(),
            git_ref: "mintswarm-settings".to_owned(),
            path: String::new(),
        },
    ];
    assert_eq!(
        locations(registered.definitions, registered.settings),
        expected
    );
    assert_eq!(locations(accepted.definitions, accepted.settings), expected);
}

#[tokio::test]
async fn a_location_in_a_code_repository_is_sent_with_its_remote() {
    let (registered, accepted) = answers(project(Some(BEE))).await;
    let code = registered.repositories[0].remote.clone();
    for answer in [
        locations(registered.definitions, registered.settings),
        locations(accepted.definitions, accepted.settings),
    ] {
        for location in answer {
            assert_eq!(location.remote, code, "{location:?}");
        }
    }

    let mut parts = project_parts(Some(BEE));
    parts.definitions.repository = "Acme/Widgets".to_owned();
    let record = ProjectRecord::new(parts).expect("a valid project record");
    let (registered, accepted) = answers(record).await;
    for definitions in [registered.definitions, accepted.definitions] {
        assert_eq!(
            definitions.expect("the definitions location").remote,
            "https://github.com/acme/widgets.git"
        );
    }
}

#[tokio::test]
async fn a_default_authenticate_is_answered_by_default() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let answer = running
        .client
        .authenticate(AuthenticateRequest::default())
        .await
        .expect("a default Authenticate is accepted")
        .into_inner();
    assert_eq!(answer, AuthenticateResponse::default());
}

#[tokio::test]
async fn a_headerless_connect_hello_is_accepted_with_the_repositories_and_memory_store() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let mut stream = Stream::open(&mut running).await;
    stream.send(connect_request::Body::Hello(hello()));
    let accepted = match stream.next().await {
        connect_response::Body::HelloAck(ack) => match ack.result {
            Some(hello_ack::Result::Accepted(accepted)) => accepted,
            other => panic!("not accepted: {other:?}"),
        },
        other => panic!("not a HelloAck: {other:?}"),
    };
    assert_eq!(accepted.acked_seq, 0);
    assert_eq!(accepted.repositories.len(), 1);
    assert_eq!(accepted.repositories[0].repo_key, repo_key(CODE));
    assert_eq!(
        accepted.memory_store.expect("the memory store").remote,
        "https://github.com/acme/memories.git"
    );

    stream.send(connect_request::Body::Heartbeat(heartbeat()));
    match stream.next().await {
        connect_response::Body::HeartbeatAck(ack) => assert!(ack.leases.is_empty()),
        other => panic!("not a HeartbeatAck: {other:?}"),
    }
    stream.send(connect_request::Body::Claim(Claim {
        request_id: "c1".to_owned(),
        slots: 1,
    }));
    match stream.next().await {
        connect_response::Body::ClaimResult(result) => {
            assert_eq!(result.request_id, "c1");
            assert!(matches!(
                result.result,
                Some(claim_result::Result::NoWork(_))
            ));
        }
        other => panic!("not a ClaimResult: {other:?}"),
    }
    stream.send(connect_request::Body::Goodbye(Goodbye {
        reason: GoodbyeReason::Drained.into(),
    }));
    let end = tokio::time::timeout(WAIT, stream.inbound.message())
        .await
        .expect("the stream ends in time");
    assert!(matches!(end, Ok(None)), "{end:?}");
}

#[tokio::test]
async fn a_first_message_that_is_not_hello_ends_the_stream() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let mut stream = Stream::open(&mut running).await;
    stream.send(connect_request::Body::Heartbeat(heartbeat()));
    let status = tokio::time::timeout(WAIT, stream.inbound.message())
        .await
        .expect("the plane answers in time")
        .expect_err("the stream fails");
    assert_eq!(status.code(), Code::FailedPrecondition);
}

#[tokio::test]
async fn a_stop_ends_an_open_connect_stream_with_unavailable_and_the_server() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    running.stop.send_replace(true);
    let status = tokio::time::timeout(WAIT, stream.inbound.message())
        .await
        .expect("the stream ends in time")
        .expect_err("the stream fails");
    assert_eq!(status.code(), Code::Unavailable);
    drop(stream);
    let served = tokio::time::timeout(Duration::from_secs(2), running.served)
        .await
        .expect("the server stops within two seconds")
        .expect("the server's task does not panic");
    assert!(served.is_ok(), "{served:?}");
}

#[tokio::test]
async fn the_blob_calls_are_unimplemented() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let status = running
        .client
        .stat_blobs(StatBlobsRequest::default())
        .await
        .expect_err("StatBlobs is refused");
    assert_eq!(status.code(), Code::Unimplemented);
}

// ---------------------------------------------------------------------------------------------
// Credentials.

#[tokio::test]
async fn a_memory_store_request_is_granted_narrowed_to_each_intention() {
    let github = Responder::start().await;
    let mut running = start(project(Some(BEE)), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let cases = [
        ("fetch", fetch(), ("contents", "read")),
        ("push", push(), ("contents", "write")),
        ("open", open_pull_request(), ("pull_requests", "write")),
    ];
    for (index, (id, binding, permission)) in cases.into_iter().enumerate() {
        let token = format!("ghs_Grant{index}Value0123456789abcdef");
        script_grant(&github, &token, permission);
        let credential = match request(&mut stream, id, memory_store(), binding).await {
            credential_response::Result::Credential(credential) => credential,
            credential_response::Result::Denied(denied) => panic!("{id} refused: {denied:?}"),
        };
        assert_eq!(credential.token.expect("a token").value, token);
        assert!(credential.expires_at.is_some());
        let (name, level) = permission;
        assert_eq!(
            credential.permissions,
            [format!("{name}: {level}"), "metadata: read".to_owned()]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        );

        let requests = github.requests();
        let asked = requests.last().expect("GitHub was asked");
        assert_eq!(asked.method, "POST");
        assert_eq!(
            asked.path,
            format!("/app/installations/{BEE}/access_tokens")
        );
        let body: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"repositories": ["memories"], "permissions": {name: level}}),
            "{id}"
        );
    }
    assert_eq!(github.requests().len(), 3);
}

#[tokio::test]
async fn keeper_or_sign_in_installation_is_refused_with_policy() {
    for store_installation in [KEEPER, SIGN_IN] {
        let github = Responder::start().await;
        let mut running = start(project(Some(store_installation)), ready(&github)).await;
        let mut stream = Stream::accepted(&mut running).await;
        let result = request(&mut stream, "r1", memory_store(), fetch()).await;
        assert_eq!(
            denied(result),
            CredentialDenialReason::Policy,
            "{store_installation}"
        );
        assert!(github.requests().is_empty());
    }
}

#[tokio::test]
async fn a_known_repo_key_is_granted_narrowed_to_the_code_repository_and_each_intention() {
    let github = Responder::start().await;
    let mut running = start(project_with_code(BEE), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let key = RepoKey::new(repo_key(CODE)).unwrap();
    let cases = [
        ("fetch", fetch(), ("contents", "read")),
        ("push", push(), ("contents", "write")),
        ("open", open_pull_request(), ("pull_requests", "write")),
    ];
    for (index, (id, binding, permission)) in cases.into_iter().enumerate() {
        let token = format!("ghs_Code{index}Value0123456789abcdef");
        script_grant_on(&github, CODE, &token, permission);
        let credential = match request(&mut stream, id, repo_target(key.as_str()), binding).await {
            credential_response::Result::Credential(credential) => credential,
            credential_response::Result::Denied(denied) => panic!("{id} refused: {denied:?}"),
        };
        assert_eq!(credential.token.expect("a token").value, token);
        assert!(credential.expires_at.is_some());
        let (name, level) = permission;
        assert_eq!(
            credential.permissions,
            [format!("{name}: {level}"), "metadata: read".to_owned()]
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
        );

        let requests = github.requests();
        let asked = requests.last().expect("GitHub was asked");
        assert_eq!(asked.method, "POST");
        assert_eq!(
            asked.path,
            format!("/app/installations/{BEE}/access_tokens")
        );
        let body: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"repositories": ["widgets"], "permissions": {name: level}}),
            "{id}"
        );
    }
    assert_eq!(github.requests().len(), 3);
}

#[tokio::test]
async fn a_fenced_push_to_a_code_repository_is_minted_contents_write_without_a_bundle() {
    let github = Responder::start().await;
    let mut running = start(project_with_code(BEE), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let token = "ghs_FencedPushValue0123456789abcdef";
    script_grant_on(&github, CODE, token, ("contents", "write"));
    // The bundle names no record and the plane holds no bytes: development mode reads neither.
    stream.send(connect_request::Body::CredentialRequest(
        CredentialRequest {
            request_id: "fenced".to_owned(),
            target: Some(repo_target(&repo_key(CODE))),
            fence: Some(CredentialFence {
                job_id: "job-1".to_owned(),
                attempt_id: "attempt-1".to_owned(),
                lease_epoch: 3,
            }),
            binding: Some(push()),
        },
    ));
    let credential = match stream.next().await {
        connect_response::Body::CredentialResponse(response) => {
            assert_eq!(response.request_id, "fenced");
            match response.result.expect("a result") {
                credential_response::Result::Credential(credential) => credential,
                credential_response::Result::Denied(denied) => panic!("refused: {denied:?}"),
            }
        }
        other => panic!("not a CredentialResponse: {other:?}"),
    };
    assert_eq!(credential.token.expect("a token").value, token);
    let requests = github.requests();
    assert_eq!(requests.len(), 1, "only the bee's mint reaches GitHub");
    assert_eq!(
        requests[0].path,
        format!("/app/installations/{BEE}/access_tokens")
    );
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repositories": ["widgets"], "permissions": {"contents": "write"}})
    );
}

#[tokio::test]
async fn a_repo_key_on_a_keeper_or_sign_in_installation_is_refused_with_policy() {
    for code_installation in [KEEPER, SIGN_IN] {
        let github = Responder::start().await;
        let mut running = start(project_with_code(code_installation), ready(&github)).await;
        let mut stream = Stream::accepted(&mut running).await;
        let target = repo_target(&repo_key(CODE));
        let result = request(&mut stream, "r1", target, fetch()).await;
        assert_eq!(
            denied(result),
            CredentialDenialReason::Policy,
            "{code_installation}"
        );
        assert!(github.requests().is_empty());
    }
}

#[tokio::test]
async fn a_repo_key_without_an_installation_gives_no_installation() {
    let github = Responder::start().await;
    let mut running = start(project(Some(BEE)), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let result = request(&mut stream, "r1", repo_target(&repo_key(CODE)), fetch()).await;
    assert_eq!(denied(result), CredentialDenialReason::NoInstallation);
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_repo_key_gives_unknown_target() {
    let github = Responder::start().await;
    let mut running = start(project(Some(BEE)), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let result = request(&mut stream, "r1", repo_target("acme--gadgets"), fetch()).await;
    assert_eq!(denied(result), CredentialDenialReason::UnknownTarget);
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn a_memory_store_without_an_installation_gives_no_installation() {
    let github = Responder::start().await;
    let mut running = start(project(None), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let result = request(&mut stream, "r1", memory_store(), push()).await;
    assert_eq!(denied(result), CredentialDenialReason::NoInstallation);
    assert!(github.requests().is_empty());
}

#[tokio::test]
async fn without_a_token_client_the_answer_is_unavailable() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::from(Err(MintError::KeyEnv(KeyStoreError::NoHome))),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    let result = request(&mut stream, "r1", memory_store(), fetch()).await;
    assert_eq!(denied(result), CredentialDenialReason::Unavailable);
}

#[tokio::test]
async fn without_a_usable_bee_entry_every_target_is_answered_unavailable_naming_it() {
    let mut running = start(
        project_with_code(BEE),
        BeeTokens::from(Err(MintError::AppKey(AppKeyError::NoVersion {
            role: AppRole::Bee,
            entry: SecretRef("bee-private-key".to_owned()),
        }))),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    let key = RepoKey::new(repo_key(CODE)).unwrap();
    let targets = [
        ("code", repo_target(key.as_str())),
        ("memory", memory_store()),
    ];
    for (id, target) in targets {
        match request(&mut stream, id, target, fetch()).await {
            credential_response::Result::Denied(denied) => {
                assert_eq!(
                    CredentialDenialReason::try_from(denied.reason),
                    Ok(CredentialDenialReason::Unavailable),
                    "{id}"
                );
                assert!(
                    denied.detail.contains("bee-private-key"),
                    "{id}: {}",
                    denied.detail
                );
            }
            credential_response::Result::Credential(_) => panic!("{id} granted, not refused"),
        }
    }
}

#[tokio::test]
async fn a_host_rejection_gives_host_refused() {
    let github = Responder::start().await;
    github.reply(422, r#"{"message": "Validation Failed"}"#);
    let mut running = start(project(Some(BEE)), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let result = request(&mut stream, "r1", memory_store(), open_pull_request()).await;
    assert_eq!(denied(result), CredentialDenialReason::HostRefused);
    assert_eq!(github.requests().len(), 1);
}

#[tokio::test]
async fn a_granted_request_logs_no_token() {
    const TOKEN: &str = "ghs_L0ggedNeverSecret0123456789abcdef";
    let github = Responder::start().await;
    script_grant(&github, TOKEN, ("contents", "write"));
    let mut running = start(project(Some(BEE)), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let result = request(&mut stream, "r1", memory_store(), push()).await;
    assert!(matches!(result, credential_response::Result::Credential(_)));

    let capture = capture();
    let lines = capture.lines();
    assert!(
        lines.iter().any(|line| line.starts_with("span credential")),
        "{lines:#?}"
    );
    for line in &lines {
        assert!(!line.contains(TOKEN), "{line}");
        assert!(!line.contains("L0ggedNeverSecret"), "{line}");
    }
    // Other tests' credential spans may still be open, their outcome not yet recorded.
    let spans = capture.span_fields("credential");
    for fields in &spans {
        let mut fields = fields.clone();
        fields.sort();
        assert!(
            fields == ["intention", "outcome", "target"] || fields == ["intention", "target"],
            "{fields:?}"
        );
    }
    assert!(spans.iter().any(|fields| fields.len() == 3), "{spans:?}");
    assert!(
        lines
            .iter()
            .any(|line| line.contains("outcome=\"granted\"") || line.contains("outcome=granted")),
        "{lines:#?}"
    );
}

#[tokio::test]
async fn a_definitions_location_fetch_is_minted_contents_read_for_its_repository_only() {
    let record = project_with_locations(Some(LOCATIONS_BEE));
    for location in [DEFINITIONS, SETTINGS] {
        assert!(
            record
                .repositories()
                .iter()
                .all(|repo| repo.repository != location),
            "{location} is not a code repository"
        );
    }
    let github = Responder::start().await;
    let mut running = start(record, ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    for (index, (role, name)) in LOCATIONS.into_iter().enumerate() {
        let token = format!("ghs_Location{index}Value0123456789abcdef");
        script_grant_on(
            &github,
            &format!("acme/{name}"),
            &token,
            ("contents", "read"),
        );
        let credential = match request(&mut stream, name, location_target(role), fetch()).await {
            credential_response::Result::Credential(credential) => credential,
            credential_response::Result::Denied(denied) => panic!("{name} refused: {denied:?}"),
        };
        assert_eq!(credential.token.expect("a token").value, token);
        assert_eq!(credential.permissions, ["contents: read", "metadata: read"]);

        let requests = github.requests();
        assert_eq!(requests.len(), index + 1, "one mint per fetch");
        let asked = requests.last().expect("GitHub was asked");
        assert_eq!(asked.method, "POST");
        assert_eq!(
            asked.path,
            format!("/app/installations/{LOCATIONS_BEE}/access_tokens")
        );
        let body: serde_json::Value = serde_json::from_str(&asked.body).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"repositories": [name], "permissions": {"contents": "read"}}),
        );
        let lines = capture().lines();
        assert!(
            lines.iter().any(|line| line.starts_with("span credential")
                && line.contains(&format!("target=location:{name}"))),
            "{lines:#?}"
        );
    }
}

#[tokio::test]
async fn a_location_without_an_installation_gives_no_installation() {
    for (role, name) in LOCATIONS {
        let github = Responder::start().await;
        let mut running = start(project_with_locations(None), ready(&github)).await;
        let mut stream = Stream::accepted(&mut running).await;
        let result = request(&mut stream, "r1", location_target(role), fetch()).await;
        assert_eq!(
            denied(result),
            CredentialDenialReason::NoInstallation,
            "{name}"
        );
        assert!(github.requests().is_empty());
    }
}

#[tokio::test]
async fn a_location_on_a_keeper_or_sign_in_installation_is_refused_with_policy() {
    for installation in [KEEPER, SIGN_IN] {
        for (role, name) in LOCATIONS {
            let github = Responder::start().await;
            let record = project_with_locations(Some(installation));
            let mut running = start(record, ready(&github)).await;
            let mut stream = Stream::accepted(&mut running).await;
            let result = request(&mut stream, "r1", location_target(role), fetch()).await;
            assert_eq!(
                denied(result),
                CredentialDenialReason::Policy,
                "{name} on {installation}"
            );
            assert!(github.requests().is_empty());
        }
    }
}

#[tokio::test]
async fn a_fenced_push_to_a_location_is_minted_contents_write_without_a_bundle() {
    let github = Responder::start().await;
    let mut running = start(project_with_locations(Some(LOCATIONS_BEE)), ready(&github)).await;
    let mut stream = Stream::accepted(&mut running).await;
    let token = "ghs_LocationPushValue0123456789abcdef";
    script_grant_on(&github, DEFINITIONS, token, ("contents", "write"));
    // The bundle names no record and the plane holds no bytes: development mode reads neither.
    stream.send(connect_request::Body::CredentialRequest(
        CredentialRequest {
            request_id: "fenced".to_owned(),
            target: Some(location_target(LocationRole::Definitions)),
            fence: Some(CredentialFence {
                job_id: "job-1".to_owned(),
                attempt_id: "attempt-1".to_owned(),
                lease_epoch: 3,
            }),
            binding: Some(push()),
        },
    ));
    let credential = match stream.next().await {
        connect_response::Body::CredentialResponse(response) => {
            assert_eq!(response.request_id, "fenced");
            match response.result.expect("a result") {
                credential_response::Result::Credential(credential) => credential,
                credential_response::Result::Denied(denied) => panic!("refused: {denied:?}"),
            }
        }
        other => panic!("not a CredentialResponse: {other:?}"),
    };
    assert_eq!(credential.token.expect("a token").value, token);
    let requests = github.requests();
    assert_eq!(requests.len(), 1, "only the bee's mint reaches GitHub");
    assert_eq!(
        requests[0].path,
        format!("/app/installations/{LOCATIONS_BEE}/access_tokens")
    );
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"repositories": ["definitions"], "permissions": {"contents": "write"}})
    );
}

/// The two refusals of `answer`'s rules 1 and 2 that no record reaches: the record always names
/// a settings location, and every location's installation is among its installations.
#[test]
fn the_record_guarantees_a_settings_location_and_listed_location_installations() {
    let mut parts = project_parts(Some(BEE));
    parts.settings = None;
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::SettingsLocationMissing)
    ));

    let mut parts = project_parts(Some(BEE));
    parts.definitions.installation_id = Some(InstallationId(7));
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::UnknownInstallation {
            id: InstallationId(7),
            ..
        })
    ));

    let mut parts = project_parts(Some(BEE));
    parts
        .settings
        .as_mut()
        .expect("the parts name a settings location")
        .installation_id = Some(InstallationId(7));
    assert!(matches!(
        ProjectRecord::new(parts),
        Err(ProjectRecordError::UnknownInstallation {
            id: InstallationId(7),
            ..
        })
    ));
}

/// A head shapes store whose every call fails.
#[derive(Debug)]
struct Failing;

impl HeadShapes for Failing {
    fn record(&self, _shape: HeadShape) -> ShapesFuture<'_, ()> {
        Box::pin(async { Err(HeadShapesError::Pool(deadpool_postgres::PoolError::Closed)) })
    }

    fn kept_chain<'a>(
        &'a self,
        _repository: &'a str,
        _branch: &'a str,
        _head: &'a RevId,
    ) -> ShapesFuture<'a, Vec<RevId>> {
        Box::pin(async { Err(HeadShapesError::Pool(deadpool_postgres::PoolError::Closed)) })
    }
}

impl TelemetrySink for Failing {
    fn write(&self, _sample: RunnerSample) -> SinkFuture<'_, ()> {
        Box::pin(async {
            Err(TelemetrySinkError::Pool(
                deadpool_postgres::PoolError::Closed,
            ))
        })
    }

    fn read(&self) -> SinkFuture<'_, Vec<StoredSample>> {
        Box::pin(async {
            Err(TelemetrySinkError::Pool(
                deadpool_postgres::PoolError::Closed,
            ))
        })
    }
}

#[tokio::test]
async fn a_memory_assessed_is_answered_not_recorded() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    stream.send(connect_request::Body::MemoryAssessed(MemoryAssessed {
        request_id: "m-1".to_owned(),
        store: Some(MemoryStoreTarget {}),
        change: Some(MemoryChange {
            kind: MemoryChangeKind::Add.into(),
            path: "stage/implement/gates.md".to_owned(),
            text_sha256: "ab".repeat(32),
        }),
        provenance: Some(MemoryProvenance {
            source: Some(memory_provenance::Source::Session(
                memory_provenance::Session {},
            )),
        }),
        mode: MemoryApprovalMode::Shadow.into(),
        threshold: 50,
        hard_triggers: Vec::new(),
        outcome: MemoryAssessmentOutcome::Pass.into(),
        definitions_commit: "c".repeat(40),
        attempt_id: "0194c1a2-0000-7000-8000-000000000001".to_owned(),
        usage: None,
        document_sha256: "cd".repeat(32),
    }));
    match stream.next().await {
        connect_response::Body::MemoryAssessmentRecorded(recorded) => {
            assert_eq!(recorded.request_id, "m-1");
            assert!(!recorded.recorded, "{recorded:?}");
            assert_eq!(
                recorded.detail,
                "the development service records no memory assessment"
            );
            assert!(recorded.record_id.is_empty());
        }
        other => panic!("not a MemoryAssessmentRecorded: {other:?}"),
    }
    stream.send(connect_request::Body::Heartbeat(heartbeat()));
    assert!(matches!(
        stream.next().await,
        connect_response::Body::HeartbeatAck(_)
    ));
}

/// A `HeadPushed` of the job branch from `previous` to `head` of the repository keyed `key`.
fn head_pushed(request_id: &str, key: &str, previous: char, head: char) -> connect_request::Body {
    connect_request::Body::HeadPushed(HeadPushed {
        request_id: request_id.to_owned(),
        repo_key: key.to_owned(),
        branch: "mintswarm/1-change".to_owned(),
        previous_head: previous.to_string().repeat(40),
        head: head.to_string().repeat(40),
        shape_kept: true,
    })
}

#[tokio::test]
async fn a_head_pushed_is_recorded_under_the_repository_or_answered_not_recorded() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    stream.send(head_pushed("h-1", &repo_key(CODE), 'a', 'b'));
    match stream.next().await {
        connect_response::Body::HeadRecorded(recorded) => {
            assert_eq!(recorded.request_id, "h-1");
            assert!(recorded.recorded, "{recorded:?}");
        }
        other => panic!("not a HeadRecorded: {other:?}"),
    }
    let chain = running
        .shapes
        .kept_chain("ACME/Widgets", "mintswarm/1-change", &RevId("b".repeat(40)))
        .await
        .unwrap();
    assert_eq!(chain, [RevId("a".repeat(40))]);

    stream.send(head_pushed("h-2", "elsewhere", 'b', 'c'));
    match stream.next().await {
        connect_response::Body::HeadRecorded(recorded) => {
            assert_eq!(recorded.request_id, "h-2");
            assert!(!recorded.recorded);
            assert!(!recorded.detail.is_empty());
        }
        other => panic!("not a HeadRecorded: {other:?}"),
    }
}

#[tokio::test]
async fn a_head_pushed_whose_write_fails_is_answered_not_recorded() {
    let mut running = start_with(
        project(Some(BEE)),
        &GitHost::default(),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
        Arc::new(Failing),
        MemoryHeadShapes::new(),
        Arc::new(MemoryTelemetrySink::new()),
        MemoryTelemetrySink::new(),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    stream.send(head_pushed("h-1", &repo_key(CODE), 'a', 'b'));
    match stream.next().await {
        connect_response::Body::HeadRecorded(recorded) => {
            assert_eq!(recorded.request_id, "h-1");
            assert!(!recorded.recorded);
            assert!(!recorded.detail.is_empty());
        }
        other => panic!("not a HeadRecorded: {other:?}"),
    }
}

/// The samples `sink` holds once it holds any, waiting up to 5 s.
async fn stored(sink: &MemoryTelemetrySink) -> Vec<StoredSample> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let samples = sink.read().await.unwrap();
        if !samples.is_empty() || tokio::time::Instant::now() >= deadline {
            return samples;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn a_telemetry_is_stored_as_one_sample_of_its_runner() {
    let mut running = start(
        project(Some(BEE)),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
    )
    .await;
    let stream = Stream::accepted(&mut running).await;
    let export = metrics_export(&[NOW * 1_000_000_000]);
    stream.send(connect_request::Body::Telemetry(Telemetry {
        metrics: Some(export.clone()),
    }));
    let samples = stored(&running.samples).await;
    assert_eq!(samples.len(), 1, "{samples:?}");
    assert!(samples[0].runner_id.starts_with("dev-"), "{samples:?}");
    assert_eq!(otlp::metrics_from_bytes(&samples[0].bytes), Ok(export));
}

#[tokio::test]
async fn a_telemetry_whose_write_fails_leaves_the_stream_open() {
    let mut running = start_with(
        project(Some(BEE)),
        &GitHost::default(),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
        Arc::new(MemoryHeadShapes::new()),
        MemoryHeadShapes::new(),
        Arc::new(Failing),
        MemoryTelemetrySink::new(),
    )
    .await;
    let mut stream = Stream::accepted(&mut running).await;
    stream.send(connect_request::Body::Telemetry(Telemetry {
        metrics: Some(metrics_export(&[1])),
    }));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let warned = |line: &String| {
        line.starts_with("event WARN") && line.contains("a Telemetry sample was not stored")
    };
    while !capture().lines().iter().any(warned) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the failed write is logged"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    stream.send(connect_request::Body::Heartbeat(heartbeat()));
    match stream.next().await {
        connect_response::Body::HeartbeatAck(_) => {}
        other => panic!("not a HeartbeatAck: {other:?}"),
    }
}
