//! The plane's `AuthService` against Postgres, called in process with `tonic::Request` metadata
//! and an injected clock: the login RPCs without a session and every other RPC refused without
//! one; the session check's refusals and its right check; a token-provider login's grant, its
//! stored session and its expiry cap; a revoked, expired or removed static login token ending its
//! sessions at the next request; the caller's own sessions listed and revoked; the
//! `last_seen` debounce; and `BeginHostConfirm` storing a code bound to the calling session and
//! refusing a purpose outside plane administration; and `GetAcceptedState` and `AcceptOwners`
//! checking the session first and, on a plane that serves no accepted states, answering
//! `NOT_FOUND` and the admin check's refusal of an unserved repository. No real credential or
//! network is used.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_core::admin_window::ENDPOINT_ADMIN_ROWS;
use mintswarm_core::auth_service::{AuthServiceImpl, Caller, Clock, LAST_SEEN_DEBOUNCE, Right};
use mintswarm_core::auth_store::{login_tokens, sessions};
use mintswarm_core::ext::PgTx;
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_domain::auth::{LoginToken, SessionLimits, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptedBranch as WireBranch, ActionKind, ActionRefusal,
    AvailabilityReason, BeginFreshSignInRequest, BeginHostConfirmRequest, BeginLinkRequest,
    BeginLoginRequest, ClientKind, CompleteFreshSignInRequest, CompleteLinkRequest,
    CompleteLoginRequest, GetAcceptedStateRequest, GetLinkRequest, GetSessionRequest,
    ListProvidersRequest, ListSessionsRequest, LogoutRequest, LoopbackRedirect,
    PollDeviceLinkRequest, PollDeviceLoginRequest, PollFreshSignInRequest,
    ProviderKind as WireKind, RevokeSessionRequest, SessionGrant, UnlinkRequest,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;
use prost::{Message as _, Name as _};
use tokio_postgres::{Client, NoTls};
use tonic::metadata::MetadataValue;
use tonic::{Code, Request, Status};

/// The token provider with the default limits.
const TOKEN: &str = "token";
/// A token provider whose sessions go idle after 10 minutes.
const SHORT_IDLE: &str = "short-idle";
/// A token provider whose sessions end an hour after they open.
const SHORT_LIFE: &str = "short-life";

/// Static login tokens no column, status or response may show.
const CI_TOKEN: &str = "ci-login-token-marker-7f3a9c2e1b";
const BOT_TOKEN: &str = "bot-login-token-marker-4d8e6a0f5c";

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// `secs` whole seconds after the epoch.
fn at(secs: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
}

/// When the tests start.
fn t0() -> SystemTime {
    at(1_800_000_000)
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

/// The providers the service serves: three token providers and a github one, which is not
/// served.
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
        (
            ProviderId(SHORT_IDLE.to_owned()),
            token(10 * MINUTE, defaults.absolute),
        ),
        (ProviderId(SHORT_LIFE.to_owned()), token(DAY, HOUR)),
        (
            ProviderId("github".to_owned()),
            ProviderSettings {
                kind: ProviderKind::GitHub(mintswarm_config::GitHubAdmission {
                    organisations: vec!["mintswarm".to_owned()],
                    logins: Vec::new(),
                    role: None,
                }),
                session_limits: defaults,
            },
        ),
    ])
}

struct World {
    _db: TestDatabase,
    pool: Pool,
    admin: Client,
    clock: TestClock,
    service: AuthServiceImpl,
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
    let service = AuthServiceImpl::with_clock(pool.clone(), &settings(), clock.clock());
    World {
        _db: db,
        pool,
        admin,
        clock,
        service,
    }
}

impl World {
    /// Stores the token `value` named `name` of `provider`, created now and expiring at
    /// `expires_at`.
    async fn store_token(&self, name: &str, provider: &str, value: &str, expires_at: SystemTime) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        login_tokens::insert(
            &tx,
            &LoginToken {
                name: name.to_owned(),
                provider: ProviderId(provider.to_owned()),
                token_hash: TokenHash::of(value.as_bytes()),
                created_at: self.clock.now(),
                expires_at,
                revoked_at: None,
            },
        )
        .await
        .expect("the token is stored");
        tx.commit().await.expect("the transaction commits");
    }

    async fn revoke_token(&self, name: &str) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        assert!(
            login_tokens::revoke(&tx, name, self.clock.now())
                .await
                .expect("the token is revoked")
        );
        tx.commit().await.expect("the transaction commits");
    }

    async fn remove_token(&self, name: &str) {
        let tx = PgTx::begin(&self.pool).await.expect("a transaction begins");
        assert!(
            login_tokens::remove(&tx, name)
                .await
                .expect("the token is removed")
        );
        tx.commit().await.expect("the transaction commits");
    }

    /// Logs in with `provider` and the static token `value` from `host`.
    async fn login(&self, provider: &str, value: &str, host: &str) -> Result<SessionGrant, Status> {
        self.service
            .complete_login(Request::new(complete(provider, value, host)))
            .await
            .map(|response| {
                response
                    .into_inner()
                    .session
                    .expect("a login returns its session")
            })
    }

    /// The session token of a fresh login with the `ci` token of [`TOKEN`].
    async fn ci_session(&self) -> String {
        self.store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
            .await;
        let grant = self
            .login(TOKEN, CI_TOKEN, "laptop")
            .await
            .expect("the token logs in");
        session_token(&grant)
    }

    async fn get_session(&self, token: &str) -> Result<mintswarm_proto::auth::v1::Session, Status> {
        self.service
            .get_session(with_bearer(GetSessionRequest {}, token))
            .await
            .map(|response| {
                response
                    .into_inner()
                    .session
                    .expect("the session is returned")
            })
    }
}

fn complete(provider: &str, value: &str, host: &str) -> CompleteLoginRequest {
    CompleteLoginRequest {
        provider: provider.to_owned(),
        client_kind: ClientKind::Cli as i32,
        host: host.to_owned(),
        credentials: Some(Credentials::Token(Secret {
            value: value.to_owned(),
        })),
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

fn assert_code<T: std::fmt::Debug>(result: Result<T, Status>, code: Code) -> Status {
    match result {
        Err(status) => {
            assert_eq!(status.code(), code, "{status:?}");
            status
        }
        Ok(value) => panic!("expected {code:?}, got {value:?}"),
    }
}

/// Asserts that no static or session token in `tokens` shows in `text`.
fn assert_hidden(text: &str, tokens: &[&str]) {
    for token in tokens {
        assert!(!text.contains(token), "a token shows in {text}");
    }
}

/// Every guarded RPC's result for a request without a session.
async fn every_guarded_rpc(service: &AuthServiceImpl) -> Vec<Status> {
    fn request<T>(message: T, _none: ()) -> Request<T> {
        Request::new(message)
    }
    let token = ();
    let mut results = Vec::new();
    let mut push = |result: Result<(), Status>| {
        results.push(result.expect_err("the RPC is refused"));
    };
    push(
        service
            .get_session(request(GetSessionRequest {}, token))
            .await
            .map(drop),
    );
    push(
        service
            .list_sessions(request(ListSessionsRequest {}, token))
            .await
            .map(drop),
    );
    push(
        service
            .revoke_session(request(
                RevokeSessionRequest {
                    session_id: "any".to_owned(),
                },
                token,
            ))
            .await
            .map(drop),
    );
    push(
        service
            .logout(request(LogoutRequest {}, token))
            .await
            .map(drop),
    );
    push(
        service
            .begin_link(request(
                BeginLinkRequest {
                    client_kind: ClientKind::Cli as i32,
                    host: String::new(),
                },
                token,
            ))
            .await
            .map(drop),
    );
    push(
        service
            .poll_device_link(request(PollDeviceLinkRequest::default(), token))
            .await
            .map(drop),
    );
    push(
        service
            .complete_link(request(CompleteLinkRequest::default(), token))
            .await
            .map(drop),
    );
    push(
        service
            .unlink(request(UnlinkRequest {}, token))
            .await
            .map(drop),
    );
    push(
        service
            .get_link(request(GetLinkRequest {}, token))
            .await
            .map(drop),
    );
    push(
        service
            .begin_fresh_sign_in(request(BeginFreshSignInRequest::default(), token))
            .await
            .map(drop),
    );
    push(
        service
            .poll_fresh_sign_in(request(PollFreshSignInRequest::default(), token))
            .await
            .map(drop),
    );
    push(
        service
            .complete_fresh_sign_in(request(CompleteFreshSignInRequest::default(), token))
            .await
            .map(drop),
    );
    results
}

#[tokio::test]
async fn every_guarded_rpc_without_a_session_is_unauthenticated() {
    let world = setup().await;
    let results = every_guarded_rpc(&world.service).await;
    assert_eq!(results.len(), 12);
    for status in results {
        assert_eq!(status.code(), Code::Unauthenticated, "{status:?}");
    }
}

/// `GetAcceptedState` for `repository` and `AcceptOwners` for `repository` and `branch`, with
/// the session `token` or none.
async fn accepted_state_rpcs(
    service: &AuthServiceImpl,
    token: Option<&str>,
    repository: &str,
    branch: WireBranch,
) -> (Status, Status) {
    fn request<T>(message: T, token: Option<&str>) -> Request<T> {
        match token {
            Some(token) => with_bearer(message, token),
            None => Request::new(message),
        }
    }
    let get = service
        .get_accepted_state(request(
            GetAcceptedStateRequest {
                repository: repository.to_owned(),
            },
            token,
        ))
        .await
        .expect_err("the plane serves no accepted states");
    let accept = service
        .accept_owners(request(
            AcceptOwnersRequest {
                repository: repository.to_owned(),
                branch: branch as i32,
                commit: "0".repeat(40),
            },
            token,
        ))
        .await
        .expect_err("the plane serves no accepted states");
    (get, accept)
}

#[tokio::test]
async fn the_accepted_state_rpcs_check_the_session_and_answer_without_accepted_states() {
    let world = setup().await;
    let (get, accept) =
        accepted_state_rpcs(&world.service, None, "acme/widgets", WireBranch::Default).await;
    assert_eq!(get.code(), Code::Unauthenticated, "{get:?}");
    assert_eq!(accept.code(), Code::Unauthenticated, "{accept:?}");
    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
        .await;
    let token = session_token(&world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap());
    let session = Some(token.as_str());
    let (get, accept) =
        accepted_state_rpcs(&world.service, session, "acme/widgets", WireBranch::Default).await;
    assert_eq!(get.code(), Code::NotFound, "{get:?}");
    assert_eq!(accept.code(), Code::PermissionDenied, "{accept:?}");
    let details = tonic_types::pb::Status::decode(accept.details()).expect("the details decode");
    let refusal = details
        .details
        .iter()
        .find(|any| any.type_url.ends_with(&ActionRefusal::full_name()))
        .expect("the status carries an ActionRefusal");
    let refusal =
        ActionRefusal::decode(refusal.value.as_slice()).expect("the ActionRefusal decodes");
    assert_eq!(refusal.action, ActionKind::AcceptOwners as i32);
    assert_eq!(refusal.reason, AvailabilityReason::InsufficientRole as i32);
    let (get, accept) =
        accepted_state_rpcs(&world.service, session, "widgets", WireBranch::Unspecified).await;
    assert_eq!(get.code(), Code::InvalidArgument, "{get:?}");
    assert_eq!(accept.code(), Code::InvalidArgument, "{accept:?}");
    let (_, accept) = accepted_state_rpcs(
        &world.service,
        session,
        "acme/widgets",
        WireBranch::Unspecified,
    )
    .await;
    assert_eq!(accept.code(), Code::InvalidArgument, "{accept:?}");
}

/// The number of `host_confirmations` rows.
async fn host_confirmation_rows(admin: &Client) -> i64 {
    admin
        .query_one("SELECT count(*) FROM mintswarm.host_confirmations", &[])
        .await
        .expect("the table counts its rows")
        .get(0)
}

#[tokio::test]
async fn begin_host_confirm_stores_a_code_bound_to_the_calling_session() {
    let world = setup().await;
    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
        .await;
    let grant = world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap();
    let token = session_token(&grant);
    let answer = world
        .service
        .begin_host_confirm(with_bearer(
            BeginHostConfirmRequest {
                purpose: ActionKind::LoginToken as i32,
            },
            &token,
        ))
        .await
        .expect("the code is issued")
        .into_inner();
    assert_eq!(answer.code.len(), 43);
    assert!(
        answer
            .code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "the code is base64url"
    );
    assert_eq!(host_confirmation_rows(&world.admin).await, 1);
    let row = world
        .admin
        .query_one(
            "SELECT code_hash, session, purpose, used_at IS NULL, created_at, expires_at \
             FROM mintswarm.host_confirmations",
            &[],
        )
        .await
        .expect("the code's row is read");
    assert_eq!(
        row.get::<_, Vec<u8>>(0),
        TokenHash::of(answer.code.as_bytes()).0.to_vec()
    );
    assert_eq!(row.get::<_, String>(1), grant.session_id);
    assert_eq!(row.get::<_, String>(2), "ACTION_KIND_LOGIN_TOKEN");
    assert!(row.get::<_, bool>(3));
    let created_at: SystemTime = row.get(4);
    let expires_at: SystemTime = row.get(5);
    assert_eq!(expires_at, created_at + 10 * MINUTE);
    assert_eq!(
        answer.expires_at,
        Some(prost_types::Timestamp::from(expires_at))
    );
}

#[tokio::test]
async fn begin_host_confirm_refuses_a_purpose_outside_plane_administration() {
    let world = setup().await;
    let token = world.ci_session().await;
    let purposes = [
        ActionKind::Unspecified as i32,
        ActionKind::Comment as i32,
        9999,
    ]
    .into_iter()
    .chain(ENDPOINT_ADMIN_ROWS.iter().map(|kind| *kind as i32));
    for purpose in purposes {
        let refused = world
            .service
            .begin_host_confirm(with_bearer(BeginHostConfirmRequest { purpose }, &token))
            .await
            .expect_err("the purpose is refused");
        assert_eq!(refused.code(), Code::InvalidArgument, "{purpose}");
    }
    assert_eq!(host_confirmation_rows(&world.admin).await, 0);
}

#[tokio::test]
async fn begin_host_confirm_needs_a_session() {
    let world = setup().await;
    let refused = world
        .service
        .begin_host_confirm(Request::new(BeginHostConfirmRequest {
            purpose: ActionKind::LoginToken as i32,
        }))
        .await
        .expect_err("a request without a session is refused");
    assert_eq!(refused.code(), Code::Unauthenticated);
    assert_eq!(host_confirmation_rows(&world.admin).await, 0);
}

#[tokio::test]
async fn a_token_provider_session_cannot_begin_a_link() {
    let world = setup().await;
    let token = world.ci_session().await;
    let rows = |table: &'static str| {
        let admin = &world.admin;
        async move {
            admin
                .query_one(&format!("SELECT count(*) FROM mintswarm.{table}"), &[])
                .await
                .expect("the table counts its rows")
                .get::<_, i64>(0)
        }
    };
    let before = (rows("pre_sessions").await, rows("device_logins").await);
    for client_kind in [ClientKind::Cli, ClientKind::Unspecified] {
        let refused = world
            .service
            .begin_link(with_bearer(
                BeginLinkRequest {
                    client_kind: client_kind as i32,
                    host: "laptop".to_owned(),
                },
                &token,
            ))
            .await;
        assert_code(refused, Code::PermissionDenied);
    }
    assert_eq!(
        (rows("pre_sessions").await, rows("device_logins").await),
        before,
        "a refused BeginLink stores no pre-session and no device login"
    );
    let link = world
        .service
        .get_link(with_bearer(GetLinkRequest {}, &token))
        .await
        .expect("GetLink answers a session")
        .into_inner()
        .link;
    assert!(link.is_none(), "{link:?}");
    assert_code(
        world
            .service
            .complete_link(with_bearer(CompleteLinkRequest::default(), &token))
            .await,
        Code::FailedPrecondition,
    );
}

#[tokio::test]
async fn the_login_rpcs_answer_without_a_session() {
    let world = setup().await;
    let providers = world
        .service
        .list_providers(Request::new(ListProvidersRequest {}))
        .await
        .unwrap()
        .into_inner()
        .providers;
    let ids: Vec<&str> = providers
        .iter()
        .map(|provider| provider.id.as_str())
        .collect();
    assert_eq!(ids, [SHORT_IDLE, SHORT_LIFE, TOKEN]);
    assert!(
        providers
            .iter()
            .all(|provider| provider.kind == WireKind::Token as i32),
        "every token provider is listed with the token kind: {providers:?}"
    );

    let begun = world
        .service
        .begin_login(Request::new(BeginLoginRequest {
            provider: TOKEN.to_owned(),
            client_kind: ClientKind::ConsoleMcp as i32,
            host: "laptop".to_owned(),
            loopback_redirect_uri: String::new(),
        }))
        .await
        .unwrap()
        .into_inner();
    assert!(matches!(begun.start, Some(Start::Credentials(_))));

    assert_code(
        world
            .service
            .poll_device_login(Request::new(PollDeviceLoginRequest {
                handle: Some(Secret {
                    value: "a handle".to_owned(),
                }),
            }))
            .await,
        Code::NotFound,
    );

    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
        .await;
    let grant = world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap();
    assert!(!session_token(&grant).is_empty());
}

#[tokio::test]
async fn a_login_is_refused_for_a_bad_client_kind_provider_or_credentials() {
    let world = setup().await;
    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
        .await;
    for kind in [ClientKind::Web, ClientKind::Unspecified] {
        let begin = BeginLoginRequest {
            provider: TOKEN.to_owned(),
            client_kind: kind as i32,
            host: String::new(),
            loopback_redirect_uri: String::new(),
        };
        assert_code(
            world.service.begin_login(Request::new(begin)).await,
            Code::InvalidArgument,
        );
        let request = CompleteLoginRequest {
            client_kind: kind as i32,
            ..complete(TOKEN, CI_TOKEN, "laptop")
        };
        assert_code(
            world.service.complete_login(Request::new(request)).await,
            Code::InvalidArgument,
        );
    }
    for provider in ["missing", "github"] {
        assert_code(
            world
                .service
                .begin_login(Request::new(BeginLoginRequest {
                    provider: provider.to_owned(),
                    client_kind: ClientKind::Cli as i32,
                    host: String::new(),
                    loopback_redirect_uri: String::new(),
                }))
                .await,
            Code::InvalidArgument,
        );
        assert_code(
            world.login(provider, CI_TOKEN, "laptop").await,
            Code::InvalidArgument,
        );
    }
    let redirect = CompleteLoginRequest {
        credentials: Some(Credentials::Redirect(LoopbackRedirect {
            code: Some(Secret {
                value: CI_TOKEN.to_owned(),
            }),
            state: "state".to_owned(),
        })),
        ..complete(TOKEN, CI_TOKEN, "laptop")
    };
    assert_code(
        world.service.complete_login(Request::new(redirect)).await,
        Code::InvalidArgument,
    );
    let none = CompleteLoginRequest {
        credentials: None,
        ..complete(TOKEN, CI_TOKEN, "laptop")
    };
    assert_code(
        world.service.complete_login(Request::new(none)).await,
        Code::InvalidArgument,
    );
    let wrong = assert_code(
        world.login(TOKEN, BOT_TOKEN, "laptop").await,
        Code::Unauthenticated,
    );
    assert_hidden(&format!("{wrong:?}"), &[BOT_TOKEN, CI_TOKEN]);
    // A token of another token provider does not log in through this one.
    assert_code(
        world.login(SHORT_IDLE, CI_TOKEN, "laptop").await,
        Code::Unauthenticated,
    );
}

#[tokio::test]
async fn a_token_login_returns_its_session_once_with_its_limits() {
    let world = setup().await;
    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
        .await;
    let grant = world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap();
    let token = session_token(&grant);
    let limits = SessionLimits::default();
    assert_eq!(
        grant.idle_limit,
        Some(prost_types::Duration::try_from(limits.idle).unwrap())
    );
    assert_eq!(
        grant.expires_at,
        Some(prost_types::Timestamp::from(t0() + limits.absolute))
    );
    assert_hidden(&format!("{grant:?}"), &[&token, CI_TOKEN]);

    let rows = world
        .admin
        .query(
            "SELECT row_to_json(s)::text, s.interactive, s.token_hash = sha256($1::bytea) \
             FROM mintswarm.sessions s",
            &[&token.as_bytes()],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let json: String = rows[0].get(0);
    assert_hidden(&json, &[&token, CI_TOKEN]);
    assert!(
        !rows[0].get::<_, bool>(1),
        "a token session is not interactive"
    );
    assert!(
        rows[0].get::<_, bool>(2),
        "token_hash is the token's SHA-256"
    );

    let session = world.get_session(&token).await.unwrap();
    assert!(!session.interactive);
    assert!(session.current);
    let window = session
        .admin_window
        .as_ref()
        .expect("the admin window is set");
    assert!(!window.open, "the admin window is closed");
    assert_eq!(window.purpose, ActionKind::Unspecified as i32);
    assert_eq!(window.closes_at, None);
    let listed = world
        .service
        .list_sessions(with_bearer(ListSessionsRequest {}, &token))
        .await
        .unwrap()
        .into_inner();
    assert_hidden(&format!("{session:?} {listed:?}"), &[&token, CI_TOKEN]);

    let second = session_token(&world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap());
    assert_ne!(second, token);
}

#[tokio::test]
async fn a_session_is_capped_by_its_tokens_expiry() {
    let world = setup().await;
    let expiry = t0() + 3 * DAY;
    world.store_token("ci", TOKEN, CI_TOKEN, expiry).await;
    let grant = world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap();
    assert_eq!(grant.expires_at, Some(prost_types::Timestamp::from(expiry)));
    let session = world.get_session(&session_token(&grant)).await.unwrap();
    assert_eq!(
        session.expires_at,
        Some(prost_types::Timestamp::from(expiry))
    );
}

#[tokio::test]
async fn the_session_check_refuses_a_missing_malformed_or_unknown_session() {
    let world = setup().await;
    let token = world.ci_session().await;
    assert_code(
        world
            .service
            .get_session(Request::new(GetSessionRequest {}))
            .await,
        Code::Unauthenticated,
    );
    for value in [
        format!("Basic {token}"),
        "Bearer".to_owned(),
        "Bearer ".to_owned(),
        format!("Bearer {token} extra"),
        token.clone(),
    ] {
        let status = assert_code(
            world
                .service
                .get_session(with_authorization(GetSessionRequest {}, &value))
                .await,
            Code::Unauthenticated,
        );
        assert_hidden(&format!("{status:?}"), &[&token]);
    }
    let unknown = assert_code(world.get_session(BOT_TOKEN).await, Code::Unauthenticated);
    assert_hidden(&format!("{unknown:?}"), &[BOT_TOKEN]);
    assert!(world.get_session(&token).await.is_ok());
}

#[tokio::test]
async fn the_session_check_refuses_an_expired_idle_revoked_or_disabled_session() {
    let world = setup().await;
    world
        .store_token("life", SHORT_LIFE, CI_TOKEN, t0() + 90 * DAY)
        .await;
    world
        .store_token("idle", SHORT_IDLE, BOT_TOKEN, t0() + 90 * DAY)
        .await;
    let short_life = session_token(&world.login(SHORT_LIFE, CI_TOKEN, "a").await.unwrap());
    let short_idle = session_token(&world.login(SHORT_IDLE, BOT_TOKEN, "b").await.unwrap());

    world.clock.advance(9 * MINUTE);
    assert!(world.get_session(&short_life).await.is_ok());
    world.clock.advance(MINUTE);
    assert_code(world.get_session(&short_idle).await, Code::Unauthenticated);
    for _ in 0..6 {
        world.clock.advance(9 * MINUTE);
        let _ = world.get_session(&short_life).await;
    }
    // 64 minutes after the login, past the hour the session lasts.
    assert_code(world.get_session(&short_life).await, Code::Unauthenticated);

    let world = setup().await;
    let revoked = world.ci_session().await;
    world
        .service
        .logout(with_bearer(LogoutRequest {}, &revoked))
        .await
        .unwrap();
    assert_code(world.get_session(&revoked).await, Code::Unauthenticated);

    let disabled = session_token(&world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap());
    assert!(world.get_session(&disabled).await.is_ok());
    world
        .admin
        .execute("UPDATE mintswarm.identities SET disabled = true", &[])
        .await
        .unwrap();
    assert_code(world.get_session(&disabled).await, Code::Unauthenticated);
    assert_code(
        world.login(TOKEN, CI_TOKEN, "laptop").await,
        Code::PermissionDenied,
    );
}

/// A right held only by sessions from `host`.
struct FromHost(&'static str);

impl Right for FromHost {
    fn held_by(&self, caller: &Caller) -> bool {
        caller.session.host.as_deref() == Some(self.0)
    }
}

#[tokio::test]
async fn a_known_session_lacking_a_right_is_permission_denied() {
    let world = setup().await;
    let token = world.ci_session().await;
    let check = world.service.session_check();
    let metadata = with_bearer((), &token);
    let caller = check
        .authorise(metadata.metadata(), &FromHost("laptop"))
        .await
        .expect("the caller holds the right");
    assert_eq!(caller.identity.display_name, "ci");
    assert_code(
        check
            .authorise(metadata.metadata(), &FromHost("server"))
            .await,
        Code::PermissionDenied,
    );
    assert_code(
        check
            .authorise(Request::new(()).metadata(), &FromHost("laptop"))
            .await,
        Code::Unauthenticated,
    );
}

#[tokio::test]
async fn a_revoked_expired_or_removed_token_ends_its_sessions_at_the_next_request() {
    let world = setup().await;
    let token = world.ci_session().await;
    assert!(world.get_session(&token).await.is_ok());
    world.revoke_token("ci").await;
    assert_code(world.get_session(&token).await, Code::Unauthenticated);
    assert_code(
        world.login(TOKEN, CI_TOKEN, "laptop").await,
        Code::Unauthenticated,
    );

    let world = setup().await;
    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 2 * HOUR)
        .await;
    let token = session_token(&world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap());
    world.clock.advance(HOUR);
    assert!(world.get_session(&token).await.is_ok());
    world.clock.advance(HOUR);
    assert_code(world.get_session(&token).await, Code::Unauthenticated);
    assert_code(
        world.login(TOKEN, CI_TOKEN, "laptop").await,
        Code::Unauthenticated,
    );

    let world = setup().await;
    let token = world.ci_session().await;
    world.remove_token("ci").await;
    assert_code(world.get_session(&token).await, Code::Unauthenticated);
    // A token created again under the same name does not revive the earlier one's sessions.
    world.clock.advance(MINUTE);
    world
        .store_token("ci", TOKEN, BOT_TOKEN, t0() + 90 * DAY)
        .await;
    assert_code(world.get_session(&token).await, Code::Unauthenticated);
    let fresh = session_token(&world.login(TOKEN, BOT_TOKEN, "laptop").await.unwrap());
    assert!(world.get_session(&fresh).await.is_ok());

    // A token whose expiry is moved before its session's own ends it at the next request.
    world
        .admin
        .execute(
            "UPDATE mintswarm.login_tokens SET expires_at = $1::timestamptz",
            &[&(world.clock.now() + MINUTE)],
        )
        .await
        .unwrap();
    assert!(world.get_session(&fresh).await.is_ok());
    world.clock.advance(MINUTE);
    assert_code(world.get_session(&fresh).await, Code::Unauthenticated);
}

#[tokio::test]
async fn list_sessions_shows_the_callers_own_and_revoke_session_ends_one() {
    let world = setup().await;
    world
        .store_token("ci", TOKEN, CI_TOKEN, t0() + 90 * DAY)
        .await;
    world
        .store_token("bot", TOKEN, BOT_TOKEN, t0() + 90 * DAY)
        .await;
    let first = world.login(TOKEN, CI_TOKEN, "laptop").await.unwrap();
    world.clock.advance(MINUTE);
    let second_request = CompleteLoginRequest {
        client_kind: ClientKind::ConsoleMcp as i32,
        ..complete(TOKEN, CI_TOKEN, "desktop")
    };
    let second = world
        .service
        .complete_login(Request::new(second_request))
        .await
        .unwrap()
        .into_inner()
        .session
        .unwrap();
    let other = world.login(TOKEN, BOT_TOKEN, "server").await.unwrap();

    let listed = world
        .service
        .list_sessions(with_bearer(ListSessionsRequest {}, &session_token(&first)))
        .await
        .unwrap()
        .into_inner()
        .sessions;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, second.session_id);
    assert_eq!(listed[0].client_kind, ClientKind::ConsoleMcp as i32);
    assert_eq!(listed[0].host, "desktop");
    assert!(!listed[0].current);
    assert_eq!(listed[1].id, first.session_id);
    assert_eq!(listed[1].client_kind, ClientKind::Cli as i32);
    assert_eq!(listed[1].host, "laptop");
    assert!(listed[1].current);
    assert_eq!(
        listed[1].created_at,
        Some(prost_types::Timestamp::from(t0()))
    );
    assert_eq!(
        listed[1].last_seen_at,
        Some(prost_types::Timestamp::from(t0() + MINUTE))
    );
    assert_eq!(listed[1].expires_at, first.expires_at);
    assert_eq!(listed[1].idle_limit, first.idle_limit);

    let revoke = |id: &str| RevokeSessionRequest {
        session_id: id.to_owned(),
    };
    world
        .service
        .revoke_session(with_bearer(
            revoke(&second.session_id),
            &session_token(&first),
        ))
        .await
        .unwrap();
    assert_code(
        world.get_session(&session_token(&second)).await,
        Code::Unauthenticated,
    );
    assert!(world.get_session(&session_token(&first)).await.is_ok());
    assert_code(
        world
            .service
            .revoke_session(with_bearer(
                revoke(&other.session_id),
                &session_token(&first),
            ))
            .await,
        Code::NotFound,
    );
    assert_code(
        world
            .service
            .revoke_session(with_bearer(revoke("missing"), &session_token(&first)))
            .await,
        Code::NotFound,
    );
    assert!(world.get_session(&session_token(&other)).await.is_ok());
    let listed = world
        .service
        .list_sessions(with_bearer(ListSessionsRequest {}, &session_token(&first)))
        .await
        .unwrap()
        .into_inner()
        .sessions;
    assert_eq!(listed.len(), 1);
}

#[tokio::test]
async fn last_seen_is_written_at_most_once_a_debounce() {
    let world = setup().await;
    let token = world.ci_session().await;
    let stored = |world: &World, token: String| {
        let pool = world.pool.clone();
        async move {
            let tx = PgTx::begin(&pool).await.expect("a transaction begins");
            let session = sessions::find_by_token_hash(&tx, &TokenHash::of(token.as_bytes()))
                .await
                .unwrap()
                .expect("the session is stored");
            tx.rollback().await.expect("the transaction rolls back");
            session
        }
    };
    world
        .clock
        .advance(LAST_SEEN_DEBOUNCE - Duration::from_secs(1));
    let seen = world.get_session(&token).await.unwrap().last_seen_at;
    assert_eq!(seen, Some(prost_types::Timestamp::from(t0())));
    assert_eq!(stored(&world, token.clone()).await.last_seen, t0());
    world.clock.advance(Duration::from_secs(1));
    let seen = world.get_session(&token).await.unwrap().last_seen_at;
    assert_eq!(seen, Some(prost_types::Timestamp::from(world.clock.now())));
    assert_eq!(
        stored(&world, token.clone()).await.last_seen,
        world.clock.now()
    );
}
