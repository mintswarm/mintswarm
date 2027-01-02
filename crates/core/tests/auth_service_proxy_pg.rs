//! The proxy login provider against Postgres, with an injected clock: the proxy start opening a
//! `web` session from a trusted value and refusing a request without one, the session check
//! admitting the same value and revoking the session for a missing value, another bound person
//! or an unbound value, the session staying refused once the right value returns, a stream's
//! `keep_alive` ending the same way, `BeginLogin` and `CompleteLogin` refusing the provider for
//! the cli and console_mcp client kinds, and `ListProviders` naming its kind. No real credential
//! or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    InstallationSettings, ProviderKind, ProviderSettings, ProxySettings, TrustedProxy,
};
use mintswarm_core::auth_service::proxy::metadata_name;
use mintswarm_core::auth_service::web::{ProxyStartRequest, SignedIn, WebSignIn};
use mintswarm_core::auth_service::{AuthServiceImpl, Clock};
use mintswarm_core::auth_store::sessions;
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{DEFAULT_ADMIN_WINDOW, Session, SessionLimits, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, CompleteLoginRequest, GetSessionRequest, ListProvidersRequest,
    LoopbackRedirect, ProviderKind as WireKind,
};
use tokio_postgres::{Client, NoTls};
use tonic::metadata::{MetadataMap, MetadataValue};
use tonic::{Code, Request};

/// The proxy provider's id.
const PROXY: &str = "proxy";
/// The header it reads.
const HEADER: &str = "x-forwarded-user";
/// The plane's public origin.
const ORIGIN: &str = "https://plane.example.test";
/// The message of a proxy session refused for its header.
const PROXY_REFUSED: &str = "the session's proxy header is missing or names another person";

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        )))
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().expect("the clock is not poisoned") += by;
    }

    fn clock(&self) -> Clock {
        let inner = self.0.clone();
        Arc::new(move || *inner.lock().expect("the clock is not poisoned"))
    }
}

/// The served providers: one proxy provider, trusting the compose example's proxy address.
fn settings() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([(
        ProviderId(PROXY.to_owned()),
        ProviderSettings {
            kind: ProviderKind::Proxy(ProxySettings {
                header: HEADER.to_owned(),
                trusted_proxies: vec![TrustedProxy::parse("172.30.87.2").expect("an address")],
            }),
            session_limits: SessionLimits::default(),
        },
    )])
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    service: AuthServiceImpl,
    web: WebSignIn,
}

async fn setup() -> World {
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let clock = TestClock::new();
    let service = AuthServiceImpl::with_clock(pool.clone(), &settings(), clock.clock());
    let web = service.web_sign_in(
        InstallationSettings {
            public_origin: ORIGIN.to_owned(),
            webhook_urls: BTreeMap::new(),
            config_repository: None,
            ownership: None,
            admin_window: DEFAULT_ADMIN_WINDOW,
        },
        None,
    );
    World {
        _db: db,
        pool,
        admin,
        clock,
        service,
        web,
    }
}

impl World {
    /// Signs a browser in with the trusted value `subject`.
    async fn sign_in(&self, subject: &str) -> SignedIn {
        self.web
            .start_proxy(ProxyStartRequest {
                return_to: Some("/items"),
                subject: Some(subject),
                ..ProxyStartRequest::default()
            })
            .await
            .expect("the proxy start signs the browser in")
    }

    /// How many sessions are stored.
    async fn session_rows(&self) -> i64 {
        self.admin
            .query_one("SELECT count(*) FROM mintswarm.sessions", &[])
            .await
            .expect("the sessions are counted")
            .get(0)
    }

    /// The stored session of the token `token`.
    async fn session(&self, token: &str) -> Session {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let session = sessions::find_by_token_hash(&tx, &TokenHash::of(token.as_bytes()))
            .await
            .expect("the session is read")
            .expect("the session is stored");
        let _ = tx.rollback().await;
        session
    }

    /// `GetSession` with the session token `token` and, when given, `value` under the proxy
    /// provider's internal metadata name.
    async fn get_session(&self, token: &str, value: Option<&str>) -> Result<(), tonic::Status> {
        let mut request = Request::new(GetSessionRequest {});
        *request.metadata_mut() = metadata(token, value);
        self.service.get_session(request).await.map(|_| ())
    }
}

/// The metadata of a request with the session token `token` and, when given, `value` under the
/// proxy provider's internal metadata name, as the listeners pass it on.
fn metadata(token: &str, value: Option<&str>) -> MetadataMap {
    let mut metadata = MetadataMap::new();
    metadata.insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {token}")).expect("an ASCII value"),
    );
    if let Some(value) = value {
        let name = tonic::metadata::AsciiMetadataKey::from_bytes(metadata_name(HEADER).as_bytes())
            .expect("a metadata key");
        metadata.insert(
            name,
            MetadataValue::try_from(value).expect("an ASCII value"),
        );
    }
    metadata
}

/// Asserts `result` is the proxy refusal.
fn assert_proxy_refused(result: Result<(), tonic::Status>) {
    let status = result.expect_err("the session is refused");
    assert_eq!(status.code(), Code::Unauthenticated, "{status:?}");
    assert_eq!(status.message(), PROXY_REFUSED);
}

#[tokio::test]
async fn the_proxy_start_opens_a_web_session_only_with_a_trusted_value() {
    let world = setup().await;

    let refused = world
        .web
        .start_proxy(ProxyStartRequest::default())
        .await
        .expect_err("no trusted value");
    assert_eq!(refused.code, Code::Unauthenticated);
    assert_eq!(refused.reason, "PROXY_HEADER_MISSING");
    assert_eq!(world.session_rows().await, 0);

    for (request, reason) in [
        (
            ProxyStartRequest {
                purpose: Some("fresh_sign_in"),
                subject: Some("alice"),
                ..ProxyStartRequest::default()
            },
            "PURPOSE_INVALID",
        ),
        (
            ProxyStartRequest {
                provider: Some("github"),
                subject: Some("alice"),
                ..ProxyStartRequest::default()
            },
            "PROVIDER_UNKNOWN",
        ),
    ] {
        let refused = world.web.start_proxy(request).await.expect_err("refused");
        assert_eq!(refused.reason, reason);
    }
    assert_eq!(world.session_rows().await, 0);

    let signed = world.sign_in("alice").await;
    assert_eq!(signed.location, format!("{ORIGIN}/items"));
    let session = world.session(signed.session.expose()).await;
    assert_eq!(session.provider, ProviderId(PROXY.to_owned()));
    assert_eq!(session.client_kind.0, ClientKind::Web.as_str_name());
    assert!(session.interactive);
    assert_eq!(world.session_rows().await, 1);
}

#[tokio::test]
async fn a_proxy_session_is_admitted_with_its_value_and_ended_without_it() {
    let world = setup().await;
    let signed = world.sign_in("alice").await;
    let token = signed.session.expose();

    world
        .get_session(token, Some("alice"))
        .await
        .expect("the same value is admitted");
    world.clock.advance(Duration::from_secs(120));
    world
        .get_session(token, Some("alice"))
        .await
        .expect("still admitted");

    assert_proxy_refused(world.get_session(token, None).await);
    assert!(world.session(token).await.revoked_at.is_some());
    // The session is ended: the right value no longer brings it back.
    let status = world
        .get_session(token, Some("alice"))
        .await
        .expect_err("the revoked session stays refused");
    assert_eq!(status.code(), Code::Unauthenticated);
}

#[tokio::test]
async fn a_proxy_session_naming_another_person_or_an_unbound_value_is_ended() {
    let world = setup().await;
    let alice = world.sign_in("alice").await;
    let bob = world.sign_in("bob").await;
    world
        .get_session(bob.session.expose(), Some("bob"))
        .await
        .expect("bob's own session is admitted");

    // Another bound person.
    assert_proxy_refused(world.get_session(alice.session.expose(), Some("bob")).await);
    assert!(
        world
            .session(alice.session.expose())
            .await
            .revoked_at
            .is_some()
    );

    // A value no login binding holds.
    assert_proxy_refused(world.get_session(bob.session.expose(), Some("carol")).await);
    assert!(
        world
            .session(bob.session.expose())
            .await
            .revoked_at
            .is_some()
    );
}

#[tokio::test]
async fn a_streams_keep_alive_without_the_value_ends_the_session() {
    let world = setup().await;
    let signed = world.sign_in("alice").await;
    let token = signed.session.expose();
    let check = world.service.session_check();

    let presented = check
        .presented(&metadata(token, Some("alice")))
        .expect("presented");
    check
        .keep_alive(&presented)
        .await
        .expect("the opening value is admitted");

    let presented = check.presented(&metadata(token, None)).expect("presented");
    let status = check
        .keep_alive(&presented)
        .await
        .expect_err("no value is refused");
    assert_eq!(status.code(), Code::Unauthenticated);
    assert_eq!(status.message(), PROXY_REFUSED);
    assert!(world.session(token).await.revoked_at.is_some());
}

#[tokio::test]
async fn the_login_rpcs_refuse_the_proxy_provider_for_every_client_kind() {
    let world = setup().await;
    let begin = |client_kind: ClientKind| {
        Request::new(BeginLoginRequest {
            provider: PROXY.to_owned(),
            client_kind: client_kind as i32,
            host: "laptop".to_owned(),
            loopback_redirect_uri: String::new(),
        })
    };
    let complete = |client_kind: ClientKind| {
        Request::new(CompleteLoginRequest {
            provider: PROXY.to_owned(),
            client_kind: client_kind as i32,
            host: "laptop".to_owned(),
            credentials: Some(Credentials::Redirect(LoopbackRedirect::default())),
        })
    };
    for (client_kind, code) in [
        (ClientKind::Cli, Code::PermissionDenied),
        (ClientKind::ConsoleMcp, Code::PermissionDenied),
        (ClientKind::Web, Code::InvalidArgument),
    ] {
        let status = world
            .service
            .begin_login(begin(client_kind))
            .await
            .expect_err("BeginLogin is refused");
        assert_eq!(status.code(), code, "{client_kind:?}: {status:?}");
        let status = world
            .service
            .complete_login(complete(client_kind))
            .await
            .expect_err("CompleteLogin is refused");
        assert_eq!(status.code(), code, "{client_kind:?}: {status:?}");
    }
    assert_eq!(world.session_rows().await, 0);

    let listed = world
        .service
        .list_providers(Request::new(ListProvidersRequest {}))
        .await
        .expect("listed")
        .into_inner();
    assert_eq!(listed.providers.len(), 1);
    assert_eq!(listed.providers[0].id, PROXY);
    assert_eq!(listed.providers[0].kind, WireKind::Proxy as i32);
}
