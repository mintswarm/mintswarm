//! The GitHub fresh sign-in of the plane's `AuthService` against Postgres and a scripted local
//! GitHub, with an injected clock: a device fresh sign-in opening the caller's admin window as
//! `github_fresh_sign_in` and creating no session, its handle never polled by `PollDeviceLogin`;
//! another GitHub account refused with the window closed; a github session without a link, or on
//! a plane that serves no links beside a row left from an earlier configuration, checked against
//! its own GitHub user id and the row's; a github session's broken link restored; a session
//! revoked while the poll waits on the link's row lock refused; a removal from the admitting
//! organisation ending its sessions and a failed membership read ending none; a handle of
//! another session or flow, a non-interactive session and an unknown provider refused; and
//! `CompleteFreshSignIn` refusing a github provider. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{
    GitHubAdmission, KeySource, ProviderKind, ProviderSettings, Secret as ConfigSecret,
    SecretStoreSettings,
};
use mintswarm_core::auth_service::repo_roles::{
    RepoRoleCache, RoleRead, RoleReadError, RoleReader,
};
use mintswarm_core::auth_service::{AuthServiceImpl, Clock, GitHubLinks, GitHubLogin};
use mintswarm_core::auth_store::login_tokens;
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::LINK_CHANGED_KIND;
use mintswarm_domain::auth::{LoginToken, SecretRef, SessionLimits, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, ProviderId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::{cla, user_token};
use mintswarm_github::{KeyStoreError, RetryPolicy, SecretBytes, Tools, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_fresh_sign_in_response::Start as FreshStart;
use mintswarm_proto::auth::v1::begin_link_response::Start as LinkStart;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::poll_device_login_response::Result as LoginPoll;
use mintswarm_proto::auth::v1::poll_fresh_sign_in_response::Result as FreshPoll;
use mintswarm_proto::auth::v1::{
    ActionKind, BeginFreshSignInRequest, BeginLinkRequest, BeginLoginRequest, ClientKind,
    CompleteFreshSignInRequest, CompleteLoginRequest, PollDeviceLoginRequest,
    PollFreshSignInRequest, Session,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::watch::v1::watch_event::Body;
use mintswarm_proto::watch::v1::{LinkChanged, WatchEvent};
use prost::Message as _;
use serde_json::Value;
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};

/// The github provider's id.
const GITHUB: &str = "github";
/// The token provider's id.
const TOKEN_PROVIDER: &str = "token";
/// A static login token of the token provider.
const CI_TOKEN: &str = "ci-login-token-marker-7c41aa";
/// The sign-in App's id, which the links name.
const APP_ID: i64 = 103;
/// The sign-in App's client id.
const CLIENT_ID: &str = "Iv23liTestClient";
/// The GitHub numeric user id of `octocat`.
const OCTOCAT_ID: i64 = 583_231;
/// The second admitted GitHub user.
const HUBOT_ID: i64 = 7_001;
/// A GitHub user the plane knows nothing of.
const STRANGER_ID: i64 = 9_999;
/// The device flow's interval in `device-code.json`.
const INTERVAL: Duration = Duration::from_secs(5);
/// How many times the lock-wait test looks for the blocked poll, and how long apart.
const WAIT_POLLS: usize = 40;
const WAIT_STEP: Duration = Duration::from_millis(50);
/// A membership read of someone not affiliated with the organisation.
const NOT_FOUND: &str = r#"{"message": "Not Found"}"#;

/// `secs` whole seconds after the epoch.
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

/// How a test's world is set up.
#[derive(Clone, Copy)]
struct Options {
    /// Admission by the organisation `acme`; by the login list otherwise.
    by_organisation: bool,
    /// Whether the plane serves links.
    links: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            by_organisation: false,
            links: true,
        }
    }
}

/// The settings with a token provider and one github provider admitting `octocat` and `hubot`
/// by the login list, or by the membership of `acme` when `by_organisation`.
fn settings(by_organisation: bool) -> BTreeMap<ProviderId, ProviderSettings> {
    let (organisations, logins) = if by_organisation {
        (vec!["acme".to_owned()], Vec::new())
    } else {
        (Vec::new(), vec!["octocat".to_owned(), "hubot".to_owned()])
    };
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
                    organisations,
                    logins,
                    role: None,
                }),
                session_limits: SessionLimits::default(),
            },
        ),
    ])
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

fn assert_code<T: std::fmt::Debug>(result: Result<T, Status>, code: Code) -> Status {
    match result {
        Err(status) => {
            assert_eq!(status.code(), code, "{status:?}");
            status
        }
        Ok(value) => panic!("expected {code:?}, got {value:?}"),
    }
}

/// A plain connection to `db`.
async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A session's admin window columns: `admin_window_at`, `admin_window_opener` and
/// `admin_purpose`.
type Window = (Option<SystemTime>, Option<String>, Option<String>);

/// A closed window: every column NULL.
const CLOSED: Window = (None, None, None);

/// One row of `github_links`: GitHub user id, login, state, authorisation time and token
/// reference.
type LinkRow = (i64, String, String, SystemTime, String);

struct World {
    db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    github: Responder,
    store: PgSecretStore,
    service: AuthServiceImpl,
    by_organisation: bool,
}

async fn setup(options: Options) -> World {
    let db = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0;
    let admin = connect(&db).await;
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    let clock = TestClock::new();
    let github = Responder::start().await;
    let client = || {
        UserTokenClient::new(&github.base, &github.base, CLIENT_ID)
            .expect("the client builds")
            .with_clock(clock.github())
            .with_retry(single_attempt())
    };
    let roles = RepoRoleCache::new(pool.clone(), Arc::new(NoRoles), Vec::new(), clock.clock());
    let login = GitHubLogin {
        users: Arc::new(client()),
        roles,
    };
    let code_client =
        Arc::new(client().with_client_secret(SecretBytes::new(b"client-secret".to_vec())));
    let store = PgSecretStore::open(
        &SecretStoreSettings {
            key: KeySource::Given(ConfigSecret::new(STANDARD.encode([9u8; 32]))),
        },
        &Tools::default(),
        Err(KeyStoreError::NoHome),
    )
    .await
    .expect("a given key of 32 bytes opens the store");
    let mut service = AuthServiceImpl::serving(
        pool.clone(),
        &settings(options.by_organisation),
        Some(login),
        clock.clock(),
    );
    if options.links {
        service = service.with_links(GitHubLinks::new(
            store.clone(),
            u64::try_from(APP_ID).expect("the App id is positive"),
            Some(code_client),
        ));
    }
    World {
        db,
        pool,
        admin,
        clock,
        github,
        store,
        service,
        by_organisation: options.by_organisation,
    }
}

impl World {
    /// Scripts the grant of `token_reply` to `login` of `id` at the next poll: the token reply
    /// and `GET /user`.
    fn grant(&self, token_reply: &str, login: &str, id: i64) {
        self.clock.advance(INTERVAL);
        self.github.reply(200, token_reply);
        self.github.reply(200, user(login, id));
    }

    /// A cli device login as `login` of `id`, granted `token_reply`, admitted by the login list
    /// or by an active membership of `acme`: the session token.
    async fn login_as(&self, login: &str, id: i64, token_reply: &str) -> String {
        self.github.reply(200, user_token::DEVICE_CODE);
        let start = self
            .service
            .begin_login(Request::new(BeginLoginRequest {
                provider: GITHUB.to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: "laptop".to_owned(),
                loopback_redirect_uri: String::new(),
            }))
            .await
            .expect("the device flow starts")
            .into_inner()
            .start;
        let handle = match start {
            Some(Start::Device(challenge)) => challenge.handle.expect("a handle").value,
            other => panic!("expected a device challenge, got {other:?}"),
        };
        self.grant(token_reply, login, id);
        if self.by_organisation {
            self.github.reply(200, cla::ORG_MEMBERSHIP_ACTIVE);
        }
        let polled = self
            .service
            .poll_device_login(Request::new(PollDeviceLoginRequest {
                handle: Some(Secret { value: handle }),
            }))
            .await
            .expect("the login is granted")
            .into_inner()
            .result;
        match polled {
            Some(LoginPoll::Session(grant)) => {
                grant.token.expect("the grant carries its token").value
            }
            other => panic!("the poll after the grant gives a session, not {other:?}"),
        }
    }

    /// A device login as `octocat`, granted `access-token.json`: the session token.
    async fn octocat(&self) -> String {
        self.login_as("octocat", OCTOCAT_ID, user_token::ACCESS_TOKEN)
            .await
    }

    /// A session of the token provider, which is not interactive: its token.
    async fn ci_session(&self) -> String {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: "ci".to_owned(),
                provider: ProviderId(TOKEN_PROVIDER.to_owned()),
                token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
                created_at: self.clock.now(),
                expires_at: self.clock.now() + Duration::from_secs(86_400),
                revoked_at: None,
            },
        )
        .await
        .expect("the token is stored");
        tx.commit().await.expect("the transaction commits");
        self.service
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
            .value
    }

    /// `BeginFreshSignIn` of the session `token` through `provider`.
    async fn begin_fresh_through(&self, token: &str, provider: &str) -> Result<FreshStart, Status> {
        self.service
            .begin_fresh_sign_in(with_bearer(
                BeginFreshSignInRequest {
                    provider: provider.to_owned(),
                    loopback_redirect_uri: String::new(),
                },
                token,
            ))
            .await
            .map(|response| response.into_inner().start.expect("a start"))
    }

    /// Begins a device fresh sign-in of the session `token` through the github provider,
    /// GitHub starting the flow: its handle.
    async fn begin_fresh(&self, token: &str) -> String {
        self.github.reply(200, user_token::DEVICE_CODE);
        match self.begin_fresh_through(token, GITHUB).await {
            Ok(FreshStart::Device(challenge)) => {
                assert!(challenge.description.is_empty(), "{challenge:?}");
                challenge.handle.expect("a handle").value
            }
            other => panic!("expected a device challenge, got {other:?}"),
        }
    }

    /// Polls the fresh sign-in of `handle` with the session `token`, after the grant.
    async fn poll_fresh(
        service: AuthServiceImpl,
        token: String,
        handle: String,
    ) -> Result<Session, Status> {
        let polled = service
            .poll_fresh_sign_in(with_bearer(
                PollFreshSignInRequest {
                    handle: Some(Secret { value: handle }),
                },
                &token,
            ))
            .await?
            .into_inner()
            .result;
        match polled {
            Some(FreshPoll::Session(session)) => Ok(session),
            other => panic!("the poll after the grant gives the session, not {other:?}"),
        }
    }

    /// Begins a fresh sign-in of the session `token`, scripts the grant to `login` of `id` and
    /// polls it: the handle and the answer.
    async fn fresh_as(
        &self,
        token: &str,
        login: &str,
        id: i64,
    ) -> (String, Result<Session, Status>) {
        let handle = self.begin_fresh(token).await;
        self.grant(user_token::REFRESHED_TOKEN, login, id);
        let answer = Self::poll_fresh(self.service.clone(), token.to_owned(), handle.clone()).await;
        (handle, answer)
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the table counts its rows")
            .get(0)
    }

    /// The identity and id of the session whose token is `token`.
    async fn session_of(&self, token: &str) -> (String, String) {
        let row = self
            .admin
            .query_one(
                "SELECT identity, id FROM mintswarm.sessions WHERE token_hash = $1",
                &[&TokenHash::of(token.as_bytes()).0.as_slice()],
            )
            .await
            .expect("the session is stored");
        (row.get(0), row.get(1))
    }

    /// The identity of the session whose token is `token`.
    async fn identity_of(&self, token: &str) -> String {
        self.session_of(token).await.0
    }

    /// The admin window columns of the session whose token is `token`.
    async fn window(&self, token: &str) -> Window {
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

    /// Whether the session whose token is `token` is revoked.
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

    /// The link of `identity`, if it has one.
    async fn link_of(&self, identity: &str) -> Option<LinkRow> {
        self.admin
            .query_opt(
                "SELECT github_user, login, state, authorised_at, token_ref \
                 FROM mintswarm.github_links WHERE identity = $1",
                &[&identity],
            )
            .await
            .expect("the link reads")
            .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
    }

    /// Sets the state of `identity`'s link to `state`.
    async fn set_link_state(&self, identity: &str, state: &str) {
        let updated = self
            .admin
            .execute(
                "UPDATE mintswarm.github_links SET state = $2 WHERE identity = $1",
                &[&identity, &state],
            )
            .await
            .expect("the state is set");
        assert_eq!(updated, 1);
    }

    /// Adds a link of `identity` to GitHub user `github_user` in state `state`, as one left from
    /// an earlier configuration, with no entry.
    async fn seed_link(&self, identity: &str, github_user: i64, state: &str) {
        self.admin
            .execute(
                "INSERT INTO mintswarm.github_links (identity, tenant, github_user, login, \
                 app_id, token_ref, authorised_at, state) \
                 VALUES ($1, 'default', $2, 'left-login', $3, $4, $5, $6)",
                &[
                    &identity,
                    &github_user,
                    &APP_ID,
                    &format!("github-link/{identity}"),
                    &at(1_700_000_000),
                    &state,
                ],
            )
            .await
            .expect("the link is seeded");
    }

    /// The access and refresh tokens the newest version of `identity`'s link entry holds.
    async fn entry_tokens(&self, identity: &str) -> [String; 2] {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let entry = self
            .store
            .read(&tx, &SecretRef(format!("github-link/{identity}")))
            .await
            .expect("the entry reads")
            .expect("the entry has a version");
        let _ = tx.rollback().await;
        let json: Value = serde_json::from_slice(entry.value.expose()).expect("the entry is JSON");
        ["access", "refresh"].map(|key| {
            json.get(key)
                .and_then(Value::as_str)
                .expect("the entry holds the token")
                .to_owned()
        })
    }

    /// Whether a device login or a pre-session of `handle` is left.
    async fn flow_left(&self, handle: &str) -> bool {
        let hash = TokenHash::of(handle.as_bytes()).0;
        let mut left = 0;
        for (table, column) in [
            ("device_logins", "handle_hash"),
            ("pre_sessions", "cookie_hash"),
        ] {
            left += self
                .admin
                .query_one(
                    &format!("SELECT count(*) FROM mintswarm.{table} WHERE {column} = $1"),
                    &[&hash.as_slice()],
                )
                .await
                .expect("counts")
                .get::<_, i64>(0);
        }
        left > 0
    }

    /// How many requests GitHub received.
    fn requests(&self) -> usize {
        self.github.requests().len()
    }

    /// The identity of each stored `availability.link_changed` event, in log order.
    async fn link_events(&self) -> Vec<String> {
        self.admin
            .query(
                "SELECT envelope FROM mintswarm.watch_log WHERE kind = $1 ORDER BY id",
                &[&LINK_CHANGED_KIND],
            )
            .await
            .expect("the watch log reads")
            .into_iter()
            .map(|row| {
                let envelope: Vec<u8> = row.get(0);
                let event = WatchEvent::decode(envelope.as_slice()).expect("the envelope decodes");
                match event.body {
                    Some(Body::LinkChanged(LinkChanged { identity_id })) => identity_id,
                    other => panic!("a link_changed event carries LinkChanged, not {other:?}"),
                }
            })
            .collect()
    }
}

/// The window a fresh sign-in at `now` opens: at `now`, by `github_fresh_sign_in`, for every
/// purpose.
fn opened_at(now: SystemTime) -> Window {
    (Some(now), Some("github_fresh_sign_in".to_owned()), None)
}

/// Asserts that `session`, as `PollFreshSignIn` returned it, is the caller's with its window
/// open for every purpose.
fn assert_open(session: &Session, id: &str) {
    assert_eq!(session.id, id);
    assert!(session.current);
    let window = session.admin_window.as_ref().expect("the window is shown");
    assert!(window.open, "{window:?}");
    assert_eq!(window.purpose, ActionKind::Unspecified as i32);
    assert!(window.closes_at.is_some());
}

#[tokio::test]
async fn a_device_fresh_sign_in_opens_the_callers_window_and_creates_no_session() {
    let world = setup(Options::default()).await;
    let token = world.octocat().await;
    let (identity, id) = world.session_of(&token).await;
    assert_eq!(world.count("sessions").await, 1);
    assert_eq!(world.window(&token).await, CLOSED);
    let handle = world.begin_fresh(&token).await;

    // While the flow is pending, `PollDeviceLogin` refuses its handle before any GitHub call.
    let sent = world.requests();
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
    assert_eq!(world.requests(), sent, "no token poll reaches GitHub");
    assert_eq!(world.count("sessions").await, 1);

    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);
    let now = world.clock.now();
    let session = World::poll_fresh(world.service.clone(), token.clone(), handle.clone())
        .await
        .expect("the fresh sign-in opens the window");
    assert_open(&session, &id);
    assert_eq!(world.window(&token).await, opened_at(now));
    let link = world.link_of(&identity).await.expect("the link is kept");
    assert_eq!(link.2, "LINK_STATE_ACTIVE");
    assert_eq!(link.3, now, "authorised_at is the poll's time");
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
    assert_eq!(world.count("sessions").await, 1, "no session is created");
    assert_eq!(
        world.link_events().await,
        vec![identity.clone(), identity],
        "the login's event, then the fresh sign-in's"
    );
    let hash = TokenHash::of(handle.as_bytes()).0;
    let used: bool = world
        .admin
        .query_one(
            "SELECT used_at IS NOT NULL FROM mintswarm.pre_sessions WHERE cookie_hash = $1",
            &[&hash.as_slice()],
        )
        .await
        .expect("the pre-session is kept until the sweep")
        .get(0);
    assert!(used, "the pre-session is spent");
    assert_eq!(
        world.count("device_logins").await,
        0,
        "the device login is spent"
    );
}

#[tokio::test]
async fn another_account_is_refused_and_the_window_stays_closed() {
    let world = setup(Options::default()).await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let link = world.link_of(&identity).await;
    let events = world.link_events().await;
    let (handle, answer) = world.fresh_as(&token, "someone-else", STRANGER_ID).await;
    assert_code(answer, Code::PermissionDenied);
    assert_eq!(world.window(&token).await, CLOSED);
    assert_eq!(world.link_of(&identity).await, link);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::ACCESS_TOKEN)
    );
    assert_eq!(world.link_events().await, events, "a refusal emits nothing");
    assert!(!world.flow_left(&handle).await, "the flow is forgotten");
}

#[tokio::test]
async fn a_github_session_without_a_link_is_checked_against_its_own_user_id() {
    let world = setup(Options {
        links: false,
        ..Options::default()
    })
    .await;
    let token = world.octocat().await;
    let (_, id) = world.session_of(&token).await;
    assert_eq!(world.count("github_links").await, 0);

    let (_, refused) = world.fresh_as(&token, "someone-else", STRANGER_ID).await;
    assert_code(refused, Code::PermissionDenied);
    assert_eq!(world.window(&token).await, CLOSED);

    let (_, answer) = world.fresh_as(&token, "octocat", OCTOCAT_ID).await;
    let now = world.clock.now();
    assert_open(&answer.expect("the own account opens the window"), &id);
    assert_eq!(world.window(&token).await, opened_at(now));
    assert_eq!(world.count("github_links").await, 0, "no link is created");
    assert!(world.link_events().await.is_empty());
}

/// On a plane that serves no links, a github session of `octocat` whose identity holds a
/// `refresh_failed` link to GitHub user `row_user`, left from an earlier configuration, runs a
/// fresh sign-in as `octocat`: the world, the session token, the left row and the answer.
async fn fresh_beside_a_left_row(
    row_user: i64,
) -> (World, String, Option<LinkRow>, Result<Session, Status>) {
    let world = setup(Options {
        links: false,
        ..Options::default()
    })
    .await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    world
        .seed_link(&identity, row_user, "LINK_STATE_REFRESH_FAILED")
        .await;
    let row = world.link_of(&identity).await;
    assert!(row.is_some());
    let (_, answer) = world.fresh_as(&token, "octocat", OCTOCAT_ID).await;
    (world, token, row, answer)
}

#[tokio::test]
async fn a_github_session_on_a_plane_serving_no_links_keeps_a_left_link_row() {
    let (world, token, row, answer) = fresh_beside_a_left_row(OCTOCAT_ID).await;
    let (identity, id) = world.session_of(&token).await;
    assert_open(&answer.expect("the own account opens the window"), &id);
    assert_eq!(world.window(&token).await, opened_at(world.clock.now()));
    assert_eq!(
        world.link_of(&identity).await,
        row,
        "the row keeps its pair, state and authorised_at"
    );
    assert!(world.link_events().await.is_empty());

    let (world, token, row, answer) = fresh_beside_a_left_row(STRANGER_ID).await;
    let identity = world.identity_of(&token).await;
    assert_code(answer, Code::PermissionDenied);
    assert_eq!(world.window(&token).await, CLOSED);
    assert_eq!(world.link_of(&identity).await, row);
    assert!(world.link_events().await.is_empty());
}

#[tokio::test]
async fn a_github_sessions_refresh_failed_link_is_restored_and_the_window_opens() {
    let world = setup(Options::default()).await;
    let token = world.octocat().await;
    let (identity, id) = world.session_of(&token).await;
    world
        .set_link_state(&identity, "LINK_STATE_REFRESH_FAILED")
        .await;
    let (_, answer) = world.fresh_as(&token, "octocat", OCTOCAT_ID).await;
    assert_open(&answer.expect("the window opens"), &id);
    assert_eq!(world.window(&token).await, opened_at(world.clock.now()));
    let link = world.link_of(&identity).await.expect("the link is kept");
    assert_eq!(link.2, "LINK_STATE_ACTIVE");
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_revoked_while_the_poll_waits_on_the_link_lock_is_session_gone() {
    let world = setup(Options::default()).await;
    let token = world.octocat().await;
    let (identity, id) = world.session_of(&token).await;
    let link = world.link_of(&identity).await;
    let events = world.link_events().await;
    let handle = world.begin_fresh(&token).await;
    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);

    // A separate connection holds the link's row lock.
    let holder = connect(&world.db).await;
    holder.batch_execute("BEGIN").await.expect("begins");
    let held = holder
        .query(
            "SELECT identity FROM mintswarm.github_links WHERE identity = $1 FOR UPDATE",
            &[&identity],
        )
        .await
        .expect("the row locks");
    assert_eq!(held.len(), 1);
    let holder_pid: i32 = holder
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .expect("the pid reads")
        .get(0);

    let poll = tokio::spawn(World::poll_fresh(
        world.service.clone(),
        token.clone(),
        handle.clone(),
    ));
    let mut blocked = false;
    for _ in 0..WAIT_POLLS {
        let waiting: i64 = world
            .admin
            .query_one(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                 AND pid <> $1 AND query LIKE '%FROM mintswarm.github_links%FOR UPDATE'",
                &[&holder_pid],
            )
            .await
            .expect("pg_stat_activity reads")
            .get(0);
        if waiting > 0 {
            blocked = true;
            break;
        }
        tokio::time::sleep(WAIT_STEP).await;
    }
    assert!(blocked, "the poll never blocked on the held link row");
    // So the poll has passed the session check and the core's first look at the session.
    let revoker = connect(&world.db).await;
    let revoked = revoker
        .execute(
            "UPDATE mintswarm.sessions SET revoked_at = now() WHERE id = $1",
            &[&id],
        )
        .await
        .expect("the session is revoked");
    assert_eq!(revoked, 1);
    holder.batch_execute("ROLLBACK").await.expect("rolls back");

    let answer = poll.await.expect("the poll task ends");
    assert_code(answer, Code::Unauthenticated);
    assert_eq!(world.window(&token).await, CLOSED);
    assert_eq!(world.link_of(&identity).await, link);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::ACCESS_TOKEN)
    );
    assert_eq!(world.link_events().await, events);
    assert!(
        !world.flow_left(&handle).await,
        "a refusal after the grant forgets the flow"
    );
}

#[tokio::test]
async fn a_removed_member_is_refused_and_the_organisations_sessions_end() {
    let world = setup(Options {
        by_organisation: true,
        ..Options::default()
    })
    .await;
    let first = world.octocat().await;
    let second = world.octocat().await;
    let identity = world.identity_of(&first).await;
    assert_eq!(world.identity_of(&second).await, identity);
    let events = world.link_events().await;
    let handle = world.begin_fresh(&first).await;
    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);
    world.github.reply(404, NOT_FOUND);
    let answer = World::poll_fresh(world.service.clone(), first.clone(), handle.clone()).await;
    assert_code(answer, Code::PermissionDenied);
    let last = world.github.requests().pop().expect("a request was sent");
    assert_eq!(
        (last.method.as_str(), last.path.as_str()),
        ("GET", "/user/memberships/orgs/acme")
    );
    assert!(world.revoked(&first).await);
    assert!(world.revoked(&second).await);
    assert_eq!(world.window(&first).await, CLOSED);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::ACCESS_TOKEN),
        "nothing of the pair is stored"
    );
    assert_eq!(world.link_events().await, events);
    assert!(!world.flow_left(&handle).await);
}

#[tokio::test]
async fn a_failed_membership_read_is_unavailable_and_ends_no_session() {
    let world = setup(Options {
        by_organisation: true,
        ..Options::default()
    })
    .await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let handle = world.begin_fresh(&token).await;
    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);
    world.github.reply(403, r#"{"message":"Forbidden"}"#);
    let answer = World::poll_fresh(world.service.clone(), token.clone(), handle.clone()).await;
    assert_code(answer, Code::Unavailable);
    assert!(!world.revoked(&token).await);
    assert_eq!(world.window(&token).await, CLOSED);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::ACCESS_TOKEN)
    );
    assert!(!world.flow_left(&handle).await);
}

#[tokio::test]
async fn an_active_member_opens_the_window() {
    let world = setup(Options {
        by_organisation: true,
        ..Options::default()
    })
    .await;
    let token = world.octocat().await;
    let (_, id) = world.session_of(&token).await;
    let handle = world.begin_fresh(&token).await;
    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);
    world.github.reply(200, cla::ORG_MEMBERSHIP_ACTIVE);
    let session = World::poll_fresh(world.service.clone(), token.clone(), handle)
        .await
        .expect("a member opens the window");
    assert_open(&session, &id);
    assert!(!world.revoked(&token).await);
}

#[tokio::test]
async fn a_handle_another_session_began_is_not_found() {
    let world = setup(Options::default()).await;
    let a = world.octocat().await;
    let b = world
        .login_as("hubot", HUBOT_ID, user_token::REFRESHED_TOKEN)
        .await;
    let handle = world.begin_fresh(&a).await;
    world.clock.advance(INTERVAL);
    let sent = world.requests();
    assert_code(
        World::poll_fresh(world.service.clone(), b.clone(), handle.clone()).await,
        Code::NotFound,
    );
    assert_code(
        World::poll_fresh(world.service.clone(), a.clone(), String::new()).await,
        Code::NotFound,
    );

    // And the same for a link handle.
    world.github.reply(200, user_token::DEVICE_CODE);
    let link_handle = match world
        .service
        .begin_link(with_bearer(
            BeginLinkRequest {
                client_kind: ClientKind::Cli as i32,
                host: "laptop".to_owned(),
            },
            &a,
        ))
        .await
        .expect("the link starts")
        .into_inner()
        .start
    {
        Some(LinkStart::Device(challenge)) => challenge.handle.expect("a handle").value,
        other => panic!("expected a device challenge, got {other:?}"),
    };
    let sent = sent + 1;
    assert_code(
        World::poll_fresh(world.service.clone(), a.clone(), link_handle).await,
        Code::NotFound,
    );
    assert_eq!(world.requests(), sent, "no token poll reaches GitHub");
    assert_eq!(world.window(&a).await, CLOSED);
    assert_eq!(world.window(&b).await, CLOSED);
    assert!(world.flow_left(&handle).await, "a's flow is left as it was");
}

#[tokio::test]
async fn a_non_interactive_session_is_refused() {
    let world = setup(Options::default()).await;
    let token = world.ci_session().await;
    for provider in [GITHUB, TOKEN_PROVIDER] {
        let status = assert_code(
            world.begin_fresh_through(&token, provider).await,
            Code::PermissionDenied,
        );
        let reason = tonic_types::StatusExt::get_details_error_info(&status)
            .expect("the status carries an ErrorInfo")
            .reason;
        assert_eq!(reason, "NON_INTERACTIVE_SESSION");
    }
    assert_eq!(world.count("pre_sessions").await, 0);
    assert_eq!(world.count("device_logins").await, 0);
    assert_eq!(world.requests(), 0);
}

#[tokio::test]
async fn an_unknown_provider_is_invalid_argument() {
    let world = setup(Options::default()).await;
    let token = world.octocat().await;
    let sent = world.requests();
    for provider in ["nope", TOKEN_PROVIDER, ""] {
        assert_code(
            world.begin_fresh_through(&token, provider).await,
            Code::InvalidArgument,
        );
    }
    assert_eq!(world.count("pre_sessions").await, 0);
    assert_eq!(world.requests(), sent);
}

#[tokio::test]
async fn complete_fresh_sign_in_for_github_is_failed_precondition() {
    let world = setup(Options::default()).await;
    let token = world.octocat().await;
    assert_code(
        world
            .service
            .complete_fresh_sign_in(with_bearer(
                CompleteFreshSignInRequest {
                    provider: GITHUB.to_owned(),
                    redirect: None,
                },
                &token,
            ))
            .await,
        Code::FailedPrecondition,
    );
    assert_eq!(world.window(&token).await, CLOSED);
}
