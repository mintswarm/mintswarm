//! The GitHub link of the plane's `AuthService` against Postgres and a scripted local GitHub,
//! with an injected clock: a device-flow login creating and refreshing the link and its
//! SecretStore entry in the session's transaction, a failed session insert rolling the link
//! back, a failed link write and a link conflict followed by a failed write still opening the
//! session, a retry after a link conflict updating the held link, `ALREADY_EXISTS` for an
//! account linked elsewhere, concurrent first links resolving to a refusal, the same-account
//! check's `PERMISSION_DENIED`, `GetLink` showing no token, `Unlink` deleting the link and its
//! entry and revoking the grant at best effort, and a link handle never opening a session. Each
//! login, device link and Unlink that changes a link appends one `availability.link_changed`
//! for the identity in its transaction, and a refusal, a rolled-back write or an Unlink without
//! a link appends none. The revocation hook sets an active or broken link `revoked`, deletes its
//! entry and appends one event, and changes nothing for a revoked or missing link or another
//! App's; over the Postgres watch log with the session check, only the revoked identity's
//! `Subscribe` stream, `ListWatchEvents` page and `GetWatchEvent` show its event, and its stream
//! and session stay open. No real credential or network is used.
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
use mintswarm_core::auth_service::{
    AuthServiceImpl, Clock, GitHubLinks, GitHubLogin, mark_link_broken,
};
use mintswarm_core::auth_store::pre_sessions;
use mintswarm_core::ext::{PgSecretStore, PgTx, SecretStore as _};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{
    AppendOutcome, HEARTBEAT_MIN_SECONDS, LINK_CHANGED_KIND, PgWatchLog, Retention, WEBHOOK_KIND,
    WatchLog as _, WatchService, follow_head,
};
use mintswarm_domain::auth::{SecretRef, SessionLimits, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProviderId};
use mintswarm_domain::tracker::Login;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::user_token;
use mintswarm_github::{KeyStoreError, RetryPolicy, SecretBytes, Tools, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_link_response::Start as LinkStart;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::poll_device_link_response::Result as LinkPoll;
use mintswarm_proto::auth::v1::poll_device_login_response::Result as LoginPoll;
use mintswarm_proto::auth::v1::{
    BeginLinkRequest, BeginLoginRequest, ClientKind, GetLinkRequest, GetSessionRequest, LinkState,
    PollDeviceLinkRequest, PollDeviceLoginRequest, SessionGrant, UnlinkRequest,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::watch::v1::watch_event::Body;
use mintswarm_proto::watch::v1::watch_service_server::WatchService as _;
use mintswarm_proto::watch::v1::{
    GetWatchEventRequest, LinkChanged, ListWatchEventsRequest, MarkKind, SubscribeRequest,
    SubscribeResponse, WatchEvent, subscribe_response,
};
use prost::Message as _;
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_postgres::{Client, NoTls};
use tonic::codegen::BoxStream;
use tonic::codegen::tokio_stream::StreamExt as _;
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};

/// The github provider's id.
const GITHUB: &str = "github";
/// The sign-in App's id, which the links name.
const APP_ID: i64 = 103;
/// The sign-in App's client id.
const CLIENT_ID: &str = "Iv23liTestClient";
/// The GitHub numeric user id of the `user.json` fixture.
const OCTOCAT_ID: i64 = 583_231;
/// The second admitted GitHub user.
const HUBOT_ID: i64 = 7_001;
/// The device flow's interval in `device-code.json`.
const INTERVAL: Duration = Duration::from_secs(5);
/// How many times a race test looks for the blocked insert, and how long apart.
const WAIT_POLLS: usize = 50;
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

/// The settings with one github provider admitting `octocat` and `hubot` by the login list.
fn settings() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([(
        ProviderId(GITHUB.to_owned()),
        ProviderSettings {
            kind: ProviderKind::GitHub(GitHubAdmission {
                organisations: Vec::new(),
                logins: vec!["octocat".to_owned(), "hubot".to_owned()],
                role: None,
            }),
            session_limits: SessionLimits::default(),
        },
    )])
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

fn session_token(grant: &SessionGrant) -> String {
    grant
        .token
        .as_ref()
        .expect("the grant carries its token")
        .value
        .clone()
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

/// One row of `github_links`: identity, GitHub user id, login, App id, token reference and
/// authorisation time.
type LinkRow = (String, i64, String, i64, String, SystemTime);

struct World {
    db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    github: Responder,
    store: PgSecretStore,
    service: AuthServiceImpl,
}

async fn setup() -> World {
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
    let links = GitHubLinks::new(
        store.clone(),
        u64::try_from(APP_ID).expect("the App id is positive"),
        Some(code_client),
    );
    let service = AuthServiceImpl::serving(pool.clone(), &settings(), Some(login), clock.clock())
        .with_links(links);
    World {
        db,
        pool,
        admin,
        clock,
        github,
        store,
        service,
    }
}

impl World {
    /// Begins a cli device login, GitHub starting the flow: its handle.
    async fn begin_login(&self) -> String {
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
        match start {
            Some(Start::Device(challenge)) => challenge.handle.expect("a handle").value,
            other => panic!("expected a device challenge, got {other:?}"),
        }
    }

    /// Polls the device login of `handle` with `service`.
    async fn poll_login(service: AuthServiceImpl, handle: String) -> Result<SessionGrant, Status> {
        let polled = service
            .poll_device_login(Request::new(PollDeviceLoginRequest {
                handle: Some(Secret { value: handle }),
            }))
            .await?
            .into_inner()
            .result;
        match polled {
            Some(LoginPoll::Session(grant)) => Ok(grant),
            other => panic!("the poll after the grant gives a session, not {other:?}"),
        }
    }

    /// Scripts the grant of `token_reply` to `login` of `id` at the next poll.
    fn grant(&self, token_reply: &str, login: &str, id: i64) {
        self.clock.advance(INTERVAL);
        self.github.reply(200, token_reply);
        self.github.reply(200, user(login, id));
    }

    /// A device login as `login` of `id`, granted `token_reply`.
    async fn login_as(
        &self,
        login: &str,
        id: i64,
        token_reply: &str,
    ) -> Result<SessionGrant, Status> {
        let handle = self.begin_login().await;
        self.grant(token_reply, login, id);
        Self::poll_login(self.service.clone(), handle).await
    }

    /// A device login as `octocat`, granted `access-token.json`: the session token.
    async fn octocat(&self) -> String {
        session_token(
            &self
                .login_as("octocat", OCTOCAT_ID, user_token::ACCESS_TOKEN)
                .await
                .expect("octocat logs in"),
        )
    }

    /// Begins a cli device link of the session `token`: its handle.
    async fn begin_link(&self, token: &str) -> String {
        self.github.reply(200, user_token::DEVICE_CODE);
        let start = self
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
            .start;
        match start {
            Some(LinkStart::Device(challenge)) => {
                assert!(challenge.description.is_empty(), "{challenge:?}");
                challenge.handle.expect("a handle").value
            }
            other => panic!("expected a device challenge, got {other:?}"),
        }
    }

    /// Polls the device link of `handle` with the session `token`.
    async fn poll_link(
        service: AuthServiceImpl,
        token: String,
        handle: String,
    ) -> Result<mintswarm_proto::auth::v1::Link, Status> {
        let polled = service
            .poll_device_link(with_bearer(
                PollDeviceLinkRequest {
                    handle: Some(Secret { value: handle }),
                },
                &token,
            ))
            .await?
            .into_inner()
            .result;
        match polled {
            Some(LinkPoll::Link(link)) => Ok(link),
            other => panic!("the poll after the grant gives the link, not {other:?}"),
        }
    }

    /// Unlinks the identity of the session `token`, GitHub answering the revocation `status`.
    async fn unlink(&self, token: &str, status: u16) {
        self.github.reply(status, "");
        self.service
            .unlink(with_bearer(UnlinkRequest {}, token))
            .await
            .expect("Unlink answers OK");
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the table counts its rows")
            .get(0)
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

    /// The `github_links` rows, by identity.
    async fn links(&self) -> Vec<LinkRow> {
        self.admin
            .query(
                "SELECT identity, github_user, login, app_id, token_ref, authorised_at \
                 FROM mintswarm.github_links ORDER BY identity",
                &[],
            )
            .await
            .expect("the links read")
            .into_iter()
            .map(|row| {
                (
                    row.get(0),
                    row.get(1),
                    row.get(2),
                    row.get(3),
                    row.get(4),
                    row.get(5),
                )
            })
            .collect()
    }

    /// Whether a committed link holds GitHub user `id`.
    async fn linked(&self, id: i64) -> bool {
        self.links().await.iter().any(|link| link.1 == id)
    }

    /// The link of `identity`, if it has one.
    async fn link_of(&self, identity: &str) -> Option<LinkRow> {
        self.links()
            .await
            .into_iter()
            .find(|link| link.0 == identity)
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
    async fn entry_tokens(&self, name: &str) -> [String; 2] {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let entry = self
            .store
            .read(&tx, &SecretRef(name.to_owned()))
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

    /// Whether a device login or a pre-session of `handle` is left.
    async fn flow_left(&self, handle: &str) -> bool {
        let hash = TokenHash::of(handle.as_bytes()).0;
        let count = |table: &'static str, column: &'static str| {
            let admin = &self.admin;
            async move {
                admin
                    .query_one(
                        &format!("SELECT count(*) FROM mintswarm.{table} WHERE {column} = $1"),
                        &[&hash.as_slice()],
                    )
                    .await
                    .expect("counts")
                    .get::<_, i64>(0)
            }
        };
        count("device_logins", "handle_hash").await + count("pre_sessions", "cookie_hash").await > 0
    }

    /// How many requests GitHub received.
    fn requests(&self) -> usize {
        self.github.requests().len()
    }

    /// The identity of each stored `availability.link_changed` event, in log order.
    async fn link_events(&self) -> Vec<String> {
        link_events(&self.admin).await
    }
}

/// The identity of each `availability.link_changed` event stored in the watch log `admin`
/// reads, in log order, decoded from its envelope.
async fn link_events(admin: &Client) -> Vec<String> {
    admin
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

/// An admin transaction holding an uncommitted `github_links` insert.
struct HeldInsert {
    client: Client,
    pid: i32,
}

impl HeldInsert {
    /// Holds a link of `identity` to GitHub user `github_user`, with the token reference
    /// `github-link/<identity>` and no SecretStore version, first adding identity `identity`
    /// when `new_identity`.
    async fn hold(db: &TestDatabase, identity: &str, github_user: i64, new_identity: bool) -> Self {
        let client = connect(db).await;
        let pid: i32 = client
            .query_one("SELECT pg_backend_pid()", &[])
            .await
            .expect("the backend pid")
            .get(0);
        client.batch_execute("BEGIN").await.expect("begins");
        if new_identity {
            client
                .execute(
                    "INSERT INTO mintswarm.identities (id, display_name, created_at, disabled) \
                     VALUES ($1, 'held', now(), false)",
                    &[&identity],
                )
                .await
                .expect("the identity is held");
        }
        client
            .execute(
                "INSERT INTO mintswarm.github_links (identity, tenant, github_user, login, \
                 app_id, token_ref, authorised_at, state) \
                 VALUES ($1, 'default', $2, 'held-login', $3, $4, $5, 'LINK_STATE_ACTIVE')",
                &[
                    &identity,
                    &github_user,
                    &APP_ID,
                    &format!("github-link/{identity}"),
                    &held_time(),
                ],
            )
            .await
            .expect("the link is held");
        Self { client, pid }
    }

    /// Waits until another backend of the test database is blocked on a `github_links` insert,
    /// then commits; fails the test when none blocks.
    async fn commit_once_blocked(self, admin: &Client) {
        let mut blocked = false;
        for _ in 0..WAIT_POLLS {
            let waiting: i64 = admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock' \
                     AND pid <> $1 AND query LIKE 'INSERT INTO mintswarm.github_links%'",
                    &[&self.pid],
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
        assert!(blocked, "the call never blocked on the held insert");
        self.client.batch_execute("COMMIT").await.expect("commits");
    }
}

/// The held insert's authorisation time.
fn held_time() -> SystemTime {
    at(1_700_000_000)
}

#[tokio::test]
async fn a_device_login_creates_the_link_and_its_entry() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    assert_eq!(
        world.links().await,
        vec![(
            identity.clone(),
            OCTOCAT_ID,
            "octocat".to_owned(),
            APP_ID,
            name.clone(),
            world.clock.now()
        )]
    );
    assert_eq!(world.versions(&name).await.len(), 1);
    assert_eq!(world.link_events().await, vec![identity]);
    let pair = tokens_of(user_token::ACCESS_TOKEN);
    assert_eq!(world.entry_tokens(&name).await, pair);
    for token in &pair {
        assert!(!world.any_row_holds(token).await, "a row holds a token");
    }
}

#[tokio::test]
async fn a_second_login_refreshes_the_link() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    let second = world
        .login_as("octocat", OCTOCAT_ID, user_token::REFRESHED_TOKEN)
        .await
        .expect("the second login opens a session");
    assert_eq!(world.identity_of(&session_token(&second)).await, identity);
    assert_eq!(world.versions(&name).await.len(), 2);
    assert_eq!(
        world.entry_tokens(&name).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
    let links = world.links().await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].5, world.clock.now());
    assert_eq!(world.link_events().await, vec![identity.clone(), identity]);
}

#[tokio::test]
async fn a_failed_session_insert_rolls_back_the_link() {
    let world = setup().await;
    world
        .admin
        .batch_execute(
            "CREATE FUNCTION mintswarm.test_refuse_session() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'a test refuses the session'; END $$; \
             CREATE TRIGGER test_refuse_session BEFORE INSERT ON mintswarm.sessions \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.test_refuse_session();",
        )
        .await
        .expect("the trigger is created");
    let refused = world
        .login_as("octocat", OCTOCAT_ID, user_token::ACCESS_TOKEN)
        .await;
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(world.count("github_links").await, 0);
    assert_eq!(world.count("secret_versions").await, 0);
    assert_eq!(world.count("sessions").await, 0);
    assert!(world.link_events().await.is_empty(), "the event rolls back");
}

#[tokio::test]
async fn a_failed_link_write_still_opens_the_session() {
    let world = setup().await;
    world
        .admin
        .batch_execute(
            "CREATE FUNCTION mintswarm.test_refuse_version() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'a test refuses the version'; END $$; \
             CREATE TRIGGER test_refuse_version BEFORE INSERT ON mintswarm.secret_versions \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.test_refuse_version();",
        )
        .await
        .expect("the trigger is created");
    let token = world.octocat().await;
    world
        .service
        .get_session(with_bearer(GetSessionRequest {}, &token))
        .await
        .expect("the session opened");
    assert_eq!(world.count("github_links").await, 0);
    assert_eq!(world.count("secret_versions").await, 0);
    assert!(world.link_events().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_conflict_then_a_store_error_still_opens_the_session() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    world.unlink(&token, 204).await;
    // Created only now, after the set-up's login and Unlink: it counts only its raising branch.
    world
        .admin
        .batch_execute(
            "CREATE SEQUENCE mintswarm.test_raises; \
             CREATE FUNCTION mintswarm.test_refuse_linked_version() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN \
               IF EXISTS (SELECT 1 FROM mintswarm.github_links WHERE token_ref = NEW.name) THEN \
                 PERFORM nextval('mintswarm.test_raises'); \
                 RAISE EXCEPTION 'a test refuses a version of a linked entry'; \
               END IF; \
               RETURN NEW; \
             END $$; \
             CREATE TRIGGER test_refuse_linked_version BEFORE INSERT ON mintswarm.secret_versions \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.test_refuse_linked_version();",
        )
        .await
        .expect("the trigger is created");
    assert!(
        !world.linked(OCTOCAT_ID).await,
        "no committed row holds 583231"
    );
    let held = HeldInsert::hold(&world.db, &identity, OCTOCAT_ID, false).await;

    let handle = world.begin_login().await;
    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);
    let service = world.service.clone();
    let login = tokio::spawn(World::poll_login(service, handle));
    held.commit_once_blocked(&world.admin).await;
    let grant = login
        .await
        .expect("the login task ends")
        .expect("the no-link pass opens the session");

    assert_eq!(world.identity_of(&session_token(&grant)).await, identity);
    assert_eq!(
        world.links().await,
        vec![(
            identity,
            OCTOCAT_ID,
            "held-login".to_owned(),
            APP_ID,
            name.clone(),
            held_time()
        )],
        "the held row is unchanged"
    );
    assert!(world.versions(&name).await.is_empty());
    let (moved, called): (i64, bool) = world
        .admin
        .query_one(
            "SELECT last_value, is_called FROM mintswarm.test_raises",
            &[],
        )
        .await
        .map(|row| (row.get(0), row.get(1)))
        .expect("the sequence reads");
    assert!(
        called && moved == 1,
        "the trigger raised exactly once: {moved} {called}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_conflict_then_a_retry_updates_the_held_link() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    world.unlink(&token, 204).await;
    assert!(
        !world.linked(OCTOCAT_ID).await,
        "no committed row holds 583231"
    );
    let held = HeldInsert::hold(&world.db, &identity, OCTOCAT_ID, false).await;

    let handle = world.begin_login().await;
    world.grant(user_token::REFRESHED_TOKEN, "octocat", OCTOCAT_ID);
    let service = world.service.clone();
    let login = tokio::spawn(World::poll_login(service, handle));
    held.commit_once_blocked(&world.admin).await;
    let grant = login
        .await
        .expect("the login task ends")
        .expect("the retry opens the session");

    assert_eq!(world.identity_of(&session_token(&grant)).await, identity);
    assert_eq!(
        world.links().await,
        vec![(
            identity,
            OCTOCAT_ID,
            "octocat".to_owned(),
            APP_ID,
            name.clone(),
            world.clock.now()
        )]
    );
    assert_eq!(world.versions(&name).await.len(), 1);
    assert_eq!(
        world.entry_tokens(&name).await,
        tokens_of(user_token::REFRESHED_TOKEN)
    );
}

/// A world where A is linked to octocat and B, logged in as hubot, has unlinked: the world and
/// B's session token, interactive and without a link.
async fn a_linked_b_unlinked() -> (World, String, String) {
    let world = setup().await;
    let a = world.octocat().await;
    let a_identity = world.identity_of(&a).await;
    let b = session_token(
        &world
            .login_as("hubot", HUBOT_ID, user_token::REFRESHED_TOKEN)
            .await
            .expect("hubot logs in"),
    );
    let b_identity = world.identity_of(&b).await;
    assert_ne!(a_identity, b_identity);
    world.unlink(&b, 204).await;
    let session = world
        .service
        .get_session(with_bearer(GetSessionRequest {}, &b))
        .await
        .expect("B's session is valid")
        .into_inner()
        .session
        .expect("the session");
    assert!(session.interactive);
    assert!(world.link_of(&b_identity).await.is_none());
    assert!(world.link_of(&a_identity).await.is_some());
    (world, a_identity, b)
}

#[tokio::test]
async fn linking_an_account_linked_elsewhere_is_already_exists() {
    let (world, a_identity, b) = a_linked_b_unlinked().await;
    let b_identity = world.identity_of(&b).await;
    let a_name = format!("github-link/{a_identity}");
    let a_link = world.link_of(&a_identity).await;
    let a_versions = world.versions(&a_name).await;
    let a_tokens = world.entry_tokens(&a_name).await;

    let handle = world.begin_link(&b).await;
    world.grant(user_token::ACCESS_TOKEN, "octocat", OCTOCAT_ID);
    let refused = World::poll_link(world.service.clone(), b.clone(), handle.clone()).await;
    let events = world.link_events().await;
    assert_code(refused, Code::AlreadyExists);
    assert_eq!(world.link_events().await, events, "a refusal emits nothing");
    assert_eq!(world.link_of(&a_identity).await, a_link);
    assert_eq!(world.versions(&a_name).await, a_versions);
    assert_eq!(world.entry_tokens(&a_name).await, a_tokens);
    assert!(world.link_of(&b_identity).await.is_none());
    assert!(!world.flow_left(&handle).await);
}

/// Races B's first link to GitHub user 30003 against a held insert: B's own link to 40004 when
/// `held_by_b`, or 30003's link to a third identity otherwise. The answer.
async fn race_first_link(held_by_b: bool) -> Status {
    const U3: i64 = 30_003;
    const U4: i64 = 40_004;
    let (world, _, b) = a_linked_b_unlinked().await;
    let b_identity = world.identity_of(&b).await;
    assert!(world.link_of(&b_identity).await.is_none());
    assert!(!world.linked(U3).await, "no committed row holds U3");
    let held = if held_by_b {
        HeldInsert::hold(&world.db, &b_identity, U4, false).await
    } else {
        HeldInsert::hold(&world.db, "identity-c", U3, true).await
    };

    let handle = world.begin_link(&b).await;
    world.grant(user_token::ACCESS_TOKEN, "u3", U3);
    let service = world.service.clone();
    let link = tokio::spawn(World::poll_link(service, b.clone(), handle.clone()));
    held.commit_once_blocked(&world.admin).await;
    let answer = link.await.expect("the link task ends");
    assert!(!world.flow_left(&handle).await, "the flow is gone");
    match answer {
        Err(status) => status,
        Ok(link) => panic!("the race links nothing: {link:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn concurrent_first_links_resolve_deterministically() {
    let own = race_first_link(true).await;
    assert_eq!(own.code(), Code::PermissionDenied, "{own:?}");
    let elsewhere = race_first_link(false).await;
    assert_eq!(elsewhere.code(), Code::AlreadyExists, "{elsewhere:?}");
}

#[tokio::test]
async fn a_different_github_user_is_permission_denied() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    let link = world.link_of(&identity).await;
    let versions = world.versions(&name).await;

    let handle = world.begin_link(&token).await;
    world.grant(user_token::REFRESHED_TOKEN, "someone-else", 9_999);
    let refused = World::poll_link(world.service.clone(), token.clone(), handle.clone()).await;
    assert_code(refused, Code::PermissionDenied);
    assert_eq!(world.link_of(&identity).await, link);
    assert_eq!(world.versions(&name).await, versions);
    assert_eq!(
        world.entry_tokens(&name).await,
        tokens_of(user_token::ACCESS_TOKEN)
    );
    for new in tokens_of(user_token::REFRESHED_TOKEN) {
        assert!(!world.any_row_holds(&new).await, "a row holds the new pair");
    }
    assert!(!world.flow_left(&handle).await);
}

#[tokio::test]
async fn get_link_gives_state_and_login_only() {
    let world = setup().await;
    let token = world.octocat().await;
    let response = world
        .service
        .get_link(with_bearer(GetLinkRequest {}, &token))
        .await
        .expect("GetLink answers")
        .into_inner();
    let link = response.link.clone().expect("the link");
    assert_eq!(link.state, LinkState::Active as i32);
    assert_eq!(link.login, "octocat");
    assert_eq!(link.github_user_id, OCTOCAT_ID);
    let shown = format!("{response:?}");
    let encoded = response.encode_to_vec();
    for secret in tokens_of(user_token::ACCESS_TOKEN) {
        assert!(!shown.contains(&secret), "{shown}");
        assert!(
            !encoded
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "the encoded response holds a token"
        );
    }
}

#[tokio::test]
async fn unlink_deletes_the_link_and_entry_and_revokes_the_grant() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    world.unlink(&token, 204).await;
    assert_eq!(world.count("github_links").await, 0);
    assert!(world.versions(&name).await.is_empty());
    assert_eq!(
        world.link_events().await,
        vec![identity.clone(), identity.clone()],
        "the login's event, then Unlink's"
    );
    let revocations: Vec<_> = world
        .github
        .requests()
        .into_iter()
        .filter(|request| request.method == "DELETE")
        .collect();
    assert_eq!(revocations.len(), 1, "{revocations:?}");
    assert_eq!(
        revocations[0].path,
        format!("/applications/{CLIENT_ID}/grant")
    );
    let [access, _] = tokens_of(user_token::ACCESS_TOKEN);
    assert!(
        revocations[0].body.contains(&access),
        "the old access token"
    );
    let link = world
        .service
        .get_link(with_bearer(GetLinkRequest {}, &token))
        .await
        .expect("GetLink answers")
        .into_inner()
        .link;
    assert!(link.is_none());
    // With no link, Unlink changes nothing and calls GitHub no more.
    let requests = world.requests();
    world
        .service
        .unlink(with_bearer(UnlinkRequest {}, &token))
        .await
        .expect("Unlink without a link answers OK");
    assert_eq!(world.requests(), requests);
    assert_eq!(
        world.link_events().await.len(),
        2,
        "Unlink without a link emits nothing"
    );
}

#[tokio::test]
async fn a_device_link_emits_link_changed_for_the_identity() {
    let (world, a_identity, b) = a_linked_b_unlinked().await;
    let b_identity = world.identity_of(&b).await;
    let before = world.link_events().await;
    assert_eq!(
        before,
        vec![a_identity, b_identity.clone(), b_identity.clone()],
        "A's login, B's login and B's Unlink"
    );

    let handle = world.begin_link(&b).await;
    world.grant(user_token::ACCESS_TOKEN, "hubot", HUBOT_ID);
    World::poll_link(world.service.clone(), b.clone(), handle)
        .await
        .expect("B links again");
    let mut expected = before;
    expected.push(b_identity.clone());
    assert_eq!(world.link_events().await, expected);
    assert!(world.link_of(&b_identity).await.is_some());
}

#[tokio::test]
async fn a_failed_revocation_still_unlinks() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    world.unlink(&token, 422).await;
    assert_eq!(world.count("github_links").await, 0);
    assert!(world.versions(&name).await.is_empty());
}

#[tokio::test]
async fn a_link_handle_never_opens_a_session() {
    let world = setup().await;
    let token = world.octocat().await;
    let handle = world.begin_link(&token).await;
    let requests = world.requests();
    let sessions = world.count("sessions").await;
    let poll = |handle: String| {
        world
            .service
            .poll_device_login(Request::new(PollDeviceLoginRequest {
                handle: Some(Secret { value: handle }),
            }))
    };
    assert_code(poll(handle.clone()).await, Code::NotFound);
    assert_eq!(world.requests(), requests, "no GitHub request");

    world.clock.advance(Duration::from_secs(600));
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    pre_sessions::delete_expired(&tx, world.clock.now())
        .await
        .expect("the sweep runs");
    tx.commit().await.expect("the sweep commits");
    assert!(!world.flow_left(&handle).await, "the sweep takes both");
    assert_code(poll(handle).await, Code::NotFound);
    assert_eq!(world.requests(), requests, "no GitHub request");
    assert_eq!(world.count("sessions").await, sessions);
}

impl World {
    /// The links of the sign-in App `app_id` over the world's store, with no code client.
    fn links_of_app(&self, app_id: i64) -> GitHubLinks {
        GitHubLinks::new(
            self.store.clone(),
            u64::try_from(app_id).expect("the App id is positive"),
            None,
        )
    }

    /// Runs the revocation hook of the sign-in App `app_id` for GitHub user `github_user`.
    async fn revoke(&self, app_id: i64, github_user: i64) {
        let hook = self.links_of_app(app_id).revocations(self.pool.clone());
        hook(u64::try_from(github_user).expect("the user id is positive"))
            .await
            .expect("the revocation runs");
    }

    /// The stored state of `identity`'s link.
    async fn state_of(&self, identity: &str) -> String {
        self.admin
            .query_one(
                "SELECT state FROM mintswarm.github_links WHERE identity = $1",
                &[&identity],
            )
            .await
            .expect("the link is stored")
            .get(0)
    }
}

#[tokio::test]
async fn a_revocation_revokes_an_active_link_and_deletes_its_entry() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    world.revoke(APP_ID, OCTOCAT_ID).await;
    assert_eq!(world.state_of(&identity).await, "LINK_STATE_REVOKED");
    assert!(world.versions(&name).await.is_empty(), "the entry is gone");
    assert_eq!(
        world.link_events().await,
        vec![identity.clone(), identity.clone()],
        "the login's event, then the revocation's"
    );
    world
        .service
        .get_session(with_bearer(GetSessionRequest {}, &token))
        .await
        .expect("a revocation ends no session");
    let link = world
        .service
        .get_link(with_bearer(GetLinkRequest {}, &token))
        .await
        .expect("GetLink answers")
        .into_inner()
        .link
        .expect("the revoked link is shown");
    assert_eq!(link.state, LinkState::Revoked as i32);
}

#[tokio::test]
async fn a_revocation_revokes_a_broken_link() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    assert!(
        mark_link_broken(&tx, &IdentityId(identity.clone()), world.clock.now())
            .await
            .expect("the transition runs")
    );
    tx.commit().await.expect("it commits");
    assert_eq!(world.state_of(&identity).await, "LINK_STATE_REFRESH_FAILED");

    world.revoke(APP_ID, OCTOCAT_ID).await;
    assert_eq!(world.state_of(&identity).await, "LINK_STATE_REVOKED");
    assert!(world.versions(&name).await.is_empty());
    assert_eq!(world.link_events().await, vec![identity; 3]);
}

#[tokio::test]
async fn a_revocation_of_a_revoked_missing_or_other_app_link_changes_nothing() {
    let world = setup().await;
    let token = world.octocat().await;
    let identity = world.identity_of(&token).await;
    let name = format!("github-link/{identity}");

    // Another App's revocation, and one of a GitHub user with no link.
    world.revoke(APP_ID + 1, OCTOCAT_ID).await;
    world.revoke(APP_ID, 9_999).await;
    assert_eq!(world.state_of(&identity).await, "LINK_STATE_ACTIVE");
    assert_eq!(world.versions(&name).await.len(), 1);
    assert_eq!(world.link_events().await, vec![identity.clone()]);

    // The first revocation changes the link; a redelivered one changes nothing more.
    world.revoke(APP_ID, OCTOCAT_ID).await;
    let links = world.links().await;
    world.revoke(APP_ID, OCTOCAT_ID).await;
    assert_eq!(world.links().await, links);
    assert_eq!(world.state_of(&identity).await, "LINK_STATE_REVOKED");
    assert_eq!(world.link_events().await, vec![identity.clone(), identity]);
}

/// How long a stream test waits for a message it expects.
const STREAM_WAIT: Duration = Duration::from_secs(15);

/// How often the streams' head follower polls the watch log.
const HEAD_POLL: Duration = Duration::from_millis(50);

/// The watch service over the world's Postgres watch log, with the world's session check, its
/// store, and the head follower that wakes its streams, aborted when dropped.
struct Watching {
    service: WatchService<PgWatchLog>,
    store: Arc<PgWatchLog>,
    _follower: AbortOnDrop,
}

/// A task aborted when this is dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl World {
    /// The watch service of [`Watching`].
    async fn watching(&self) -> Watching {
        let pool = Pool::builder(Manager::new(self.db.config().clone(), NoTls))
            .max_size(4)
            .wait_timeout(Some(Duration::from_secs(5)))
            .runtime(Runtime::Tokio1)
            .build()
            .expect("the pool settings are valid");
        let store = Arc::new(PgWatchLog::new(pool).await.expect("the watch log opens"));
        let (head, watched) = watch::channel(None);
        let head = Arc::new(head);
        let follower = tokio::spawn({
            let store = Arc::clone(&store);
            async move {
                let _ = follow_head(store, head, HEAD_POLL, |_| {}).await;
            }
        });
        let retention =
            Retention::new(Duration::from_secs(7 * 24 * 3600), 10_000).expect("valid retention");
        let service = WatchService::new(Arc::clone(&store), retention, watched)
            .with_sessions(self.service.session_check().clone(), Duration::from_secs(1));
        Watching {
            service,
            store,
            _follower: AbortOnDrop(follower),
        }
    }
}

impl Watching {
    /// Opens a feed stream at the head for the session `token`, heartbeating every
    /// `HEARTBEAT_MIN_SECONDS`, and reads its `CAUGHT_UP` mark.
    async fn subscribe(&self, token: &str) -> BoxStream<SubscribeResponse> {
        let request = SubscribeRequest {
            heartbeat_seconds: HEARTBEAT_MIN_SECONDS,
            ..SubscribeRequest::default()
        };
        let mut stream = self
            .service
            .subscribe(with_bearer(request, token))
            .await
            .expect("the stream opens")
            .into_inner();
        assert_eq!(
            mark_kind(&next_message(&mut stream).await),
            Some(MarkKind::CaughtUp)
        );
        stream
    }

    /// Appends a webhook event, which every session's feed carries: its id.
    async fn append_webhook(&self) -> String {
        let event = WatchEvent {
            kind: WEBHOOK_KIND.to_owned(),
            summary: WEBHOOK_KIND.to_owned(),
            ..WatchEvent::default()
        };
        match self
            .store
            .append(event, Vec::new(), None, SystemTime::now())
            .await
            .expect("the event is appended")
        {
            AppendOutcome::Appended(id) => id.to_string(),
            AppendOutcome::Duplicate => panic!("an append without a delivery is never a duplicate"),
        }
    }

    /// The kinds and ids of the filterless `ListWatchEvents` page from the oldest event that the
    /// session `token` reads.
    async fn listed(&self, token: &str) -> Vec<(String, String)> {
        self.service
            .list_watch_events(with_bearer(ListWatchEventsRequest::default(), token))
            .await
            .expect("the list answers")
            .into_inner()
            .events
            .into_iter()
            .map(|event| (event.kind, event.id))
            .collect()
    }

    /// The answer of `GetWatchEvent` of `id` for the session `token`.
    async fn get(&self, token: &str, id: &str) -> Result<WatchEvent, Status> {
        self.service
            .get_watch_event(with_bearer(
                GetWatchEventRequest { id: id.to_owned() },
                token,
            ))
            .await
            .map(|response| response.into_inner().event.expect("the event"))
    }
}

/// The next message of `stream`, which must come within [`STREAM_WAIT`].
async fn next_message(stream: &mut BoxStream<SubscribeResponse>) -> subscribe_response::Message {
    timeout(STREAM_WAIT, stream.next())
        .await
        .expect("the stream sends within the wait")
        .expect("the stream is open")
        .expect("the stream has not failed")
        .message
        .expect("the response carries a message")
}

/// The mark kind of `message`, if it is a mark.
fn mark_kind(message: &subscribe_response::Message) -> Option<MarkKind> {
    match message {
        subscribe_response::Message::Mark(mark) => MarkKind::try_from(mark.kind).ok(),
        subscribe_response::Message::Event(_) => None,
    }
}

/// The next event of `stream`, skipping heartbeats.
async fn next_event(stream: &mut BoxStream<SubscribeResponse>) -> WatchEvent {
    loop {
        match next_message(stream).await {
            subscribe_response::Message::Event(event) => return event,
            message => assert_eq!(mark_kind(&message), Some(MarkKind::Heartbeat)),
        }
    }
}

/// The identity a `availability.link_changed` event names.
fn named_identity(event: &WatchEvent) -> &str {
    assert_eq!(event.kind, LINK_CHANGED_KIND);
    match &event.body {
        Some(Body::LinkChanged(LinkChanged { identity_id })) => identity_id,
        other => panic!("a link_changed event carries LinkChanged, not {other:?}"),
    }
}

/// A world where A is linked to octocat and B to hubot, each with an interactive session: the
/// world, A's session token and identity, and B's session token.
async fn two_linked() -> (World, String, String, String) {
    let world = setup().await;
    let a = world.octocat().await;
    let a_identity = world.identity_of(&a).await;
    let b = session_token(
        &world
            .login_as("hubot", HUBOT_ID, user_token::REFRESHED_TOKEN)
            .await
            .expect("hubot logs in"),
    );
    assert_ne!(world.identity_of(&b).await, a_identity);
    (world, a, a_identity, b)
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_linked_identitys_stream_receives_its_link_changed() {
    let (world, a, a_identity, b) = two_linked().await;
    let watching = world.watching().await;
    let mut a_stream = watching.subscribe(&a).await;
    let mut b_stream = watching.subscribe(&b).await;

    world.revoke(APP_ID, OCTOCAT_ID).await;
    let changed = next_event(&mut a_stream).await;
    assert_eq!(named_identity(&changed), a_identity);
    // B's next event is the one appended after the revocation: its link_changed never came.
    let later = watching.append_webhook().await;
    let b_next = next_event(&mut b_stream).await;
    assert_eq!(
        (b_next.kind.as_str(), b_next.id.as_str()),
        (WEBHOOK_KIND, later.as_str())
    );
    assert_eq!(next_event(&mut a_stream).await.id, later);

    // The pull path and the read by id hide it from B alike.
    let a_listed = watching.listed(&a).await;
    let b_listed = watching.listed(&b).await;
    assert!(
        a_listed.contains(&(LINK_CHANGED_KIND.to_owned(), changed.id.clone())),
        "{a_listed:?}"
    );
    assert!(
        b_listed.iter().all(|(_, id)| *id != changed.id),
        "{b_listed:?}"
    );
    assert_eq!(
        b_listed
            .iter()
            .filter(|(kind, _)| kind == LINK_CHANGED_KIND)
            .count(),
        1,
        "only B's own login: {b_listed:?}"
    );
    assert_eq!(
        a_listed
            .iter()
            .filter(|(kind, _)| kind == LINK_CHANGED_KIND)
            .count(),
        2,
        "A's login and A's revocation"
    );
    let found = watching
        .get(&a, &changed.id)
        .await
        .expect("A reads its own");
    assert_eq!(named_identity(&found), a_identity);
    let hidden = watching
        .get(&b, &changed.id)
        .await
        .expect_err("hidden from B");
    assert_eq!(hidden.code(), Code::NotFound, "{hidden:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_link_leaves_the_identitys_stream_open() {
    let (world, a, a_identity, _) = two_linked().await;
    let watching = world.watching().await;
    let mut stream = watching.subscribe(&a).await;

    world.revoke(APP_ID, OCTOCAT_ID).await;
    assert_eq!(named_identity(&next_event(&mut stream).await), a_identity);
    let later = watching.append_webhook().await;
    assert_eq!(next_event(&mut stream).await.id, later);
    // Idle now: the stream sends its heartbeat, so it was not ended.
    let message = next_message(&mut stream).await;
    assert_eq!(
        mark_kind(&message),
        Some(MarkKind::Heartbeat),
        "{message:?}"
    );
    world
        .service
        .get_session(with_bearer(GetSessionRequest {}, &a))
        .await
        .expect("the session stays valid");
}
