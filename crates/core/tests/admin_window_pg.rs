//! The admin window against Postgres, with an injected clock: a window opened with its opener
//! and purpose, the paired CHECK refusing an opener without a window time and an unknown opener,
//! the window step resetting an open window and leaving a closed one as it was, only a GitHub
//! fresh sign-in's window holding the endpoint admin rows, `GetSession` and `ListSessions`
//! reporting the window open inside its length and closed outside it, the session's row lock
//! timing out, the classing of every action kind as plane administration or not, and a host
//! confirmation opening the window for its purpose alone, refused when used, expired, unknown or
//! not a plane purpose. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_core::admin_window::{self, HostConfirmed, WindowStep};
use mintswarm_core::auth_service::{AuthServiceImpl, Clock};
use mintswarm_core::auth_store::{AuthStoreError, host_confirmations, login_tokens, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    AdminPurpose, AdminScope, AdminWindowOpener, HostConfirmation, LoginToken, OneTimeRefusal,
    SessionLimits, TokenHash,
};
use mintswarm_domain::ids::{ProviderId, SessionId};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    ActionKind, AdminWindow, ClientKind, CompleteLoginRequest, GetSessionRequest,
    ListSessionsRequest,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use tonic::Request;
use tonic::metadata::MetadataValue;

/// The token provider the sessions log in with.
const TOKEN: &str = "token";
/// The static login token they log in with.
const CI_TOKEN: &str = "ci-login-token-marker-2559";

const MINUTE: Duration = Duration::from_secs(60);
const SECOND: Duration = Duration::from_secs(1);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// The window length the service is given.
const LENGTH: Duration = Duration::from_secs(30 * 60);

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

    fn set(&self, to: SystemTime) {
        *self.0.lock().expect("the clock is not poisoned") = to;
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

fn settings() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([(
        ProviderId(TOKEN.to_owned()),
        ProviderSettings {
            kind: ProviderKind::Token,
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
}

/// A logged-in session: its id and token.
struct Signed {
    id: SessionId,
    token: String,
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
    let service = AuthServiceImpl::with_clock(pool.clone(), &settings(), clock.clock())
        .with_admin_window(LENGTH);
    let world = World {
        _db: db,
        pool,
        admin,
        clock,
        service,
    };
    let tx = world.begin().await;
    login_tokens::insert(
        &tx,
        &LoginToken {
            name: "ci".to_owned(),
            provider: ProviderId(TOKEN.to_owned()),
            token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
            created_at: t0(),
            expires_at: t0() + 90 * DAY,
            revoked_at: None,
        },
    )
    .await
    .expect("the token is stored");
    tx.commit().await.expect("the transaction commits");
    world
}

/// `message` with the Bearer session token `token`.
fn with_bearer<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    request.metadata_mut().insert(
        "authorization",
        MetadataValue::try_from(format!("Bearer {token}")).expect("the value is valid metadata"),
    );
    request
}

/// The closed window's report.
fn closed() -> AdminWindow {
    AdminWindow {
        open: false,
        purpose: ActionKind::Unspecified as i32,
        closes_at: None,
    }
}

/// An open window's report, of `purpose`, closing at `closes_at`.
fn open(purpose: ActionKind, closes_at: SystemTime) -> AdminWindow {
    AdminWindow {
        open: true,
        purpose: purpose as i32,
        closes_at: Some(prost_types::Timestamp::from(closes_at)),
    }
}

impl World {
    async fn begin(&self) -> PgTx {
        PgTx::begin(&self.pool).await.expect("a transaction begins")
    }

    /// A fresh session of the `ci` token, logged in at the clock's time.
    async fn sign_in(&self, host: &str) -> Signed {
        let grant = self
            .service
            .complete_login(Request::new(CompleteLoginRequest {
                provider: TOKEN.to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: host.to_owned(),
                credentials: Some(Credentials::Token(Secret {
                    value: CI_TOKEN.to_owned(),
                })),
            }))
            .await
            .expect("the token logs in")
            .into_inner()
            .session
            .expect("a login returns its session");
        Signed {
            id: SessionId(grant.session_id.clone()),
            token: grant.token.expect("the grant carries its token").value,
        }
    }

    /// Opens `session`'s window at `at`, by `opener`, for `purpose` (every purpose when
    /// `None`).
    async fn open(
        &self,
        session: &Signed,
        opener: AdminWindowOpener,
        purpose: Option<&str>,
        at: SystemTime,
    ) {
        let tx = self.begin().await;
        let purpose = purpose.map(|name| AdminPurpose(name.to_owned()));
        assert!(
            sessions::open_admin_window(&tx, &session.id, opener, purpose.as_ref(), at)
                .await
                .expect("the window opens")
        );
        tx.commit().await.expect("the transaction commits");
    }

    /// The window step of `action` on `session` at `now`, committed.
    async fn perform(&self, session: &Signed, action: ActionKind, now: SystemTime) -> WindowStep {
        let tx = self.begin().await;
        let step = admin_window::perform(
            &tx,
            &session.id,
            &admin_window::purpose(action),
            admin_window::scope(action),
            LENGTH,
            now,
        )
        .await
        .expect("the window step runs");
        tx.commit().await.expect("the transaction commits");
        step
    }

    /// `session`'s row as JSON, read through the admin client.
    async fn row(&self, session: &Signed) -> String {
        self.admin
            .query_one(
                "SELECT to_jsonb(s)::text FROM mintswarm.sessions s WHERE id = $1",
                &[&session.id.0],
            )
            .await
            .expect("the session's row is read")
            .get(0)
    }

    /// `session`'s admin window as `GetSession` reports it at `now`.
    async fn reported(&self, session: &Signed, now: SystemTime) -> AdminWindow {
        self.clock.set(now);
        self.service
            .get_session(with_bearer(GetSessionRequest {}, &session.token))
            .await
            .expect("the session is read")
            .into_inner()
            .session
            .expect("the session is returned")
            .admin_window
            .expect("the admin window is always set")
    }

    /// Every listed session's admin window as `ListSessions` reports it at `now`, by id.
    async fn listed(&self, caller: &Signed, now: SystemTime) -> BTreeMap<String, AdminWindow> {
        self.clock.set(now);
        self.service
            .list_sessions(with_bearer(ListSessionsRequest {}, &caller.token))
            .await
            .expect("the sessions are listed")
            .into_inner()
            .sessions
            .into_iter()
            .map(|session| {
                (
                    session.id,
                    session
                        .admin_window
                        .expect("the admin window is always set"),
                )
            })
            .collect()
    }
}

#[tokio::test]
async fn opening_the_window_stores_its_opener_and_purpose() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let tx = world.begin().await;
    let before = sessions::find(&tx, &signed.id)
        .await
        .unwrap()
        .expect("the session is stored");
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(before.admin_window_at, None);
    assert_eq!(before.admin_window_opener, None);
    assert_eq!(before.admin_purpose, None);

    let opened_at = t0() + MINUTE;
    world
        .open(
            &signed,
            AdminWindowOpener::HostConfirmation,
            Some("ACTION_KIND_ACCEPT_OWNERS"),
            opened_at,
        )
        .await;
    let tx = world.begin().await;
    let after = sessions::find(&tx, &signed.id).await.unwrap().unwrap();
    assert_eq!(after.admin_window_at, Some(opened_at));
    assert_eq!(
        after.admin_window_opener,
        Some(AdminWindowOpener::HostConfirmation)
    );
    assert_eq!(
        after.admin_purpose,
        Some(AdminPurpose("ACTION_KIND_ACCEPT_OWNERS".to_owned()))
    );

    // Opening again for every purpose clears the purpose and takes the new opener.
    assert!(
        sessions::open_admin_window(
            &tx,
            &signed.id,
            AdminWindowOpener::GithubFreshSignIn,
            None,
            opened_at + MINUTE,
        )
        .await
        .unwrap()
    );
    let again = sessions::find(&tx, &signed.id).await.unwrap().unwrap();
    assert_eq!(again.admin_window_at, Some(opened_at + MINUTE));
    assert_eq!(
        again.admin_window_opener,
        Some(AdminWindowOpener::GithubFreshSignIn)
    );
    assert_eq!(again.admin_purpose, None);
    assert!(
        !sessions::open_admin_window(
            &tx,
            &SessionId("missing".to_owned()),
            AdminWindowOpener::GithubFreshSignIn,
            None,
            opened_at,
        )
        .await
        .unwrap()
    );
    tx.commit().await.expect("the transaction commits");
}

#[tokio::test]
async fn an_opener_without_a_window_time_or_an_unknown_opener_is_refused() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let before = world.row(&signed).await;
    for (statement, what) in [
        (
            "UPDATE mintswarm.sessions SET admin_window_opener = 'github_fresh_sign_in' \
             WHERE id = $1",
            "an opener without a window time",
        ),
        (
            "UPDATE mintswarm.sessions SET admin_window_at = now() WHERE id = $1",
            "a window time without an opener",
        ),
        (
            "UPDATE mintswarm.sessions SET admin_window_at = now(), \
             admin_window_opener = 'fresh_sign_in' WHERE id = $1",
            "an unknown opener",
        ),
    ] {
        let error = world
            .admin
            .execute(statement, &[&signed.id.0])
            .await
            .expect_err(what);
        assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION), "{what}");
    }
    assert_eq!(world.row(&signed).await, before);

    // The store's own insert is refused the same way for a time without an opener.
    let tx = world.begin().await;
    let mut stored = sessions::find(&tx, &signed.id).await.unwrap().unwrap();
    tx.rollback().await.expect("the transaction rolls back");
    stored.id = SessionId("session-unpaired".to_owned());
    stored.token_hash = TokenHash::of(b"unpaired");
    stored.admin_window_at = Some(t0());
    let tx = world.begin().await;
    assert!(matches!(
        sessions::insert(&tx, &stored).await,
        Err(AuthStoreError::Tx(_))
    ));
    tx.rollback().await.expect("the transaction rolls back");
}

#[tokio::test]
async fn the_perform_step_on_an_open_window_resets_it_and_get_session_closes_later() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let opened_at = t0() + MINUTE;
    world
        .open(
            &signed,
            AdminWindowOpener::GithubFreshSignIn,
            None,
            opened_at,
        )
        .await;
    assert_eq!(
        world.reported(&signed, opened_at).await,
        open(ActionKind::Unspecified, opened_at + LENGTH)
    );

    let performed_at = opened_at + 10 * MINUTE;
    assert_eq!(
        world
            .perform(&signed, ActionKind::BranchProtection, performed_at)
            .await,
        WindowStep::Reset
    );
    let tx = world.begin().await;
    let after = sessions::find(&tx, &signed.id).await.unwrap().unwrap();
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(after.admin_window_at, Some(performed_at));
    assert_eq!(
        after.admin_window_opener,
        Some(AdminWindowOpener::GithubFreshSignIn)
    );
    assert_eq!(after.admin_purpose, None);
    let reported = world.reported(&signed, performed_at).await;
    assert_eq!(
        reported,
        open(ActionKind::Unspecified, performed_at + LENGTH)
    );
    assert!(performed_at + LENGTH > opened_at + LENGTH);

    // The reset window is still open past the first window's end.
    assert!(
        world
            .reported(&signed, opened_at + LENGTH + MINUTE)
            .await
            .open
    );
}

#[tokio::test]
async fn the_perform_step_on_a_closed_window_confirms_and_leaves_the_row() {
    let world = setup().await;
    let action = ActionKind::BranchProtection;

    let unset = world.sign_in("unset").await;
    let before = world.row(&unset).await;
    assert_eq!(
        world.perform(&unset, action, t0() + MINUTE).await,
        WindowStep::Confirm
    );
    assert_eq!(world.row(&unset).await, before);

    let stale = world.sign_in("stale").await;
    world
        .open(&stale, AdminWindowOpener::GithubFreshSignIn, None, t0())
        .await;
    let before = world.row(&stale).await;
    assert_eq!(
        world.perform(&stale, action, t0() + LENGTH + SECOND).await,
        WindowStep::Confirm
    );
    assert_eq!(world.row(&stale).await, before);

    let other = world.sign_in("other").await;
    world
        .open(
            &other,
            AdminWindowOpener::GithubFreshSignIn,
            Some("ACTION_KIND_RULESETS"),
            t0(),
        )
        .await;
    let before = world.row(&other).await;
    assert_eq!(
        world.perform(&other, action, t0() + MINUTE).await,
        WindowStep::Confirm
    );
    assert_eq!(world.row(&other).await, before);

    // A session that is gone confirms too, and nothing is written.
    let tx = world.begin().await;
    let missing = admin_window::perform(
        &tx,
        &SessionId("missing".to_owned()),
        &admin_window::purpose(action),
        admin_window::scope(action),
        LENGTH,
        t0(),
    )
    .await
    .unwrap();
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(missing, WindowStep::Confirm);
}

#[tokio::test]
async fn get_session_and_list_sessions_report_the_window_open_inside_it_and_closed_outside_it() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    assert_eq!(world.reported(&signed, t0()).await, closed());

    let opened_at = t0() + MINUTE;
    world
        .open(
            &signed,
            AdminWindowOpener::GithubFreshSignIn,
            Some("ACTION_KIND_RULESETS"),
            opened_at,
        )
        .await;
    let inside = open(ActionKind::Rulesets, opened_at + LENGTH);
    assert_eq!(world.reported(&signed, opened_at).await, inside);
    assert_eq!(world.reported(&signed, opened_at + LENGTH).await, inside);
    assert_eq!(
        world.listed(&signed, opened_at + LENGTH).await[&signed.id.0],
        inside
    );
    assert_eq!(
        world.reported(&signed, opened_at + LENGTH + SECOND).await,
        closed()
    );
    assert_eq!(
        world.listed(&signed, opened_at + LENGTH + SECOND).await[&signed.id.0],
        closed()
    );

    // A purpose that names no action holds no action, so its window is reported closed.
    for name in ["settings", "ACTION_KIND_UNSPECIFIED"] {
        let odd = world.sign_in(name).await;
        let at = opened_at + 2 * LENGTH;
        world
            .open(&odd, AdminWindowOpener::GithubFreshSignIn, Some(name), at)
            .await;
        assert_eq!(world.reported(&odd, at + MINUTE).await, closed(), "{name}");
        assert_eq!(
            world.listed(&odd, at + MINUTE).await[&odd.id.0],
            closed(),
            "{name}"
        );
        let before = world.row(&odd).await;
        assert_eq!(
            world
                .perform(&odd, ActionKind::BranchProtection, at + MINUTE)
                .await,
            WindowStep::Confirm,
            "{name}"
        );
        assert_eq!(world.row(&odd).await, before, "{name}");
    }
}

#[tokio::test]
async fn the_perform_step_holds_the_endpoint_admin_rows_only_for_a_github_fresh_sign_in() {
    let world = setup().await;
    let row = ActionKind::BranchProtection;
    let now = t0() + MINUTE;

    let oidc = world.sign_in("oidc").await;
    world
        .open(&oidc, AdminWindowOpener::OidcFreshSignIn, None, t0())
        .await;
    let host = world.sign_in("host").await;
    world
        .open(
            &host,
            AdminWindowOpener::HostConfirmation,
            Some("ACTION_KIND_BRANCH_PROTECTION"),
            t0(),
        )
        .await;
    for signed in [&oidc, &host] {
        let before = world.row(signed).await;
        assert_eq!(world.perform(signed, row, now).await, WindowStep::Confirm);
        assert_eq!(world.row(signed).await, before);
    }

    let github = world.sign_in("github").await;
    world
        .open(&github, AdminWindowOpener::GithubFreshSignIn, None, t0())
        .await;
    assert_eq!(world.perform(&github, row, now).await, WindowStep::Reset);

    // An OIDC fresh sign-in's window for every purpose holds the plane administration values.
    assert_eq!(
        world.perform(&oidc, ActionKind::AcceptOwners, now).await,
        WindowStep::Reset
    );
    let tx = world.begin().await;
    let reset = sessions::find(&tx, &oidc.id).await.unwrap().unwrap();
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(reset.admin_window_at, Some(now));
}

#[tokio::test]
async fn the_session_row_lock_waits_and_times_out() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let holder = world.begin().await;
    let held = sessions::lock(&holder, &signed.id)
        .await
        .expect("the first lock is granted");
    assert_eq!(held.map(|session| session.id), Some(signed.id.clone()));

    let waiter = world.begin().await;
    assert!(matches!(
        sessions::lock_within(&waiter, &signed.id, Duration::from_millis(200)).await,
        Err(AuthStoreError::LockTimeout)
    ));
    let _ = waiter.rollback().await;

    holder.commit().await.expect("the holder commits");
    let after = world.begin().await;
    let locked = sessions::lock_within(&after, &signed.id, Duration::from_millis(200))
        .await
        .expect("the lock is granted once the holder ends");
    assert!(locked.is_some());
    after.commit().await.expect("the transaction commits");
}

/// A host confirmation of `code` for `session`, of stored purpose `purpose`, issued at
/// `created_at`.
fn host_code(
    code: &[u8],
    session: &Signed,
    purpose: &str,
    created_at: SystemTime,
) -> HostConfirmation {
    HostConfirmation {
        code_hash: TokenHash::of(code),
        session: session.id.clone(),
        purpose: AdminPurpose(purpose.to_owned()),
        created_at,
        expires_at: HostConfirmation::expiry_for(created_at),
        used_at: None,
    }
}

impl World {
    /// Stores `confirmation`, committed.
    async fn store_code(&self, confirmation: &HostConfirmation) {
        let tx = self.begin().await;
        host_confirmations::insert(&tx, confirmation)
            .await
            .expect("the code is stored");
        tx.commit().await.expect("the transaction commits");
    }

    /// `hash`'s host confirmation row as JSON, read through the admin client.
    async fn code_row(&self, hash: &TokenHash) -> String {
        self.admin
            .query_one(
                "SELECT to_jsonb(c)::text FROM mintswarm.host_confirmations c \
                 WHERE code_hash = $1::bytea",
                &[&hash.0.as_slice()],
            )
            .await
            .expect("the code's row is read")
            .get(0)
    }

    /// Uses the code of `hash` at `now`, committing only when the window opened.
    async fn confirm(&self, hash: &TokenHash, now: SystemTime) -> HostConfirmed {
        let tx = self.begin().await;
        let answer = admin_window::open_by_host_confirmation(&tx, hash, now)
            .await
            .expect("the confirmation runs");
        if matches!(answer, HostConfirmed::Opened(_)) {
            tx.commit().await.expect("the transaction commits");
        } else {
            tx.rollback().await.expect("the transaction rolls back");
        }
        answer
    }
}

#[test]
fn plane_administration_classes_every_action_kind() {
    let plane = [
        ActionKind::AcceptOwners,
        ActionKind::RunnerRegistrationToken,
        ActionKind::LoginToken,
        ActionKind::RevokeAnySession,
        ActionKind::PlaneSettings,
    ];
    let mut walked = 0;
    for value in 0..64 {
        let Ok(kind) = ActionKind::try_from(value) else {
            continue;
        };
        walked += 1;
        assert_eq!(
            admin_window::is_plane_administration(kind),
            plane.contains(&kind),
            "{kind:?}"
        );
        assert_eq!(
            admin_window::is_plane_purpose(&admin_window::purpose(kind)),
            admin_window::is_plane_administration(kind),
            "{kind:?}"
        );
    }
    assert_eq!(walked, 24);
    assert!(!admin_window::is_plane_purpose(&AdminPurpose(
        "ACTION_KIND_NOT_A_VALUE".to_owned()
    )));
    assert!(!admin_window::is_plane_purpose(
        &AdminPurpose(String::new())
    ));
}

#[tokio::test]
async fn a_host_confirmation_opens_the_window_for_its_purpose_alone() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let code = host_code(
        b"login-token code",
        &signed,
        "ACTION_KIND_LOGIN_TOKEN",
        t0(),
    );
    world.store_code(&code).await;

    let now = t0() + MINUTE;
    let answer = world.confirm(&code.code_hash, now).await;
    assert_eq!(
        answer,
        HostConfirmed::Opened(HostConfirmation {
            used_at: Some(now),
            ..code.clone()
        })
    );
    let tx = world.begin().await;
    let stored = host_confirmations::find(&tx, &code.code_hash)
        .await
        .unwrap()
        .expect("the code is stored");
    assert_eq!(stored.used_at, Some(now));
    let session = sessions::find(&tx, &signed.id).await.unwrap().unwrap();
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(session.admin_window_at, Some(now));
    assert_eq!(
        session.admin_window_opener,
        Some(AdminWindowOpener::HostConfirmation)
    );
    assert_eq!(
        session.admin_purpose,
        Some(AdminPurpose("ACTION_KIND_LOGIN_TOKEN".to_owned()))
    );
    let window = session.admin_window();
    assert!(window.holds(
        now,
        LENGTH,
        &admin_window::purpose(ActionKind::LoginToken),
        AdminScope::Plane
    ));
    assert!(!window.holds(
        now,
        LENGTH,
        &admin_window::purpose(ActionKind::PlaneSettings),
        AdminScope::Plane
    ));
    assert!(!window.holds(
        now,
        LENGTH,
        &admin_window::purpose(ActionKind::BranchProtection),
        AdminScope::GitHub
    ));
}

#[tokio::test]
async fn a_used_expired_or_unknown_host_confirmation_is_refused_with_nothing_written() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let now = t0() + 20 * MINUTE;
    let used = HostConfirmation {
        used_at: Some(t0()),
        ..host_code(b"used code", &signed, "ACTION_KIND_LOGIN_TOKEN", t0())
    };
    let expired = host_code(
        b"expired code",
        &signed,
        "ACTION_KIND_LOGIN_TOKEN",
        now - 11 * MINUTE,
    );
    world.store_code(&used).await;
    world.store_code(&expired).await;
    let before = world.row(&signed).await;
    let used_row = world.code_row(&used.code_hash).await;
    let expired_row = world.code_row(&expired.code_hash).await;

    assert_eq!(
        world.confirm(&used.code_hash, now).await,
        HostConfirmed::Refused(OneTimeRefusal::Used)
    );
    assert_eq!(
        world.confirm(&expired.code_hash, now).await,
        HostConfirmed::Refused(OneTimeRefusal::Expired)
    );
    assert_eq!(
        world.confirm(&TokenHash::of(b"never stored"), now).await,
        HostConfirmed::Missing
    );
    assert_eq!(world.row(&signed).await, before);
    assert_eq!(world.code_row(&used.code_hash).await, used_row);
    assert_eq!(world.code_row(&expired.code_hash).await, expired_row);
}

#[tokio::test]
async fn a_host_confirmation_of_a_github_purpose_is_refused_and_rolled_back() {
    let world = setup().await;
    let signed = world.sign_in("laptop").await;
    let code = host_code(
        b"github code",
        &signed,
        "ACTION_KIND_BRANCH_PROTECTION",
        t0(),
    );
    world.store_code(&code).await;
    let before = world.row(&signed).await;

    assert_eq!(
        world.confirm(&code.code_hash, t0() + MINUTE).await,
        HostConfirmed::NotPlanePurpose
    );
    let tx = world.begin().await;
    let stored = host_confirmations::find(&tx, &code.code_hash)
        .await
        .unwrap()
        .expect("the code is stored");
    tx.rollback().await.expect("the transaction rolls back");
    assert_eq!(stored.used_at, None);
    assert_eq!(world.row(&signed).await, before);
}
