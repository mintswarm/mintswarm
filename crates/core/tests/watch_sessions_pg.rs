//! `WatchService` with the session check against Postgres, called in process with
//! `tonic::Request` metadata and an injected clock: every RPC refused without a valid session
//! and served with one; an open `Subscribe` stream ending with `UNAUTHENTICATED` when its
//! session is revoked, reaches its absolute expiry or fails its admission re-check, whether its
//! client reads or not, or when the organisation that admitted it removes its person through
//! the membership hook; and a stream keeping its session from idling out while it stays open.
//! No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_core::auth_service::{AuthServiceImpl, Clock, MembershipChanges};
use mintswarm_core::auth_store::{login_tokens, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::watch::{
    AppendOutcome, Cursor, MembershipChange, MemoryWatchLog, Retention, WEBHOOK_KIND, WatchLog,
    WatchService, membership_change,
};
use mintswarm_domain::auth::{LoginToken, Session, SessionLimits, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    ClientKind, CompleteLoginRequest, GetSessionRequest, LogoutRequest, RevokeSessionRequest,
    SessionGrant,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::watch::v1::watch_service_server::WatchService as _;
use mintswarm_proto::watch::v1::{
    GetServerInfoRequest, GetWatchEventRequest, ListWatchEventsRequest, MarkKind, SubscribeRequest,
    SubscribeResponse, WatchEvent, subscribe_response,
};
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_postgres::{Client, NoTls};
use tonic::codegen::BoxStream;
use tonic::codegen::tokio_stream::StreamExt as _;
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};
use uuid::Uuid;

/// A token provider with the default limits.
const TOKEN: &str = "token";
/// A token provider whose sessions end an hour after they open, idling out only after a day.
const SHORT_LIFE: &str = "short-life";
/// A token provider whose sessions go idle after 2 seconds.
const IDLE_2S: &str = "idle-2s";
/// A token provider whose sessions go idle after 1 second.
const IDLE_1S: &str = "idle-1s";

/// The static login token every test logs in with.
const CI_TOKEN: &str = "ci-login-token-marker-2b7d4f9a6e";

/// The longest interval between two checks of a stream's session in these tests.
const RECHECK: Duration = Duration::from_millis(50);

/// How long a test waits for something the stream does within a few re-checks.
const WAIT: Duration = Duration::from_secs(10);

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// When the tests start.
fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// A clock the test moves.
#[derive(Clone)]
struct TestClock(Arc<Mutex<SystemTime>>);

impl TestClock {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(t0())))
    }

    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().expect("the clock is not poisoned");
        *now += by;
    }

    fn now(&self) -> SystemTime {
        *self.0.lock().expect("the clock is not poisoned")
    }

    fn clock(&self) -> Clock {
        let inner = self.0.clone();
        Arc::new(move || *inner.lock().expect("the clock is not poisoned"))
    }
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// The token providers the auth service serves.
fn settings() -> BTreeMap<ProviderId, ProviderSettings> {
    let token = |idle, absolute| ProviderSettings {
        kind: ProviderKind::Token,
        session_limits: SessionLimits { idle, absolute },
    };
    let defaults = SessionLimits::default();
    BTreeMap::from([
        (
            ProviderId(TOKEN.to_owned()),
            token(defaults.idle, defaults.absolute),
        ),
        (ProviderId(SHORT_LIFE.to_owned()), token(DAY, HOUR)),
        (
            ProviderId(IDLE_2S.to_owned()),
            token(Duration::from_secs(2), defaults.absolute),
        ),
        (
            ProviderId(IDLE_1S.to_owned()),
            token(Duration::from_secs(1), defaults.absolute),
        ),
    ])
}

/// Retention that keeps every event the tests append.
fn retention() -> Retention {
    Retention::new(Duration::from_secs(7 * 24 * 3600), 10_000).expect("valid retention")
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    auth: AuthServiceImpl,
    store: Arc<MemoryWatchLog>,
    head: watch::Sender<Option<Cursor>>,
    watch: WatchService<MemoryWatchLog>,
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
    let pool = pool_on(&db);
    let clock = TestClock::new();
    let auth = AuthServiceImpl::with_clock(pool.clone(), &settings(), clock.clock());
    let store = Arc::new(MemoryWatchLog::new());
    let (head, head_rx) = watch::channel(None);
    let watch = WatchService::new(store.clone(), retention(), head_rx)
        .with_sessions(auth.session_check().clone(), RECHECK);
    World {
        _db: db,
        pool,
        admin,
        clock,
        auth,
        store,
        head,
        watch,
    }
}

impl World {
    /// Stores the static login token [`CI_TOKEN`] named `ci` of `provider`, created now and
    /// expiring at `expires_at`.
    async fn store_token(&self, provider: &str, expires_at: SystemTime) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: "ci".to_owned(),
                provider: ProviderId(provider.to_owned()),
                token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
                created_at: self.clock.now(),
                expires_at,
                revoked_at: None,
            },
        )
        .await
        .expect("the token is stored");
        tx.commit().await.expect("the transaction commits");
    }

    /// Logs in with `provider` and [`CI_TOKEN`].
    async fn login(&self, provider: &str) -> SessionGrant {
        self.auth
            .complete_login(Request::new(CompleteLoginRequest {
                provider: provider.to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: "laptop".to_owned(),
                credentials: Some(Credentials::Token(Secret {
                    value: CI_TOKEN.to_owned(),
                })),
            }))
            .await
            .expect("the token logs in")
            .into_inner()
            .session
            .expect("a login returns its session")
    }

    /// The session token of a fresh login with `provider`, whose static login token expires in
    /// 90 days.
    async fn session_of(&self, provider: &str) -> String {
        self.store_token(provider, t0() + 90 * DAY).await;
        token_of(&self.login(provider).await)
    }

    /// The stored session of `token`.
    async fn stored(&self, token: &str) -> Session {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        let session = sessions::find_by_token_hash(&tx, &TokenHash::of(token.as_bytes()))
            .await
            .expect("the session is read")
            .expect("the session is stored");
        tx.commit().await.expect("the transaction commits");
        session
    }

    /// Opens a `Subscribe` stream at the head with the session `token` and reads its
    /// `CAUGHT_UP` mark.
    async fn open_stream(&self, token: &str) -> BoxStream<SubscribeResponse> {
        let mut stream = self
            .watch
            .subscribe(with_bearer(SubscribeRequest::default(), token))
            .await
            .expect("the stream opens")
            .into_inner();
        let message = next_message(&mut stream).await;
        assert_eq!(mark_kind(&message), Some(MarkKind::CaughtUp));
        stream
    }

    /// Appends a webhook event, wakes the streams and returns its id.
    async fn append(&self) -> Uuid {
        let event = WatchEvent {
            kind: WEBHOOK_KIND.to_owned(),
            summary: WEBHOOK_KIND.to_owned(),
            ..WatchEvent::default()
        };
        let AppendOutcome::Appended(id) = self
            .store
            .append(event, Vec::new(), None, SystemTime::now())
            .await
            .expect("the event is appended")
        else {
            panic!("an append without a delivery is never a duplicate");
        };
        let head = self.store.head().await.expect("the head is read");
        self.head.send_replace(head);
        id
    }

    /// Waits until the stored `last_seen` of `token`'s session equals the clock.
    async fn until_touched(&self, token: &str) {
        let now = self.clock.now();
        timeout(WAIT, async {
            while self.stored(token).await.last_seen != now {
                tokio::time::sleep(RECHECK / 2).await;
            }
        })
        .await
        .expect("the stream writes last_seen within a few re-checks");
    }
}

fn token_of(grant: &SessionGrant) -> String {
    grant
        .token
        .as_ref()
        .expect("the grant carries its token")
        .value
        .clone()
}

/// `message` with `authorization: <value>`.
fn with_authorization<T>(message: T, value: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.metadata_mut().insert(
        "authorization",
        MetadataValue::try_from(value).expect("the value is valid metadata"),
    );
    request
}

/// `message` with the Bearer session token `token`.
fn with_bearer<T>(message: T, token: &str) -> Request<T> {
    with_authorization(message, &format!("Bearer {token}"))
}

/// The next message of `stream`, which must come within [`WAIT`].
async fn next_message(stream: &mut BoxStream<SubscribeResponse>) -> subscribe_response::Message {
    timeout(WAIT, stream.next())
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

/// The status `stream` ends with, within [`WAIT`], skipping any message before it.
async fn ended_with(stream: &mut BoxStream<SubscribeResponse>) -> Status {
    timeout(WAIT, async {
        loop {
            match stream.next().await {
                Some(Ok(_)) => {}
                Some(Err(status)) => return status,
                None => panic!("the stream ended without a status"),
            }
        }
    })
    .await
    .expect("the stream ends within the wait")
}

/// Asserts that `stream` ends with `UNAUTHENTICATED`.
async fn assert_unauthenticated(stream: &mut BoxStream<SubscribeResponse>) {
    let status = ended_with(stream).await;
    assert_eq!(status.code(), Code::Unauthenticated, "{status:?}");
}

/// The results of the four RPCs of `watch`, asking for the event `id`, with `authorization` as
/// the requests' `authorization` metadata, or none.
async fn every_rpc(
    watch: &WatchService<MemoryWatchLog>,
    id: Uuid,
    authorization: Option<&str>,
) -> Vec<Result<(), Code>> {
    fn request<T>(message: T, authorization: Option<&str>) -> Request<T> {
        match authorization {
            Some(value) => with_authorization(message, value),
            None => Request::new(message),
        }
    }
    let code = |status: Status| status.code();
    vec![
        watch
            .get_server_info(request(GetServerInfoRequest {}, authorization))
            .await
            .map(drop)
            .map_err(code),
        watch
            .subscribe(request(SubscribeRequest::default(), authorization))
            .await
            .map(drop)
            .map_err(code),
        watch
            .list_watch_events(request(ListWatchEventsRequest::default(), authorization))
            .await
            .map(drop)
            .map_err(code),
        watch
            .get_watch_event(request(
                GetWatchEventRequest { id: id.to_string() },
                authorization,
            ))
            .await
            .map(drop)
            .map_err(code),
    ]
}

#[tokio::test]
async fn every_rpc_needs_a_session_once_the_check_is_set() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let id = world.append().await;
    let refused = vec![Err(Code::Unauthenticated); 4];

    assert_eq!(every_rpc(&world.watch, id, None).await, refused);
    for value in ["Basic Y2k6Y2k=", "Bearer", "Bearer unknown-session-token"] {
        assert_eq!(
            every_rpc(&world.watch, id, Some(value)).await,
            refused,
            "{value}"
        );
    }
    let bearer = format!("Bearer {token}");
    assert_eq!(
        every_rpc(&world.watch, id, Some(&bearer)).await,
        vec![Ok(()); 4]
    );
}

#[tokio::test]
async fn without_the_check_every_rpc_answers_without_a_session() {
    let world = setup().await;
    let id = world.append().await;
    let unchecked = WatchService::new(world.store.clone(), retention(), world.head.subscribe());
    assert_eq!(every_rpc(&unchecked, id, None).await, vec![Ok(()); 4]);
}

#[tokio::test]
async fn an_open_stream_ends_when_its_session_is_revoked() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let mut stream = world.open_stream(&token).await;
    let id = world.append().await;
    assert!(matches!(
        next_message(&mut stream).await,
        subscribe_response::Message::Event(event) if event.id == id.to_string()
    ));

    let session = world.stored(&token).await;
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    assert!(
        sessions::revoke(&tx, &session.id, world.clock.now())
            .await
            .expect("the session is revoked")
    );
    tx.commit().await.expect("the transaction commits");
    assert_unauthenticated(&mut stream).await;
}

#[tokio::test]
async fn an_open_stream_ends_on_logout() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let mut stream = world.open_stream(&token).await;
    world
        .auth
        .logout(with_bearer(LogoutRequest {}, &token))
        .await
        .expect("the session logs out");
    assert_unauthenticated(&mut stream).await;
}

#[tokio::test]
async fn an_open_stream_ends_when_another_session_revokes_it() {
    let world = setup().await;
    world.store_token(TOKEN, t0() + 90 * DAY).await;
    let streamed = world.login(TOKEN).await;
    let other = token_of(&world.login(TOKEN).await);
    let mut stream = world.open_stream(&token_of(&streamed)).await;
    world
        .auth
        .revoke_session(with_bearer(
            RevokeSessionRequest {
                session_id: streamed.session_id.clone(),
            },
            &other,
        ))
        .await
        .expect("the other session revokes it");
    assert_unauthenticated(&mut stream).await;
    // The revoking session is untouched.
    assert!(
        world
            .auth
            .get_session(with_bearer(GetSessionRequest {}, &other))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_open_stream_ends_at_its_absolute_limit() {
    let world = setup().await;
    let token = world.session_of(SHORT_LIFE).await;
    assert_eq!(world.stored(&token).await.absolute_expiry, t0() + HOUR);
    let mut stream = world.open_stream(&token).await;

    world.clock.advance(HOUR - Duration::from_secs(1));
    world.until_touched(&token).await;
    world.clock.advance(Duration::from_secs(1));
    assert_unauthenticated(&mut stream).await;
}

#[tokio::test]
async fn an_open_stream_ends_at_an_expiry_its_login_token_capped() {
    let world = setup().await;
    world.store_token(SHORT_LIFE, t0() + 30 * MINUTE).await;
    let token = token_of(&world.login(SHORT_LIFE).await);
    assert_eq!(
        world.stored(&token).await.absolute_expiry,
        t0() + 30 * MINUTE
    );
    let mut stream = world.open_stream(&token).await;

    world.clock.advance(30 * MINUTE - Duration::from_secs(1));
    world.until_touched(&token).await;
    world.clock.advance(Duration::from_secs(1));
    assert_unauthenticated(&mut stream).await;
}

#[tokio::test]
async fn an_open_stream_keeps_its_session_from_idling_out() {
    for provider in [IDLE_2S, IDLE_1S] {
        let world = setup().await;
        let token = world.session_of(provider).await;
        let idle_limit = world.stored(&token).await.idle_limit;
        let mut stream = world.open_stream(&token).await;

        let step = idle_limit / 2;
        for _ in 0..12 {
            world.clock.advance(step);
            world.until_touched(&token).await;
        }

        let id = world.append().await;
        loop {
            match next_message(&mut stream).await {
                subscribe_response::Message::Event(event) => {
                    assert_eq!(event.id, id.to_string(), "{provider}");
                    break;
                }
                message => assert_eq!(mark_kind(&message), Some(MarkKind::Heartbeat)),
            }
        }
        assert!(
            world
                .auth
                .session_check()
                .authenticate(with_bearer((), &token).metadata())
                .await
                .is_ok(),
            "{provider}"
        );
    }
}

/// How often a client that barely reads takes one message: slow enough that it never reaches
/// the end of a batch of the stream's reads within [`WAIT`].
const SLOW_READ: Duration = Duration::from_millis(250);

/// More events than one read of the log and the stream's channel hold together, so a stream
/// whose client does not read waits in a send.
const BACKLOG: usize = 150;

#[tokio::test]
async fn a_stream_whose_client_does_not_read_is_still_checked() {
    let world = setup().await;
    let token = world.session_of(IDLE_1S).await;
    let mut stream = world.open_stream(&token).await;
    for _ in 0..BACKLOG {
        world.append().await;
    }

    // Nothing is read, so the stream's task waits in a send while its session is checked.
    for _ in 0..6 {
        world.clock.advance(Duration::from_millis(500));
        world.until_touched(&token).await;
    }

    let session = world.stored(&token).await;
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    assert!(
        sessions::revoke(&tx, &session.id, world.clock.now())
            .await
            .expect("the session is revoked")
    );
    tx.commit().await.expect("the transaction commits");

    // The stream puts its terminal status before the messages it still holds, so a client
    // taking one message every SLOW_READ sees the status as soon as the stream has ended.
    let status = timeout(WAIT, async {
        loop {
            tokio::time::sleep(SLOW_READ).await;
            let next = std::future::poll_fn(|cx| Poll::Ready(stream.as_mut().poll_next(cx))).await;
            match next {
                Poll::Ready(Some(Err(status))) => return status,
                Poll::Ready(Some(Ok(_))) | Poll::Pending => {}
                Poll::Ready(None) => panic!("the stream ended without a status"),
            }
        }
    })
    .await
    .expect("the stream ends within the wait");
    assert_eq!(status.code(), Code::Unauthenticated, "{status:?}");
}

#[tokio::test]
async fn an_open_stream_ends_when_its_login_token_is_revoked() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let mut stream = world.open_stream(&token).await;
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    assert!(
        login_tokens::revoke(&tx, "ci", world.clock.now())
            .await
            .expect("the token is revoked")
    );
    tx.commit().await.expect("the transaction commits");
    assert_unauthenticated(&mut stream).await;
}

#[tokio::test]
async fn an_open_stream_ends_when_its_login_token_is_removed() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let mut stream = world.open_stream(&token).await;
    let tx = PgTx::begin(&world.pool)
        .await
        .expect("a transaction begins");
    assert!(
        login_tokens::remove(&tx, "ci")
            .await
            .expect("the token is removed")
    );
    tx.commit().await.expect("the transaction commits");
    assert_unauthenticated(&mut stream).await;
}

#[tokio::test]
async fn an_open_stream_ends_when_its_identity_is_disabled() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let mut stream = world.open_stream(&token).await;
    world
        .admin
        .execute("UPDATE mintswarm.identities SET disabled = true", &[])
        .await
        .expect("the identity is disabled");
    assert_unauthenticated(&mut stream).await;
}

/// The change of the documented `organization` `member_removed` delivery,
/// `tests/fixtures/webhooks/organization.member_removed.json`.
fn removal() -> MembershipChange {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/webhooks/organization.member_removed.json");
    let bytes = std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let payload = serde_json::from_slice(&bytes).expect("the fixture is JSON");
    membership_change("organization", &payload).expect("a removal")
}

#[tokio::test]
async fn an_open_stream_ends_when_the_admitting_organisation_removes_its_person() {
    let world = setup().await;
    let token = world.session_of(TOKEN).await;
    let session = world.stored(&token).await;
    world
        .admin
        .execute(
            "UPDATE mintswarm.sessions SET github_user = 1000001, github_login = 'person', \
             admitted_organisation = 'Placeholder-Org' WHERE id = $1",
            &[&session.id.0],
        )
        .await
        .expect("the session holds the admission facts");
    let mut stream = world.open_stream(&token).await;
    let id = world.append().await;
    assert!(matches!(
        next_message(&mut stream).await,
        subscribe_response::Message::Event(event) if event.id == id.to_string()
    ));

    let effects = MembershipChanges::new(["placeholder-org/widgets".to_owned()])
        .apply(&world.pool, &removal(), world.clock.now())
        .await
        .expect("the removal applies");
    assert_eq!(effects.revoked, 1);
    assert_unauthenticated(&mut stream).await;
}
