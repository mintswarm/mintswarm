//! The plane's `mintswarm.auth.v1.AuthService` (design #634, §6 and §8.1): the login providers it
//! serves, the login RPCs that open a session, and the session RPCs, each guarded by the session
//! check.
//!
//! - **Without a session.** `ListProviders` lists the served providers. `BeginLogin` refuses a
//!   `client_kind` of `web` or unspecified and an unknown provider with `INVALID_ARGUMENT`, and
//!   otherwise delegates to the provider; a github provider starts its device flow, and answers
//!   `FAILED_PRECONDITION` when the sign-in App's own settings refuse it, naming the setting, and
//!   `UNAVAILABLE` when GitHub cannot be reached. `PollDeviceLogin` finds the github device login
//!   of its handle and polls GitHub at most once: `NOT_FOUND` for an unknown, expired or spent
//!   handle, `pending` while the flow is pending, `PERMISSION_DENIED` when the person declines or
//!   admission refuses, `FAILED_PRECONDITION` for the App's own settings, `UNAVAILABLE` when
//!   GitHub fails, after a grant with a new login needed, and otherwise the session, opened in
//!   the transaction that deletes the device login. A device login of the `web` client kind,
//!   which the HTTP edge's web device fallback starts, is `NOT_FOUND` here: only the edge's poll
//!   route completes one. `CompleteLogin` refuses a bad client kind, an unknown
//!   provider and the wrong credentials case with `INVALID_ARGUMENT`; refused credentials are
//!   `UNAUTHENTICATED` and a refused login `PERMISSION_DENIED`. It then finds or creates the
//!   login binding and its identity, refuses a disabled identity with `PERMISSION_DENIED`, mints
//!   a session token of 256 random bits, stores only its SHA-256, and returns it once as a
//!   `Secret` with the session's limits. The absolute expiry is capped by the credential's own
//!   expiry, a static login token's.
//! - **With a session.** `GetSession`, `ListSessions`, `RevokeSession` and `Logout` call
//!   [`SessionCheck::authenticate`] first. `ListSessions` lists the caller identity's sessions
//!   that are still valid, newest first, with `current` on the caller's own. `RevokeSession` is
//!   `NOT_FOUND` for an unknown session or another identity's. `Logout` revokes the caller's
//!   session.
//! - **Links.** `BeginLink`, `PollDeviceLink`, `CompleteLink`, `Unlink` and `GetLink` call the
//!   session check, then answer `UNIMPLEMENTED`: the GitHub link is not served yet.
//!
//! The session check is in `auth_service/check.rs`, the served login providers and the token
//! login provider in `auth_service/providers.rs`, the github login provider in
//! `auth_service/github.rs`, the RepoRole cache in `auth_service/repo_roles.rs`, and the HTTP
//! edge's web sign-in flows in `auth_service/web.rs` ([`web::WebSignIn`]).

mod check;
mod github;
mod providers;
pub mod repo_roles;
pub mod web;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use deadpool_postgres::Pool;
use mintswarm_config::ProviderSettings;
use mintswarm_domain::auth::{
    ClientKindName, GitHubSessionFacts, Identity, LoginBinding, PreSessionPurpose, Session,
    TokenHash, absolute_expiry,
};
use mintswarm_domain::ids::{IdentityId, ProviderId, SessionId};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::{
    BeginLinkRequest, BeginLinkResponse, BeginLoginRequest, BeginLoginResponse, ClientKind,
    CompleteLinkRequest, CompleteLinkResponse, CompleteLoginRequest, CompleteLoginResponse,
    DevicePending, GetLinkRequest, GetLinkResponse, GetSessionRequest, GetSessionResponse,
    ListProvidersRequest, ListProvidersResponse, ListSessionsRequest, ListSessionsResponse,
    LogoutRequest, LogoutResponse, PollDeviceLinkRequest, PollDeviceLinkResponse,
    PollDeviceLoginRequest, PollDeviceLoginResponse, RevokeSessionRequest, RevokeSessionResponse,
    SessionGrant, UnlinkRequest, UnlinkResponse, poll_device_login_response,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;
use ring::rand::{SecureRandom as _, SystemRandom};
use tonic::{Request, Response, Status};
use uuid::Uuid;

pub use check::{Caller, Clock, LAST_SEEN_DEBOUNCE, Right, SessionCheck, system_clock};
pub use github::{
    AdmittedLogin, DevicePollError, DevicePollOutcome, DeviceStarted, GitHubLogin, GitHubProvider,
};
pub use providers::{Admission, AdmitError, LoginProviders, ServedProvider, TokenProvider};

use crate::auth_store::{
    AuthStoreError, Consumed, Uniqueness, bindings, device_logins, identities, pre_sessions,
    sessions,
};
use crate::ext::{AuthError, AuthProvider, PgTx, VerifiedSubject};
use check::{database_unavailable, store_status};

/// The plane's `AuthService`, over the plane's database and the served login providers.
#[derive(Clone)]
pub struct AuthServiceImpl {
    pool: Pool,
    providers: Arc<LoginProviders>,
    check: SessionCheck,
    clock: Clock,
    random: SystemRandom,
}

impl std::fmt::Debug for AuthServiceImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthServiceImpl")
            .field("providers", &self.providers)
            .finish_non_exhaustive()
    }
}

impl AuthServiceImpl {
    /// The service over `pool`, serving the token providers of `settings` on the system clock.
    pub fn new(pool: Pool, settings: &BTreeMap<ProviderId, ProviderSettings>) -> Self {
        Self::with_clock(pool, settings, system_clock())
    }

    /// The service over `pool`, serving the token providers of `settings`, reading time from
    /// `clock`.
    pub fn with_clock(
        pool: Pool,
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        clock: Clock,
    ) -> Self {
        Self::serving(pool, settings, None, clock)
    }

    /// The service over `pool`, serving the providers of `settings`, the github ones reading
    /// GitHub with `github` and left out without it, reading time from `clock`.
    pub fn serving(
        pool: Pool,
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        github: Option<GitHubLogin>,
        clock: Clock,
    ) -> Self {
        let providers = Arc::new(LoginProviders::new(
            settings,
            &pool,
            &clock,
            github.as_ref(),
        ));
        Self {
            check: SessionCheck::new(pool.clone(), providers.clone(), clock.clone()),
            pool,
            providers,
            clock,
            random: SystemRandom::new(),
        }
    }

    /// The session check the service's guarded RPCs call, for other services to share.
    pub fn session_check(&self) -> &SessionCheck {
        &self.check
    }

    /// The served provider `id` and whether `client_kind` may log in through it.
    fn login_provider(&self, id: &str, client_kind: i32) -> Result<&ServedProvider, Status> {
        client_kind_name(client_kind)?;
        self.providers
            .get(&ProviderId(id.to_owned()))
            .ok_or_else(|| Status::invalid_argument("the login provider is not known"))
    }

    /// Opens a session of `subject` with `provider` for `login`, finding or creating its login
    /// binding and identity, and gives its grant. With a device login's handle hash, it deletes
    /// that device login in the same transaction, and a device login already gone is
    /// `NOT_FOUND`. With a pre-session's key hash, it uses that device-fallback pre-session in
    /// the same transaction too, and one that is gone, used, expired or of another purpose is
    /// `NOT_FOUND`.
    async fn open_session(
        &self,
        provider: &ServedProvider,
        login: OpenedLogin<'_>,
    ) -> Result<SessionGrant, Status> {
        let OpenedLogin {
            client_kind,
            host,
            subject,
            github,
            device,
            pre_session,
        } = login;
        let provider_id = provider.id().clone();
        let limits = self.providers.limits(&provider_id).unwrap_or_default();
        let token = mint_token(&self.random)
            .map_err(|_| Status::internal("no random session token could be made"))?;
        // One retry: a concurrent first login may create the binding first.
        for attempt in 0..2 {
            let now = (self.clock)();
            let tx = PgTx::begin(&self.pool)
                .await
                .map_err(|_| database_unavailable())?;
            if let Some(hash) = pre_session {
                match pre_sessions::consume(&tx, hash, now).await {
                    Ok(Consumed::Taken(taken))
                        if taken.purpose == PreSessionPurpose::DeviceFallback => {}
                    Ok(_) => {
                        let _ = tx.rollback().await;
                        return Err(device_not_found());
                    }
                    Err(error) => {
                        let _ = tx.rollback().await;
                        return Err(store_status(&error));
                    }
                }
            }
            if let Some(hash) = device {
                match device_logins::consume(&tx, hash).await {
                    Ok(Some(_)) => {}
                    Ok(None) => {
                        let _ = tx.rollback().await;
                        return Err(device_not_found());
                    }
                    Err(error) => {
                        let _ = tx.rollback().await;
                        return Err(store_status(&error));
                    }
                }
            }
            let identity = match bound_identity(&tx, &provider_id, subject, now).await {
                Ok(identity) => identity,
                Err(AuthStoreError::Conflict(Uniqueness::Binding)) if attempt == 0 => {
                    let _ = tx.rollback().await;
                    continue;
                }
                Err(error) => {
                    let _ = tx.rollback().await;
                    return Err(store_status(&error));
                }
            };
            if identity.disabled {
                let _ = tx.rollback().await;
                return Err(Status::permission_denied("the identity is disabled"));
            }
            let interactive = provider.interactive();
            let session = Session {
                id: SessionId(Uuid::now_v7().hyphenated().to_string()),
                token_hash: TokenHash::of(token.as_bytes()),
                identity: identity.id,
                provider: provider_id.clone(),
                client_kind: client_kind.clone(),
                host: Some(host.to_owned()).filter(|host| !host.is_empty()),
                created_at: now,
                last_seen: now,
                idle_limit: limits.idle,
                absolute_expiry: absolute_expiry(now, &limits, subject.expires_at),
                revoked_at: None,
                login_fresh_at: interactive.then_some(now),
                admin_window_at: None,
                admin_purpose: None,
                admitted_at: Some(now),
                interactive,
                github: github.clone(),
            };
            if let Err(error) = sessions::insert(&tx, &session).await {
                let _ = tx.rollback().await;
                return Err(store_status(&error));
            }
            tx.commit().await.map_err(|_| database_unavailable())?;
            return Ok(SessionGrant {
                session_id: session.id.0,
                token: Some(Secret { value: token }),
                expires_at: Some(prost_types::Timestamp::from(session.absolute_expiry)),
                idle_limit: Some(proto_duration(session.idle_limit)),
            });
        }
        Err(Status::unavailable(
            "the login binding changed during the login; try again",
        ))
    }
}

/// What a session is opened for: the login's client kind, host and verified subject, a github
/// session's admission facts, the device login's handle hash for a device-flow login, and the
/// pre-session's key hash for the web device fallback.
struct OpenedLogin<'a> {
    client_kind: ClientKindName,
    host: &'a str,
    subject: &'a VerifiedSubject,
    github: Option<GitHubSessionFacts>,
    device: Option<&'a TokenHash>,
    pre_session: Option<&'a TokenHash>,
}

/// The `NOT_FOUND` status of a device-flow handle that is unknown, expired or spent.
fn device_not_found() -> Status {
    Status::not_found("the device-flow handle is not known or has expired")
}

/// No random token could be made: the system's random source failed.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("no random token could be made")]
pub struct MintError;

/// A new token of 256 bits from `random`, as base64url without padding: what a session token and
/// a static login token are. Only its SHA-256 ([`TokenHash::of`] the returned text) is stored.
///
/// # Errors
///
/// [`MintError`] when `random` fails.
pub fn mint_token(random: &SystemRandom) -> Result<String, MintError> {
    let mut bytes = [0_u8; 32];
    random.fill(&mut bytes).map_err(|_| MintError)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// A new static login token from the system's random source, as [`mint_token`] makes it.
///
/// # Errors
///
/// [`MintError`] when the random source fails.
pub fn mint_login_token() -> Result<String, MintError> {
    mint_token(&SystemRandom::new())
}

/// How many connections a host command's pool holds.
const HOST_POOL_SIZE: usize = 2;

/// How long a host command's pool waits for a connection, or to make one.
const HOST_POOL_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// A small pool on the database of `config`, for a host command's [`PgTx`]s, such as the
/// login-token commands'.
///
/// # Errors
///
/// [`StartError::Pool`](crate::plane::StartError::Pool) when the pool cannot be built.
pub fn host_pool(config: &crate::plane::Config) -> Result<Pool, crate::plane::StartError> {
    Pool::builder(deadpool_postgres::Manager::new(
        config.clone(),
        tokio_postgres::NoTls,
    ))
    .max_size(HOST_POOL_SIZE)
    .wait_timeout(Some(HOST_POOL_WAIT))
    .create_timeout(Some(HOST_POOL_WAIT))
    .runtime(deadpool_postgres::Runtime::Tokio1)
    .build()
    .map_err(|_| crate::plane::StartError::Pool)
}

/// The identity `subject` of `provider` is bound to, creating the identity and its binding when
/// there is none.
async fn bound_identity(
    tx: &PgTx,
    provider: &ProviderId,
    subject: &VerifiedSubject,
    now: SystemTime,
) -> Result<Identity, AuthStoreError> {
    if let Some(binding) = bindings::find(tx, provider, &subject.subject).await? {
        return identities::find(tx, &binding.identity)
            .await?
            .ok_or(AuthStoreError::Corrupt {
                column: "login_bindings.identity",
            });
    }
    let identity = Identity {
        id: IdentityId(Uuid::now_v7().hyphenated().to_string()),
        display_name: subject.display_name.clone(),
        created_at: now,
        disabled: false,
    };
    identities::insert(tx, &identity).await?;
    bindings::insert(
        tx,
        &LoginBinding {
            provider: provider.clone(),
            subject: subject.subject.clone(),
            identity: identity.id.clone(),
        },
    )
    .await?;
    Ok(identity)
}

/// The auth.v1 name of `client_kind`, which must be `cli` or `console_mcp`.
fn client_kind_name(client_kind: i32) -> Result<ClientKindName, Status> {
    match ClientKind::try_from(client_kind) {
        Ok(kind @ (ClientKind::Cli | ClientKind::ConsoleMcp)) => {
            Ok(ClientKindName(kind.as_str_name().to_owned()))
        }
        _ => Err(Status::invalid_argument(
            "the client kind must be cli or console_mcp",
        )),
    }
}

/// `duration` as a protobuf duration, saturating at its largest value.
fn proto_duration(duration: std::time::Duration) -> prost_types::Duration {
    prost_types::Duration::try_from(duration).unwrap_or(prost_types::Duration {
        seconds: i64::MAX,
        nanos: 0,
    })
}

/// The status of a provider's refusal of a login: no case carries a credential.
fn login_refused(error: &AuthError) -> Status {
    match error {
        AuthError::WrongCredentials => {
            Status::unauthenticated("the login credentials are not valid")
        }
        AuthError::Refused(_) => Status::permission_denied("the login provider refuses the login"),
        AuthError::Unavailable(_) => Status::unavailable("the login provider is unavailable"),
        AuthError::Misconfigured(message) => Status::failed_precondition(message.clone()),
    }
}

/// The status of a device-flow poll's failure. An `UNAVAILABLE` after GitHub granted says that
/// a new login is needed.
fn poll_refused(error: &AuthError) -> Status {
    match error {
        AuthError::Unavailable(message) => Status::unavailable(message.clone()),
        other => login_refused(other),
    }
}

/// `session` as its owner sees it, `current` when it is the caller's own.
fn proto_session(session: &Session, current: bool) -> mintswarm_proto::auth::v1::Session {
    mintswarm_proto::auth::v1::Session {
        id: session.id.0.clone(),
        provider: session.provider.0.clone(),
        client_kind: ClientKind::from_str_name(&session.client_kind.0)
            .map_or(ClientKind::Unspecified as i32, |kind| kind as i32),
        host: session.host.clone().unwrap_or_default(),
        created_at: Some(prost_types::Timestamp::from(session.created_at)),
        last_seen_at: Some(prost_types::Timestamp::from(session.last_seen)),
        expires_at: Some(prost_types::Timestamp::from(session.absolute_expiry)),
        idle_limit: Some(proto_duration(session.idle_limit)),
        interactive: session.interactive,
        current,
    }
}

/// The `UNIMPLEMENTED` status of a link RPC.
fn links_not_served() -> Status {
    Status::unimplemented("GitHub links are not served yet")
}

#[tonic::async_trait]
impl AuthService for AuthServiceImpl {
    async fn list_providers(
        &self,
        _request: Request<ListProvidersRequest>,
    ) -> Result<Response<ListProvidersResponse>, Status> {
        Ok(Response::new(ListProvidersResponse {
            providers: self.providers.list(),
        }))
    }

    async fn begin_login(
        &self,
        request: Request<BeginLoginRequest>,
    ) -> Result<Response<BeginLoginResponse>, Status> {
        let request = request.into_inner();
        let provider = self.login_provider(&request.provider, request.client_kind)?;
        let start = provider
            .begin(&request)
            .await
            .map_err(|error| login_refused(&error))?;
        Ok(Response::new(BeginLoginResponse { start: Some(start) }))
    }

    async fn poll_device_login(
        &self,
        request: Request<PollDeviceLoginRequest>,
    ) -> Result<Response<PollDeviceLoginResponse>, Status> {
        let handle = request
            .into_inner()
            .handle
            .map(|handle| handle.value)
            .unwrap_or_default();
        if handle.is_empty() {
            return Err(device_not_found());
        }
        let hash = TokenHash::of(handle.as_bytes());
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let found = device_logins::find(&tx, &hash).await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let stored = found
            .map_err(|error| store_status(&error))?
            .ok_or_else(device_not_found)?;
        // Only the HTTP edge's poll route completes a web device login.
        if stored.client_kind.0 == ClientKind::Web.as_str_name() {
            return Err(device_not_found());
        }
        let Some(provider @ ServedProvider::GitHub(github)) = self.providers.get(&stored.provider)
        else {
            return Err(device_not_found());
        };
        let (admitted, handle_hash) = match github.poll(&stored, &handle).await {
            Ok(DevicePollOutcome::Pending) => {
                return Ok(Response::new(PollDeviceLoginResponse {
                    result: Some(poll_device_login_response::Result::Pending(
                        DevicePending {},
                    )),
                }));
            }
            Ok(DevicePollOutcome::Granted {
                admitted,
                handle_hash,
            }) => (admitted, handle_hash),
            Err(DevicePollError::NotFound) => return Err(device_not_found()),
            Err(DevicePollError::Login(error)) => return Err(poll_refused(&error)),
        };
        let opened = self
            .open_session(
                provider,
                OpenedLogin {
                    client_kind: stored.client_kind.clone(),
                    host: stored.host.as_deref().unwrap_or_default(),
                    subject: &admitted.subject,
                    github: Some(admitted.facts.clone()),
                    device: Some(&handle_hash),
                    pre_session: None,
                },
            )
            .await;
        if opened.is_err() {
            // GitHub has spent the device code, so the device login goes whatever happened.
            github.forget_device_login(&handle_hash).await;
        }
        Ok(Response::new(PollDeviceLoginResponse {
            result: Some(poll_device_login_response::Result::Session(opened?)),
        }))
    }

    async fn complete_login(
        &self,
        request: Request<CompleteLoginRequest>,
    ) -> Result<Response<CompleteLoginResponse>, Status> {
        let request = request.into_inner();
        let provider = self.login_provider(&request.provider, request.client_kind)?;
        match &request.credentials {
            Some(credentials) if provider.takes(credentials) => {}
            _ => {
                return Err(Status::invalid_argument(
                    "the credentials are not the case the login provider expects",
                ));
            }
        }
        let subject = provider
            .complete(&request)
            .await
            .map_err(|error| login_refused(&error))?;
        let grant = self
            .open_session(
                provider,
                OpenedLogin {
                    client_kind: client_kind_name(request.client_kind)?,
                    host: &request.host,
                    subject: &subject,
                    github: None,
                    device: None,
                    pre_session: None,
                },
            )
            .await?;
        Ok(Response::new(CompleteLoginResponse {
            session: Some(grant),
        }))
    }

    async fn get_session(
        &self,
        request: Request<GetSessionRequest>,
    ) -> Result<Response<GetSessionResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        Ok(Response::new(GetSessionResponse {
            session: Some(proto_session(&caller.session, true)),
        }))
    }

    async fn list_sessions(
        &self,
        request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let listed = sessions::list_for_identity(&tx, &caller.identity.id).await;
        let _ = tx.rollback().await;
        let listed = listed.map_err(|error| store_status(&error))?;
        let sessions = listed
            .iter()
            .filter(|session| session.validity(now).is_ok())
            .map(|session| proto_session(session, session.id == caller.session.id))
            .collect();
        Ok(Response::new(ListSessionsResponse { sessions }))
    }

    async fn revoke_session(
        &self,
        request: Request<RevokeSessionRequest>,
    ) -> Result<Response<RevokeSessionResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let id = SessionId(request.into_inner().session_id);
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let revoked = async {
            match sessions::find(&tx, &id).await? {
                Some(session) if session.identity == caller.identity.id => {
                    sessions::revoke(&tx, &id, now).await
                }
                _ => Ok(false),
            }
        }
        .await;
        match revoked {
            Ok(true) => {
                tx.commit().await.map_err(|_| database_unavailable())?;
                Ok(Response::new(RevokeSessionResponse {}))
            }
            Ok(false) => {
                let _ = tx.rollback().await;
                Err(Status::not_found("the session is not one of the caller's"))
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(store_status(&error))
            }
        }
    }

    async fn logout(
        &self,
        request: Request<LogoutRequest>,
    ) -> Result<Response<LogoutResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        if let Err(error) = sessions::revoke(&tx, &caller.session.id, now).await {
            let _ = tx.rollback().await;
            return Err(store_status(&error));
        }
        tx.commit().await.map_err(|_| database_unavailable())?;
        Ok(Response::new(LogoutResponse {}))
    }

    async fn begin_link(
        &self,
        request: Request<BeginLinkRequest>,
    ) -> Result<Response<BeginLinkResponse>, Status> {
        self.check.authenticate(request.metadata()).await?;
        Err(links_not_served())
    }

    async fn poll_device_link(
        &self,
        request: Request<PollDeviceLinkRequest>,
    ) -> Result<Response<PollDeviceLinkResponse>, Status> {
        self.check.authenticate(request.metadata()).await?;
        Err(links_not_served())
    }

    async fn complete_link(
        &self,
        request: Request<CompleteLinkRequest>,
    ) -> Result<Response<CompleteLinkResponse>, Status> {
        self.check.authenticate(request.metadata()).await?;
        Err(links_not_served())
    }

    async fn unlink(
        &self,
        request: Request<UnlinkRequest>,
    ) -> Result<Response<UnlinkResponse>, Status> {
        self.check.authenticate(request.metadata()).await?;
        Err(links_not_served())
    }

    async fn get_link(
        &self,
        request: Request<GetLinkRequest>,
    ) -> Result<Response<GetLinkResponse>, Status> {
        self.check.authenticate(request.metadata()).await?;
        Err(links_not_served())
    }
}
