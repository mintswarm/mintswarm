//! The HTTP edge's web sign-in flows against Postgres and a scripted local GitHub, with an
//! injected clock: the start route's authorise URL and stored pre-session, every refused
//! callback changing nothing, an `error` callback spending the pre-session only with the
//! matching `state`, a successful callback writing the GitHub link, two concurrent callbacks with
//! one cookie, a `link` callback linking the signed-in identity and its refusals of an account
//! linked elsewhere and of a different GitHub user, the web device fallback's poll,
//! `PollDeviceLogin` refusing a web device login, the start refused on an insecure public
//! origin, and a `fresh_sign_in` callback opening the signed-in session's window with no new
//! session, refusing another account, and its start refusing a non-interactive session. No real
//! credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{GitHubAdmission, InstallationSettings, ProviderKind, ProviderSettings};
use mintswarm_core::auth_service::repo_roles::{
    RepoRoleCache, RoleRead, RoleReadError, RoleReader,
};
use mintswarm_core::auth_service::web::{
    CALLBACK_PATH, CallbackOutcome, CallbackRequest, DevicePoll, SignedIn, StartRequest, Started,
    WebSignIn,
};
use mintswarm_core::auth_service::{AuthServiceImpl, Clock, GitHubLinks, GitHubLogin};
use mintswarm_core::auth_store::{login_tokens, pre_sessions};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    DEFAULT_ABSOLUTE_LIMIT, DEFAULT_ADMIN_WINDOW, LoginToken, PreSession, SecretRef, SessionLimits,
    TokenHash,
};
use mintswarm_domain::ids::{GitHubUserId, ProviderId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::user_token;
use mintswarm_github::{RetryPolicy, SecretBytes, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    ClientKind, CompleteLoginRequest, PollDeviceLoginRequest, UnlinkRequest,
};
use mintswarm_proto::common::v1::Secret;
use serde_json::Value;
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request};

/// The github provider's id.
const GITHUB: &str = "github";
/// The plane's public origin in most tests.
const ORIGIN: &str = "https://plane.example.test:8443";
/// The device flow's interval in `device-code.json`.
const INTERVAL: Duration = Duration::from_secs(5);
/// GitHub's answer to a poll before the person has authorised.
const PENDING: &str = r#"{"error": "authorization_pending"}"#;
/// The sign-in App's id, which the links name.
const APP_ID: u64 = 4_242;
/// The GitHub numeric user id of the `user.json` fixture.
const OCTOCAT_ID: i64 = 583_231;
/// The second admitted GitHub user.
const HUBOT_ID: i64 = 7_001;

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

    fn advance(&self, by: Duration) {
        *self.0.lock().expect("the clock is not poisoned") += by;
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().expect("the clock is not poisoned")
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

/// A role reader that serves no repository.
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

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

/// The `/user` reply of `login` with GitHub user id `id`.
fn user(login: &str, id: i64) -> String {
    format!(r#"{{"login": "{login}", "id": {id}, "type": "User"}}"#)
}

/// The access and refresh tokens of the token reply `body`.
fn tokens_of(body: &str) -> [String; 2] {
    let body: Value = serde_json::from_str(body).expect("the fixture parses");
    ["access_token", "refresh_token"].map(|key| {
        body.get(key)
            .and_then(Value::as_str)
            .expect("the fixture holds the token")
            .to_owned()
    })
}

fn with_bearer<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.metadata_mut().insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {token}")).expect("the value is valid metadata"),
    );
    request
}

/// The token provider's id.
const TOKEN_PROVIDER: &str = "token";
/// A static login token of the token provider.
const CI_TOKEN: &str = "ci-login-token-marker-5e2b8d";

/// The settings with one github provider admitting `octocat` and `hubot` by the login list,
/// and one token provider.
fn settings() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([
        (
            ProviderId(TOKEN_PROVIDER.to_owned()),
            ProviderSettings {
                kind: ProviderKind::Token,
                session_limits: SessionLimits::default(),
            },
        ),
        (
            ProviderId(GITHUB.to_owned()),
            ProviderSettings {
                kind: ProviderKind::GitHub(GitHubAdmission {
                    organisations: Vec::new(),
                    logins: vec!["octocat".to_owned(), "hubot".to_owned()],
                    role: None,
                }),
                session_limits: SessionLimits::default(),
            },
        ),
    ])
}

fn installation(origin: &str) -> InstallationSettings {
    InstallationSettings {
        public_origin: origin.to_owned(),
        webhook_urls: BTreeMap::new(),
        config_repository: None,
        ownership: None,
        admin_window: DEFAULT_ADMIN_WINDOW,
    }
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    github: Responder,
    store: PgSecretStore,
    service: AuthServiceImpl,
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

/// The sign-in App's client on `github` with its client secret.
fn code_client_on(github: &Responder, clock: &TestClock) -> Arc<UserTokenClient> {
    Arc::new(
        UserTokenClient::new(&github.base, &github.base, "Iv23liTestClient")
            .expect("the client builds")
            .with_clock(clock.github())
            .with_retry(single_attempt())
            .with_client_secret(SecretBytes::new(b"client-secret".to_vec())),
    )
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
        .max_size(6)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let clock = TestClock::new();
    let github = Responder::start().await;
    let users = UserTokenClient::new(&github.base, &github.base, "Iv23liTestClient")
        .expect("the client builds")
        .with_clock(clock.github())
        .with_retry(single_attempt());
    let roles = RepoRoleCache::new(pool.clone(), Arc::new(NoRoles), Vec::new(), clock.clock());
    let login = GitHubLogin {
        users: Arc::new(users),
        roles,
    };
    let store = test_store().await;
    let links = GitHubLinks::new(store.clone(), APP_ID, Some(code_client_on(&github, &clock)));
    let service = AuthServiceImpl::serving(pool.clone(), &settings(), Some(login), clock.clock())
        .with_links(links);
    World {
        _db: db,
        pool,
        admin,
        clock,
        github,
        store,
        service,
    }
}

impl World {
    /// The sign-in App's client with its client secret.
    fn code_client(&self) -> Arc<UserTokenClient> {
        code_client_on(&self.github, &self.clock)
    }

    /// The `github_links` rows: identity, GitHub user id, login, App id and token reference.
    async fn links(&self) -> Vec<(String, i64, String, i64, String)> {
        self.admin
            .query(
                "SELECT identity, github_user, login, app_id, token_ref \
                 FROM mintswarm.github_links ORDER BY identity",
                &[],
            )
            .await
            .expect("the links read")
            .into_iter()
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
            .collect()
    }

    /// The identity of the session whose token is `token`.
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

    /// The versions of entry `name`, oldest first.
    async fn versions(&self, name: &str) -> Vec<uuid::Uuid> {
        self.admin
            .query(
                "SELECT version FROM mintswarm.secret_versions WHERE name = $1 ORDER BY version",
                &[&name],
            )
            .await
            .expect("the versions read")
            .into_iter()
            .map(|row| row.get(0))
            .collect()
    }

    /// The access and refresh tokens the newest version of entry `name` holds.
    async fn entry_tokens(&self, name: &str) -> [Option<String>; 2] {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let entry = self
            .store
            .read(&tx, &SecretRef(name.to_owned()))
            .await
            .expect("the entry reads")
            .expect("the entry has a version");
        let _ = tx.rollback().await;
        let json: Value = serde_json::from_slice(entry.value.expose()).expect("the entry is JSON");
        ["access", "refresh"].map(|key| json.get(key).and_then(Value::as_str).map(str::to_owned))
    }

    /// Whether any row of any table of the plane holds `text` in plain text.
    async fn any_row_holds(&self, text: &str) -> bool {
        let tables: Vec<String> = self
            .admin
            .query(
                "SELECT table_name::text FROM information_schema.tables \
                 WHERE table_schema = 'mintswarm' AND table_type = 'BASE TABLE'",
                &[],
            )
            .await
            .expect("the tables list")
            .into_iter()
            .map(|row| row.get(0))
            .collect();
        for table in tables {
            let rows = self
                .admin
                .query(&format!("SELECT t::text FROM mintswarm.{table} t"), &[])
                .await
                .expect("the table reads");
            if rows
                .iter()
                .any(|row| row.get::<_, String>(0).contains(text))
            {
                return true;
            }
        }
        false
    }

    /// Unlinks the identity of the session `token`, GitHub revoking the grant.
    async fn unlink(&self, token: &str) {
        self.github.reply(204, "");
        self.service
            .unlink(with_bearer(UnlinkRequest {}, token))
            .await
            .expect("the identity unlinks");
    }

    /// A redirect sign-in as `login` of id `id`, granted `token_reply`.
    async fn sign_in_as(
        &self,
        web: &WebSignIn,
        login: &str,
        id: i64,
        token_reply: &str,
    ) -> SignedIn {
        let start = started(web, "/").await;
        let state = state_of(&start.location);
        self.github.reply(200, token_reply);
        self.github.reply(200, user(login, id));
        match web
            .callback(callback(Some(start.pre_session.expose()), Some(&state)))
            .await
            .expect("the callback signs in")
        {
            CallbackOutcome::SignedIn(signed) => signed,
            other => panic!("expected a sign-in, got {other:?}"),
        }
    }

    /// Starts a link of the session `token`'s identity and completes its callback, GitHub
    /// granting `token_reply` to the person `user_reply` names.
    async fn link_callback(
        &self,
        web: &WebSignIn,
        token: &str,
        token_reply: &str,
        user_reply: String,
    ) -> Result<CallbackOutcome, mintswarm_core::auth_service::web::WebRefusal> {
        let start = web
            .start(StartRequest {
                return_to: Some("/settings/link"),
                purpose: Some("link"),
                session: Some(token),
                ..StartRequest::default()
            })
            .await
            .expect("a signed-in session starts a link");
        let state = state_of(&start.location);
        self.github.reply(200, token_reply);
        self.github.reply(200, user_reply);
        web.callback(callback(Some(start.pre_session.expose()), Some(&state)))
            .await
    }

    /// The web sign-in on `origin`, with the redirect flow.
    fn redirecting(&self, origin: &str) -> WebSignIn {
        self.service
            .web_sign_in(installation(origin), Some(self.code_client()))
    }

    /// The web sign-in on `origin`, with the device fallback.
    fn falling_back(&self, origin: &str) -> WebSignIn {
        self.service.web_sign_in(installation(origin), None)
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the table counts its rows")
            .get(0)
    }

    async fn pre_session(&self, cookie: &str) -> PreSession {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let found = pre_sessions::find(&tx, &TokenHash::of(cookie.as_bytes()))
            .await
            .expect("the pre-session reads")
            .expect("the pre-session is stored");
        let _ = tx.rollback().await;
        found
    }

    /// How many token requests GitHub received.
    fn token_requests(&self) -> usize {
        self.github
            .requests()
            .iter()
            .filter(|request| request.path == "/login/oauth/access_token")
            .count()
    }
}

async fn started(web: &WebSignIn, return_to: &str) -> Started {
    web.start(StartRequest {
        return_to: Some(return_to),
        ..StartRequest::default()
    })
    .await
    .expect("the flow starts")
}

/// The `state` of an authorise URL.
fn state_of(location: &str) -> String {
    query(location, "state").expect("the URL carries a state")
}

fn query(location: &str, name: &str) -> Option<String> {
    query_pairs(location)
        .into_iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

/// The query pairs of `location`, percent-decoded.
fn query_pairs(location: &str) -> Vec<(String, String)> {
    let query = location.split_once('?').map_or("", |(_, query)| query);
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (decode(key), decode(value)))
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).expect("ASCII");
                out.push(u8::from_str_radix(hex, 16).expect("hex"));
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).expect("UTF-8")
}

/// A callback with `cookie`, `state` and a code.
fn callback<'a>(cookie: Option<&'a str>, state: Option<&'a str>) -> CallbackRequest<'a> {
    CallbackRequest {
        pre_session: cookie,
        state,
        code: Some("the-code"),
        error: None,
    }
}

/// Scripts GitHub's replies to a granted exchange and `GET /user`.
fn grant(github: &Responder) {
    github.reply(200, user_token::ACCESS_TOKEN);
    github.reply(200, user_token::USER);
}

/// A successful sign-in through the redirect.
async fn sign_in(world: &World, web: &WebSignIn) -> SignedIn {
    let start = started(web, "/items/1").await;
    let state = state_of(&start.location);
    grant(&world.github);
    match web
        .callback(callback(Some(start.pre_session.expose()), Some(&state)))
        .await
        .expect("the callback signs in")
    {
        CallbackOutcome::SignedIn(signed) => signed,
        other => panic!("expected a sign-in, got {other:?}"),
    }
}

#[tokio::test]
async fn the_start_gives_the_authorise_url_and_stores_the_pre_session() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let start = started(&web, "/items/1").await;
    assert!(
        start
            .location
            .starts_with(&format!("{}/login/oauth/authorize?", world.github.base)),
        "{}",
        start.location
    );
    assert_eq!(
        query(&start.location, "redirect_uri").as_deref(),
        Some(format!("{ORIGIN}{CALLBACK_PATH}").as_str())
    );
    assert_eq!(
        query(&start.location, "code_challenge_method").as_deref(),
        Some("S256")
    );
    let stored = world.pre_session(start.pre_session.expose()).await;
    assert_eq!(stored.provider, ProviderId(GITHUB.to_owned()));
    assert_eq!(stored.return_to.as_deref(), Some("/items/1"));
    assert_eq!(
        stored.state.as_deref(),
        Some(state_of(&start.location).as_str())
    );
    assert!(stored.pkce_verifier.is_some());
    assert!(stored.used_at.is_none());
    assert!(!format!("{start:?}").contains(start.pre_session.expose()));
    // Nothing went to GitHub.
    assert!(world.github.requests().is_empty());
}

#[tokio::test]
async fn the_start_refuses_a_bad_return_to_an_unknown_provider_and_purpose() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    for (request, reason) in [
        (
            StartRequest {
                return_to: Some("//evil.example"),
                ..StartRequest::default()
            },
            "RETURN_TO_INVALID",
        ),
        (
            StartRequest {
                provider: Some("other"),
                ..StartRequest::default()
            },
            "PROVIDER_UNKNOWN",
        ),
        (
            StartRequest {
                purpose: Some("device_fallback"),
                ..StartRequest::default()
            },
            "PURPOSE_INVALID",
        ),
    ] {
        let refusal = web.start(request).await.expect_err("refused");
        assert_eq!(refusal.code, Code::InvalidArgument);
        assert_eq!(refusal.reason, reason);
    }
    let refusal = web
        .start(StartRequest {
            purpose: Some("link"),
            ..StartRequest::default()
        })
        .await
        .expect_err("a link needs a session");
    assert_eq!(refusal.code, Code::Unauthenticated);
    assert_eq!(world.count("pre_sessions").await, 0);
}

#[tokio::test]
async fn every_refused_callback_changes_nothing() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let start = started(&web, "/items/1").await;
    let cookie = start.pre_session.expose().to_owned();
    let state = state_of(&start.location);
    let other = started(&web, "/").await;
    let other_state = state_of(&other.location);
    let refused = [
        callback(None, Some(&state)),
        callback(Some("a-foreign-cookie"), Some(&state)),
        callback(Some(&cookie), Some(&other_state)),
        callback(Some(&cookie), None),
        CallbackRequest {
            pre_session: Some(&cookie),
            state: Some(&other_state),
            code: None,
            error: Some("access_denied"),
        },
        CallbackRequest {
            pre_session: Some(&cookie),
            state: None,
            code: None,
            error: Some("access_denied"),
        },
    ];
    for request in refused {
        let refusal = web.callback(request).await.expect_err("refused");
        assert_eq!(refusal.code, Code::PermissionDenied, "{request:?}");
        assert!(
            matches!(refusal.reason, "PRE_SESSION_INVALID" | "STATE_MISMATCH"),
            "{refusal:?}"
        );
        assert!(world.pre_session(&cookie).await.used_at.is_none());
    }
    assert_eq!(world.count("sessions").await, 0);
    assert_eq!(world.token_requests(), 0);

    // An expired pre-session, at exactly its lifetime.
    world.clock.advance(Duration::from_secs(600));
    let refusal = web
        .callback(callback(Some(&cookie), Some(&state)))
        .await
        .expect_err("expired");
    assert_eq!(refusal.reason, "PRE_SESSION_INVALID");
    assert_eq!(world.count("sessions").await, 0);
    assert_eq!(world.token_requests(), 0);
}

#[tokio::test]
async fn an_error_callback_spends_the_pre_session_only_with_its_state() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let start = started(&web, "/").await;
    let cookie = start.pre_session.expose().to_owned();
    let state = state_of(&start.location);
    let refusal = web
        .callback(CallbackRequest {
            pre_session: Some(&cookie),
            state: Some(&state),
            code: None,
            error: Some("access_denied"),
        })
        .await
        .expect_err("GitHub refused");
    assert_eq!(refusal.reason, "GITHUB_REFUSED");
    assert!(world.pre_session(&cookie).await.used_at.is_some());
    assert_eq!(world.count("sessions").await, 0);
    assert_eq!(world.token_requests(), 0);
}

#[tokio::test]
async fn a_successful_callback_opens_a_web_session_and_returns_to_the_stored_path() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let start = started(&web, "/items/1").await;
    let cookie = start.pre_session.expose().to_owned();
    let state = state_of(&start.location);
    grant(&world.github);
    let CallbackOutcome::SignedIn(signed) = web
        .callback(callback(Some(&cookie), Some(&state)))
        .await
        .expect("signed in")
    else {
        panic!("a login callback signs in");
    };
    assert_eq!(signed.location, format!("{ORIGIN}/items/1"));
    assert_eq!(signed.lifetime, DEFAULT_ABSOLUTE_LIMIT);
    assert!(!format!("{signed:?}").contains(signed.session.expose()));
    assert!(world.pre_session(&cookie).await.used_at.is_some());
    let kind: String = world
        .admin
        .query_one("SELECT client_kind FROM mintswarm.sessions", &[])
        .await
        .expect("one session")
        .get(0);
    assert_eq!(kind, "CLIENT_KIND_WEB");
    let exchange = world
        .github
        .requests()
        .into_iter()
        .find(|request| request.path == "/login/oauth/access_token")
        .expect("the code is exchanged");
    assert!(
        exchange.body.contains("code_verifier="),
        "{}",
        exchange.body
    );
    assert!(exchange.body.contains("redirect_uri="), "{}", exchange.body);

    // A second callback with the same cookie is refused as used.
    let refusal = web
        .callback(callback(Some(&cookie), Some(&state)))
        .await
        .expect_err("used");
    assert_eq!(refusal.reason, "PRE_SESSION_INVALID");
    assert_eq!(world.count("sessions").await, 1);

    // Logout revokes it.
    web.logout(Some(signed.session.expose()))
        .await
        .expect("logged out");
    let revoked: Option<SystemTime> = world
        .admin
        .query_one("SELECT revoked_at FROM mintswarm.sessions", &[])
        .await
        .expect("one session")
        .get(0);
    assert!(revoked.is_some());
    web.logout(None).await.expect("a logout without a session");
}

#[tokio::test]
async fn two_concurrent_callbacks_with_one_cookie_open_at_most_one_session() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let start = started(&web, "/").await;
    let cookie = start.pre_session.expose().to_owned();
    let state = state_of(&start.location);
    grant(&world.github);
    let (first, second) = tokio::join!(
        web.callback(callback(Some(&cookie), Some(&state))),
        web.callback(callback(Some(&cookie), Some(&state))),
    );
    assert_eq!(
        usize::from(first.is_ok()) + usize::from(second.is_ok()),
        1,
        "{first:?} {second:?}"
    );
    assert_eq!(world.count("sessions").await, 1);
    assert_eq!(world.token_requests(), 1);
}

#[tokio::test]
async fn a_redirect_login_with_links_writes_the_link() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let signed = sign_in(&world, &web).await;
    let identity = world.identity_of(signed.session.expose()).await;
    let name = format!("github-link/{identity}");
    assert_eq!(
        world.links().await,
        vec![(
            identity.clone(),
            OCTOCAT_ID,
            "octocat".to_owned(),
            i64::try_from(APP_ID).unwrap(),
            name.clone()
        )]
    );
    assert_eq!(world.versions(&name).await.len(), 1);
    let [access, refresh] = tokens_of(user_token::ACCESS_TOKEN);
    assert_eq!(
        world.entry_tokens(&name).await,
        [Some(access.clone()), Some(refresh.clone())]
    );
    for token in [&access, &refresh] {
        assert!(!world.any_row_holds(token).await, "a row holds a token");
    }
}

#[tokio::test]
async fn a_non_interactive_session_cannot_start_a_link() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    login_tokens::insert(
        &tx,
        &LoginToken {
            name: "ci".to_owned(),
            provider: ProviderId(TOKEN_PROVIDER.to_owned()),
            token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
            created_at: at(1_800_000_000),
            expires_at: at(1_800_000_000 + 86_400),
            revoked_at: None,
        },
    )
    .await
    .expect("the token is stored");
    tx.commit().await.expect("the transaction commits");
    let grant = world
        .service
        .complete_login(Request::new(CompleteLoginRequest {
            provider: TOKEN_PROVIDER.to_owned(),
            client_kind: ClientKind::Cli as i32,
            host: "ci".to_owned(),
            credentials: Some(Credentials::Token(Secret {
                value: CI_TOKEN.to_owned(),
            })),
        }))
        .await
        .expect("the token logs in")
        .into_inner()
        .session
        .expect("a session");
    let token = grant.token.expect("a token").value;
    let refusal = web
        .start(StartRequest {
            purpose: Some("link"),
            session: Some(&token),
            ..StartRequest::default()
        })
        .await
        .expect_err("a token session cannot link");
    assert_eq!(refusal.code, Code::PermissionDenied);
    assert_eq!(refusal.reason, "NON_INTERACTIVE_SESSION");
    assert_eq!(world.count("pre_sessions").await, 0);
    assert!(world.github.requests().is_empty());
}

#[tokio::test]
async fn a_link_callback_links_the_signed_in_identity() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let signed = sign_in(&world, &web).await;
    let token = signed.session.expose().to_owned();
    let identity = world.identity_of(&token).await;
    world.unlink(&token).await;
    assert!(world.links().await.is_empty());

    let linked = world
        .link_callback(
            &web,
            &token,
            user_token::REFRESHED_TOKEN,
            user_token::USER.to_owned(),
        )
        .await
        .expect("the link callback links");
    let CallbackOutcome::Linked { location } = linked else {
        panic!("a link callback opens no session: {linked:?}");
    };
    assert_eq!(location, format!("{ORIGIN}/settings/link"));
    let name = format!("github-link/{identity}");
    assert_eq!(
        world.links().await,
        vec![(
            identity,
            OCTOCAT_ID,
            "octocat".to_owned(),
            i64::try_from(APP_ID).unwrap(),
            name.clone()
        )]
    );
    let [access, refresh] = tokens_of(user_token::REFRESHED_TOKEN);
    assert_eq!(
        world.entry_tokens(&name).await,
        [Some(access), Some(refresh)]
    );
    assert_eq!(world.count("sessions").await, 1, "no new session");
}

#[tokio::test]
async fn a_link_callback_for_an_account_linked_elsewhere_is_refused() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let a = sign_in(&world, &web).await;
    let a_identity = world.identity_of(a.session.expose()).await;
    let a_name = format!("github-link/{a_identity}");
    let b = world
        .sign_in_as(&web, "hubot", HUBOT_ID, user_token::REFRESHED_TOKEN)
        .await;
    let b_token = b.session.expose().to_owned();
    let b_identity = world.identity_of(&b_token).await;
    assert_ne!(a_identity, b_identity);
    world.unlink(&b_token).await;
    let links = world.links().await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].0, a_identity);
    let a_versions = world.versions(&a_name).await;
    let a_tokens = world.entry_tokens(&a_name).await;

    let refusal = world
        .link_callback(
            &web,
            &b_token,
            user_token::REFRESHED_TOKEN,
            user_token::USER.to_owned(),
        )
        .await
        .expect_err("the account is linked to A");
    assert_eq!(refusal.code, Code::AlreadyExists);
    assert_eq!(refusal.reason, "GITHUB_ACCOUNT_LINKED");
    assert_eq!(
        world.links().await,
        links,
        "A's link is unchanged, B has none"
    );
    assert_eq!(world.versions(&a_name).await, a_versions);
    assert_eq!(world.entry_tokens(&a_name).await, a_tokens);
    assert!(
        world
            .versions(&format!("github-link/{b_identity}"))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_link_callback_for_a_different_github_user_is_refused() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let signed = sign_in(&world, &web).await;
    let token = signed.session.expose().to_owned();
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    let links = world.links().await;
    let versions = world.versions(&name).await;

    let refusal = world
        .link_callback(
            &web,
            &token,
            user_token::REFRESHED_TOKEN,
            user("someone-else", 9_999),
        )
        .await
        .expect_err("another GitHub user");
    assert_eq!(refusal.code, Code::PermissionDenied);
    assert_eq!(refusal.reason, "DIFFERENT_GITHUB_ACCOUNT");
    assert_eq!(world.links().await, links);
    assert_eq!(world.versions(&name).await, versions);
    let [access, refresh] = tokens_of(user_token::ACCESS_TOKEN);
    assert_eq!(
        world.entry_tokens(&name).await,
        [Some(access), Some(refresh)]
    );
    for new in tokens_of(user_token::REFRESHED_TOKEN) {
        assert!(!world.any_row_holds(&new).await, "a row holds the new pair");
    }
}

#[tokio::test]
async fn the_device_fallback_polls_through_the_pre_session_and_poll_device_login_refuses_it() {
    let world = setup().await;
    let web = world.falling_back("http://127.0.0.1:8787");
    assert!(!web.redirects());
    world.github.reply(200, user_token::DEVICE_CODE);
    let start = started(&web, "/items/1").await;
    assert_eq!(start.location, "http://127.0.0.1:8787/items/1");
    let cookie = start.pre_session.expose().to_owned();
    assert_eq!(
        world.github.requests()[0].path,
        "/login/device/code",
        "the start begins GitHub's device flow"
    );

    // No cookie, or a foreign one, is refused.
    for refused in [None, Some("a-foreign-cookie")] {
        let refusal = web.poll_device(refused).await.expect_err("refused");
        assert_eq!(refusal.reason, "PRE_SESSION_INVALID");
    }

    // The gRPC poll refuses the web device login's handle.
    let grpc = world
        .service
        .poll_device_login(Request::new(PollDeviceLoginRequest {
            handle: Some(Secret {
                value: cookie.clone(),
            }),
        }))
        .await
        .expect_err("a web device login is the edge's");
    assert_eq!(grpc.code(), Code::NotFound);

    let DevicePoll::Pending {
        user_code,
        verification_uri,
        ..
    } = web.poll_device(Some(&cookie)).await.expect("pending")
    else {
        panic!("the first poll is pending");
    };
    assert_eq!(user_code, "WDJB-MJHT");
    assert_eq!(verification_uri, "https://github.com/login/device");

    world.clock.advance(INTERVAL);
    world.github.reply(200, PENDING);
    assert!(matches!(
        web.poll_device(Some(&cookie)).await,
        Ok(DevicePoll::Pending { .. })
    ));
    assert_eq!(world.count("sessions").await, 0);

    world.clock.advance(INTERVAL);
    grant(&world.github);
    let DevicePoll::SignedIn(signed) = web.poll_device(Some(&cookie)).await.expect("granted")
    else {
        panic!("the poll after the grant signs in");
    };
    assert_eq!(signed.location, "http://127.0.0.1:8787/items/1");
    assert_eq!(world.count("sessions").await, 1);
    assert_eq!(world.count("device_logins").await, 0);
    assert!(world.pre_session(&cookie).await.used_at.is_some());
    let refusal = web.poll_device(Some(&cookie)).await.expect_err("spent");
    assert_eq!(refusal.reason, "PRE_SESSION_INVALID");
}

#[tokio::test]
async fn the_start_is_refused_on_a_plain_http_origin_off_loopback() {
    let world = setup().await;
    for web in [
        world.redirecting("http://plane.example.test"),
        world.falling_back("http://plane.example.test"),
    ] {
        let refusal = web
            .start(StartRequest::default())
            .await
            .expect_err("refused");
        assert_eq!(refusal.code, Code::FailedPrecondition);
        assert_eq!(refusal.reason, "INSECURE_PUBLIC_ORIGIN");
    }
    assert_eq!(world.count("pre_sessions").await, 0);
    assert!(world.github.requests().is_empty());
}

#[tokio::test]
async fn the_start_sweeps_used_and_expired_pre_sessions() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let old = started(&web, "/").await;
    world.clock.advance(Duration::from_secs(600));
    let _ = started(&web, "/").await;
    assert_eq!(world.count("pre_sessions").await, 1);
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    let found = pre_sessions::find(&tx, &TokenHash::of(old.pre_session.expose().as_bytes()))
        .await
        .expect("reads");
    let _ = tx.rollback().await;
    assert!(found.is_none());
}

impl World {
    /// Starts a fresh sign-in of the session `token` and completes its callback, GitHub
    /// granting `refreshed-token.json` to the person `user_reply` names.
    async fn fresh_callback(
        &self,
        web: &WebSignIn,
        token: &str,
        user_reply: String,
    ) -> Result<CallbackOutcome, mintswarm_core::auth_service::web::WebRefusal> {
        let start = web
            .start(StartRequest {
                return_to: Some("/settings/admin"),
                purpose: Some("fresh_sign_in"),
                session: Some(token),
                ..StartRequest::default()
            })
            .await
            .expect("a signed-in session starts a fresh sign-in");
        let state = state_of(&start.location);
        self.github.reply(200, user_token::REFRESHED_TOKEN);
        self.github.reply(200, user_reply);
        web.callback(callback(Some(start.pre_session.expose()), Some(&state)))
            .await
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
}

#[tokio::test]
async fn a_fresh_sign_in_callback_opens_the_window_and_opens_no_session() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let signed = sign_in(&world, &web).await;
    let token = signed.session.expose().to_owned();
    let identity = world.identity_of(&token).await;
    let sessions = world.count("sessions").await;
    let outcome = world
        .fresh_callback(&web, &token, user("octocat", OCTOCAT_ID))
        .await
        .expect("the fresh sign-in opens the window");
    let CallbackOutcome::WindowOpened { location } = outcome else {
        panic!("expected the window opened, got {outcome:?}");
    };
    assert_eq!(location, format!("{ORIGIN}/settings/admin"));
    assert_eq!(
        world.window(&token).await,
        (
            Some(world.clock.now()),
            Some("github_fresh_sign_in".to_owned()),
            None
        )
    );
    assert_eq!(world.count("sessions").await, sessions, "no session opens");
    let [access, refresh] = tokens_of(user_token::REFRESHED_TOKEN);
    assert_eq!(
        world.entry_tokens(&format!("github-link/{identity}")).await,
        [Some(access), Some(refresh)]
    );
}

#[tokio::test]
async fn a_fresh_sign_in_callback_by_another_account_is_different_github_account() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let signed = sign_in(&world, &web).await;
    let token = signed.session.expose().to_owned();
    let refusal = world
        .fresh_callback(&web, &token, user("hubot", HUBOT_ID))
        .await
        .expect_err("another account is refused");
    assert_eq!(refusal.code, Code::PermissionDenied);
    assert_eq!(refusal.reason, "DIFFERENT_GITHUB_ACCOUNT");
    assert_eq!(world.window(&token).await, (None, None, None));
    for new in tokens_of(user_token::REFRESHED_TOKEN) {
        assert!(!world.any_row_holds(&new).await, "a row holds the new pair");
    }
}

#[tokio::test]
async fn the_start_refuses_a_fresh_sign_in_of_a_non_interactive_session() {
    let world = setup().await;
    let web = world.redirecting(ORIGIN);
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    login_tokens::insert(
        &tx,
        &LoginToken {
            name: "ci".to_owned(),
            provider: ProviderId(TOKEN_PROVIDER.to_owned()),
            token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
            created_at: at(1_800_000_000),
            expires_at: at(1_800_000_000 + 86_400),
            revoked_at: None,
        },
    )
    .await
    .expect("the token is stored");
    tx.commit().await.expect("the transaction commits");
    let token = world
        .service
        .complete_login(Request::new(CompleteLoginRequest {
            provider: TOKEN_PROVIDER.to_owned(),
            client_kind: ClientKind::Cli as i32,
            host: "ci".to_owned(),
            credentials: Some(Credentials::Token(Secret {
                value: CI_TOKEN.to_owned(),
            })),
        }))
        .await
        .expect("the token logs in")
        .into_inner()
        .session
        .expect("a session")
        .token
        .expect("a token")
        .value;
    let refusal = web
        .start(StartRequest {
            purpose: Some("fresh_sign_in"),
            session: Some(&token),
            ..StartRequest::default()
        })
        .await
        .expect_err("a token session cannot run a fresh sign-in");
    assert_eq!(refusal.code, Code::PermissionDenied);
    assert_eq!(refusal.reason, "NON_INTERACTIVE_SESSION");
    assert_eq!(world.count("pre_sessions").await, 0);
    assert!(world.github.requests().is_empty());
}
