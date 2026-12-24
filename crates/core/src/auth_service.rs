//! The plane's `mintswarm.auth.v1.AuthService` (design #634, §6 and §8.1): the login providers it
//! serves, the login RPCs that open a session, and the session RPCs, each guarded by the session
//! check.
//!
//! - **Without a session.** `ListProviders` lists the served providers. `BeginLogin` refuses a
//!   `client_kind` of `web` or unspecified and an unknown provider with `INVALID_ARGUMENT`, and
//!   otherwise delegates to the provider. `PollDeviceLogin` is `NOT_FOUND`, since no served
//!   provider issues a device-flow handle. `CompleteLogin` refuses a bad client kind, an unknown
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
//! The session check is in `auth_service/check.rs`, and the served login providers and the
//! token login provider in `auth_service/providers.rs`.

mod check;
mod providers;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use deadpool_postgres::Pool;
use mintswarm_config::ProviderSettings;
use mintswarm_domain::auth::{
    ClientKindName, Identity, LoginBinding, Session, TokenHash, absolute_expiry,
};
use mintswarm_domain::ids::{IdentityId, ProviderId, SessionId};
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::{
    BeginLinkRequest, BeginLinkResponse, BeginLoginRequest, BeginLoginResponse, ClientKind,
    CompleteLinkRequest, CompleteLinkResponse, CompleteLoginRequest, CompleteLoginResponse,
    GetLinkRequest, GetLinkResponse, GetSessionRequest, GetSessionResponse, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LogoutRequest,
    LogoutResponse, PollDeviceLinkRequest, PollDeviceLinkResponse, PollDeviceLoginRequest,
    PollDeviceLoginResponse, RevokeSessionRequest, RevokeSessionResponse, SessionGrant,
    UnlinkRequest, UnlinkResponse,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;
use ring::rand::{SecureRandom as _, SystemRandom};
use tonic::{Request, Response, Status};
use uuid::Uuid;

pub use check::{Caller, Clock, LAST_SEEN_DEBOUNCE, Right, SessionCheck, system_clock};
pub use providers::{AdmitError, LoginProviders, ServedProvider, TokenProvider};

use crate::auth_store::{AuthStoreError, Uniqueness, bindings, identities, sessions};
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
    /// The service over `pool`, serving the providers of `settings` on the system clock.
    pub fn new(pool: Pool, settings: &BTreeMap<ProviderId, ProviderSettings>) -> Self {
        Self::with_clock(pool, settings, system_clock())
    }

    /// The service over `pool`, serving the providers of `settings`, reading time from `clock`.
    pub fn with_clock(
        pool: Pool,
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        clock: Clock,
    ) -> Self {
        let providers = Arc::new(LoginProviders::new(settings, &pool, &clock));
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

    /// 256 random bits as base64url without padding.
    fn mint_token(&self) -> Result<String, Status> {
        let mut bytes = [0_u8; 32];
        self.random
            .fill(&mut bytes)
            .map_err(|_| Status::internal("no random session token could be made"))?;
        Ok(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Opens a session of `subject` with `provider` for `request`, finding or creating its
    /// login binding and identity, and gives its grant.
    async fn open_session(
        &self,
        provider: &ServedProvider,
        request: &CompleteLoginRequest,
        subject: &VerifiedSubject,
    ) -> Result<SessionGrant, Status> {
        let provider_id = provider.id().clone();
        let limits = self.providers.limits(&provider_id).unwrap_or_default();
        let client_kind = client_kind_name(request.client_kind)?;
        let token = self.mint_token()?;
        // One retry: a concurrent first login may create the binding first.
        for attempt in 0..2 {
            let now = (self.clock)();
            let tx = PgTx::begin(&self.pool)
                .await
                .map_err(|_| database_unavailable())?;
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
                host: Some(request.host.clone()).filter(|host| !host.is_empty()),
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
        _request: Request<PollDeviceLoginRequest>,
    ) -> Result<Response<PollDeviceLoginResponse>, Status> {
        Err(Status::not_found(
            "the device-flow handle is not known or has expired",
        ))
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
        let grant = self.open_session(provider, &request, &subject).await?;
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
