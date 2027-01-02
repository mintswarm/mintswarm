//! The plane's `mintswarm.auth.v1.AuthService` (design #634, §6 and §8.1): the login providers it
//! serves, the login RPCs that open a session, and the session RPCs, each guarded by the session
//! check.
//!
//! - **Without a session.** `ListProviders` lists the served providers. `BeginLogin` refuses a
//!   `client_kind` of `web` or unspecified and an unknown provider with `INVALID_ARGUMENT`, then
//!   a proxy provider, which signs in only in a browser at the HTTP edge, with
//!   `PERMISSION_DENIED`, and otherwise delegates to the provider; a github provider starts its device flow, and answers
//!   `FAILED_PRECONDITION` when the sign-in App's own settings refuse it, naming the setting, and
//!   `UNAVAILABLE` when GitHub cannot be reached. An oidc provider starts the device grant when
//!   its issuer's metadata offers it, and otherwise answers a `redirect` to the client's
//!   `loopback_redirect_uri`, `INVALID_ARGUMENT` when that is missing or not
//!   `http://127.0.0.1:<port>/<path>`. `PollDeviceLogin` finds the device login of its handle
//!   and polls its provider's issuer at most once: `NOT_FOUND` for an unknown, expired or spent
//!   handle, `pending` while the flow is pending, `PERMISSION_DENIED` when the person declines or
//!   admission or the claim rule refuses, `UNAUTHENTICATED` for an ID token the checks refuse,
//!   `FAILED_PRECONDITION` for the provider's own settings, `UNAVAILABLE` when the issuer fails,
//!   after a grant with a new login needed, and otherwise the session, opened in the transaction
//!   that deletes the device login. A device login of the `web` client kind,
//!   which the HTTP edge's web device fallback starts, is `NOT_FOUND` here: only the edge's poll
//!   route completes one. So is a device login paired with a pre-session, a device-flow link's
//!   or a device fresh sign-in's, before any GitHub call: a link or fresh sign-in handle never
//!   opens a session. `CompleteLogin` refuses a bad client kind, an unknown
//!   provider and the wrong credentials case with `INVALID_ARGUMENT`, and a proxy provider,
//!   after the client kind, with `PERMISSION_DENIED`; refused credentials are
//!   `UNAUTHENTICATED` and a refused login `PERMISSION_DENIED`; an oidc provider takes the
//!   loopback redirect's `code` and `state`. It then finds or creates the
//!   login binding and its identity, refuses a disabled identity with `PERMISSION_DENIED`, mints
//!   a session token of 256 random bits, stores only its SHA-256, and returns it once as a
//!   `Secret` with the session's limits. The absolute expiry is capped by the credential's own
//!   expiry, a static login token's. An oidc login's subject is `<iss>#<sub>`, and its session
//!   carries no GitHub facts and writes no GitHub link.
//! - **With a session.** `GetSession`, `ListSessions`, `RevokeSession` and `Logout` call
//!   [`SessionCheck::authenticate`] first. `ListSessions` lists the caller identity's sessions
//!   that are still valid, newest first, with `current` on the caller's own. `RevokeSession` is
//!   `NOT_FOUND` for an unknown session or another identity's. `Logout` revokes the caller's
//!   session.
//! - **The link at login.** When the plane serves links ([`AuthServiceImpl::with_links`]), a
//!   github login creates or refreshes the identity's GitHub link with the login's token pair,
//!   in the transaction that opens the session, after the identity is found or created. A
//!   refusal, the identity linked to another GitHub account or the account linked to another
//!   identity, is logged and stores nothing, and the session opens all the same. A login makes
//!   at most three passes: the first; one retry, shared by a login binding conflict and a link
//!   conflict, which still writes the link, a second conflict of either kind being
//!   `UNAVAILABLE`; and, after any other failure of the link write, which is logged, one pass
//!   that opens the session without it.
//! - **Links.** `BeginLink`, `PollDeviceLink`, `CompleteLink`, `Unlink` and `GetLink` call the
//!   session check first.
//!   - `BeginLink` refuses a non-interactive session with `PERMISSION_DENIED`, a `client_kind`
//!     other than `cli` or `console_mcp` with `INVALID_ARGUMENT`, and a plane that serves no
//!     links, or no github provider for the session, with `FAILED_PRECONDITION`. It sweeps the
//!     used and expired pre-sessions, as `BeginFreshSignIn` does, stores a pre-session of purpose `link` bound to the
//!     caller's session, keyed by the hash of a fresh handle, and starts the device flow with
//!     that handle, answering the `device` case with no description.
//!   - `PollDeviceLink` is `NOT_FOUND` for a handle without a live link pre-session of the
//!     caller's session, and pending while GitHub is. Once GitHub grants it reads `GET /user`,
//!     then in one transaction uses the pre-session, deletes the device login and writes the
//!     link, running that transaction once more after a link conflict. A refusal or a failure
//!     after the grant deletes the device login and the pre-session: `PERMISSION_DENIED` for a
//!     GitHub user id other than the link's (the same-account check), `ALREADY_EXISTS` for an
//!     account linked to another identity, `UNAVAILABLE` otherwise.
//!   - `CompleteLink` is `FAILED_PRECONDITION`: a link completes by device flow or through the
//!     HTTP edge.
//!   - `GetLink` gives the caller's link's state, login and GitHub user id, unset when there is
//!     none, and never a token.
//!   - `Unlink` deletes the caller's link and its SecretStore entry in one transaction, then
//!     revokes the grant at best effort; a plane that serves no links is `FAILED_PRECONDITION`.
//! - **Administration.** `BeginFreshSignIn`, `PollFreshSignIn`, `CompleteFreshSignIn` and
//!   `BeginHostConfirm` call the session check first; the fresh sign-in's rules are in
//!   `auth_service/fresh_sign_in.rs`.
//!   - `BeginFreshSignIn` refuses a non-interactive session with `PERMISSION_DENIED`, a
//!     provider neither the session's own nor the github provider of its GitHub link with
//!     `INVALID_ARGUMENT`, and a linked session of another kind on a plane that serves no links
//!     or whose link is not active with `FAILED_PRECONDITION`. Through a github provider, and
//!     through the session's own oidc provider whose issuer offers the device grant, it sweeps
//!     the used and expired pre-sessions, stores a pre-session of purpose `fresh_sign_in` bound
//!     to the caller's session, keyed by the hash of a fresh handle, and starts the device flow
//!     with that handle and the session's own client kind and host, answering the `device` case
//!     with no description. Through an oidc provider whose issuer offers no device grant it
//!     answers a `redirect` to the request's `loopback_redirect_uri`, `INVALID_ARGUMENT` when
//!     that is missing or not `http://127.0.0.1:<port>/<path>`, its `fresh_sign_in` pre-session
//!     keyed by the hash of `state`. Every oidc request asks the issuer for a new login
//!     (`prompt=login`, `max_age=0`).
//!   - `PollFreshSignIn` is `NOT_FOUND` for a handle without a live fresh sign-in pre-session of
//!     the caller's session, before any GitHub call, and pending while GitHub is. Once GitHub
//!     grants, the shared core checks the account and the admitting organisation, then in one
//!     transaction spends the flow, writes the held link and opens the window, opened by
//!     `github_fresh_sign_in` for every purpose; it answers the caller's session with its window
//!     open and creates no session. A refusal or a failure after the grant deletes the device
//!     login and the pre-session: `UNAUTHENTICATED` for a session ended meanwhile,
//!     `PERMISSION_DENIED` for another GitHub account or a removal from the admitting
//!     organisation, which ends the sessions it admitted, `FAILED_PRECONDITION` for a session of
//!     another kind whose link is gone or not active, `UNAVAILABLE` when GitHub or the database
//!     fails. Through the session's own oidc provider it polls the issuer's device grant, and
//!     once it grants runs the OIDC core with the pre-session's creation time: the claim rule,
//!     the session's own subject and `auth_time`, each refusal `PERMISSION_DENIED`, ending no
//!     session, and the window opened at `auth_time` by `oidc_fresh_sign_in`; a refusal after
//!     the grant deletes the device login and the pre-session.
//!   - `CompleteFreshSignIn` is `FAILED_PRECONDITION` for a github provider: a GitHub fresh
//!     sign-in completes by device flow or through the HTTP edge. Through the session's own
//!     oidc provider it takes the loopback redirect's `code` and `state`, which must be those of
//!     a live `fresh_sign_in` pre-session of that provider and the caller's session
//!     (`PERMISSION_DENIED` otherwise, changing nothing), and runs the OIDC core as
//!     `PollFreshSignIn` does.
//!   - `BeginHostConfirm` refuses with `INVALID_ARGUMENT` a purpose that is not a plane
//!     administration action ([`admin_window::is_plane_administration`]): unspecified, unknown,
//!     or a GitHub action, which needs a fresh GitHub sign-in. It mints a code of 256 random
//!     bits, stores only its SHA-256 as a host confirmation bound to the caller's session and
//!     the purpose's value name, expiring 10 minutes after issue, and returns the code with its
//!     expiry. A host operator uses it with `mintswarm-server confirm`.
//!
//!   - `GetAcceptedState` and `AcceptOwners` call the session check first; their rules are in
//!     `auth_service/accepted.rs`. On a plane that serves no accepted states
//!     ([`AuthServiceImpl::with_accepted_states`]), `GetAcceptedState` refuses a repository that
//!     is not `owner/name` with `INVALID_ARGUMENT` and any other with `NOT_FOUND`, and
//!     `AcceptOwners` refuses a malformed repository or an unspecified branch with
//!     `INVALID_ARGUMENT` and any other request as the admin check refuses an unserved
//!     repository: `PERMISSION_DENIED` with an `ActionRefusal` of `accept_owners` and reason
//!     `insufficient_role`.
//!
//!   `GetSession` and `ListSessions` report each session's admin
//!   window from the domain's window state, with the service's window length
//!   ([`AuthServiceImpl::with_admin_window`]): open at the time of the read, with its purpose
//!   (unspecified for every purpose) and its closing time, `admin_window_at` plus the length;
//!   closed, with no purpose and no closing time, otherwise. A window whose stored purpose names
//!   no `ActionKind`, or names `ACTION_KIND_UNSPECIFIED`, holds no action under the window test,
//!   so it is reported closed.
//! - **Refresh and the broken-link transition.** [`AuthServiceImpl::user_token`] gives an
//!   interactive caller's user token, refreshing it on demand under the link's row lock when it
//!   is within [`REFRESH_MARGIN`] of its expiry, once across replicas, and re-checking the
//!   admitting organisation's membership. [`mark_link_broken`] is the only code that sets a link
//!   to `refresh_failed`; it serves a refused refresh, a secretless refresh whose client
//!   credentials GitHub refuses, and the write path's 401 to a write made with the user token
//!   ([`user_writes`](crate::user_writes)).
//!
//! The session check is in `auth_service/check.rs`, the served login providers and the token
//! login provider in `auth_service/providers.rs`, the reader of the installation document's
//! providers in `auth_service/settings_providers.rs` ([`SettingsProviders`]), the github login provider in
//! `auth_service/github.rs`, the oidc login provider and its issuer client in
//! `auth_service/oidc.rs` and `auth_service/oidc/issuer.rs`, the proxy login provider in
//! `auth_service/proxy.rs`, the device-login bookkeeping both
//! share in `auth_service/device.rs`, the GitHub link in `auth_service/links.rs`, its on-demand refresh
//! and the broken-link transition in `auth_service/link_refresh.rs`, the GitHub and OIDC fresh sign-ins in
//! `auth_service/fresh_sign_in.rs`, `GetAcceptedState` and `AcceptOwners` in
//! `auth_service/accepted.rs` ([`AcceptedStates`]), the RepoRole cache in
//! `auth_service/repo_roles.rs`, the membership hook, which ends the sessions an organisation
//! admitted on a removal and drops RepoRole entries, in `auth_service/membership.rs`
//! ([`MembershipChanges`]), and the HTTP edge's web sign-in flows in `auth_service/web.rs`
//! ([`web::WebSignIn`]).

mod accepted;
mod check;
mod device;
mod fresh_sign_in;
mod github;
mod link_refresh;
mod links;
mod membership;
mod oidc;
mod providers;
pub mod proxy;
pub mod repo_roles;
mod settings_providers;
pub mod web;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
/// The pool [`host_pool`] gives, named for the host commands that hold one.
pub use deadpool_postgres::Pool;
use mintswarm_config::ProviderSettings;
use mintswarm_domain::auth::{
    ClientKindName, DEFAULT_ADMIN_WINDOW, GitHubSessionFacts, HostConfirmation, Identity,
    LoginBinding, PreSessionPurpose, Session, TokenHash, absolute_expiry,
};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProviderId, SessionId};
use mintswarm_github::UserTokens;
use mintswarm_proto::auth::v1::auth_service_server::AuthService;
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptOwnersResponse, ActionKind, AdminWindow, BeginFreshSignInRequest,
    BeginFreshSignInResponse, BeginHostConfirmRequest, BeginHostConfirmResponse, BeginLinkRequest,
    BeginLinkResponse, BeginLoginRequest, BeginLoginResponse, ClientKind,
    CompleteFreshSignInRequest, CompleteFreshSignInResponse, CompleteLinkRequest,
    CompleteLinkResponse, CompleteLoginRequest, CompleteLoginResponse, DeviceChallenge,
    DevicePending, GetAcceptedStateRequest, GetAcceptedStateResponse, GetLinkRequest,
    GetLinkResponse, GetSessionRequest, GetSessionResponse, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LogoutRequest,
    LogoutResponse, PollDeviceLinkRequest, PollDeviceLinkResponse, PollDeviceLoginRequest,
    PollDeviceLoginResponse, PollFreshSignInRequest, PollFreshSignInResponse, RevokeSessionRequest,
    RevokeSessionResponse, SessionGrant, UnlinkRequest, UnlinkResponse,
    begin_fresh_sign_in_response, begin_link_response, poll_device_link_response,
    poll_device_login_response, poll_fresh_sign_in_response,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;
use ring::rand::{SecureRandom as _, SystemRandom};
use tonic::{Request, Response, Status};
use uuid::Uuid;

pub use accepted::{AcceptedReads, AcceptedStates, HEAD_READ_LIMIT};
pub use check::{Caller, Clock, LAST_SEEN_DEBOUNCE, Presented, Right, SessionCheck, system_clock};
pub use device::DevicePollError;
pub use github::{
    AdmittedLogin, DevicePollOutcome, DeviceStarted, DeviceTokens, GitHubLogin, GitHubProvider,
    GrantedLogin, GrantedPoll,
};
pub use link_refresh::{REFRESH_MARGIN, mark_link_broken};
pub use links::GitHubLinks;
pub use membership::{MembershipChanges, MembershipEffects};
pub use oidc::{
    ClientSecret, DeviceAnswer, DeviceGrant, Issuer, IssuerHttp, IssuerHttpError, Metadata,
    OidcLogin, OidcPoll, OidcProvider, SecretUnusable, loopback_uri, read_client_secret,
};
pub use providers::{
    Admission, AdmitError, LoginProviders, ProviderConflict, ServedProvider, TokenProvider,
};
use repo_roles::RepoRoleCache;
pub use settings_providers::{SettingsProviders, SettingsRead};

use crate::admin_window;
use crate::auth_store::{
    AuthStoreError, Consumed, Uniqueness, bindings, device_logins, host_confirmations, identities,
    pre_sessions, sessions,
};
use crate::ext::{AuthError, AuthProvider, PgTx, VerifiedSubject};
use check::{database_unavailable, store_status};
use fresh_sign_in::FreshProvider;

/// The plane's `AuthService`, over the plane's database and the served login providers.
#[derive(Clone)]
pub struct AuthServiceImpl {
    pool: Pool,
    providers: Arc<LoginProviders>,
    check: SessionCheck,
    clock: Clock,
    random: SystemRandom,
    links: Option<Arc<GitHubLinks>>,
    roles: Option<RepoRoleCache>,
    admin_window: Duration,
    accepted: Option<Arc<AcceptedStates>>,
}

impl std::fmt::Debug for AuthServiceImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthServiceImpl")
            .field("providers", &self.providers)
            .field("links", &self.links)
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
        Self::build(pool, settings, github, None, clock)
    }

    /// The service over `pool`, serving the providers of `settings` as [`Self::serving`] does,
    /// and the oidc ones too, reaching their issuers through `oidc`. An oidc provider that names
    /// a `client_secret` is served only when `oidc` holds its secret.
    pub fn serving_oidc(
        pool: Pool,
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        github: Option<GitHubLogin>,
        oidc: OidcLogin,
        clock: Clock,
    ) -> Self {
        Self::build(pool, settings, github, Some(&oidc), clock)
    }

    /// The service over `pool`, serving the providers of `settings` that `github` and `oidc`
    /// let it serve.
    fn build(
        pool: Pool,
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        github: Option<GitHubLogin>,
        oidc: Option<&OidcLogin>,
        clock: Clock,
    ) -> Self {
        let providers = Arc::new(LoginProviders::new(
            settings,
            &pool,
            &clock,
            github.as_ref(),
            oidc,
        ));
        Self {
            check: SessionCheck::new(pool.clone(), providers.clone(), clock.clone()),
            pool,
            providers,
            clock,
            random: SystemRandom::new(),
            links: None,
            roles: github.map(|github| github.roles),
            admin_window: DEFAULT_ADMIN_WINDOW,
            accepted: None,
        }
    }

    /// The service serving the GitHub link over `links`: a github login then creates or
    /// refreshes the link, and the link RPCs are served.
    #[must_use]
    pub fn with_links(mut self, links: GitHubLinks) -> Self {
        self.links = Some(Arc::new(links));
        self
    }

    /// The service with an admin window of `length`, `installation.admin_window`, in place of
    /// [`DEFAULT_ADMIN_WINDOW`]; `GetSession`, `ListSessions` and the availability loader read
    /// it.
    #[must_use]
    pub fn with_admin_window(mut self, length: Duration) -> Self {
        self.admin_window = length;
        self
    }

    /// The service serving `GetAcceptedState` and `AcceptOwners` over `accepted`.
    #[must_use]
    pub fn with_accepted_states(mut self, accepted: AcceptedStates) -> Self {
        self.accepted = Some(Arc::new(accepted));
        self
    }

    /// How long an admin window stays open.
    pub fn admin_window(&self) -> Duration {
        self.admin_window
    }

    /// The served login providers, shared with the session check and the HTTP edge, which the
    /// settings provider reader fills with the installation document's.
    pub fn login_providers(&self) -> Arc<LoginProviders> {
        self.providers.clone()
    }

    /// The session check the service's guarded RPCs call, for other services to share.
    pub fn session_check(&self) -> &SessionCheck {
        &self.check
    }

    /// The RepoRole cache the github login providers read, when the plane serves one.
    pub fn repo_roles(&self) -> Option<&RepoRoleCache> {
        self.roles.as_ref()
    }

    /// The served provider `id` and whether `client_kind` may log in through it: a `client_kind`
    /// of `web` or unspecified and an unknown provider are `INVALID_ARGUMENT`, and a proxy
    /// provider, which signs in only in a browser at the HTTP edge, is `PERMISSION_DENIED`.
    fn login_provider(&self, id: &str, client_kind: i32) -> Result<ServedProvider, Status> {
        client_kind_name(client_kind)?;
        let provider = self
            .providers
            .get(&ProviderId(id.to_owned()))
            .ok_or_else(|| Status::invalid_argument("the login provider is not known"))?;
        if matches!(provider, ServedProvider::Proxy(_)) {
            return Err(Status::permission_denied(
                "a proxy provider signs in only in a browser, at the HTTP edge",
            ));
        }
        Ok(provider)
    }

    /// Opens a session of `subject` with `provider` for `login`, finding or creating its login
    /// binding and identity, and gives its grant. With a device login's handle hash, it deletes
    /// that device login in the same transaction, and a device login already gone is
    /// `NOT_FOUND`. With a pre-session's key hash, it uses that device-fallback pre-session in
    /// the same transaction too, and one that is gone, used, expired or of another purpose is
    /// `NOT_FOUND`. With links served, a github login's token pair is kept in the identity's
    /// link in the same transaction, as the module docs say.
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
            tokens,
        } = login;
        let provider_id = provider.id().clone();
        let limits = self.providers.limits(&provider_id).unwrap_or_default();
        let token = mint_token(&self.random)
            .map_err(|_| Status::internal("no random session token could be made"))?;
        // What the link write keeps, while it is still tried.
        let mut linking = match (&self.links, &github, tokens) {
            (Some(links), Some(facts), Some(tokens)) => Some((links, facts, tokens)),
            _ => None,
        };
        // One retry, shared by a concurrent first login creating the binding first and a
        // concurrent first link; and one pass without the link after the link write failed.
        let mut retried = false;
        let mut passes = 0;
        loop {
            passes += 1;
            if passes > 3 {
                return Err(retry_spent());
            }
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
                Err(AuthStoreError::Conflict(Uniqueness::Binding)) => {
                    let _ = tx.rollback().await;
                    if retried {
                        return Err(retry_spent());
                    }
                    retried = true;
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
            if let Some((links, facts, tokens)) = linking {
                let written = links
                    .store_link(
                        &tx,
                        &identity.id,
                        facts.user.clone(),
                        &facts.login,
                        tokens,
                        now,
                    )
                    .await;
                match written {
                    Ok(links::LinkOutcome::Stored(_)) => {}
                    Ok(refusal) => {
                        // A link problem never keeps a person out of read-only use.
                        tracing::warn!(
                            identity = %identity.id.0,
                            refusal = ?refusal,
                            "a login's GitHub link is refused, and the session opens without it"
                        );
                    }
                    Err(error) if links::is_link_conflict(&error) => {
                        let _ = tx.rollback().await;
                        if retried {
                            return Err(retry_spent());
                        }
                        retried = true;
                        continue;
                    }
                    Err(error) => {
                        let _ = tx.rollback().await;
                        tracing::warn!(
                            identity = %identity.id.0,
                            error = %error,
                            "a login's GitHub link could not be written, and the session opens without it"
                        );
                        linking = None;
                        continue;
                    }
                }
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
                admin_window_opener: None,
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
    }
}

/// What a session is opened for: the login's client kind, host and verified subject, a github
/// session's admission facts, the device login's handle hash for a device-flow login, the
/// pre-session's key hash for the web device fallback, and a github login's token pair, which
/// the GitHub link keeps.
struct OpenedLogin<'a> {
    client_kind: ClientKindName,
    host: &'a str,
    subject: &'a VerifiedSubject,
    github: Option<GitHubSessionFacts>,
    device: Option<&'a TokenHash>,
    pre_session: Option<&'a TokenHash>,
    tokens: Option<&'a UserTokens>,
}

/// The `UNAVAILABLE` status of a login whose one retry was spent.
fn retry_spent() -> Status {
    Status::unavailable("the login binding or GitHub link changed during the login; try again")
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
        AuthError::BadRequest(message) => Status::invalid_argument(message.clone()),
    }
}

/// Whether `stored` and `given` are the same, in time that does not depend on where they
/// differ: both are hashed with SHA-256, and the XOR of the two digests is folded.
fn same(stored: &str, given: &str) -> bool {
    use sha2::Digest as _;
    let stored = sha2::Sha256::digest(stored.as_bytes());
    let given = sha2::Sha256::digest(given.as_bytes());
    stored
        .iter()
        .zip(given.iter())
        .fold(0_u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

/// The status of a device-flow poll's failure. An `UNAVAILABLE` after GitHub granted says that
/// a new login is needed.
fn poll_refused(error: &AuthError) -> Status {
    match error {
        AuthError::Unavailable(message) => Status::unavailable(message.clone()),
        other => login_refused(other),
    }
}

/// `session` as its owner sees it at `now`, `current` when it is the caller's own, with its
/// admin window of `length` as the module docs say.
fn proto_session(
    session: &Session,
    current: bool,
    length: Duration,
    now: SystemTime,
) -> mintswarm_proto::auth::v1::Session {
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
        admin_window: Some(proto_admin_window(session, length, now)),
    }
}

/// `session`'s admin window of `length` at `now`: open with its purpose and closing time while
/// the window is open and its purpose is every purpose or an `ActionKind` other than
/// unspecified, and closed otherwise.
fn proto_admin_window(session: &Session, length: Duration, now: SystemTime) -> AdminWindow {
    let state = session.admin_window();
    let purpose = match &state.purpose {
        None => Some(ActionKind::Unspecified),
        Some(purpose) => {
            ActionKind::from_str_name(&purpose.0).filter(|kind| *kind != ActionKind::Unspecified)
        }
    };
    match (purpose, state.closes_at(length)) {
        (Some(purpose), Some(closes_at)) if state.is_open(now, length) => AdminWindow {
            open: true,
            purpose: purpose as i32,
            closes_at: Some(prost_types::Timestamp::from(closes_at)),
        },
        _ => AdminWindow {
            open: false,
            purpose: ActionKind::Unspecified as i32,
            closes_at: None,
        },
    }
}

/// The `FAILED_PRECONDITION` status of a link RPC on a plane that serves no links.
fn links_not_served() -> Status {
    Status::failed_precondition("the plane does not serve GitHub links")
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
        let found = async {
            let device = device_logins::find(&tx, &hash).await?;
            let paired = pre_sessions::find(&tx, &hash).await?;
            Ok::<_, AuthStoreError>((device, paired))
        }
        .await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let (stored, paired) = found.map_err(|error| store_status(&error))?;
        let stored = stored.ok_or_else(device_not_found)?;
        // Only the HTTP edge's poll route completes a web device login, and only
        // `PollDeviceLink` a device link's: a handle paired with a pre-session opens no session.
        if stored.client_kind.0 == ClientKind::Web.as_str_name() || paired.is_some() {
            return Err(device_not_found());
        }
        let pending = || {
            Ok(Response::new(PollDeviceLoginResponse {
                result: Some(poll_device_login_response::Result::Pending(
                    DevicePending {},
                )),
            }))
        };
        let refused = |error: DevicePollError| match error {
            DevicePollError::NotFound => device_not_found(),
            DevicePollError::Login(error) => poll_refused(&error),
        };
        let provider = self
            .providers
            .get(&stored.provider)
            .ok_or_else(device_not_found)?;
        let (subject, facts, tokens, handle_hash) = match &provider {
            ServedProvider::GitHub(github) => match github.poll(&stored, &handle).await {
                Ok(DevicePollOutcome::Pending) => return pending(),
                Ok(DevicePollOutcome::Granted(granted)) => {
                    let GrantedPoll {
                        admitted,
                        tokens,
                        handle_hash,
                    } = *granted;
                    (
                        admitted.subject,
                        Some(admitted.facts),
                        Some(tokens),
                        handle_hash,
                    )
                }
                Err(error) => return Err(refused(error)),
            },
            ServedProvider::Oidc(oidc) => match oidc.poll(&stored, &handle).await {
                Ok(OidcPoll::Pending) => return pending(),
                Ok(OidcPoll::Granted {
                    subject,
                    handle_hash,
                }) => (subject, None, None, handle_hash),
                Err(error) => return Err(refused(error)),
            },
            ServedProvider::Token(_) | ServedProvider::Proxy(_) => return Err(device_not_found()),
        };
        let opened = self
            .open_session(
                &provider,
                OpenedLogin {
                    client_kind: stored.client_kind.clone(),
                    host: stored.host.as_deref().unwrap_or_default(),
                    subject: &subject,
                    github: facts,
                    device: Some(&handle_hash),
                    pre_session: None,
                    tokens: tokens.as_ref(),
                },
            )
            .await;
        drop(tokens);
        if opened.is_err() {
            // The issuer has spent the device code, so the device login goes whatever happened.
            match &provider {
                ServedProvider::GitHub(github) => github.forget_device_login(&handle_hash).await,
                ServedProvider::Oidc(oidc) => oidc.forget_device_login(&handle_hash).await,
                ServedProvider::Token(_) | ServedProvider::Proxy(_) => {}
            }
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
                &provider,
                OpenedLogin {
                    client_kind: client_kind_name(request.client_kind)?,
                    host: &request.host,
                    subject: &subject,
                    github: None,
                    device: None,
                    pre_session: None,
                    tokens: None,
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
        let now = (self.clock)();
        Ok(Response::new(GetSessionResponse {
            session: Some(proto_session(&caller.session, true, self.admin_window, now)),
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
            .map(|session| {
                proto_session(
                    session,
                    session.id == caller.session.id,
                    self.admin_window,
                    now,
                )
            })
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
        let caller = self.check.authenticate(request.metadata()).await?;
        if !caller.session.interactive {
            return Err(Status::permission_denied(
                "a non-interactive session cannot link a GitHub account",
            ));
        }
        let request = request.into_inner();
        client_kind_name(request.client_kind)?;
        let client_kind = ClientKind::try_from(request.client_kind)
            .map_err(|_| Status::invalid_argument("the client kind must be cli or console_mcp"))?;
        if self.links.is_none() {
            return Err(links_not_served());
        }
        let github = self.link_provider(&caller.session.provider)?;
        let now = (self.clock)();
        let handle = mint_token(&self.random)
            .map_err(|_| Status::internal("no random handle could be made"))?;
        let pre_session = mintswarm_domain::auth::PreSession {
            cookie_hash: TokenHash::of(handle.as_bytes()),
            provider: github.id().clone(),
            purpose: PreSessionPurpose::Link,
            state: None,
            pkce_verifier: None,
            nonce: None,
            return_to: None,
            session: Some(caller.session.id.clone()),
            created_at: now,
            used_at: None,
            redirect_uri: None,
        };
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let stored = async {
            pre_sessions::delete_expired(&tx, now).await?;
            pre_sessions::insert(&tx, &pre_session).await
        }
        .await;
        if let Err(error) = stored {
            let _ = tx.rollback().await;
            return Err(store_status(&error));
        }
        tx.commit().await.map_err(|_| database_unavailable())?;
        let host = Some(request.host).filter(|host| !host.is_empty());
        let started = github
            .begin_link_device(&handle, client_kind, host)
            .await
            .map_err(|error| login_refused(&error))?;
        Ok(Response::new(BeginLinkResponse {
            start: Some(begin_link_response::Start::Device(DeviceChallenge {
                user_code: started.user_code,
                verification_url: started.verification_uri,
                interval: Some(
                    prost_types::Duration::try_from(started.interval).unwrap_or_default(),
                ),
                expires_at: Some(prost_types::Timestamp::from(started.expires_at)),
                handle: Some(Secret { value: handle }),
                description: String::new(),
            })),
        }))
    }

    async fn poll_device_link(
        &self,
        request: Request<PollDeviceLinkRequest>,
    ) -> Result<Response<PollDeviceLinkResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let handle = request
            .into_inner()
            .handle
            .map(|handle| handle.value)
            .unwrap_or_default();
        if handle.is_empty() {
            return Err(device_not_found());
        }
        let Some(links) = &self.links else {
            return Err(links_not_served());
        };
        let hash = TokenHash::of(handle.as_bytes());
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let found = async {
            let paired = pre_sessions::find(&tx, &hash).await?;
            let device = device_logins::find(&tx, &hash).await?;
            Ok::<_, AuthStoreError>((paired, device))
        }
        .await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let (paired, device) = found.map_err(|error| store_status(&error))?;
        let (Some(paired), Some(device)) = (paired, device) else {
            return Err(device_not_found());
        };
        if paired.purpose != PreSessionPurpose::Link
            || paired.check(now).is_err()
            || paired.session.as_ref() != Some(&caller.session.id)
            || paired.state.is_some()
            || device.provider != paired.provider
        {
            return Err(device_not_found());
        }
        let Some(ServedProvider::GitHub(github)) = self.providers.get(&device.provider) else {
            return Err(device_not_found());
        };
        let (tokens, handle_hash) = match github.poll_tokens(&device, &handle).await {
            Ok(DeviceTokens::Pending) => {
                return Ok(Response::new(PollDeviceLinkResponse {
                    result: Some(poll_device_link_response::Result::Pending(DevicePending {})),
                }));
            }
            Ok(DeviceTokens::Granted {
                tokens,
                handle_hash,
            }) => (tokens, handle_hash),
            Err(DevicePollError::NotFound) => return Err(device_not_found()),
            Err(DevicePollError::Login(error)) => return Err(poll_refused(&error)),
        };
        let linked = self
            .link_granted(
                links,
                &github,
                &caller.identity.id,
                &hash,
                &handle_hash,
                &tokens,
            )
            .await;
        drop(tokens);
        match linked {
            Ok(link) => Ok(Response::new(PollDeviceLinkResponse {
                result: Some(poll_device_link_response::Result::Link(link)),
            })),
            Err(status) => {
                // GitHub has spent the device code, so the device login and its pre-session go
                // whatever happened.
                self.forget_link_flow(&hash, &handle_hash).await;
                Err(status)
            }
        }
    }

    async fn complete_link(
        &self,
        request: Request<CompleteLinkRequest>,
    ) -> Result<Response<CompleteLinkResponse>, Status> {
        self.check.authenticate(request.metadata()).await?;
        Err(Status::failed_precondition(
            "a link completes by device flow or through the HTTP edge, not with a loopback redirect",
        ))
    }

    async fn unlink(
        &self,
        request: Request<UnlinkRequest>,
    ) -> Result<Response<UnlinkResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let Some(links) = &self.links else {
            return Err(links_not_served());
        };
        links
            .unlink(&self.pool, &caller.identity.id, (self.clock)())
            .await?;
        Ok(Response::new(UnlinkResponse {}))
    }

    async fn get_link(
        &self,
        request: Request<GetLinkRequest>,
    ) -> Result<Response<GetLinkResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let link = match &self.links {
            Some(links) => links.get_link(&self.pool, &caller.identity.id).await?,
            None => None,
        };
        Ok(Response::new(GetLinkResponse { link }))
    }

    async fn begin_fresh_sign_in(
        &self,
        request: Request<BeginFreshSignInRequest>,
    ) -> Result<Response<BeginFreshSignInResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let request = request.into_inner();
        let provider = ProviderId(request.provider);
        let fresh = self
            .fresh_provider(&caller, &provider)
            .await
            .map_err(|refusal| refusal.status())?;
        // A device login is the calling session's own client kind and host.
        let client_kind =
            ClientKind::from_str_name(&caller.session.client_kind.0).unwrap_or(ClientKind::Cli);
        let github = match fresh {
            FreshProvider::GitHub(github) => github,
            FreshProvider::Oidc(oidc) => {
                let metadata = oidc
                    .issuer()
                    .metadata()
                    .await
                    .map_err(|error| login_refused(&error))?;
                let start = if metadata.device_authorization_endpoint.is_some() {
                    let handle = self.fresh_pre_session(oidc.id(), &caller).await?;
                    let challenge = oidc
                        .begin_fresh_device(&handle, client_kind, caller.session.host.clone())
                        .await
                        .map_err(|error| login_refused(&error))?;
                    begin_fresh_sign_in_response::Start::Device(challenge)
                } else {
                    let redirect = oidc
                        .begin_fresh_loopback(&caller.session.id, &request.loopback_redirect_uri)
                        .await
                        .map_err(|error| login_refused(&error))?;
                    begin_fresh_sign_in_response::Start::Redirect(redirect)
                };
                return Ok(Response::new(BeginFreshSignInResponse {
                    start: Some(start),
                }));
            }
        };
        let handle = self.fresh_pre_session(github.id(), &caller).await?;
        let started = github
            .begin_link_device(&handle, client_kind, caller.session.host.clone())
            .await
            .map_err(|error| login_refused(&error))?;
        Ok(Response::new(BeginFreshSignInResponse {
            start: Some(begin_fresh_sign_in_response::Start::Device(
                DeviceChallenge {
                    user_code: started.user_code,
                    verification_url: started.verification_uri,
                    interval: Some(
                        prost_types::Duration::try_from(started.interval).unwrap_or_default(),
                    ),
                    expires_at: Some(prost_types::Timestamp::from(started.expires_at)),
                    handle: Some(Secret { value: handle }),
                    description: String::new(),
                },
            )),
        }))
    }

    async fn poll_fresh_sign_in(
        &self,
        request: Request<PollFreshSignInRequest>,
    ) -> Result<Response<PollFreshSignInResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let handle = request
            .into_inner()
            .handle
            .map(|handle| handle.value)
            .unwrap_or_default();
        if handle.is_empty() {
            return Err(device_not_found());
        }
        let hash = TokenHash::of(handle.as_bytes());
        let now = (self.clock)();
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let found = async {
            let paired = pre_sessions::find(&tx, &hash).await?;
            let device = device_logins::find(&tx, &hash).await?;
            Ok::<_, AuthStoreError>((paired, device))
        }
        .await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let (paired, device) = found.map_err(|error| store_status(&error))?;
        let (Some(paired), Some(device)) = (paired, device) else {
            return Err(device_not_found());
        };
        if paired.purpose != PreSessionPurpose::FreshSignIn
            || paired.check(now).is_err()
            || paired.session.as_ref() != Some(&caller.session.id)
            || paired.state.is_some()
            || device.provider != paired.provider
        {
            return Err(device_not_found());
        }
        let github = match self.providers.get(&device.provider) {
            Some(ServedProvider::GitHub(github)) => github,
            Some(ServedProvider::Oidc(oidc)) => {
                return self
                    .poll_oidc_fresh(&oidc, &caller, &paired, &device, &handle)
                    .await;
            }
            _ => return Err(device_not_found()),
        };
        let (tokens, handle_hash) = match github.poll_tokens(&device, &handle).await {
            Ok(DeviceTokens::Pending) => {
                return Ok(Response::new(PollFreshSignInResponse {
                    result: Some(poll_fresh_sign_in_response::Result::Pending(
                        DevicePending {},
                    )),
                }));
            }
            Ok(DeviceTokens::Granted {
                tokens,
                handle_hash,
            }) => (tokens, handle_hash),
            Err(DevicePollError::NotFound) => return Err(device_not_found()),
            Err(DevicePollError::Login(error)) => return Err(poll_refused(&error)),
        };
        let opened = self
            .fresh_granted(
                &github,
                self.links.as_deref(),
                &caller.session.id,
                Some((&hash, &handle_hash)),
                &tokens,
            )
            .await;
        drop(tokens);
        match opened {
            Ok(session) => {
                let now = (self.clock)();
                Ok(Response::new(PollFreshSignInResponse {
                    result: Some(poll_fresh_sign_in_response::Result::Session(proto_session(
                        &session,
                        true,
                        self.admin_window,
                        now,
                    ))),
                }))
            }
            Err(refusal) => {
                // GitHub has spent the device code, so the device login and its pre-session go
                // whatever happened.
                self.forget_link_flow(&hash, &handle_hash).await;
                Err(refusal.status())
            }
        }
    }

    async fn complete_fresh_sign_in(
        &self,
        request: Request<CompleteFreshSignInRequest>,
    ) -> Result<Response<CompleteFreshSignInResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let request = request.into_inner();
        let provider = ProviderId(request.provider);
        let oidc = match self
            .fresh_provider(&caller, &provider)
            .await
            .map_err(|refusal| refusal.status())?
        {
            FreshProvider::GitHub(_) => {
                return Err(Status::failed_precondition(
                    "a GitHub fresh sign-in completes by device flow or through the HTTP edge, \
                     not with a loopback redirect",
                ));
            }
            FreshProvider::Oidc(oidc) => oidc,
        };
        let redirect = request.redirect.unwrap_or_default();
        let code = redirect
            .code
            .as_ref()
            .map(|code| code.value.as_str())
            .unwrap_or_default();
        let (claims, created_at) = oidc
            .take_fresh_loopback(&caller.session.id, code, &redirect.state)
            .await
            .map_err(|error| match error {
                AuthError::WrongCredentials => {
                    Status::permission_denied("the fresh sign-in's credentials are not valid")
                }
                other => login_refused(&other),
            })?;
        let session = self
            .oidc_granted(&oidc, &caller.session.id, created_at, None, &claims)
            .await
            .map_err(|refusal| refusal.status())?;
        let now = (self.clock)();
        Ok(Response::new(CompleteFreshSignInResponse {
            session: Some(proto_session(&session, true, self.admin_window, now)),
        }))
    }

    async fn begin_host_confirm(
        &self,
        request: Request<BeginHostConfirmRequest>,
    ) -> Result<Response<BeginHostConfirmResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let kind = ActionKind::try_from(request.into_inner().purpose)
            .ok()
            .filter(|kind| admin_window::is_plane_administration(*kind))
            .ok_or_else(|| {
                Status::invalid_argument(
                    "the purpose must be a plane administration action; GitHub admin actions \
                     need a fresh GitHub sign-in",
                )
            })?;
        let code = mint_token(&self.random)
            .map_err(|_| Status::internal("no random code could be made"))?;
        let created_at = (self.clock)();
        let confirmation = HostConfirmation {
            code_hash: TokenHash::of(code.as_bytes()),
            session: caller.session.id.clone(),
            purpose: admin_window::purpose(kind),
            created_at,
            expires_at: HostConfirmation::expiry_for(created_at),
            used_at: None,
        };
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        if let Err(error) = host_confirmations::insert(&tx, &confirmation).await {
            let _ = tx.rollback().await;
            return Err(store_status(&error));
        }
        tx.commit().await.map_err(|_| database_unavailable())?;
        Ok(Response::new(BeginHostConfirmResponse {
            code,
            expires_at: Some(prost_types::Timestamp::from(confirmation.expires_at)),
        }))
    }

    async fn get_accepted_state(
        &self,
        request: Request<GetAcceptedStateRequest>,
    ) -> Result<Response<GetAcceptedStateResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let request = request.into_inner();
        let Some(accepted) = &self.accepted else {
            accepted::check_repository(&request.repository)?;
            return Err(accepted::not_served());
        };
        let now = (self.clock)();
        accepted
            .get(&caller, request, self.providers.conflict(), now)
            .await
            .map(Response::new)
    }

    async fn accept_owners(
        &self,
        request: Request<AcceptOwnersRequest>,
    ) -> Result<Response<AcceptOwnersResponse>, Status> {
        let caller = self.check.authenticate(request.metadata()).await?;
        let request = request.into_inner();
        let Some(accepted) = &self.accepted else {
            accepted::check_request(&request)?;
            return Err(accepted::refused(
                mintswarm_proto::auth::v1::AvailabilityReason::InsufficientRole,
            ));
        };
        accepted
            .accept(&caller, request, &self.clock)
            .await
            .map(Response::new)
    }
}

impl AuthServiceImpl {
    /// The github provider a session of `provider` links through: that provider when it is a
    /// served github one, or else the single github provider of the server config, whatever
    /// github providers the installation document adds.
    fn link_provider(&self, provider: &ProviderId) -> Result<GitHubProvider, Status> {
        if let Some(ServedProvider::GitHub(github)) = self.providers.get(provider) {
            return Ok(github);
        }
        let mut served = self.providers.file_github().into_iter();
        match (served.next(), served.next()) {
            (Some(github), None) => Ok(github),
            _ => Err(Status::failed_precondition(
                "no single github login provider is served to link through",
            )),
        }
    }

    /// Links `identity` with the granted `tokens` of the device link whose pre-session key hash
    /// is `hash` and device login handle hash `handle_hash`: `GET /user` outside any
    /// transaction, then one transaction that uses the pre-session, deletes the device login and
    /// writes the link, run once more after a link conflict.
    async fn link_granted(
        &self,
        links: &GitHubLinks,
        github: &GitHubProvider,
        identity: &IdentityId,
        hash: &TokenHash,
        handle_hash: &TokenHash,
        tokens: &UserTokens,
    ) -> Result<mintswarm_proto::auth::v1::Link, Status> {
        let after_grant = || {
            Status::unavailable(
                "GitHub could not be read after the link was granted; begin a new link",
            )
        };
        let user = github
            .login()
            .users
            .user(tokens.access())
            .await
            .map_err(|_| after_grant())?;
        let user_id = i64::try_from(user.id).map_err(|_| after_grant())?;
        for attempt in 0..2 {
            let now = (self.clock)();
            let tx = PgTx::begin(&self.pool)
                .await
                .map_err(|_| database_unavailable())?;
            let used = async {
                let taken = match pre_sessions::consume(&tx, hash, now).await? {
                    Consumed::Taken(taken) => taken.purpose == PreSessionPurpose::Link,
                    Consumed::Refused(_) | Consumed::Missing => false,
                };
                Ok::<_, AuthStoreError>(
                    taken && device_logins::consume(&tx, handle_hash).await?.is_some(),
                )
            }
            .await;
            match used {
                Ok(true) => {}
                Ok(false) => {
                    let _ = tx.rollback().await;
                    return Err(device_not_found());
                }
                Err(error) => {
                    let _ = tx.rollback().await;
                    return Err(store_status(&error));
                }
            }
            let written = links
                .store_link(
                    &tx,
                    identity,
                    GitHubUserId(user_id),
                    &user.login.0,
                    tokens,
                    now,
                )
                .await;
            match written {
                Ok(links::LinkOutcome::Stored(link)) => {
                    tx.commit().await.map_err(|_| database_unavailable())?;
                    return Ok(links::proto_link(&link));
                }
                Ok(refusal) => {
                    let _ = tx.rollback().await;
                    return Err(links::link_status(Ok(&refusal)));
                }
                Err(error) if links::is_link_conflict(&error) && attempt == 0 => {
                    let _ = tx.rollback().await;
                }
                Err(error) => {
                    let _ = tx.rollback().await;
                    return Err(links::link_status(Err(&error)));
                }
            }
        }
        Err(links::link_changed())
    }

    /// Sweeps the used and expired pre-sessions and stores a pre-session of purpose
    /// `fresh_sign_in` for `provider`, bound to `caller`'s session and keyed by the hash of a
    /// fresh handle, which it gives.
    async fn fresh_pre_session(
        &self,
        provider: &ProviderId,
        caller: &Caller,
    ) -> Result<String, Status> {
        let now = (self.clock)();
        let handle = mint_token(&self.random)
            .map_err(|_| Status::internal("no random handle could be made"))?;
        let pre_session = mintswarm_domain::auth::PreSession {
            cookie_hash: TokenHash::of(handle.as_bytes()),
            provider: provider.clone(),
            purpose: PreSessionPurpose::FreshSignIn,
            state: None,
            pkce_verifier: None,
            nonce: None,
            return_to: None,
            session: Some(caller.session.id.clone()),
            created_at: now,
            used_at: None,
            redirect_uri: None,
        };
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let stored = async {
            pre_sessions::delete_expired(&tx, now).await?;
            pre_sessions::insert(&tx, &pre_session).await
        }
        .await;
        if let Err(error) = stored {
            let _ = tx.rollback().await;
            return Err(store_status(&error));
        }
        tx.commit().await.map_err(|_| database_unavailable())?;
        Ok(handle)
    }

    /// Polls the device fresh sign-in of `handle` through `caller`'s own `oidc` provider, its
    /// pre-session `paired` and device login `device` already checked: pending while the
    /// issuer is, and once it grants, the OIDC core with the pre-session's creation time. A
    /// refusal after the grant deletes the device login and the pre-session.
    async fn poll_oidc_fresh(
        &self,
        oidc: &OidcProvider,
        caller: &Caller,
        paired: &mintswarm_domain::auth::PreSession,
        device: &device_logins::DeviceLogin,
        handle: &str,
    ) -> Result<Response<PollFreshSignInResponse>, Status> {
        let hash = TokenHash::of(handle.as_bytes());
        let (claims, handle_hash) = match oidc.poll_claims(device, handle).await {
            Ok(oidc::OidcClaimsPoll::Pending) => {
                return Ok(Response::new(PollFreshSignInResponse {
                    result: Some(poll_fresh_sign_in_response::Result::Pending(
                        DevicePending {},
                    )),
                }));
            }
            Ok(oidc::OidcClaimsPoll::Granted {
                claims,
                handle_hash,
            }) => (claims, handle_hash),
            Err(DevicePollError::NotFound) => return Err(device_not_found()),
            Err(DevicePollError::Login(error)) => return Err(poll_refused(&error)),
        };
        let opened = self
            .oidc_granted(
                oidc,
                &caller.session.id,
                paired.created_at,
                Some((&hash, &handle_hash)),
                &claims,
            )
            .await;
        match opened {
            Ok(session) => {
                let now = (self.clock)();
                Ok(Response::new(PollFreshSignInResponse {
                    result: Some(poll_fresh_sign_in_response::Result::Session(proto_session(
                        &session,
                        true,
                        self.admin_window,
                        now,
                    ))),
                }))
            }
            Err(refusal) => {
                // The issuer has spent the device code, so the device login and its pre-session
                // go whatever happened.
                self.forget_link_flow(&hash, &handle_hash).await;
                Err(refusal.status())
            }
        }
    }

    /// Deletes the device login of `handle_hash` and the pre-session of `hash`, as far as the
    /// database allows: what stays is swept once expired.
    async fn forget_link_flow(&self, hash: &TokenHash, handle_hash: &TokenHash) {
        let warn = |error: &dyn std::fmt::Display| {
            tracing::warn!(
                error = %error,
                "a device link's device login and pre-session could not be deleted; the sweep \
                 deletes them once expired"
            );
        };
        let tx = match PgTx::begin(&self.pool).await {
            Ok(tx) => tx,
            Err(error) => return warn(&error),
        };
        let forgotten = async {
            device_logins::delete(&tx, handle_hash).await?;
            pre_sessions::delete(&tx, hash).await
        }
        .await;
        match forgotten {
            Ok(_) => {
                if let Err(error) = tx.commit().await {
                    warn(&error);
                }
            }
            Err(error) => {
                warn(&error);
                // The transaction has already failed: a failed rollback closes the connection.
                let _ = tx.rollback().await;
            }
        }
    }
}
