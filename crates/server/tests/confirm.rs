//! `mintswarm-server confirm` against a migrated database, with scripted input and an injected
//! clock: the session's facts printed before the prompt; nothing written without a `yes`; a
//! `yes` using the code and opening the session's window for the code's purpose alone, opened by
//! `host_confirmation`; an unknown, used or expired code refused with a message that says which
//! and nothing written, also when the code expires while the prompt waits; and a stored GitHub
//! purpose refused before the prompt. The sessions are opened through the plane's `AuthService`
//! with a static login token. No real credential or network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime};

use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_core::admin_window;
use mintswarm_core::auth_service::{AuthServiceImpl, host_pool};
use mintswarm_core::auth_store::{host_confirmations, identities, login_tokens, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{
    AdminPurpose, AdminScope, AdminWindowOpener, DEFAULT_ADMIN_WINDOW, HostConfirmation,
    LoginToken, Session, SessionLimits, TokenHash,
};
use mintswarm_domain::ids::{ProviderId, SessionId};
use mintswarm_domain::time::format_rfc3339_utc;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{ActionKind, ClientKind, CompleteLoginRequest};
use mintswarm_proto::common::v1::Secret;
use mintswarm_server::confirm::{FAILED, run};
use tokio_postgres::{Client, NoTls};

/// The static login token the sessions log in with.
const CI_TOKEN: &str = "ci-login-token-marker-2563";
/// The host the sessions log in from.
const HOST: &str = "laptop";
/// The prompt's opening words.
const PROMPT: &str = "Type yes";

const MINUTE: Duration = Duration::from_secs(60);

/// The settings' one provider, a token provider.
fn providers() -> BTreeMap<ProviderId, ProviderSettings> {
    BTreeMap::from([(
        ProviderId("token".to_owned()),
        ProviderSettings {
            kind: ProviderKind::Token,
            session_limits: SessionLimits::default(),
        },
    )])
}

/// Now, in whole seconds, which `timestamptz` keeps exactly.
fn whole_now() -> SystemTime {
    let since = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("the clock is after the epoch");
    SystemTime::UNIX_EPOCH + Duration::from_secs(since.as_secs())
}

/// A transaction on `db`, on a pool of its own.
async fn begin(db: &TestDatabase) -> PgTx {
    let pool = host_pool(db.config()).expect("the pool builds");
    PgTx::begin(&pool).await.expect("a transaction begins")
}

struct World {
    db: TestDatabase,
    admin: Client,
    service: AuthServiceImpl,
    /// When the codes are issued.
    t0: SystemTime,
}

/// What a run gave: its exit code, stdout and stderr.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

async fn setup() -> World {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let service = AuthServiceImpl::new(
        host_pool(db.config()).expect("the pool builds"),
        &providers(),
    );
    let t0 = whole_now();
    let tx = begin(&db).await;
    login_tokens::insert(
        &tx,
        &LoginToken {
            name: "ci".to_owned(),
            provider: ProviderId("token".to_owned()),
            token_hash: TokenHash::of(CI_TOKEN.as_bytes()),
            created_at: t0,
            expires_at: t0 + 90 * 24 * 60 * MINUTE,
            revoked_at: None,
        },
    )
    .await
    .expect("the token is stored");
    tx.commit().await.expect("the transaction commits");
    World {
        db,
        admin,
        service,
        t0,
    }
}

impl World {
    /// A fresh session of the `ci` token from [`HOST`].
    async fn sign_in(&self) -> SessionId {
        let grant = self
            .service
            .complete_login(tonic::Request::new(CompleteLoginRequest {
                provider: "token".to_owned(),
                client_kind: ClientKind::Cli as i32,
                host: HOST.to_owned(),
                credentials: Some(Credentials::Token(Secret {
                    value: CI_TOKEN.to_owned(),
                })),
            }))
            .await
            .expect("the token logs in")
            .into_inner()
            .session
            .expect("a login returns its session");
        SessionId(grant.session_id)
    }

    /// Stores a code `code` for `session` of stored purpose `purpose`, issued at `created_at`,
    /// used at `used_at`.
    async fn store_code(
        &self,
        code: &str,
        session: &SessionId,
        purpose: &str,
        created_at: SystemTime,
        used_at: Option<SystemTime>,
    ) {
        let tx = begin(&self.db).await;
        host_confirmations::insert(
            &tx,
            &HostConfirmation {
                code_hash: TokenHash::of(code.as_bytes()),
                session: session.clone(),
                purpose: AdminPurpose(purpose.to_owned()),
                created_at,
                expires_at: HostConfirmation::expiry_for(created_at),
                used_at,
            },
        )
        .await
        .expect("the code is stored");
        tx.commit().await.expect("the transaction commits");
    }

    /// Runs `confirm code` with `input` and the times `clock` gives.
    async fn confirm(&self, code: &str, input: &str, clock: &dyn Fn() -> SystemTime) -> Ran {
        let mut stdin = input.as_bytes();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run(
            code,
            self.db.config(),
            clock,
            &mut stdin,
            &mut stdout,
            &mut stderr,
        )
        .await;
        Ran {
            code,
            stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
            stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
        }
    }

    /// Runs `confirm code` with `input` at a minute after [`World::t0`].
    async fn confirm_now(&self, code: &str, input: &str) -> Ran {
        let at = self.t0 + MINUTE;
        self.confirm(code, input, &move || at).await
    }

    /// Every host confirmation row and `session`'s row, as JSON.
    async fn rows(&self, session: &SessionId) -> (Vec<String>, String) {
        let codes = self
            .admin
            .query(
                "SELECT to_jsonb(c)::text FROM mintswarm.host_confirmations c \
                 ORDER BY code_hash",
                &[],
            )
            .await
            .expect("the codes are read")
            .iter()
            .map(|row| row.get(0))
            .collect();
        let session = self
            .admin
            .query_one(
                "SELECT to_jsonb(s)::text FROM mintswarm.sessions s WHERE id = $1",
                &[&session.0],
            )
            .await
            .expect("the session is read")
            .get(0);
        (codes, session)
    }

    /// `session` as stored.
    async fn session(&self, session: &SessionId) -> Session {
        let tx = begin(&self.db).await;
        let found = sessions::find(&tx, session)
            .await
            .expect("the session is read")
            .expect("the session is stored");
        tx.rollback().await.expect("the transaction rolls back");
        found
    }

    /// The `used_at` of `code`'s host confirmation.
    async fn used_at(&self, code: &str) -> Option<SystemTime> {
        let tx = begin(&self.db).await;
        let found = host_confirmations::find(&tx, &TokenHash::of(code.as_bytes()))
            .await
            .expect("the code is read")
            .expect("the code is stored");
        tx.rollback().await.expect("the transaction rolls back");
        found.used_at
    }
}

#[tokio::test]
async fn confirm_prints_the_session_before_asking() {
    let world = setup().await;
    let session_id = world.sign_in().await;
    world
        .store_code(
            "print-code",
            &session_id,
            "ACTION_KIND_LOGIN_TOKEN",
            world.t0,
            None,
        )
        .await;
    let session = world.session(&session_id).await;
    let tx = begin(&world.db).await;
    let identity = identities::find(&tx, &session.identity)
        .await
        .unwrap()
        .expect("the identity is stored");
    tx.rollback().await.expect("the transaction rolls back");

    let ran = world.confirm_now("print-code", "no\n").await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    let prompt = ran.stdout.find(PROMPT).expect("the prompt is printed");
    for fact in [
        identity.display_name.clone(),
        identity.id.0.clone(),
        "provider: token".to_owned(),
        "client kind: cli".to_owned(),
        format!("host: {HOST}"),
        format!("created: {}", format_rfc3339_utc(session.created_at)),
        "purpose: login_token".to_owned(),
    ] {
        let at = ran
            .stdout
            .find(&fact)
            .unwrap_or_else(|| panic!("{fact:?} is printed: {}", ran.stdout));
        assert!(at < prompt, "{fact:?} comes before the prompt");
    }
}

#[tokio::test]
async fn confirm_writes_nothing_without_a_yes() {
    let world = setup().await;
    let session = world.sign_in().await;
    world
        .store_code(
            "declined-code",
            &session,
            "ACTION_KIND_LOGIN_TOKEN",
            world.t0,
            None,
        )
        .await;
    let before = world.rows(&session).await;
    for input in ["no\n", "y\n", "\n", ""] {
        let ran = world.confirm_now("declined-code", input).await;
        assert_eq!(ran.code, FAILED, "{input:?}");
        assert!(ran.stderr.contains("declined"), "{input:?}: {}", ran.stderr);
        assert_eq!(world.rows(&session).await, before, "{input:?}");
    }
    assert_eq!(world.used_at("declined-code").await, None);
}

#[tokio::test]
async fn confirm_with_yes_opens_the_window_for_the_purpose_only() {
    let world = setup().await;
    for (code, input) in [("yes-code", "yes\n"), ("upper-code", " YES \n")] {
        let session_id = world.sign_in().await;
        world
            .store_code(code, &session_id, "ACTION_KIND_LOGIN_TOKEN", world.t0, None)
            .await;
        let ran = world.confirm_now(code, input).await;
        assert_eq!(ran.code, 0, "{input:?}: {}", ran.stderr);
        assert!(ran.stderr.is_empty(), "{}", ran.stderr);
        let now = world.t0 + MINUTE;
        assert_eq!(world.used_at(code).await, Some(now));
        let session = world.session(&session_id).await;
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
            DEFAULT_ADMIN_WINDOW,
            &admin_window::purpose(ActionKind::LoginToken),
            AdminScope::Plane
        ));
        assert!(!window.holds(
            now,
            DEFAULT_ADMIN_WINDOW,
            &admin_window::purpose(ActionKind::PlaneSettings),
            AdminScope::Plane
        ));
    }
}

#[tokio::test]
async fn confirm_refuses_an_unknown_used_or_expired_code() {
    let world = setup().await;
    let session = world.sign_in().await;
    let now = world.t0 + MINUTE;
    world
        .store_code(
            "used-code",
            &session,
            "ACTION_KIND_LOGIN_TOKEN",
            world.t0,
            Some(world.t0),
        )
        .await;
    world
        .store_code(
            "expired-code",
            &session,
            "ACTION_KIND_LOGIN_TOKEN",
            now - 11 * MINUTE,
            None,
        )
        .await;
    let before = world.rows(&session).await;
    for (code, says) in [
        ("never-issued", "not known"),
        ("used-code", "already used"),
        ("expired-code", "expired"),
    ] {
        let ran = world.confirm_now(code, "yes\n").await;
        assert_eq!(ran.code, FAILED, "{code}");
        assert!(ran.stderr.contains(says), "{code}: {}", ran.stderr);
        assert!(!ran.stdout.contains(PROMPT), "{code}: {}", ran.stdout);
        assert_eq!(world.rows(&session).await, before, "{code}");
    }
}

#[tokio::test]
async fn confirm_refuses_a_code_that_expires_while_it_asks() {
    let world = setup().await;
    let session = world.sign_in().await;
    world
        .store_code(
            "slow-code",
            &session,
            "ACTION_KIND_LOGIN_TOKEN",
            world.t0,
            None,
        )
        .await;
    let before = world.rows(&session).await;
    let calls = Cell::new(0_u32);
    let t0 = world.t0;
    let clock = move || {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            t0
        } else {
            t0 + 11 * MINUTE
        }
    };
    let ran = world.confirm("slow-code", "yes\n", &clock).await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(ran.stdout.contains(PROMPT), "{}", ran.stdout);
    assert!(ran.stderr.contains("expired"), "{}", ran.stderr);
    assert_eq!(world.used_at("slow-code").await, None);
    assert_eq!(world.rows(&session).await, before);
}

#[tokio::test]
async fn confirm_refuses_a_stored_github_purpose() {
    let world = setup().await;
    let session = world.sign_in().await;
    world
        .store_code(
            "github-code",
            &session,
            "ACTION_KIND_BRANCH_PROTECTION",
            world.t0,
            None,
        )
        .await;
    let before = world.rows(&session).await;
    let ran = world.confirm_now("github-code", "yes\n").await;
    assert_eq!(ran.code, FAILED, "{}", ran.stderr);
    assert!(
        ran.stderr.contains("not a plane administration action"),
        "{}",
        ran.stderr
    );
    assert!(!ran.stdout.contains(PROMPT), "{}", ran.stdout);
    assert_eq!(world.rows(&session).await, before);
}
