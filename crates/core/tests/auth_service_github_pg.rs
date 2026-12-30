//! The github login provider of the plane's `AuthService` against Postgres and a scripted local
//! GitHub, with an injected clock and a fake role reader: the device-flow login binding the
//! GitHub numeric user id, admission by organisation, login list and role with its refusals, the
//! user token stored nowhere, per-request admission ending a session once its role drops or its
//! login leaves the list, the RepoRole cache's invalidation, the device flow refused for the web
//! client kind, and `BeginLogin`'s refusals for the sign-in App's own settings. No real
//! credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{GitHubAdmission, ProviderKind, ProviderSettings};
use mintswarm_core::auth_service::repo_roles::{
    REPO_ROLE_TTL, RepoRoleCache, RoleRead, RoleReadError, RoleReader,
};
use mintswarm_core::auth_service::{AuthServiceImpl, Clock, GitHubLogin};
use mintswarm_core::auth_store::{repo_roles, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{SessionLimits, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, ProviderId};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::test_fixtures::{cla, user_token};
use mintswarm_github::{RetryPolicy, UserTokenClient};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::poll_device_login_response::Result as PollResult;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, DeviceChallenge, GetSessionRequest, ListProvidersRequest,
    PollDeviceLoginRequest, ProviderKind as WireKind, SessionGrant,
};
use mintswarm_proto::common::v1::Secret;
use serde_json::Value;
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};

/// The github provider's id.
const GITHUB: &str = "github";
/// The served repository the role rule reads.
const SERVED: &str = "acme/widgets";
/// The GitHub numeric user id of the `user.json` fixture.
const OCTOCAT_ID: i64 = 583_231;
/// The device flow's interval in `device-code.json`.
const INTERVAL: Duration = Duration::from_secs(5);
/// GitHub's answer to a poll before the person has authorised.
const PENDING: &str = r#"{"error": "authorization_pending"}"#;
/// A membership read refused with a 403.
const FORBIDDEN: &str = r#"{"message": "Resource not accessible by integration"}"#;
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
        let mut now = self.0.lock().expect("the clock is not poisoned");
        *now += by;
    }

    fn clock(&self) -> Clock {
        let inner = self.0.clone();
        Arc::new(move || *inner.lock().expect("the clock is not poisoned"))
    }

    /// The clock in the github crate's whole Unix seconds.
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

/// A role reader whose answer the test sets, counting its reads.
#[derive(Default)]
struct FakeReader {
    role: Mutex<Option<RepoRole>>,
    reads: AtomicUsize,
}

impl FakeReader {
    /// Answers `role`, or fails when `None`.
    fn set(&self, role: Option<RepoRole>) {
        *self.role.lock().expect("the reader is not poisoned") = role;
    }

    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl RoleReader for FakeReader {
    fn read_role<'a>(
        &'a self,
        _repository: &'a str,
        _login: &'a Login,
        _user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            (*self.role.lock().expect("the reader is not poisoned")).ok_or(RoleReadError::NotServed)
        })
    }
}

fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

fn admission(organisations: &[&str], logins: &[&str], role: Option<RepoRole>) -> GitHubAdmission {
    let owned = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
    GitHubAdmission {
        organisations: owned(organisations),
        logins: owned(logins),
        role,
    }
}

/// The settings with one github provider admitting by `admission`.
fn settings(admission: GitHubAdmission) -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([(
        ProviderId(GITHUB.to_owned()),
        ProviderSettings {
            kind: ProviderKind::GitHub(admission),
            session_limits: SessionLimits::default(),
        },
    )])
}

/// The `/user` reply of `login` with the fixture's user id.
fn user(login: &str) -> String {
    format!(r#"{{"login": "{login}", "id": {OCTOCAT_ID}, "type": "User"}}"#)
}

/// The access and refresh tokens of `access-token.json`.
fn fixture_tokens() -> [String; 2] {
    let body: Value = serde_json::from_str(user_token::ACCESS_TOKEN).expect("the fixture parses");
    ["access_token", "refresh_token"].map(|key| {
        body.get(key)
            .and_then(Value::as_str)
            .expect("the fixture holds the token")
            .to_owned()
    })
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    github: Responder,
    reader: Arc<FakeReader>,
    login: GitHubLogin,
    service: AuthServiceImpl,
}

async fn setup(rule: GitHubAdmission) -> World {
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
    let github = Responder::start().await;
    let users = UserTokenClient::new(&github.base, &github.base, "Iv23liTestClient")
        .expect("the client builds")
        .with_clock(clock.github())
        .with_retry(single_attempt());
    let reader = Arc::new(FakeReader::default());
    let roles = RepoRoleCache::new(
        pool.clone(),
        reader.clone(),
        vec![SERVED.to_owned()],
        clock.clock(),
    );
    let login = GitHubLogin {
        users: Arc::new(users),
        roles,
    };
    let service = AuthServiceImpl::serving(
        pool.clone(),
        &settings(rule),
        Some(login.clone()),
        clock.clock(),
    );
    World {
        _db: db,
        pool,
        admin,
        clock,
        github,
        reader,
        login,
        service,
    }
}

fn begin_request(client_kind: ClientKind) -> BeginLoginRequest {
    BeginLoginRequest {
        provider: GITHUB.to_owned(),
        client_kind: client_kind as i32,
        host: "laptop".to_owned(),
        loopback_redirect_uri: String::new(),
    }
}

fn poll_request(handle: &str) -> PollDeviceLoginRequest {
    PollDeviceLoginRequest {
        handle: Some(Secret {
            value: handle.to_owned(),
        }),
    }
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

impl World {
    /// Begins a cli device login with `service`, GitHub starting the flow.
    async fn begin(&self, service: &AuthServiceImpl) -> DeviceChallenge {
        self.github.reply(200, user_token::DEVICE_CODE);
        let start = service
            .begin_login(Request::new(begin_request(ClientKind::Cli)))
            .await
            .expect("the device flow starts")
            .into_inner()
            .start;
        match start {
            Some(Start::Device(challenge)) => challenge,
            other => panic!("expected a device challenge, got {other:?}"),
        }
    }

    /// Polls `handle` with `service`.
    async fn poll(&self, service: &AuthServiceImpl, handle: &str) -> Result<PollResult, Status> {
        service
            .poll_device_login(Request::new(poll_request(handle)))
            .await
            .map(|response| response.into_inner().result.expect("a poll gives a result"))
    }

    /// A device login with `service` that GitHub grants at its first poll, `after_grant` being
    /// the replies to the reads after the grant, in order.
    async fn login_with(
        &self,
        service: &AuthServiceImpl,
        after_grant: &[(u16, String)],
    ) -> Result<SessionGrant, Status> {
        let challenge = self.begin(service).await;
        let handle = challenge
            .handle
            .expect("the challenge carries its handle")
            .value;
        self.clock.advance(INTERVAL);
        self.github.reply(200, user_token::ACCESS_TOKEN);
        for (status, body) in after_grant {
            self.github.reply(*status, body.clone());
        }
        match self.poll(service, &handle).await? {
            PollResult::Session(grant) => Ok(grant),
            PollResult::Pending(_) => panic!("the poll after the grant is not pending"),
        }
    }

    async fn get_session(&self, service: &AuthServiceImpl, token: &str) -> Result<(), Status> {
        service
            .get_session(with_bearer(GetSessionRequest {}, token))
            .await
            .map(drop)
    }

    async fn count(&self, table: &str) -> i64 {
        self.admin
            .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
            .await
            .expect("the table counts its rows")
            .get(0)
    }

    /// The session of `token` as stored.
    async fn stored_session(&self, token: &str) -> mintswarm_domain::auth::Session {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let session = sessions::find_by_token_hash(&tx, &TokenHash::of(token.as_bytes()))
            .await
            .expect("the session reads")
            .expect("the session is stored");
        let _ = tx.rollback().await;
        session
    }

    /// The method and path of each request GitHub received.
    fn sent(&self) -> Vec<String> {
        self.github
            .requests()
            .iter()
            .map(|request| format!("{} {}", request.method, request.path))
            .collect()
    }
}

#[tokio::test]
async fn cli_device_login_binds_the_numeric_user_id_and_a_renamed_login_reuses_the_identity() {
    let world = setup(admission(&["acme"], &[], None)).await;
    let challenge = world.begin(&world.service).await;
    assert_eq!(challenge.user_code, "WDJB-MJHT");
    assert_eq!(
        challenge.verification_url,
        "https://github.com/login/device"
    );
    // The clock starts at 1_800_000_000, and the request names a cli client on host laptop.
    assert_eq!(
        challenge.description,
        "mintswarm login from the mintswarm CLI on host laptop, started 2027-01-15T08:00:00.000Z"
    );
    let handle = challenge
        .handle
        .expect("the challenge carries its handle")
        .value;

    // Before the interval: pending, and nothing goes to GitHub.
    let first = world.poll(&world.service, &handle).await.unwrap();
    assert!(matches!(first, PollResult::Pending(_)), "{first:?}");
    assert_eq!(world.sent(), ["POST /login/device/code"]);

    world.clock.advance(INTERVAL);
    world.github.reply(200, PENDING);
    let second = world.poll(&world.service, &handle).await.unwrap();
    assert!(matches!(second, PollResult::Pending(_)), "{second:?}");

    world.clock.advance(INTERVAL);
    world.github.reply(200, user_token::ACCESS_TOKEN);
    world.github.reply(200, user_token::USER);
    world.github.reply(200, cla::ORG_MEMBERSHIP_ACTIVE);
    let PollResult::Session(grant) = world.poll(&world.service, &handle).await.unwrap() else {
        panic!("the third poll grants");
    };
    assert_eq!(
        world.sent(),
        [
            "POST /login/device/code",
            "POST /login/oauth/access_token",
            "POST /login/oauth/access_token",
            "GET /user",
            "GET /user/memberships/orgs/acme",
        ]
    );
    let bindings = world
        .admin
        .query(
            "SELECT provider, subject, identity FROM mintswarm.login_bindings",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].get::<_, String>(0), GITHUB);
    assert_eq!(bindings[0].get::<_, String>(1), OCTOCAT_ID.to_string());
    let first = world.stored_session(&session_token(&grant)).await;
    let facts = first
        .github
        .clone()
        .expect("a github session keeps its facts");
    assert_eq!(facts.user, GitHubUserId(OCTOCAT_ID));
    assert_eq!(facts.login, "octocat");
    assert_eq!(facts.organisation.as_deref(), Some("acme"));
    assert_eq!(first.client_kind.0, "CLIENT_KIND_CLI");
    assert_eq!(first.host.as_deref(), Some("laptop"));
    assert!(first.interactive);
    assert_eq!(world.count("device_logins").await, 0);

    // The same GitHub user id under a changed login reuses the identity.
    let renamed = world
        .login_with(
            &world.service,
            &[
                (200, user("octocat-renamed")),
                (200, cla::ORG_MEMBERSHIP_ACTIVE.to_owned()),
            ],
        )
        .await
        .expect("the renamed login is admitted");
    let second = world.stored_session(&session_token(&renamed)).await;
    assert_eq!(second.identity, first.identity);
    assert_ne!(second.id, first.id);
    assert_eq!(
        second
            .github
            .expect("a github session keeps its facts")
            .login,
        "octocat-renamed"
    );
    assert_eq!(world.count("login_bindings").await, 1);
    assert_eq!(world.count("identities").await, 1);
}

#[tokio::test]
async fn admission_refuses_outsiders_and_roles_below_the_threshold() {
    let world = setup(admission(&["acme"], &["alice"], Some(RepoRole::Write))).await;
    let octocat = || (200, user("octocat"));
    let not_found = || (404, NOT_FOUND.to_owned());
    let pending = || (200, cla::ORG_MEMBERSHIP_PENDING.to_owned());
    let mut reads = 0;
    for (membership, role) in [
        (not_found(), RepoRole::NoAccess),
        (not_found(), RepoRole::Read),
        (not_found(), RepoRole::Triage),
        (pending(), RepoRole::NoAccess),
    ] {
        // Past the TTL, so each case reads its role afresh.
        world.clock.advance(REPO_ROLE_TTL + Duration::from_secs(1));
        world.reader.set(Some(role));
        let refused = world
            .login_with(&world.service, &[octocat(), membership])
            .await;
        assert_code(refused, Code::PermissionDenied);
        reads += 1;
        assert_eq!(world.reader.reads(), reads, "the role is read for {role:?}");
    }

    // A role of write does not meet a threshold of maintain.
    let maintain = AuthServiceImpl::serving(
        world.pool.clone(),
        &settings(admission(&["acme"], &["alice"], Some(RepoRole::Maintain))),
        Some(world.login.clone()),
        world.clock.clock(),
    );
    world.clock.advance(REPO_ROLE_TTL + Duration::from_secs(1));
    world.reader.set(Some(RepoRole::Write));
    assert_code(
        world.login_with(&maintain, &[octocat(), not_found()]).await,
        Code::PermissionDenied,
    );
    assert_eq!(world.count("sessions").await, 0);
    assert_eq!(world.count("login_bindings").await, 0);
    assert_eq!(world.count("device_logins").await, 0);

    // A membership 403 with nothing else admitting refuses no one and admits no one.
    world.clock.advance(REPO_ROLE_TTL + Duration::from_secs(1));
    world.reader.set(Some(RepoRole::NoAccess));
    let status = assert_code(
        world
            .login_with(&world.service, &[octocat(), (403, FORBIDDEN.to_owned())])
            .await,
        Code::Unavailable,
    );
    assert!(status.message().contains("new login"), "{status:?}");
    assert_eq!(world.count("device_logins").await, 0);
    assert_eq!(world.count("sessions").await, 0);

    // Each rule admits on its own.
    world
        .login_with(
            &world.service,
            &[octocat(), (200, cla::ORG_MEMBERSHIP_ACTIVE.to_owned())],
        )
        .await
        .expect("an active member is admitted");
    let before = world.github.requests().len();
    world
        .login_with(&world.service, &[(200, user("Alice"))])
        .await
        .expect("a listed login is admitted, ignoring case");
    assert_eq!(
        world.github.requests().len(),
        before + 3,
        "a listed login reads no membership"
    );
    world.clock.advance(REPO_ROLE_TTL + Duration::from_secs(1));
    world.reader.set(Some(RepoRole::Write));
    world
        .login_with(&world.service, &[octocat(), not_found()])
        .await
        .expect("a write role is admitted");
    assert_eq!(world.count("sessions").await, 3);
}

#[tokio::test]
async fn the_github_provider_is_listed_with_the_github_kind() {
    let world = setup(admission(&["acme"], &[], None)).await;
    let providers = world
        .service
        .list_providers(Request::new(ListProvidersRequest {}))
        .await
        .expect("ListProviders answers without a session")
        .into_inner()
        .providers;
    let listed: Vec<(&str, i32)> = providers
        .iter()
        .map(|provider| (provider.id.as_str(), provider.kind))
        .collect();
    assert_eq!(listed, [(GITHUB, WireKind::Github as i32)]);
}

#[tokio::test]
async fn a_membership_failure_after_a_grant_needs_a_new_login() {
    let world = setup(admission(&["acme"], &[], None)).await;
    let status = assert_code(
        world
            .login_with(
                &world.service,
                &[(200, user("octocat")), (403, FORBIDDEN.to_owned())],
            )
            .await,
        Code::Unavailable,
    );
    assert!(status.message().contains("new login"), "{status:?}");
    assert_eq!(world.count("device_logins").await, 0);
    assert_eq!(world.count("sessions").await, 0);
    assert_eq!(world.reader.reads(), 0, "no role rule, no role read");
}

#[tokio::test]
async fn the_user_token_is_stored_nowhere() {
    let world = setup(admission(&["acme"], &[], None)).await;
    let tokens = fixture_tokens();
    let grant = world
        .login_with(
            &world.service,
            &[
                (200, user_token::USER.to_owned()),
                (200, cla::ORG_MEMBERSHIP_ACTIVE.to_owned()),
            ],
        )
        .await
        .expect("the login is admitted");
    let refused = world
        .login_with(
            &world.service,
            &[
                (200, user_token::USER.to_owned()),
                (404, NOT_FOUND.to_owned()),
            ],
        )
        .await
        .expect_err("a non-member is refused");

    let tables = world
        .admin
        .query(
            "SELECT table_name::text FROM information_schema.tables \
             WHERE table_schema = 'mintswarm' AND table_type = 'BASE TABLE'",
            &[],
        )
        .await
        .unwrap();
    assert!(tables.len() > 10, "every table of the schema is listed");
    for row in &tables {
        let table: String = row.get(0);
        let dump: String = world
            .admin
            .query_one(
                &format!(
                    "SELECT coalesce(string_agg(row_to_json(t)::text, ' '), '') \
                     FROM mintswarm.\"{table}\" t"
                ),
                &[],
            )
            .await
            .unwrap()
            .get(0);
        for token in &tokens {
            assert!(
                !dump.contains(token.as_str()),
                "a user token shows in {table}"
            );
        }
        assert!(
            !dump.contains("3584d83530557fdd1f46af8289938c8ef79f9dc5"),
            "the device code shows in {table}"
        );
    }
    assert_eq!(world.count("secret_versions").await, 0);
    assert_eq!(world.count("github_links").await, 0);
    assert_eq!(world.count("device_logins").await, 0);
    for text in [
        format!("{grant:?}"),
        format!("{:?}", world.service),
        format!("{refused:?}"),
        refused.message().to_owned(),
    ] {
        for token in &tokens {
            assert!(
                !text.contains(token.as_str()),
                "a user token shows in {text}"
            );
        }
    }
}

#[tokio::test]
async fn a_role_drop_ends_the_session_once_the_cache_entry_expires() {
    let world = setup(admission(&[], &[], Some(RepoRole::Write))).await;
    world.reader.set(Some(RepoRole::Write));
    let grant = world
        .login_with(&world.service, &[(200, user("octocat"))])
        .await
        .expect("a write role is admitted");
    let token = session_token(&grant);
    assert_eq!(world.reader.reads(), 1);

    // Past the TTL, a failing read leaves the session as it is.
    world.clock.advance(REPO_ROLE_TTL + Duration::from_secs(1));
    world.reader.set(None);
    assert_code(
        world.get_session(&world.service, &token).await,
        Code::Unavailable,
    );
    assert_eq!(world.reader.reads(), 2);
    world.reader.set(Some(RepoRole::Write));
    world
        .get_session(&world.service, &token)
        .await
        .expect("the session was not ended");
    assert_eq!(world.reader.reads(), 3);

    // The role drops: inside the TTL the cached role still admits, with no read.
    world.reader.set(Some(RepoRole::Read));
    world.clock.advance(REPO_ROLE_TTL / 2);
    world
        .get_session(&world.service, &token)
        .await
        .expect("the cached role admits inside the TTL");
    assert_eq!(world.reader.reads(), 3);

    world
        .clock
        .advance(REPO_ROLE_TTL / 2 + Duration::from_secs(1));
    assert_code(
        world.get_session(&world.service, &token).await,
        Code::Unauthenticated,
    );
    assert_eq!(world.reader.reads(), 4);
}

#[tokio::test]
async fn a_login_removed_from_the_list_ends_its_session() {
    let world = setup(admission(&[], &["octocat"], None)).await;
    let grant = world
        .login_with(&world.service, &[(200, user("octocat"))])
        .await
        .expect("a listed login is admitted");
    let token = session_token(&grant);
    world
        .get_session(&world.service, &token)
        .await
        .expect("the session is admitted");

    // A restart with the login removed from the provider definition.
    let restarted = AuthServiceImpl::serving(
        world.pool.clone(),
        &settings(admission(&[], &["alice"], None)),
        Some(world.login.clone()),
        world.clock.clock(),
    );
    assert_code(
        world.get_session(&restarted, &token).await,
        Code::Unauthenticated,
    );
    assert_eq!(world.reader.reads(), 0);
}

#[tokio::test]
async fn invalidation_drops_one_entry_and_forces_a_read() {
    let world = setup(admission(&[], &[], Some(RepoRole::Write))).await;
    world.reader.set(Some(RepoRole::Write));
    let grant = world
        .login_with(&world.service, &[(200, user("octocat"))])
        .await
        .expect("a write role is admitted");
    let token = session_token(&grant);
    assert_eq!(world.reader.reads(), 1);

    // Another user's entry and another repository's entry.
    let pool = world.pool.clone();
    let tx = PgTx::begin(&pool).await.unwrap();
    let now = (world.clock.clock())();
    repo_roles::upsert(&tx, SERVED, &GitHubUserId(1), RepoRole::Admin, now)
        .await
        .unwrap();
    repo_roles::upsert(
        &tx,
        "acme/gadgets",
        &GitHubUserId(OCTOCAT_ID),
        RepoRole::Admin,
        now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    world.reader.set(Some(RepoRole::Read));
    world.clock.advance(Duration::from_secs(10));
    assert!(
        world
            .login
            .roles
            .invalidate(SERVED, &GitHubUserId(OCTOCAT_ID))
            .await
            .unwrap()
    );
    assert_code(
        world.get_session(&world.service, &token).await,
        Code::Unauthenticated,
    );
    assert_eq!(
        world.reader.reads(),
        2,
        "the invalidated role is read again"
    );
    let left: Vec<(String, i64)> = world
        .admin
        .query(
            "SELECT repository, github_user FROM mintswarm.repo_roles \
             WHERE role = 'admin' ORDER BY repository",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        left,
        [
            ("acme/gadgets".to_owned(), OCTOCAT_ID),
            (SERVED.to_owned(), 1),
        ]
    );
}

#[tokio::test]
async fn the_device_flow_is_refused_for_web() {
    let world = setup(admission(&["acme"], &[], None)).await;
    assert_code(
        world
            .service
            .begin_login(Request::new(begin_request(ClientKind::Web)))
            .await,
        Code::InvalidArgument,
    );
    assert!(world.github.requests().is_empty());
    assert_eq!(world.count("device_logins").await, 0);
}

#[tokio::test]
async fn begin_login_names_the_sign_in_apps_own_settings() {
    let world = setup(admission(&["acme"], &[], None)).await;
    for (error, names) in [
        ("device_flow_disabled", "Device Flow"),
        ("incorrect_client_credentials", "apps.sign-in.client_id"),
    ] {
        world
            .github
            .reply(400, format!(r#"{{"error": "{error}"}}"#));
        let status = assert_code(
            world
                .service
                .begin_login(Request::new(begin_request(ClientKind::Cli)))
                .await,
            Code::FailedPrecondition,
        );
        assert!(status.message().contains(names), "{status:?}");
    }
    assert_eq!(world.count("device_logins").await, 0);
}

#[tokio::test]
async fn of_two_concurrent_polls_only_one_reaches_github() {
    let world = setup(admission(&["acme"], &[], None)).await;
    let challenge = world.begin(&world.service).await;
    let handle = challenge
        .handle
        .expect("the challenge carries its handle")
        .value;

    // Pending: one poll goes to GitHub, the other is pending without a request.
    world.clock.advance(INTERVAL);
    world.github.reply(200, PENDING);
    let (one, two) = tokio::join!(
        world.poll(&world.service, &handle),
        world.poll(&world.service, &handle)
    );
    for polled in [one, two] {
        assert!(matches!(polled, Ok(PollResult::Pending(_))), "{polled:?}");
    }
    let polls = |world: &World| {
        world
            .sent()
            .iter()
            .filter(|sent| *sent == "POST /login/oauth/access_token")
            .count()
    };
    assert_eq!(polls(&world), 1);

    // Granted: the winner opens the session; the other call neither polls nor deletes it.
    world.clock.advance(INTERVAL);
    world.github.reply(200, user_token::ACCESS_TOKEN);
    world.github.reply(200, user_token::USER);
    world.github.reply(200, cla::ORG_MEMBERSHIP_ACTIVE);
    let (one, two) = tokio::join!(
        world.poll(&world.service, &handle),
        world.poll(&world.service, &handle)
    );
    let granted = [&one, &two]
        .iter()
        .filter(|polled| matches!(polled, Ok(PollResult::Session(_))))
        .count();
    assert_eq!(granted, 1, "{one:?} {two:?}");
    for polled in [&one, &two] {
        assert!(
            matches!(polled, Ok(PollResult::Session(_) | PollResult::Pending(_))),
            "{polled:?}"
        );
    }
    assert_eq!(polls(&world), 2);
    assert_eq!(world.count("sessions").await, 1);
    assert_eq!(world.count("device_logins").await, 0);

    // A later poll of the spent handle is not found.
    world.clock.advance(INTERVAL);
    assert_code(world.poll(&world.service, &handle).await, Code::NotFound);
}

#[tokio::test]
async fn a_failed_hold_after_the_grant_ends_the_login() {
    let world = setup(admission(&["acme"], &[], None)).await;
    let challenge = world.begin(&world.service).await;
    let handle = challenge
        .handle
        .expect("the challenge carries its handle")
        .value;
    // The database refuses the write that holds the granted login, and nothing else.
    world
        .admin
        .batch_execute(
            "CREATE FUNCTION mintswarm.refuse_hold() RETURNS trigger LANGUAGE plpgsql AS \
             $$ BEGIN RAISE EXCEPTION 'the hold is refused'; END $$; \
             CREATE TRIGGER refuse_hold BEFORE UPDATE ON mintswarm.device_logins \
             FOR EACH ROW WHEN (NEW.next_poll_at >= NEW.expires_at) \
             EXECUTE FUNCTION mintswarm.refuse_hold();",
        )
        .await
        .expect("the trigger is created");

    world.clock.advance(INTERVAL);
    world.github.reply(200, user_token::ACCESS_TOKEN);
    let status = assert_code(world.poll(&world.service, &handle).await, Code::Unavailable);
    assert!(
        status.message().contains("begin a new login"),
        "{}",
        status.message()
    );
    assert_eq!(world.count("device_logins").await, 0);
    assert_eq!(world.count("sessions").await, 0);

    // The spent handle is not polled again.
    world.clock.advance(INTERVAL);
    assert_code(world.poll(&world.service, &handle).await, Code::NotFound);
    let polls = world
        .sent()
        .iter()
        .filter(|sent| *sent == "POST /login/oauth/access_token")
        .count();
    assert_eq!(polls, 1);
}
