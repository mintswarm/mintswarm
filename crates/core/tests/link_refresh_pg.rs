//! The on-demand refresh of the GitHub link against Postgres and a scripted local GitHub, with
//! an injected clock: two concurrent callers on one near-expiry link making one refresh and
//! sharing the new token, a fresh or non-expiring token returned without a refresh, a refused
//! refresh breaking the link and keeping the session, a broken link refused without a GitHub
//! call, a refresh timeout and a lock wait that runs out answering `UNAVAILABLE` with the stored
//! refresh token kept, the admitting organisation's membership re-read with the new token, in
//! one attempt cut off after the refresh timeout, a caller that waited for the lock refused once
//! its session was ended, the provider's client refreshing without the client secret, a
//! secretless refresh whose client credentials GitHub refuses breaking the link while the same
//! answer with the secret stays `UNAVAILABLE`, and a non-interactive session refused. The broken-link transition appends one
//! `availability.link_changed`, and a call on a link already broken appends none. No real
//! credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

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
use mintswarm_core::auth_service::{
    AuthServiceImpl, Caller, Clock, GitHubLinks, GitHubLogin, mark_link_broken,
};
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::LINK_CHANGED_KIND;
use mintswarm_domain::auth::{SecretRef, SessionLimits, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProviderId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::{Request as Sent, Responder};
use mintswarm_github::test_fixtures::{cla, user_token};
use mintswarm_github::{KeyStoreError, RetryPolicy, SecretBytes, Token, Tools, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::poll_device_login_response::Result as LoginPoll;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, GetSessionRequest, PollDeviceLoginRequest,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::watch::v1::watch_event::Body;
use mintswarm_proto::watch::v1::{LinkChanged, WatchEvent};
use prost::Message as _;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};

/// The github provider's id.
const GITHUB: &str = "github";
/// The sign-in App's id, which the links name.
const APP_ID: u64 = 103;
/// The sign-in App's client id.
const CLIENT_ID: &str = "Iv23liTestClient";
/// The GitHub numeric user id of the logins.
const OCTOCAT_ID: i64 = 583_231;
/// The device flow's interval in `device-code.json`.
const INTERVAL: Duration = Duration::from_secs(5);
/// The lifetime of the access token in `access-token.json`.
const ACCESS_LIFETIME: Duration = Duration::from_secs(28_800);
/// How far before its expiry the near-expiry tests call: well within the refresh margin.
const BEFORE_EXPIRY: Duration = Duration::from_secs(60);
/// The OAuth endpoint a refresh posts to.
const ACCESS_TOKEN_PATH: &str = "/login/oauth/access_token";
/// The lock wait and refresh timeout the failure tests inject.
const SHORT: Duration = Duration::from_millis(200);
/// How many times the race test looks for the two blocked callers, and how long apart: 3
/// seconds at most, under the 5-second link lock wait.
const WAIT_POLLS: usize = 30;
const WAIT_STEP: Duration = Duration::from_millis(100);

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

/// The sign-in App's code client a world refreshes with.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CodeClient {
    /// On the scripted GitHub, with the client secret.
    #[default]
    WithSecret,
    /// None: the provider's client, which has no secret, refreshes.
    Absent,
    /// With the client secret, on a listener that accepts and never answers, its refresh
    /// timeout [`SHORT`].
    Stalled,
}

/// How a test's world is set up.
#[derive(Default)]
struct Options {
    /// Admission by these organisations; by the login list when empty.
    organisations: Vec<String>,
    code_client: CodeClient,
    /// The link lock wait injected into the links, the default when unset.
    lock_wait: Option<Duration>,
}

/// The settings with one github provider admitting `octocat` by the login list, or by the
/// membership of `organisations` when it names any.
fn settings(organisations: &[String]) -> BTreeMap<ProviderId, ProviderSettings> {
    let logins = if organisations.is_empty() {
        vec!["octocat".to_owned()]
    } else {
        Vec::new()
    };
    BTreeMap::from([(
        ProviderId(GITHUB.to_owned()),
        ProviderSettings {
            kind: ProviderKind::GitHub(GitHubAdmission {
                organisations: organisations.to_vec(),
                logins,
                role: None,
            }),
            session_limits: SessionLimits::default(),
        },
    )])
}

/// The `/user` reply of `octocat`.
fn octocat_user() -> String {
    format!(r#"{{"login": "octocat", "id": {OCTOCAT_ID}, "type": "User"}}"#)
}

/// GitHub's OAuth refusal of a refresh token.
fn bad_refresh_token() -> &'static str {
    r#"{"error":"bad_refresh_token","error_description":"described","error_uri":"https://docs.github.com"}"#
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

/// The access token of the token reply `body`.
fn access_of(body: &str) -> String {
    let body: Value = serde_json::from_str(body).expect("the fixture parses");
    body.get("access_token")
        .and_then(Value::as_str)
        .expect("the fixture holds the access token")
        .to_owned()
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

/// Whether `request` is a refresh: a token post with the `refresh_token` grant.
fn is_refresh(request: &Sent) -> bool {
    request.method == "POST"
        && request.path == ACCESS_TOKEN_PATH
        && request.body.contains("grant_type=refresh_token")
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

/// The base of a listener that accepts connections and never answers, and how many it has
/// accepted.
async fn stalled_listener() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the listener binds");
    let base = format!(
        "http://{}",
        listener.local_addr().expect("the listener has an address")
    );
    let accepted = Arc::new(AtomicUsize::new(0));
    let counted = accepted.clone();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
    });
    (base, accepted)
}

struct World {
    db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    github: Responder,
    store: PgSecretStore,
    service: AuthServiceImpl,
    organisations: Vec<String>,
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
    let client = |base: &str| {
        UserTokenClient::new(base, base, CLIENT_ID)
            .expect("the client builds")
            .with_clock(clock.github())
            .with_retry(single_attempt())
    };
    let roles = RepoRoleCache::new(pool.clone(), Arc::new(NoRoles), Vec::new(), clock.clock());
    let login = GitHubLogin {
        users: Arc::new(client(&github.base)),
        roles,
    };
    let secret = || SecretBytes::new(b"client-secret".to_vec());
    let code_client = match options.code_client {
        CodeClient::WithSecret => Some(client(&github.base).with_client_secret(secret())),
        CodeClient::Absent => None,
        CodeClient::Stalled => Some(
            client(&stalled_listener().await.0)
                .with_client_secret(secret())
                .with_refresh_timeout(SHORT),
        ),
    };
    let store = PgSecretStore::open(
        &SecretStoreSettings {
            key: KeySource::Given(ConfigSecret::new(STANDARD.encode([9u8; 32]))),
        },
        &Tools::default(),
        Err(KeyStoreError::NoHome),
    )
    .await
    .expect("a given key of 32 bytes opens the store");
    let mut links = GitHubLinks::new(store.clone(), APP_ID, code_client.map(Arc::new));
    if let Some(wait) = options.lock_wait {
        links = links.with_lock_wait(wait);
    }
    let service = AuthServiceImpl::serving(
        pool.clone(),
        &settings(&options.organisations),
        Some(login),
        clock.clock(),
    )
    .with_links(links);
    World {
        db,
        pool,
        admin,
        clock,
        github,
        store,
        service,
        organisations: options.organisations,
    }
}

impl World {
    /// A cli device login as `octocat`, granted `token_reply`, admitted by the login list or,
    /// when the world admits by organisation, by an active membership: the session token.
    async fn login(&self, token_reply: &str) -> String {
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
        self.clock.advance(INTERVAL);
        self.github.reply(200, token_reply);
        self.github.reply(200, octocat_user());
        if !self.organisations.is_empty() {
            self.github.reply(200, cla::ORG_MEMBERSHIP_ACTIVE);
        }
        let polled = self
            .service
            .poll_device_login(Request::new(PollDeviceLoginRequest {
                handle: Some(Secret { value: handle }),
            }))
            .await
            .expect("the poll answers")
            .into_inner()
            .result;
        match polled {
            Some(LoginPoll::Session(grant)) => {
                grant.token.expect("the grant carries its token").value
            }
            other => panic!("the poll after the grant gives a session, not {other:?}"),
        }
    }

    /// A service over the world's database, store and clock whose github provider's client
    /// reads the API from a listener that never answers, with the default retry policy and a
    /// refresh timeout of [`SHORT`], and whose code client refreshes on the scripted GitHub;
    /// and how many connections that listener accepted.
    async fn with_stalled_api(&self) -> (AuthServiceImpl, Arc<AtomicUsize>) {
        let (stalled, accepted) = stalled_listener().await;
        let users = UserTokenClient::new(&self.github.base, &stalled, CLIENT_ID)
            .expect("the client builds")
            .with_clock(self.clock.github())
            .with_refresh_timeout(SHORT);
        let code_client = UserTokenClient::new(&self.github.base, &self.github.base, CLIENT_ID)
            .expect("the client builds")
            .with_clock(self.clock.github())
            .with_retry(single_attempt())
            .with_client_secret(SecretBytes::new(b"client-secret".to_vec()));
        let login = GitHubLogin {
            users: Arc::new(users),
            roles: RepoRoleCache::new(
                self.pool.clone(),
                Arc::new(NoRoles),
                Vec::new(),
                self.clock.clock(),
            ),
        };
        let links = GitHubLinks::new(self.store.clone(), APP_ID, Some(Arc::new(code_client)));
        let service = AuthServiceImpl::serving(
            self.pool.clone(),
            &settings(&self.organisations),
            Some(login),
            self.clock.clock(),
        )
        .with_links(links);
        (service, accepted)
    }

    /// How many membership reads of `acme` the scripted GitHub received.
    fn membership_reads(&self) -> usize {
        self.github
            .requests()
            .iter()
            .filter(|request| request.path == "/user/memberships/orgs/acme")
            .count()
    }

    /// Moves the clock to [`BEFORE_EXPIRY`] before the login's access token expires.
    fn near_expiry(&self) {
        self.clock.advance(ACCESS_LIFETIME - BEFORE_EXPIRY);
    }

    /// The checked caller of the session `token`.
    async fn caller(&self, token: &str) -> Caller {
        self.service
            .session_check()
            .authenticate(with_bearer((), token).metadata())
            .await
            .expect("the session is valid")
    }

    /// The user token of the session `token`'s caller.
    async fn user_token(&self, token: &str) -> Result<Token, Status> {
        let caller = self.caller(token).await;
        self.service.user_token(&caller).await
    }

    /// How many requests the scripted GitHub received.
    fn sent(&self) -> usize {
        self.github.requests().len()
    }

    /// How many refreshes the scripted GitHub received.
    fn refreshes(&self) -> usize {
        self.github
            .requests()
            .iter()
            .filter(|request| is_refresh(request))
            .count()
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

    /// The stored state of `identity`'s link.
    async fn link_state(&self, identity: &str) -> String {
        self.admin
            .query_one(
                "SELECT state FROM mintswarm.github_links WHERE identity = $1",
                &[&identity],
            )
            .await
            .expect("the link is stored")
            .get(0)
    }

    /// How many versions `identity`'s link entry has.
    async fn versions(&self, identity: &str) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.secret_versions WHERE name = $1",
                &[&format!("github-link/{identity}")],
            )
            .await
            .expect("the versions count")
            .get(0)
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
        tx.rollback().await.expect("the read rolls back");
        let json: Value = serde_json::from_slice(entry.value.expose()).expect("the entry is JSON");
        ["access", "refresh"].map(|key| {
            json.get(key)
                .and_then(Value::as_str)
                .expect("the entry holds the token")
                .to_owned()
        })
    }

    /// A connection holding `identity`'s link row lock in an open transaction, and its pid.
    async fn hold_link(&self, identity: &str) -> (Client, i32) {
        let holder = connect(&self.db).await;
        holder.batch_execute("BEGIN").await.expect("begins");
        let held = holder
            .query(
                "SELECT identity FROM mintswarm.github_links WHERE identity = $1 FOR UPDATE",
                &[&identity],
            )
            .await
            .expect("the row locks");
        assert_eq!(held.len(), 1);
        let pid: i32 = holder
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .expect("the pid reads")
            .get(0);
        (holder, pid)
    }

    /// Waits until `count` other backends wait for the link row lock that `holder_pid` holds,
    /// looking [`WAIT_POLLS`] times; fails the test when they never do.
    async fn await_waiters(&self, holder_pid: i32, count: i64) {
        for _ in 0..WAIT_POLLS {
            let waiting: i64 = self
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
            if waiting >= count {
                return;
            }
            tokio::time::sleep(WAIT_STEP).await;
        }
        panic!("{count} callers never blocked on the held link row");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_callers_refresh_once_and_share_the_new_token() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    let caller = world.caller(&token).await;
    world.github.reply(200, user_token::REFRESHED_TOKEN);

    let (holder, pid) = world.hold_link(&identity).await;
    let calls: Vec<_> = (0..2)
        .map(|_| {
            let service = world.service.clone();
            let caller = caller.clone();
            tokio::spawn(async move { service.user_token(&caller).await })
        })
        .collect();
    world.await_waiters(pid, 2).await;
    holder.batch_execute("ROLLBACK").await.expect("rolls back");

    let refreshed = access_of(user_token::REFRESHED_TOKEN);
    for call in calls {
        let token = call
            .await
            .expect("the call does not panic")
            .expect("the caller gets a token");
        assert_eq!(token.expose(), refreshed);
    }
    assert_eq!(world.refreshes(), 1);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_that_waited_is_refused_once_the_organisation_ended_its_session() {
    let world = setup(Options {
        organisations: vec!["acme".to_owned()],
        ..Options::default()
    })
    .await;
    let first = world.login(user_token::ACCESS_TOKEN).await;
    let second = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&first).await;
    world.near_expiry();
    let callers = [world.caller(&first).await, world.caller(&second).await];
    let membership_reads = world.membership_reads();
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    world.github.reply(404, r#"{"message":"Not Found"}"#);

    let (holder, pid) = world.hold_link(&identity).await;
    let calls: Vec<_> = callers
        .into_iter()
        .map(|caller| {
            let service = world.service.clone();
            tokio::spawn(async move { service.user_token(&caller).await })
        })
        .collect();
    world.await_waiters(pid, 2).await;
    holder.batch_execute("ROLLBACK").await.expect("rolls back");

    for call in calls {
        assert_code(
            call.await.expect("the call does not panic"),
            Code::Unauthenticated,
        );
    }
    assert_eq!(world.refreshes(), 1);
    assert_eq!(world.membership_reads(), membership_reads + 1);
    assert!(world.revoked(&first).await);
    assert!(world.revoked(&second).await);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

#[tokio::test]
async fn a_stalled_membership_read_is_one_attempt_and_keeps_the_refreshed_pair() {
    let world = setup(Options {
        organisations: vec!["acme".to_owned()],
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    let (service, accepted) = world.with_stalled_api().await;
    let caller = service
        .session_check()
        .authenticate(with_bearer((), &token).metadata())
        .await
        .expect("the session is valid");
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    let started = Instant::now();
    let user_token = service
        .user_token(&caller)
        .await
        .expect("the token is given");
    let elapsed = started.elapsed();
    assert_eq!(user_token.expose(), access_of(user_token::REFRESHED_TOKEN));
    assert!(elapsed >= SHORT - Duration::from_millis(50), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(
        accepted.load(Ordering::SeqCst),
        1,
        "the read is one attempt"
    );
    assert_eq!(world.refreshes(), 1);
    assert!(!world.revoked(&token).await);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

#[tokio::test]
async fn a_fresh_token_is_returned_without_a_refresh() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    let sent = world.sent();
    let user_token = world.user_token(&token).await.expect("the token is given");
    assert_eq!(user_token.expose(), access_of(user_token::ACCESS_TOKEN));
    assert_eq!(world.sent(), sent);
    assert_eq!(world.versions(&identity).await, 1);
}

#[tokio::test]
async fn a_pair_without_expiry_is_returned_without_a_refresh() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN_NO_EXPIRY).await;
    let identity = world.identity_of(&token).await;
    world.clock.advance(ACCESS_LIFETIME * 2);
    let sent = world.sent();
    let user_token = world.user_token(&token).await.expect("the token is given");
    assert_eq!(
        user_token.expose(),
        access_of(user_token::ACCESS_TOKEN_NO_EXPIRY)
    );
    assert_eq!(world.sent(), sent);
    assert_eq!(world.versions(&identity).await, 1);
}

#[tokio::test]
async fn a_refused_refresh_breaks_the_link_and_keeps_the_session() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    assert_eq!(
        world.link_events().await,
        vec![identity.clone()],
        "the login's"
    );
    world.near_expiry();
    world.github.reply(200, bad_refresh_token());
    assert_code(world.user_token(&token).await, Code::FailedPrecondition);
    assert_eq!(world.refreshes(), 1);
    assert_eq!(
        world.link_state(&identity).await,
        "LINK_STATE_REFRESH_FAILED"
    );
    assert_eq!(
        world.link_events().await,
        vec![identity.clone(), identity.clone()],
        "the broken-link transition emits one event"
    );
    assert!(!world.revoked(&token).await);
    world
        .service
        .get_session(with_bearer(GetSessionRequest {}, &token))
        .await
        .expect("the session stays valid");
}

#[tokio::test]
async fn a_broken_link_is_refused_without_a_github_call() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    world.near_expiry();
    world.github.reply(200, bad_refresh_token());
    assert_code(world.user_token(&token).await, Code::FailedPrecondition);
    let sent = world.sent();
    let events = world.link_events().await;
    assert_code(world.user_token(&token).await, Code::FailedPrecondition);
    assert_eq!(world.sent(), sent);
    assert_eq!(world.link_events().await, events);
}

#[tokio::test]
async fn mark_link_broken_on_a_broken_link_emits_nothing() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = IdentityId(world.identity_of(&token).await);
    let broken = |at: SystemTime| {
        let pool = world.pool.clone();
        let identity = identity.clone();
        async move {
            let tx = PgTx::begin(&pool).await.expect("a transaction begins");
            let changed = mark_link_broken(&tx, &identity, at)
                .await
                .expect("the transition runs");
            tx.commit().await.expect("it commits");
            changed
        }
    };
    assert!(broken(at(1_800_000_000)).await, "an active link breaks");
    assert_eq!(
        world.link_events().await,
        vec![identity.0.clone(), identity.0.clone()]
    );
    assert!(!broken(at(1_800_000_000)).await, "a broken link stays");
    assert_eq!(world.link_events().await.len(), 2, "and emits nothing");
}

#[tokio::test]
async fn a_refresh_timeout_is_unavailable_and_keeps_the_refresh_token() {
    let world = setup(Options {
        code_client: CodeClient::Stalled,
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    let started = Instant::now();
    assert_code(world.user_token(&token).await, Code::Unavailable);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::ACCESS_TOKEN)
    );
    assert_eq!(world.versions(&identity).await, 1);
    assert_eq!(world.link_state(&identity).await, "LINK_STATE_ACTIVE");
}

#[tokio::test]
async fn a_lock_wait_expiry_is_unavailable_and_keeps_the_refresh_token() {
    let world = setup(Options {
        lock_wait: Some(SHORT),
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    let caller = world.caller(&token).await;
    let sent = world.sent();
    let (holder, _) = world.hold_link(&identity).await;
    let started = Instant::now();
    assert_code(world.service.user_token(&caller).await, Code::Unavailable);
    let elapsed = started.elapsed();
    holder.batch_execute("ROLLBACK").await.expect("rolls back");
    assert!(elapsed >= SHORT - Duration::from_millis(50), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert_eq!(world.sent(), sent);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::ACCESS_TOKEN)
    );
    assert_eq!(world.versions(&identity).await, 1);
    assert_eq!(world.link_state(&identity).await, "LINK_STATE_ACTIVE");
}

#[tokio::test]
async fn a_removed_member_ends_the_sessions_the_organisation_admitted() {
    let world = setup(Options {
        organisations: vec!["acme".to_owned()],
        ..Options::default()
    })
    .await;
    let first = world.login(user_token::ACCESS_TOKEN).await;
    let second = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&first).await;
    assert_eq!(world.identity_of(&second).await, identity);
    world.near_expiry();
    let caller = world.caller(&first).await;
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    world.github.reply(404, r#"{"message":"Not Found"}"#);
    assert_code(
        world.service.user_token(&caller).await,
        Code::Unauthenticated,
    );
    let last = world.github.requests().pop().expect("a request was sent");
    assert_eq!(
        (last.method.as_str(), last.path.as_str()),
        ("GET", "/user/memberships/orgs/acme")
    );
    assert!(world.revoked(&first).await);
    assert!(world.revoked(&second).await);
    for token in [&first, &second] {
        assert_code(
            world
                .service
                .get_session(with_bearer(GetSessionRequest {}, token))
                .await,
            Code::Unauthenticated,
        );
    }
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

#[tokio::test]
async fn an_active_member_keeps_the_refreshed_token() {
    let world = setup(Options {
        organisations: vec!["acme".to_owned()],
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    world.near_expiry();
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    world.github.reply(200, cla::ORG_MEMBERSHIP_ACTIVE);
    let user_token = world.user_token(&token).await.expect("the token is given");
    assert_eq!(user_token.expose(), access_of(user_token::REFRESHED_TOKEN));
    assert!(!world.revoked(&token).await);
}

#[tokio::test]
async fn a_membership_read_failure_keeps_the_refreshed_token() {
    let world = setup(Options {
        organisations: vec!["acme".to_owned()],
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    world.github.reply(403, r#"{"message":"Forbidden"}"#);
    let user_token = world.user_token(&token).await.expect("the token is given");
    assert_eq!(user_token.expose(), access_of(user_token::REFRESHED_TOKEN));
    assert!(!world.revoked(&token).await);
    assert_eq!(
        world.entry_tokens(&identity).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

#[tokio::test]
async fn without_the_client_secret_the_provider_client_refreshes() {
    let world = setup(Options {
        code_client: CodeClient::Absent,
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    world.near_expiry();
    world.github.reply(200, user_token::REFRESHED_TOKEN);
    let user_token = world.user_token(&token).await.expect("the token is given");
    assert_eq!(user_token.expose(), access_of(user_token::REFRESHED_TOKEN));
    let refreshes: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .filter(is_refresh)
        .collect();
    assert_eq!(refreshes.len(), 1);
    assert!(
        !refreshes[0].body.contains("client_secret"),
        "the provider's client sends no secret"
    );
}

/// GitHub's answer to a refresh whose client credentials it does not accept.
fn incorrect_client_credentials() -> &'static str {
    r#"{"error":"incorrect_client_credentials","error_description":"described","error_uri":"https://docs.github.com"}"#
}

#[tokio::test]
async fn a_secretless_refresh_with_incorrect_client_credentials_breaks_the_link() {
    let world = setup(Options {
        code_client: CodeClient::Absent,
        ..Options::default()
    })
    .await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    world.github.reply(200, incorrect_client_credentials());
    assert_code(world.user_token(&token).await, Code::FailedPrecondition);
    assert_eq!(world.refreshes(), 1);
    assert_eq!(
        world.link_state(&identity).await,
        "LINK_STATE_REFRESH_FAILED"
    );
    assert_eq!(
        world.link_events().await,
        vec![identity.clone(), identity.clone()],
        "the login's, then the broken-link transition's"
    );
    assert!(!world.revoked(&token).await);
}

#[tokio::test]
async fn incorrect_client_credentials_with_the_secret_is_unavailable_and_keeps_the_link() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    let identity = world.identity_of(&token).await;
    world.near_expiry();
    world.github.reply(200, incorrect_client_credentials());
    assert_code(world.user_token(&token).await, Code::Unavailable);
    assert_eq!(world.refreshes(), 1);
    assert_eq!(world.link_state(&identity).await, "LINK_STATE_ACTIVE");
    assert_eq!(
        world.link_events().await,
        vec![identity.clone()],
        "only the login's"
    );
}

#[tokio::test]
async fn a_non_interactive_session_is_refused() {
    let world = setup(Options::default()).await;
    let token = world.login(user_token::ACCESS_TOKEN).await;
    world.near_expiry();
    let mut caller = world.caller(&token).await;
    caller.session.interactive = false;
    let sent = world.sent();
    let status = assert_code(
        world.service.user_token(&caller).await,
        Code::PermissionDenied,
    );
    let reason = tonic_types::StatusExt::get_details_error_info(&status)
        .expect("the status carries an ErrorInfo")
        .reason;
    assert_eq!(reason, "NON_INTERACTIVE_SESSION");
    assert_eq!(world.sent(), sent);
}
