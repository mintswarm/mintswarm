//! The oidc login provider of the plane's `AuthService` against Postgres and the fake issuer,
//! with an injected clock: `BeginLogin` answering the device grant when the metadata offers it
//! and otherwise a loopback redirect to the client's 127.0.0.1 listener, the binding keyed on
//! `<iss>#<sub>` from both flows, an ID token with a wrong nonce, issuer or audience refused with
//! nothing written, the claim rule refusing and admitting on the loopback, device and web flows,
//! the loopback `BeginLogin` and the oidc start route sweeping expired pre-sessions, the start
//! route taking the login and fresh_sign_in purposes and refusing the others, an oidc session
//! having no GitHub link until Link GitHub, and the fresh sign-in of an oidc session. Through its
//! own provider, by the device grant, the loopback redirect and the start route, it asks for
//! `prompt=login` and `max_age=0`, refuses a missing, early or far-future `auth_time`, another
//! subject and a claim-rule miss with the window closed and the session live, refuses a session
//! ended meanwhile and a crossed flow, and opens the window at `auth_time` as
//! `oidc_fresh_sign_in`, which holds `accept_owners` but never `branch_protection`. Through
//! github it is `INVALID_ARGUMENT` without a link, the window opened through the github
//! provider of an active link, and `FAILED_PRECONDITION` for a link deleted, broken or revoked
//! meanwhile, creating and repairing no link, the link and the github fresh sign-in still going
//! through the server config's github provider beside a github provider of the installation
//! document. No real issuer, credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    ClaimRule, GitHubAdmission, InstallationSettings, OidcSettings, ProviderKind, ProviderSettings,
};
use mintswarm_core::admin_check::{self, AdminAnswer, AdminFacts, Via};
use mintswarm_core::admin_window::{self, WindowStep};
use mintswarm_core::auth_service::repo_roles::{
    RepoRoleCache, RoleRead, RoleReadError, RoleReader,
};
use mintswarm_core::auth_service::web::{
    CallbackOutcome, CallbackRequest, StartRequest, WebSignIn,
};
use mintswarm_core::auth_service::{
    AuthServiceImpl, ClientSecret, Clock, GitHubLinks, GitHubLogin, IssuerHttp, OidcLogin,
};
use mintswarm_core::auth_store::{pre_sessions, sessions};
use mintswarm_core::availability::Facts;
use mintswarm_core::ext::{PgSecretStore, PgTx};
use mintswarm_core::migrations;
use mintswarm_core::testing::oidc_issuer::{
    CLIENT_ID, CLIENT_SECRET, ClientAuth, FakeIssuer, TokenSpec, USER_CODE,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    AdminScope, DEFAULT_ADMIN_WINDOW, PreSession, PreSessionPurpose, SecretRef, SessionLimits,
    TokenHash,
};
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{GitHubUserId, ProjectId, ProviderId, RevId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::user_token;
use mintswarm_github::{RetryPolicy, SecretBytes, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_fresh_sign_in_response::Start as FreshStart;
use mintswarm_proto::auth::v1::begin_link_response::Start as LinkStart;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::poll_device_link_response::Result as LinkPoll;
use mintswarm_proto::auth::v1::poll_device_login_response::Result as LoginPoll;
use mintswarm_proto::auth::v1::poll_fresh_sign_in_response::Result as FreshPoll;
use mintswarm_proto::auth::v1::{
    ActionKind, BeginFreshSignInRequest, BeginFreshSignInResponse, BeginLinkRequest,
    BeginLoginRequest, ClientKind, CompleteFreshSignInRequest, CompleteLoginRequest,
    GetLinkRequest, LinkState, ListProvidersRequest, LoopbackRedirect, PollDeviceLinkRequest,
    PollDeviceLoginRequest, PollFreshSignInRequest, ProviderKind as WireKind,
    Session as FreshSession, SessionGrant,
};
use mintswarm_proto::common::v1::Secret;
use serde_json::json;
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Response, Status};

/// The oidc provider's id.
const SSO: &str = "sso";
/// The github provider's id.
const GITHUB: &str = "github";
/// The sign-in App's id.
const APP_ID: u64 = 103;
/// The listener a CLI opened.
const LISTENER: &str = "http://127.0.0.1:49152/callback";
/// The plane's public origin.
const ORIGIN: &str = "http://127.0.0.1:8080";
/// The GitHub user id of the `user.json` fixture.
const OCTOCAT_ID: i64 = 583_231;
/// The interval of the fake issuer's device grant and GitHub's `device-code.json`.
const INTERVAL: Duration = Duration::from_secs(5);

fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(at(1_800_000_000))))
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().expect("the clock is not poisoned")
    }

    fn advance(&self, by: Duration) {
        *self.0.lock().expect("the clock is not poisoned") += by;
    }

    fn clock(&self) -> Clock {
        let inner = self.0.clone();
        Arc::new(move || *inner.lock().expect("the clock is not poisoned"))
    }

    fn github(&self) -> mintswarm_github::Clock {
        let inner = self.0.clone();
        mintswarm_github::Clock::from_fn(move || {
            inner
                .lock()
                .expect("the clock is not poisoned")
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs())
        })
    }
}

struct NoRoles;

impl RoleReader for NoRoles {
    fn read_role<'a>(
        &'a self,
        _repository: &'a str,
        _login: &'a Login,
        _user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        Box::pin(async { Err(RoleReadError::NotServed) })
    }
}

/// The oidc provider of `issuer`, admitting members of `engineers` or `ops`, or the domain
/// `acme.test`.
fn oidc_settings(issuer: &str) -> OidcSettings {
    OidcSettings {
        issuer: issuer.to_owned(),
        client_id: CLIENT_ID.to_owned(),
        client_secret: Some(SecretRef("oidc-client".to_owned())),
        scopes: vec!["groups".to_owned()],
        admission: ClaimRule {
            claims: BTreeMap::from([
                (
                    "groups".to_owned(),
                    vec!["engineers".to_owned(), "ops".to_owned()],
                ),
                ("hd".to_owned(), vec!["acme.test".to_owned()]),
            ]),
        },
    }
}

fn settings(issuer: &str, github: bool) -> BTreeMap<ProviderId, ProviderSettings> {
    let mut settings = BTreeMap::from([(
        ProviderId(SSO.to_owned()),
        ProviderSettings {
            kind: ProviderKind::Oidc(oidc_settings(issuer)),
            session_limits: SessionLimits::default(),
        },
    )]);
    if github {
        settings.insert(
            ProviderId(GITHUB.to_owned()),
            ProviderSettings {
                kind: ProviderKind::GitHub(GitHubAdmission {
                    organisations: Vec::new(),
                    logins: vec!["octocat".to_owned()],
                    role: None,
                }),
                session_limits: SessionLimits::default(),
            },
        );
    }
    settings
}

/// An engineer of `sub`.
fn engineer(sub: &str) -> TokenSpec {
    TokenSpec::of(
        sub,
        json!({"groups": ["staff", "engineers"], "name": "Ada", "email": "ada@acme.test"}),
    )
}

fn with_bearer<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.metadata_mut().insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {token}")).expect("the value is valid metadata"),
    );
    request
}

fn assert_code<T: std::fmt::Debug>(result: Result<T, Status>, code: Code) -> Status {
    match result {
        Err(status) => {
            assert_eq!(status.code(), code, "{status:?}");
            status
        }
        Ok(value) => panic!("expected {code:?}, got {value:?}"),
    }
}

fn session_token(grant: &SessionGrant) -> String {
    grant
        .token
        .as_ref()
        .expect("the grant carries its token")
        .value
        .clone()
}

/// The value of `name` in the query of `url`.
fn query_value(url: &str, name: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    issuer: FakeIssuer,
    second: FakeIssuer,
    github: Responder,
    service: AuthServiceImpl,
}

/// A world whose oidc provider's issuer offers the device grant when `device_grant`, beside a
/// second oidc provider `other` at another issuer, and a github provider with links when
/// `github`.
async fn setup(device_grant: bool, github: bool) -> World {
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
        .max_size(6)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let clock = TestClock::new();
    let issuer = FakeIssuer::start(device_grant, ClientAuth::Basic);
    issuer.set_now(clock.now());
    let second = FakeIssuer::start(false, ClientAuth::Public);
    second.set_now(clock.now());
    let mut providers = settings(issuer.issuer(), github);
    providers.insert(
        ProviderId("other".to_owned()),
        ProviderSettings {
            kind: ProviderKind::Oidc(OidcSettings {
                client_secret: None,
                ..oidc_settings(second.issuer())
            }),
            session_limits: SessionLimits::default(),
        },
    );
    let oidc = OidcLogin::new(IssuerHttp::new().expect("the client builds"))
        .with_secret(ProviderId(SSO.to_owned()), ClientSecret::new(CLIENT_SECRET));
    let responder = Responder::start().await;
    let service = if github {
        let client = || {
            UserTokenClient::new(&responder.base, &responder.base, "Iv23liTestClient")
                .expect("the client builds")
                .with_clock(clock.github())
                .with_retry(RetryPolicy {
                    attempts: 1,
                    ..RetryPolicy::default()
                })
        };
        let login = GitHubLogin {
            users: Arc::new(client()),
            roles: RepoRoleCache::new(pool.clone(), Arc::new(NoRoles), Vec::new(), clock.clock()),
        };
        let store = test_store().await;
        let links = GitHubLinks::new(
            store,
            APP_ID,
            Some(Arc::new(client().with_client_secret(SecretBytes::new(
                b"client-secret".to_vec(),
            )))),
        );
        AuthServiceImpl::serving_oidc(pool.clone(), &providers, Some(login), oidc, clock.clock())
            .with_links(links)
    } else {
        AuthServiceImpl::serving_oidc(pool.clone(), &providers, None, oidc, clock.clock())
    };
    World {
        _db: db,
        pool,
        admin,
        clock,
        issuer,
        second,
        github: responder,
        service,
    }
}

/// The SecretStore under a test key.
async fn test_store() -> PgSecretStore {
    use base64::Engine as _;
    let settings = mintswarm_config::SecretStoreSettings {
        key: mintswarm_config::KeySource::Given(mintswarm_config::Secret::new(
            base64::engine::general_purpose::STANDARD.encode([7u8; 32]),
        )),
    };
    PgSecretStore::open(
        &settings,
        &mintswarm_github::Tools::default(),
        Err(mintswarm_github::KeyStoreError::NoHome),
    )
    .await
    .expect("a given key of 32 bytes opens the store")
}

fn begin_request(provider: &str, listener: &str) -> BeginLoginRequest {
    BeginLoginRequest {
        provider: provider.to_owned(),
        client_kind: ClientKind::Cli as i32,
        host: "laptop".to_owned(),
        loopback_redirect_uri: listener.to_owned(),
    }
}

fn complete_request(provider: &str, code: &str, state: &str) -> CompleteLoginRequest {
    CompleteLoginRequest {
        provider: provider.to_owned(),
        client_kind: ClientKind::Cli as i32,
        host: "laptop".to_owned(),
        credentials: Some(Credentials::Redirect(LoopbackRedirect {
            code: Some(Secret {
                value: code.to_owned(),
            }),
            state: state.to_owned(),
        })),
    }
}

impl World {
    async fn begin(&self, provider: &str, listener: &str) -> Result<Start, Status> {
        self.service
            .begin_login(Request::new(begin_request(provider, listener)))
            .await
            .map(|response| response.into_inner().start.expect("a start"))
    }

    /// The authorise URL of a loopback `BeginLogin` of `provider`.
    async fn begin_redirect(&self, provider: &str) -> String {
        match self.begin(provider, LISTENER).await {
            Ok(Start::Redirect(redirect)) => redirect.url,
            other => panic!("expected a redirect, got {other:?}"),
        }
    }

    /// Opens `url` as a browser that signs in at once: the code and state the issuer redirects
    /// back with, and where to.
    async fn browse(url: &str) -> (String, String, String) {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("the client builds");
        let response = client.get(url).send().await.expect("the issuer answers");
        assert_eq!(response.status(), reqwest::StatusCode::FOUND);
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .expect("a redirect names its location")
            .to_owned();
        let code = query_value(&location, "code").expect("a code");
        let state = query_value(&location, "state").expect("a state");
        let back = location.split('?').next().expect("a location").to_owned();
        (code, state, back)
    }

    /// A loopback login of `provider` whose issuer issues `spec`.
    async fn loopback_login(
        &self,
        provider: &str,
        issuer: &FakeIssuer,
        spec: TokenSpec,
    ) -> Result<SessionGrant, Status> {
        issuer.set_token(spec);
        let url = self.begin_redirect(provider).await;
        let (code, state, back) = Self::browse(&url).await;
        assert_eq!(
            back, LISTENER,
            "the issuer returns to the client's listener"
        );
        self.service
            .complete_login(Request::new(complete_request(provider, &code, &state)))
            .await
            .map(|response| response.into_inner().session.expect("a session"))
    }

    /// A device login of the device-grant issuer, granted with `spec`.
    async fn device_login(&self, spec: TokenSpec) -> Result<SessionGrant, Status> {
        self.issuer.set_token(spec);
        let challenge = match self.begin(SSO, "").await {
            Ok(Start::Device(challenge)) => challenge,
            other => panic!("expected a device challenge, got {other:?}"),
        };
        let handle = challenge.handle.expect("a handle").value;
        let poll = || {
            self.service
                .poll_device_login(Request::new(PollDeviceLoginRequest {
                    handle: Some(Secret {
                        value: handle.clone(),
                    }),
                }))
        };
        self.clock.advance(INTERVAL);
        match poll().await?.into_inner().result {
            Some(LoginPoll::Pending(_)) => {}
            other => panic!("the first poll is pending: {other:?}"),
        }
        self.issuer.approve_devices();
        self.clock.advance(INTERVAL);
        match poll().await?.into_inner().result {
            Some(LoginPoll::Session(grant)) => Ok(grant),
            other => panic!("the poll after the grant gives the session: {other:?}"),
        }
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the table counts its rows")
            .get(0)
    }

    /// The bindings, as provider, subject and identity.
    async fn bindings(&self) -> Vec<(String, String, String)> {
        self.admin
            .query(
                "SELECT provider, subject, identity FROM mintswarm.login_bindings ORDER BY subject",
                &[],
            )
            .await
            .expect("the bindings read")
            .into_iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect()
    }

    /// How many pre-sessions are unused.
    async fn unused_pre_sessions(&self) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.pre_sessions WHERE used_at IS NULL",
                &[],
            )
            .await
            .expect("the pre-sessions count")
            .get(0)
    }

    fn web(&self) -> WebSignIn {
        self.service.web_sign_in(
            InstallationSettings {
                public_origin: ORIGIN.to_owned(),
                webhook_urls: BTreeMap::new(),
                config_repository: None,
                ownership: None,
                admin_window: DEFAULT_ADMIN_WINDOW,
            },
            None,
        )
    }

    /// Inserts a pre-session created `age` before now.
    async fn old_pre_session(&self, key: &[u8], age: Duration) -> TokenHash {
        let pre_session = PreSession {
            cookie_hash: TokenHash::of(key),
            provider: ProviderId(SSO.to_owned()),
            purpose: PreSessionPurpose::Login,
            state: Some("old-state".to_owned()),
            pkce_verifier: None,
            nonce: None,
            return_to: None,
            session: None,
            created_at: self.clock.now() - age,
            used_at: None,
            redirect_uri: None,
        };
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        pre_sessions::insert(&tx, &pre_session)
            .await
            .expect("the pre-session is stored");
        tx.commit().await.expect("the transaction commits");
        pre_session.cookie_hash
    }

    async fn pre_session_exists(&self, hash: &TokenHash) -> bool {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let found = pre_sessions::find(&tx, hash)
            .await
            .expect("the pre-session reads");
        let _ = tx.rollback().await;
        found.is_some()
    }
}

#[tokio::test]
async fn begin_login_answers_device_when_the_metadata_offers_it() {
    let world = setup(true, false).await;
    match world.begin(SSO, LISTENER).await {
        Ok(Start::Device(challenge)) => {
            assert_eq!(challenge.user_code, USER_CODE);
            assert!(
                challenge
                    .description
                    .starts_with("mintswarm login from the mintswarm CLI on host laptop"),
                "{challenge:?}"
            );
        }
        other => panic!("expected a device challenge, got {other:?}"),
    }
    // No listener is needed for the device grant.
    assert!(matches!(world.begin(SSO, "").await, Ok(Start::Device(_))));
    assert_eq!(world.count("pre_sessions").await, 0);
    assert_eq!(world.count("device_logins").await, 2);
}

#[tokio::test]
async fn begin_login_answers_a_loopback_redirect_otherwise() {
    let world = setup(false, false).await;
    let url = world.begin_redirect(SSO).await;
    assert!(
        url.starts_with(&format!("{}/authorize?", world.issuer.issuer())),
        "{url}"
    );
    assert_eq!(query_value(&url, "redirect_uri").as_deref(), Some(LISTENER));
    assert_eq!(query_value(&url, "client_id").as_deref(), Some(CLIENT_ID));
    assert_eq!(query_value(&url, "scope").as_deref(), Some("openid groups"));
    assert_eq!(
        query_value(&url, "code_challenge_method").as_deref(),
        Some("S256")
    );
    let state = query_value(&url, "state").expect("a state");
    assert!(query_value(&url, "nonce").is_some());
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    let stored = pre_sessions::find(&tx, &TokenHash::of(state.as_bytes()))
        .await
        .expect("the pre-session reads")
        .expect("the pre-session is keyed by the hash of state");
    let _ = tx.rollback().await;
    assert_eq!(stored.redirect_uri.as_deref(), Some(LISTENER));
    assert_eq!(stored.purpose, PreSessionPurpose::Login);
    assert_eq!(stored.provider, ProviderId(SSO.to_owned()));
    for listener in [
        "",
        "http://localhost:49152/callback",
        "http://127.0.0.1/callback",
        "http://127.0.0.1:0/callback",
        "https://127.0.0.1:49152/callback",
        "http://127.0.0.1:49152/callback?x=1",
        "http://plane.example.test:49152/callback",
    ] {
        assert_code(world.begin(SSO, listener).await, Code::InvalidArgument);
    }
    assert_eq!(world.count("pre_sessions").await, 1);
}

#[tokio::test]
async fn a_loopback_begin_login_sweeps_expired_pre_sessions() {
    let world = setup(false, false).await;
    let old = world
        .old_pre_session(b"old key", Duration::from_secs(601))
        .await;
    let young = world
        .old_pre_session(b"young key", Duration::from_secs(60))
        .await;
    world.begin_redirect(SSO).await;
    assert!(
        !world.pre_session_exists(&old).await,
        "the old one is swept"
    );
    assert!(
        world.pre_session_exists(&young).await,
        "the young one stays"
    );
}

#[tokio::test]
async fn a_loopback_login_binds_iss_hash_sub() {
    let world = setup(false, false).await;
    let grant = world
        .loopback_login(SSO, &world.issuer, engineer("u-1"))
        .await
        .expect("the login opens a session");
    let bindings = world.bindings().await;
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].0, SSO);
    assert_eq!(bindings[0].1, format!("{}#u-1", world.issuer.issuer()));
    let first = bindings[0].2.clone();
    let name: String = world
        .admin
        .query_one(
            "SELECT display_name FROM mintswarm.identities WHERE id = $1",
            &[&first],
        )
        .await
        .expect("the identity reads")
        .get(0);
    assert_eq!(name, "Ada");

    world
        .loopback_login(SSO, &world.issuer, engineer("u-1"))
        .await
        .expect("a second login opens a session");
    assert_eq!(
        world.bindings().await.len(),
        1,
        "the same sub reuses its binding"
    );
    world
        .loopback_login(SSO, &world.issuer, engineer("u-2"))
        .await
        .expect("another sub logs in");
    world
        .loopback_login("other", &world.second, engineer("u-1"))
        .await
        .expect("the same sub at a second issuer logs in");
    let bindings = world.bindings().await;
    assert_eq!(bindings.len(), 3);
    let identities: std::collections::BTreeSet<&str> = bindings
        .iter()
        .map(|(_, _, identity)| identity.as_str())
        .collect();
    assert_eq!(identities.len(), 3, "each subject has its own identity");
    assert!(
        bindings.contains(&(
            "other".to_owned(),
            format!("{}#u-1", world.second.issuer()),
            bindings
                .iter()
                .find(|(provider, _, _)| provider == "other")
                .expect("the second issuer's binding")
                .2
                .clone()
        ))
    );
    // The session is interactive, has no GitHub facts and is capped by the limits alone.
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    let session =
        sessions::find_by_token_hash(&tx, &TokenHash::of(session_token(&grant).as_bytes()))
            .await
            .expect("the session reads")
            .expect("the session is stored");
    let _ = tx.rollback().await;
    assert!(session.interactive);
    assert!(session.github.is_none());
    assert_eq!(
        session.absolute_expiry,
        session.created_at + SessionLimits::default().absolute
    );
}

#[tokio::test]
async fn a_used_loopback_state_is_refused() {
    let world = setup(false, false).await;
    world.issuer.set_token(engineer("u-1"));
    let url = world.begin_redirect(SSO).await;
    let (code, state, _) = World::browse(&url).await;
    world
        .service
        .complete_login(Request::new(complete_request(SSO, &code, &state)))
        .await
        .expect("the first completion signs in");
    assert_code(
        world
            .service
            .complete_login(Request::new(complete_request(SSO, &code, &state)))
            .await,
        Code::Unauthenticated,
    );
    // Another provider's pre-session, or a state that names none, changes nothing.
    let url = world.begin_redirect(SSO).await;
    let (code, state, _) = World::browse(&url).await;
    for (provider, state) in [("other", state.as_str()), (SSO, "unknown-state")] {
        assert_code(
            world
                .service
                .complete_login(Request::new(complete_request(provider, &code, state)))
                .await,
            Code::Unauthenticated,
        );
    }
    assert_eq!(world.unused_pre_sessions().await, 1);
}

#[tokio::test]
async fn a_device_login_binds_iss_hash_sub() {
    let world = setup(true, false).await;
    world
        .device_login(engineer("u-1"))
        .await
        .expect("the device login opens a session");
    let bindings = world.bindings().await;
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].1, format!("{}#u-1", world.issuer.issuer()));
    assert_eq!(world.count("device_logins").await, 0);
    world
        .device_login(engineer("u-1"))
        .await
        .expect("a second device login opens a session");
    assert_eq!(world.bindings().await.len(), 1);
    world
        .device_login(engineer("u-2"))
        .await
        .expect("another sub logs in");
    assert_eq!(world.bindings().await.len(), 2);
    assert_eq!(world.count("sessions").await, 3);
}

#[tokio::test]
async fn an_id_token_with_a_wrong_nonce_issuer_or_audience_is_refused() {
    let world = setup(false, false).await;
    for spec in [
        TokenSpec {
            nonce: Some(Some("another-nonce".to_owned())),
            ..engineer("u-1")
        },
        TokenSpec {
            iss: Some("https://elsewhere.example.test".to_owned()),
            ..engineer("u-1")
        },
        TokenSpec {
            aud: Some(json!("another-client")),
            ..engineer("u-1")
        },
    ] {
        assert_code(
            world.loopback_login(SSO, &world.issuer, spec).await,
            Code::Unauthenticated,
        );
        assert_eq!(world.count("login_bindings").await, 0);
        assert_eq!(world.count("identities").await, 0);
        assert_eq!(world.count("sessions").await, 0);
        assert_eq!(
            world.unused_pre_sessions().await,
            0,
            "the pre-session is spent"
        );
    }
}

#[tokio::test]
async fn claims_outside_the_claim_rule_are_refused() {
    let outsiders = [
        TokenSpec::of("u-1", json!({"groups": ["staff", "sales"]})),
        TokenSpec::of("u-1", json!({"groups": "sales", "hd": "other.test"})),
    ];
    let world = setup(false, false).await;
    for spec in outsiders.clone() {
        assert_code(
            world.loopback_login(SSO, &world.issuer, spec).await,
            Code::PermissionDenied,
        );
    }
    let device = setup(true, false).await;
    for spec in outsiders.clone() {
        assert_code(device.device_login(spec).await, Code::PermissionDenied);
    }
    let web = world.web();
    for spec in outsiders {
        world.issuer.set_token(spec);
        let started = web
            .start_oidc(StartRequest {
                provider: Some(SSO),
                ..StartRequest::default()
            })
            .await
            .expect("the start route starts");
        let (code, state, back) = World::browse(&started.location).await;
        assert_eq!(back, format!("{ORIGIN}/auth/oidc/callback"));
        let refused = web
            .oidc_callback(CallbackRequest {
                pre_session: Some(started.pre_session.expose()),
                state: Some(&state),
                code: Some(&code),
                error: None,
            })
            .await
            .expect_err("the claim rule refuses");
        assert_eq!(refused.code, Code::PermissionDenied);
    }
    for world in [&world, &device] {
        assert_eq!(world.count("login_bindings").await, 0);
        assert_eq!(world.count("sessions").await, 0);
    }
}

#[tokio::test]
async fn any_listed_claim_admits() {
    let world = setup(false, false).await;
    for spec in [
        TokenSpec::of("u-1", json!({"groups": ["ops"]})),
        TokenSpec::of("u-2", json!({"groups": "engineers"})),
        TokenSpec::of("u-3", json!({"groups": ["sales"], "hd": "acme.test"})),
    ] {
        world
            .loopback_login(SSO, &world.issuer, spec)
            .await
            .expect("a listed claim admits");
    }
    assert_eq!(world.count("sessions").await, 3);
    let web = world.web();
    world.issuer.set_token(engineer("u-4"));
    let started = web
        .start_oidc(StartRequest::default())
        .await
        .expect_err("two oidc providers are served, so one must be named");
    assert_eq!(started.reason, "PROVIDER_UNKNOWN");
    let started = web
        .start_oidc(StartRequest {
            provider: Some(SSO),
            return_to: Some("/jobs"),
            ..StartRequest::default()
        })
        .await
        .expect("the start route starts");
    let (code, state, _) = World::browse(&started.location).await;
    let signed = web
        .oidc_callback(CallbackRequest {
            pre_session: Some(started.pre_session.expose()),
            state: Some(&state),
            code: Some(&code),
            error: None,
        })
        .await
        .expect("the web sign-in is admitted");
    match signed {
        CallbackOutcome::SignedIn(signed) => assert_eq!(signed.location, format!("{ORIGIN}/jobs")),
        other => panic!("a login signs in, not {other:?}"),
    }
}

#[tokio::test]
async fn start_oidc_purposes_and_their_refusals() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    let unused = world.unused_pre_sessions().await;
    let web = world.web();
    for purpose in ["link", "device_fallback"] {
        let refused = web
            .start_oidc(StartRequest {
                provider: Some(SSO),
                purpose: Some(purpose),
                session: Some(&token),
                ..StartRequest::default()
            })
            .await
            .expect_err("only login and fresh_sign_in start");
        assert_eq!(refused.code, Code::InvalidArgument);
        assert_eq!(refused.reason, "PURPOSE_INVALID");
    }
    let refused = web
        .start_oidc(StartRequest {
            provider: Some(SSO),
            purpose: Some("fresh_sign_in"),
            ..StartRequest::default()
        })
        .await
        .expect_err("a fresh sign-in needs a session");
    assert_eq!(
        (refused.code, refused.reason),
        (Code::Unauthenticated, "SESSION_REQUIRED")
    );
    let refused = web
        .start_oidc(StartRequest {
            provider: Some("other"),
            purpose: Some("fresh_sign_in"),
            session: Some(&token),
            ..StartRequest::default()
        })
        .await
        .expect_err("another oidc provider is not the session's own");
    assert_eq!(
        (refused.code, refused.reason),
        (Code::InvalidArgument, "PROVIDER_INVALID")
    );
    assert_eq!(world.unused_pre_sessions().await, unused);
    let refused = web
        .start_oidc(StartRequest {
            provider: Some("unknown"),
            ..StartRequest::default()
        })
        .await
        .expect_err("an unknown provider is refused");
    assert_eq!(refused.reason, "PROVIDER_UNKNOWN");
    let refused = web
        .start_oidc(StartRequest {
            provider: Some(SSO),
            return_to: Some("https://elsewhere.example.test/"),
            ..StartRequest::default()
        })
        .await
        .expect_err("an absolute return_to is refused");
    assert_eq!(refused.reason, "RETURN_TO_INVALID");
    let insecure = world.service.web_sign_in(
        InstallationSettings {
            public_origin: "http://plane.example.test".to_owned(),
            webhook_urls: BTreeMap::new(),
            config_repository: None,
            ownership: None,
            admin_window: DEFAULT_ADMIN_WINDOW,
        },
        None,
    );
    let refused = insecure
        .start_oidc(StartRequest {
            provider: Some(SSO),
            ..StartRequest::default()
        })
        .await
        .expect_err("an insecure origin is refused");
    assert_eq!(refused.reason, "INSECURE_PUBLIC_ORIGIN");
    assert_eq!(world.unused_pre_sessions().await, unused);
}

#[tokio::test]
async fn start_oidc_sweeps_expired_pre_sessions() {
    let world = setup(false, false).await;
    let old = world
        .old_pre_session(b"old key", Duration::from_secs(601))
        .await;
    let young = world
        .old_pre_session(b"young key", Duration::from_secs(60))
        .await;
    world
        .web()
        .start_oidc(StartRequest {
            provider: Some(SSO),
            ..StartRequest::default()
        })
        .await
        .expect("the start route starts");
    assert!(
        !world.pre_session_exists(&old).await,
        "the old one is swept"
    );
    assert!(
        world.pre_session_exists(&young).await,
        "the young one stays"
    );
}

#[tokio::test]
async fn the_oidc_providers_are_listed_with_the_oidc_kind() {
    let world = setup(false, true).await;
    let listed: Vec<(String, i32)> = world
        .service
        .list_providers(Request::new(ListProvidersRequest {}))
        .await
        .expect("the providers list")
        .into_inner()
        .providers
        .into_iter()
        .map(|provider| (provider.id, provider.kind))
        .collect();
    assert_eq!(
        listed,
        [
            (GITHUB.to_owned(), WireKind::Github as i32),
            ("other".to_owned(), WireKind::Oidc as i32),
            (SSO.to_owned(), WireKind::Oidc as i32),
        ]
    );
}

#[tokio::test]
async fn an_oidc_session_has_no_link_until_link_github() {
    let world = setup(false, true).await;
    let grant = world
        .loopback_login(
            SSO,
            &world.issuer,
            TokenSpec::of(
                "u-1",
                json!({
                    "groups": ["engineers"],
                    "email": "octocat@github.com",
                    "preferred_username": "octocat",
                    "github_id": OCTOCAT_ID,
                }),
            ),
        )
        .await
        .expect("the oidc login opens a session");
    let token = session_token(&grant);
    let link = world
        .service
        .get_link(with_bearer(GetLinkRequest {}, &token))
        .await
        .expect("GetLink answers")
        .into_inner()
        .link;
    assert_eq!(link, None, "no link at login, whatever the claims hold");
    assert_eq!(world.count("github_links").await, 0);
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    let session = sessions::find_by_token_hash(&tx, &TokenHash::of(token.as_bytes()))
        .await
        .expect("the session reads")
        .expect("the session is stored");
    let _ = tx.rollback().await;
    assert!(session.github.is_none());

    world.github.reply(200, user_token::DEVICE_CODE);
    let handle = match world
        .service
        .begin_link(with_bearer(
            BeginLinkRequest {
                client_kind: ClientKind::Cli as i32,
                host: "laptop".to_owned(),
            },
            &token,
        ))
        .await
        .expect("the link starts through the github provider")
        .into_inner()
        .start
    {
        Some(LinkStart::Device(challenge)) => challenge.handle.expect("a handle").value,
        other => panic!("expected a device challenge, got {other:?}"),
    };
    world.clock.advance(INTERVAL);
    world.github.reply(200, user_token::ACCESS_TOKEN);
    world.github.reply(
        200,
        format!(r#"{{"login": "octocat", "id": {OCTOCAT_ID}, "type": "User"}}"#),
    );
    let linked = world
        .service
        .poll_device_link(with_bearer(
            PollDeviceLinkRequest {
                handle: Some(Secret { value: handle }),
            },
            &token,
        ))
        .await
        .expect("the link is granted")
        .into_inner()
        .result;
    assert!(matches!(linked, Some(LinkPoll::Link(_))), "{linked:?}");
    let link = world
        .service
        .get_link(with_bearer(GetLinkRequest {}, &token))
        .await
        .expect("GetLink answers")
        .into_inner()
        .link
        .expect("the link is there now");
    assert_eq!(link.state, LinkState::Active as i32);
    assert_eq!(link.github_user_id, OCTOCAT_ID);
}

/// An oidc session of `u-1` at the `sso` provider, in a world serving github and links: its
/// token and identity.
async fn oidc_session(world: &World) -> (String, String) {
    let grant = world
        .loopback_login(SSO, &world.issuer, engineer("u-1"))
        .await
        .expect("the oidc login opens a session");
    let token = session_token(&grant);
    let identity: String = world
        .admin
        .query_one(
            "SELECT identity FROM mintswarm.sessions WHERE token_hash = $1",
            &[&TokenHash::of(token.as_bytes()).0.as_slice()],
        )
        .await
        .expect("the session is stored")
        .get(0);
    (token, identity)
}

impl World {
    /// Scripts GitHub's grant to `octocat` at the next device poll: the token reply and
    /// `GET /user`.
    fn grant_octocat(&self, token_reply: &str) {
        self.clock.advance(INTERVAL);
        self.github.reply(200, token_reply);
        self.github.reply(
            200,
            format!(r#"{{"login": "octocat", "id": {OCTOCAT_ID}, "type": "User"}}"#),
        );
    }

    /// Links the identity of the oidc session `token` to `octocat` by the device flow.
    async fn link_octocat(&self, token: &str) {
        self.github.reply(200, user_token::DEVICE_CODE);
        let handle = match self
            .service
            .begin_link(with_bearer(
                BeginLinkRequest {
                    client_kind: ClientKind::Cli as i32,
                    host: "laptop".to_owned(),
                },
                token,
            ))
            .await
            .expect("the link starts")
            .into_inner()
            .start
        {
            Some(LinkStart::Device(challenge)) => challenge.handle.expect("a handle").value,
            other => panic!("expected a device challenge, got {other:?}"),
        };
        self.grant_octocat(user_token::ACCESS_TOKEN);
        let linked = self
            .service
            .poll_device_link(with_bearer(
                PollDeviceLinkRequest {
                    handle: Some(Secret { value: handle }),
                },
                token,
            ))
            .await
            .expect("the link is granted")
            .into_inner()
            .result;
        assert!(matches!(linked, Some(LinkPoll::Link(_))), "{linked:?}");
    }

    /// `BeginFreshSignIn` of the session `token` through `provider`, with no listener.
    async fn begin_fresh(
        &self,
        token: &str,
        provider: &str,
    ) -> Result<BeginFreshSignInResponse, Status> {
        self.begin_fresh_to(token, provider, "").await
    }

    /// `BeginFreshSignIn` of the session `token` through `provider`, naming `listener`.
    async fn begin_fresh_to(
        &self,
        token: &str,
        provider: &str,
        listener: &str,
    ) -> Result<BeginFreshSignInResponse, Status> {
        self.service
            .begin_fresh_sign_in(with_bearer(
                BeginFreshSignInRequest {
                    provider: provider.to_owned(),
                    loopback_redirect_uri: listener.to_owned(),
                },
                token,
            ))
            .await
            .map(Response::into_inner)
    }

    /// Begins a device fresh sign-in of the session `token` through the github provider: its
    /// handle.
    async fn begin_github_fresh(&self, token: &str) -> String {
        self.github.reply(200, user_token::DEVICE_CODE);
        match self.begin_fresh(token, GITHUB).await {
            Ok(BeginFreshSignInResponse {
                start: Some(FreshStart::Device(challenge)),
            }) => challenge.handle.expect("a handle").value,
            other => panic!("expected a device challenge, got {other:?}"),
        }
    }

    /// Polls the fresh sign-in of `handle` with the session `token`, after the grant.
    async fn poll_fresh(&self, token: &str, handle: &str) -> Result<FreshSession, Status> {
        let polled = self
            .service
            .poll_fresh_sign_in(with_bearer(
                PollFreshSignInRequest {
                    handle: Some(Secret {
                        value: handle.to_owned(),
                    }),
                },
                token,
            ))
            .await?
            .into_inner()
            .result;
        match polled {
            Some(FreshPoll::Session(session)) => Ok(session),
            other => panic!("the poll after the grant gives the session, not {other:?}"),
        }
    }

    /// The admin window columns of the session `token`: time, opener and purpose.
    async fn window(&self, token: &str) -> (Option<SystemTime>, Option<String>, Option<String>) {
        let row = self
            .admin
            .query_one(
                "SELECT admin_window_at, admin_window_opener, admin_purpose \
                 FROM mintswarm.sessions WHERE token_hash = $1",
                &[&TokenHash::of(token.as_bytes()).0.as_slice()],
            )
            .await
            .expect("the session is stored");
        (row.get(0), row.get(1), row.get(2))
    }

    /// `identity`'s link row: GitHub user id, state and authorisation time, if it has one.
    async fn link_row(&self, identity: &str) -> Option<(i64, String, SystemTime)> {
        self.admin
            .query_opt(
                "SELECT github_user, state, authorised_at FROM mintswarm.github_links \
                 WHERE identity = $1",
                &[&identity],
            )
            .await
            .expect("the link reads")
            .map(|row| (row.get(0), row.get(1), row.get(2)))
    }

    /// How many versions the link entries have, and how many `availability.link_changed`
    /// events are stored.
    async fn link_writes(&self) -> (i64, i64) {
        let count = |query: &'static str| {
            let admin = &self.admin;
            async move {
                admin
                    .query_one(query, &[])
                    .await
                    .expect("counts")
                    .get::<_, i64>(0)
            }
        };
        (
            count("SELECT count(*) FROM mintswarm.secret_versions WHERE name LIKE 'github-link/%'")
                .await,
            count(
                "SELECT count(*) FROM mintswarm.watch_log \
                 WHERE kind = 'availability.link_changed'",
            )
            .await,
        )
    }

    /// Whether a device login or a pre-session of `handle` is left.
    async fn flow_left(&self, handle: &str) -> bool {
        let hash = TokenHash::of(handle.as_bytes());
        let device: i64 = self
            .admin
            .query_one(
                "SELECT count(*) FROM mintswarm.device_logins WHERE handle_hash = $1",
                &[&hash.0.as_slice()],
            )
            .await
            .expect("counts")
            .get(0);
        device > 0 || self.pre_session_exists(&hash).await
    }
}

/// A closed window: every column NULL.
const CLOSED: (Option<SystemTime>, Option<String>, Option<String>) = (None, None, None);

/// An engineer of `sub` whose ID token states `auth_time`, when given.
fn fresh_engineer(sub: &str, auth_time: Option<u64>) -> TokenSpec {
    let mut spec = engineer(sub);
    if let Some(auth_time) = auth_time {
        spec.claims.insert("auth_time".to_owned(), json!(auth_time));
    }
    spec
}

/// `at` in whole seconds since the Unix epoch.
fn secs(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// `prompt` and `max_age` of a recorded request.
fn fresh_parameters(
    request: &std::collections::HashMap<String, String>,
) -> (Option<&str>, Option<&str>) {
    (
        request.get("prompt").map(String::as_str),
        request.get("max_age").map(String::as_str),
    )
}

/// What a fresh sign-in asks the issuer for: a new login, stating `auth_time`.
const FRESH: (Option<&str>, Option<&str>) = (Some("login"), Some("0"));

/// The ID token of a fresh sign-in, given the second its flow began in.
type SpecAt = fn(u64) -> TokenSpec;

/// An oidc session of `u-1` at the `sso` provider by the device grant, in a world whose issuer
/// offers it: its token and identity.
async fn oidc_device_session(world: &World) -> (String, String) {
    let grant = world
        .device_login(engineer("u-1"))
        .await
        .expect("the oidc device login opens a session");
    let token = session_token(&grant);
    let identity = world.identity_of(&token).await;
    (token, identity)
}

impl World {
    /// The identity of the session `token`.
    async fn identity_of(&self, token: &str) -> String {
        self.admin
            .query_one(
                "SELECT identity FROM mintswarm.sessions WHERE token_hash = $1",
                &[&TokenHash::of(token.as_bytes()).0.as_slice()],
            )
            .await
            .expect("the session is stored")
            .get(0)
    }

    /// Whether the session `token` is revoked.
    async fn revoked(&self, token: &str) -> bool {
        self.admin
            .query_one(
                "SELECT revoked_at IS NOT NULL FROM mintswarm.sessions WHERE token_hash = $1",
                &[&TokenHash::of(token.as_bytes()).0.as_slice()],
            )
            .await
            .expect("the session is stored")
            .get(0)
    }

    /// Revokes the session `token`.
    async fn revoke(&self, token: &str) {
        self.admin
            .execute(
                "UPDATE mintswarm.sessions SET revoked_at = now() WHERE token_hash = $1",
                &[&TokenHash::of(token.as_bytes()).0.as_slice()],
            )
            .await
            .expect("the session is revoked");
    }

    /// `CompleteFreshSignIn` of the session `token` through `sso` with `code` and `state`.
    async fn complete_fresh(
        &self,
        token: &str,
        code: &str,
        state: &str,
    ) -> Result<FreshSession, Status> {
        self.service
            .complete_fresh_sign_in(with_bearer(
                CompleteFreshSignInRequest {
                    provider: SSO.to_owned(),
                    redirect: Some(LoopbackRedirect {
                        code: Some(Secret {
                            value: code.to_owned(),
                        }),
                        state: state.to_owned(),
                    }),
                },
                token,
            ))
            .await
            .map(|response| response.into_inner().session.expect("a session"))
    }

    /// Begins a loopback fresh sign-in of the session `token` through `sso` and signs in at the
    /// issuer, which issues `spec` of the second the flow began in: the code and state.
    async fn browse_oidc_fresh(&self, token: &str, spec: SpecAt) -> (String, String) {
        let began = secs(self.clock.now());
        let url = match self.begin_fresh_to(token, SSO, LISTENER).await {
            Ok(BeginFreshSignInResponse {
                start: Some(FreshStart::Redirect(redirect)),
            }) => redirect.url,
            other => panic!("expected a redirect, got {other:?}"),
        };
        self.issuer.set_token(spec(began));
        let (code, state, back) = Self::browse(&url).await;
        assert_eq!(back, LISTENER, "the issuer returns to the listener");
        (code, state)
    }

    /// A loopback fresh sign-in of the session `token` through `sso`, its ID token `spec`.
    async fn oidc_loopback_fresh(&self, token: &str, spec: SpecAt) -> Result<FreshSession, Status> {
        let (code, state) = self.browse_oidc_fresh(token, spec).await;
        self.complete_fresh(token, &code, &state).await
    }

    /// Begins a device fresh sign-in of the session `token` through `sso`: its handle and the
    /// second it began in.
    async fn begin_oidc_device_fresh(&self, token: &str) -> (String, u64) {
        let began = secs(self.clock.now());
        match self.begin_fresh(token, SSO).await {
            Ok(BeginFreshSignInResponse {
                start: Some(FreshStart::Device(challenge)),
            }) => (challenge.handle.expect("a handle").value, began),
            other => panic!("expected a device challenge, got {other:?}"),
        }
    }

    /// A device fresh sign-in of the session `token` through `sso`, its ID token `spec`:
    /// pending, then granted.
    async fn oidc_device_fresh(&self, token: &str, spec: SpecAt) -> Result<FreshSession, Status> {
        let (handle, began) = self.begin_oidc_device_fresh(token).await;
        self.issuer.set_token(spec(began));
        self.clock.advance(INTERVAL);
        let pending = self
            .service
            .poll_fresh_sign_in(with_bearer(
                PollFreshSignInRequest {
                    handle: Some(Secret {
                        value: handle.clone(),
                    }),
                },
                token,
            ))
            .await?
            .into_inner()
            .result;
        assert!(
            matches!(pending, Some(FreshPoll::Pending(_))),
            "{pending:?}"
        );
        self.issuer.approve_devices();
        self.clock.advance(INTERVAL);
        let polled = self.poll_fresh(token, &handle).await;
        if polled.is_err() {
            assert!(
                !self.flow_left(&handle).await,
                "a refused flow is forgotten"
            );
        }
        polled
    }

    /// The window rules on the session `token`'s window at the clock's time: whether the
    /// confirm hook confirms `branch_protection`, what the window step answers for it, and the
    /// admin check's answer for `accept_owners` to a bootstrap operator under the fallback.
    async fn window_rules(&self, token: &str) -> (bool, WindowStep, AdminAnswer) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let session = sessions::find_by_token_hash(&tx, &TokenHash::of(token.as_bytes()))
            .await
            .expect("the session reads")
            .expect("the session is stored");
        let now = self.clock.now();
        let mut facts = Facts::new(true, session.client_kind.clone(), true, GitHost::default());
        facts.admin_window = session.admin_window();
        facts.admin_window_length = DEFAULT_ADMIN_WINDOW;
        facts.now = now;
        let hook = admin_window::confirm_hook()(&facts, ActionKind::BranchProtection);
        let step = admin_window::perform(
            &tx,
            &session.id,
            &admin_window::purpose(ActionKind::BranchProtection),
            AdminScope::GitHub,
            DEFAULT_ADMIN_WINDOW,
            now,
        )
        .await
        .expect("the window step runs");
        let project = ProjectId("widgets".to_owned());
        let answer = admin_check::decide(
            &AdminFacts {
                session: &session,
                window_length: DEFAULT_ADMIN_WINDOW,
                now,
                act_as_user: true,
                action_project: Some(project.clone()),
                config_project: Some(project),
                config_owners: Vec::new(),
                project_owners: Vec::new(),
                link: None,
                bootstrap_operator: true,
            },
            ActionKind::AcceptOwners,
            Via::PlaneRecord,
        );
        // Nothing the step wrote is kept.
        let _ = tx.rollback().await;
        (hook, step, answer)
    }
}

/// The opened window of `auth_time`: every purpose, opened by `oidc_fresh_sign_in`.
fn oidc_window(auth_time: u64) -> (Option<SystemTime>, Option<String>, Option<String>) {
    (
        Some(at(auth_time)),
        Some("oidc_fresh_sign_in".to_owned()),
        None,
    )
}

/// The ID tokens a fresh sign-in refuses for `u-1`, given the second its flow began in: an
/// early, a missing and a far-future `auth_time`, another subject, and a claim-rule miss.
const REFUSED: [(&str, SpecAt); 5] = [
    ("an early auth_time", |began| {
        fresh_engineer("u-1", Some(began - 1))
    }),
    ("no auth_time", |_| fresh_engineer("u-1", None)),
    ("a far-future auth_time", |began| {
        fresh_engineer("u-1", Some(began + 3_600))
    }),
    ("another subject", |began| {
        fresh_engineer("u-2", Some(began))
    }),
    ("a claim-rule miss", |began| {
        TokenSpec::of("u-1", json!({"groups": ["staff"], "auth_time": began}))
    }),
];

#[tokio::test]
async fn an_oidc_loopback_fresh_sign_in_asks_for_a_new_login_and_opens_at_auth_time() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    let sessions = world.count("sessions").await;
    let began = secs(world.clock.now());
    let session = world
        .oidc_loopback_fresh(&token, |began| fresh_engineer("u-1", Some(began)))
        .await
        .expect("an auth_time of the flow's second opens the window");
    assert!(session.admin_window.expect("the window is shown").open);
    assert_eq!(
        fresh_parameters(world.issuer.authorise_requests().last().expect("a request")),
        FRESH
    );
    assert_eq!(world.window(&token).await, oidc_window(began));
    assert_eq!(world.count("sessions").await, sessions, "no session opens");
    world.clock.advance(Duration::from_secs(10));
    let later = secs(world.clock.now()) + 5;
    world
        .oidc_loopback_fresh(&token, |began| fresh_engineer("u-1", Some(began + 5)))
        .await
        .expect("a later auth_time opens the window");
    assert_eq!(world.window(&token).await, oidc_window(later));
}

#[tokio::test]
async fn an_oidc_device_fresh_sign_in_asks_for_a_new_login_and_opens_at_auth_time() {
    let world = setup(true, true).await;
    let (token, _) = oidc_device_session(&world).await;
    assert_eq!(
        fresh_parameters(world.issuer.device_requests().last().expect("a request")),
        (None, None),
        "a login asks for no new login"
    );
    let began = secs(world.clock.now());
    world
        .oidc_device_fresh(&token, |began| fresh_engineer("u-1", Some(began)))
        .await
        .expect("an auth_time of the flow's second opens the window");
    assert_eq!(
        fresh_parameters(world.issuer.device_requests().last().expect("a request")),
        FRESH
    );
    assert_eq!(world.window(&token).await, oidc_window(began));
    let later = secs(world.clock.now()) + 7;
    world
        .oidc_device_fresh(&token, |began| fresh_engineer("u-1", Some(began + 7)))
        .await
        .expect("a later auth_time opens the window");
    assert_eq!(world.window(&token).await, oidc_window(later));
}

#[tokio::test]
async fn an_oidc_loopback_fresh_sign_in_refuses_what_shows_no_new_login_of_the_subject() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    for (case, spec) in REFUSED {
        assert_code(
            world.oidc_loopback_fresh(&token, spec).await,
            Code::PermissionDenied,
        );
        assert_eq!(world.window(&token).await, CLOSED, "{case}");
        assert!(
            !world.revoked(&token).await,
            "{case}: the session stays live"
        );
    }
    assert_eq!(world.unused_pre_sessions().await, 0, "each flow is spent");
}

#[tokio::test]
async fn an_oidc_device_fresh_sign_in_refuses_what_shows_no_new_login_of_the_subject() {
    let world = setup(true, true).await;
    let (token, _) = oidc_device_session(&world).await;
    for (case, spec) in REFUSED {
        assert_code(
            world.oidc_device_fresh(&token, spec).await,
            Code::PermissionDenied,
        );
        assert_eq!(world.window(&token).await, CLOSED, "{case}");
        assert!(
            !world.revoked(&token).await,
            "{case}: the session stays live"
        );
    }
}

#[tokio::test]
async fn an_oidc_fresh_sign_in_of_a_session_ended_meanwhile_is_refused() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    let (code, state) = world
        .browse_oidc_fresh(&token, |began| fresh_engineer("u-1", Some(began)))
        .await;
    world.revoke(&token).await;
    assert_code(
        world.complete_fresh(&token, &code, &state).await,
        Code::Unauthenticated,
    );
    assert_eq!(world.window(&token).await, CLOSED);
    let world = setup(true, true).await;
    let (token, _) = oidc_device_session(&world).await;
    let (handle, began) = world.begin_oidc_device_fresh(&token).await;
    world.issuer.set_token(fresh_engineer("u-1", Some(began)));
    world.issuer.approve_devices();
    world.revoke(&token).await;
    world.clock.advance(INTERVAL);
    assert_code(
        world.poll_fresh(&token, &handle).await,
        Code::Unauthenticated,
    );
    assert_eq!(world.window(&token).await, CLOSED);
}

#[tokio::test]
async fn an_oidc_fresh_sign_in_without_a_device_grant_needs_a_loopback_listener() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    let pre_sessions = world.count("pre_sessions").await;
    for listener in ["", "http://localhost:49152/callback"] {
        assert_code(
            world.begin_fresh_to(&token, SSO, listener).await,
            Code::InvalidArgument,
        );
    }
    assert_eq!(world.count("pre_sessions").await, pre_sessions);
    assert_eq!(world.window(&token).await, CLOSED);
}

#[tokio::test]
async fn an_oidc_fresh_sign_in_and_a_login_never_complete_each_other() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    // A login's pre-session at CompleteFreshSignIn: refused, and left for its login.
    world
        .issuer
        .set_token(fresh_engineer("u-1", Some(secs(world.clock.now()))));
    let url = world.begin_redirect(SSO).await;
    let (code, state, _) = World::browse(&url).await;
    assert_code(
        world.complete_fresh(&token, &code, &state).await,
        Code::PermissionDenied,
    );
    assert_eq!(world.window(&token).await, CLOSED);
    world
        .service
        .complete_login(Request::new(complete_request(SSO, &code, &state)))
        .await
        .expect("the login's pre-session still completes its login");
    // A fresh sign-in's pre-session at CompleteLogin: refused, and left for its fresh sign-in.
    let (code, state) = world
        .browse_oidc_fresh(&token, |began| fresh_engineer("u-1", Some(began)))
        .await;
    let sessions = world.count("sessions").await;
    assert_code(
        world
            .service
            .complete_login(Request::new(complete_request(SSO, &code, &state)))
            .await,
        Code::Unauthenticated,
    );
    assert_eq!(world.count("sessions").await, sessions);
    world
        .complete_fresh(&token, &code, &state)
        .await
        .expect("the fresh sign-in's pre-session still completes it");
    // A device fresh sign-in's handle at PollDeviceLogin.
    let world = setup(true, true).await;
    let (token, _) = oidc_device_session(&world).await;
    let (handle, began) = world.begin_oidc_device_fresh(&token).await;
    world.issuer.set_token(fresh_engineer("u-1", Some(began)));
    world.issuer.approve_devices();
    world.clock.advance(INTERVAL);
    let sessions = world.count("sessions").await;
    assert_code(
        world
            .service
            .poll_device_login(Request::new(PollDeviceLoginRequest {
                handle: Some(Secret {
                    value: handle.clone(),
                }),
            }))
            .await,
        Code::NotFound,
    );
    assert_eq!(world.count("sessions").await, sessions);
    world
        .poll_fresh(&token, &handle)
        .await
        .expect("the handle still completes its fresh sign-in");
}

#[tokio::test]
async fn an_oidc_fresh_sign_in_window_holds_accept_owners_but_not_branch_protection() {
    for device_grant in [false, true] {
        let world = setup(device_grant, true).await;
        let token = if device_grant {
            let (token, _) = oidc_device_session(&world).await;
            world
                .oidc_device_fresh(&token, |began| fresh_engineer("u-1", Some(began)))
                .await
                .expect("the window opens");
            token
        } else {
            let (token, _) = oidc_session(&world).await;
            world
                .oidc_loopback_fresh(&token, |began| fresh_engineer("u-1", Some(began)))
                .await
                .expect("the window opens");
            token
        };
        assert_eq!(
            world.window_rules(&token).await,
            (true, WindowStep::Confirm, AdminAnswer::Allowed),
            "device grant {device_grant}"
        );
    }
}

#[tokio::test]
async fn an_oidc_fresh_sign_in_through_the_start_route_asks_for_a_new_login_and_opens_at_auth_time()
{
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    let web = world.web();
    let web = &web;
    let start = || {
        web.start_oidc(StartRequest {
            provider: Some(SSO),
            purpose: Some("fresh_sign_in"),
            return_to: Some("/settings"),
            session: Some(&token),
            proxy: &[],
        })
    };
    let complete = |pre_session: String, code: String, state: String| async move {
        web.oidc_callback(CallbackRequest {
            pre_session: Some(&pre_session),
            state: Some(&state),
            code: Some(&code),
            error: None,
        })
        .await
    };
    // An early auth_time is refused.
    let began = secs(world.clock.now());
    let started = start().await.expect("the fresh sign-in starts");
    assert_eq!(
        (
            query_value(&started.location, "prompt").as_deref(),
            query_value(&started.location, "max_age").as_deref()
        ),
        FRESH
    );
    world
        .issuer
        .set_token(fresh_engineer("u-1", Some(began - 1)));
    let (code, state, _) = World::browse(&started.location).await;
    assert_eq!(
        fresh_parameters(world.issuer.authorise_requests().last().expect("a request")),
        FRESH
    );
    let refused = complete(started.pre_session.expose().to_owned(), code, state)
        .await
        .expect_err("an early auth_time is refused");
    assert_eq!(
        (refused.code, refused.reason),
        (Code::PermissionDenied, "NOT_REAUTHENTICATED")
    );
    assert_eq!(world.window(&token).await, CLOSED);
    assert!(!world.revoked(&token).await);
    // An auth_time of the flow's second opens the window.
    let began = secs(world.clock.now());
    let started = start().await.expect("the fresh sign-in starts");
    world.issuer.set_token(fresh_engineer("u-1", Some(began)));
    let (code, state, _) = World::browse(&started.location).await;
    let sessions = world.count("sessions").await;
    match complete(started.pre_session.expose().to_owned(), code, state).await {
        Ok(CallbackOutcome::WindowOpened { location }) => {
            assert_eq!(location, format!("{ORIGIN}/settings"));
        }
        other => panic!("the window opens, not {other:?}"),
    }
    assert_eq!(world.window(&token).await, oidc_window(began));
    assert_eq!(world.count("sessions").await, sessions, "no session opens");
    assert_eq!(
        world.window_rules(&token).await,
        (true, WindowStep::Confirm, AdminAnswer::Allowed)
    );
    // A session ended before the callback is refused.
    let started = start().await.expect("the fresh sign-in starts");
    world.issuer.set_token(fresh_engineer("u-1", Some(began)));
    let (code, state, _) = World::browse(&started.location).await;
    world.revoke(&token).await;
    let refused = complete(started.pre_session.expose().to_owned(), code, state)
        .await
        .expect_err("an ended session is refused");
    assert_eq!(
        (refused.code, refused.reason),
        (Code::Unauthenticated, "SESSION_REQUIRED")
    );
}

#[tokio::test]
async fn an_unlinked_oidc_session_naming_github_is_invalid_argument() {
    let world = setup(false, true).await;
    let (token, _) = oidc_session(&world).await;
    let pre_sessions = world.count("pre_sessions").await;
    assert_code(
        world.begin_fresh(&token, GITHUB).await,
        Code::InvalidArgument,
    );
    assert_eq!(world.count("pre_sessions").await, pre_sessions);
    assert!(world.github.requests().is_empty());
}

#[tokio::test]
async fn a_linked_oidc_sessions_github_fresh_sign_in_opens_its_window() {
    let world = setup(false, true).await;
    let (token, identity) = oidc_session(&world).await;
    world.link_octocat(&token).await;
    let sessions = world.count("sessions").await;
    let (versions, events) = world.link_writes().await;
    let handle = world.begin_github_fresh(&token).await;
    world.grant_octocat(user_token::REFRESHED_TOKEN);
    let now = world.clock.now();
    let session = world
        .poll_fresh(&token, &handle)
        .await
        .expect("the linked account opens the window");
    let window = session.admin_window.expect("the window is shown");
    assert!(window.open, "{window:?}");
    assert_eq!(
        world.window(&token).await,
        (Some(now), Some("github_fresh_sign_in".to_owned()), None)
    );
    assert_eq!(
        world.link_row(&identity).await,
        Some((OCTOCAT_ID, "LINK_STATE_ACTIVE".to_owned(), now))
    );
    assert_eq!(world.link_writes().await, (versions + 1, events + 1));
    assert_eq!(world.count("sessions").await, sessions);
    let (hook, step, _) = world.window_rules(&token).await;
    assert!(!hook, "the hook does not confirm branch_protection");
    assert_eq!(step, WindowStep::Reset, "the window step holds it");
}

#[tokio::test]
async fn a_linked_oidc_sessions_link_deleted_before_the_grant_is_refused_and_no_link_is_created() {
    let world = setup(false, true).await;
    let (token, identity) = oidc_session(&world).await;
    world.link_octocat(&token).await;
    let handle = world.begin_github_fresh(&token).await;
    world
        .admin
        .execute(
            "DELETE FROM mintswarm.github_links WHERE identity = $1",
            &[&identity],
        )
        .await
        .expect("the link is deleted");
    let (versions, events) = world.link_writes().await;
    world.grant_octocat(user_token::REFRESHED_TOKEN);
    assert_code(
        world.poll_fresh(&token, &handle).await,
        Code::FailedPrecondition,
    );
    assert_eq!(world.link_row(&identity).await, None, "no link is created");
    assert_eq!(world.count("github_links").await, 0);
    assert_eq!(world.link_writes().await, (versions, events));
    assert_eq!(world.window(&token).await, CLOSED);
    assert!(!world.flow_left(&handle).await, "the flow is forgotten");
}

#[tokio::test]
async fn a_linked_oidc_sessions_refresh_failed_link_is_refused_and_kept() {
    let world = setup(false, true).await;
    let (token, identity) = oidc_session(&world).await;
    world.link_octocat(&token).await;
    let handle = world.begin_github_fresh(&token).await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.github_links SET state = 'LINK_STATE_REFRESH_FAILED' \
             WHERE identity = $1",
            &[&identity],
        )
        .await
        .expect("the link breaks");
    let link = world.link_row(&identity).await;
    let writes = world.link_writes().await;
    world.grant_octocat(user_token::REFRESHED_TOKEN);
    assert_code(
        world.poll_fresh(&token, &handle).await,
        Code::FailedPrecondition,
    );
    assert_eq!(
        world.link_row(&identity).await,
        link,
        "the link keeps its state"
    );
    assert_eq!(world.link_writes().await, writes, "and its pair");
    assert_eq!(world.window(&token).await, CLOSED);
}

#[tokio::test]
async fn begin_fresh_sign_in_on_a_revoked_link_is_failed_precondition() {
    let world = setup(false, true).await;
    let (token, identity) = oidc_session(&world).await;
    world.link_octocat(&token).await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.github_links SET state = 'LINK_STATE_REVOKED' WHERE identity = $1",
            &[&identity],
        )
        .await
        .expect("the link is revoked");
    let pre_sessions = world.count("pre_sessions").await;
    let sent = world.github.requests().len();
    assert_code(
        world.begin_fresh(&token, GITHUB).await,
        Code::FailedPrecondition,
    );
    assert_eq!(
        world.count("pre_sessions").await,
        pre_sessions,
        "no pre-session is stored"
    );
    assert_eq!(world.github.requests().len(), sent);
}

#[tokio::test]
async fn an_oidc_session_links_through_the_file_github_provider_beside_a_settings_one() {
    let world = setup(false, true).await;
    let settings = BTreeMap::from([(
        ProviderId("gh-settings".to_owned()),
        ProviderSettings {
            kind: ProviderKind::GitHub(GitHubAdmission {
                organisations: Vec::new(),
                logins: vec!["octocat".to_owned()],
                role: None,
            }),
            session_limits: SessionLimits::default(),
        },
    )]);
    let refused = world.service.login_providers().serve_settings(
        &settings,
        None,
        &BTreeMap::new(),
        &RevId(format!("{:040x}", 1)),
    );
    assert!(refused.is_empty(), "{refused:?}");
    let listed: Vec<(String, i32)> = world
        .service
        .list_providers(Request::new(ListProvidersRequest {}))
        .await
        .expect("the providers list")
        .into_inner()
        .providers
        .into_iter()
        .map(|provider| (provider.id, provider.kind))
        .collect();
    assert!(
        listed.contains(&("gh-settings".to_owned(), WireKind::Github as i32)),
        "{listed:?}"
    );
    let (token, identity) = oidc_session(&world).await;
    world.link_octocat(&token).await;
    let handle = world.begin_github_fresh(&token).await;
    world.grant_octocat(user_token::REFRESHED_TOKEN);
    let now = world.clock.now();
    world
        .poll_fresh(&token, &handle)
        .await
        .expect("the file's github provider opens the window");
    assert_eq!(
        world.link_row(&identity).await,
        Some((OCTOCAT_ID, "LINK_STATE_ACTIVE".to_owned(), now))
    );
    assert_code(
        world.begin_fresh(&token, "gh-settings").await,
        Code::InvalidArgument,
    );
}
