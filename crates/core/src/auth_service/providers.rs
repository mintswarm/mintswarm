//! The login providers the plane serves, built from the settings' `providers`, and the token
//! login provider, which admits the static login tokens of `login_tokens`.
//!
//! The login provider trait, [`AuthProvider`], cannot be a `dyn` object, so the served providers
//! are the cases of [`ServedProvider`]. Token, github and oidc entries are served, the github ones
//! only when the plane has a [`GitHubLogin`] to read GitHub with, and the oidc ones only when it
//! has an [`OidcLogin`] holding the client secret each names; an entry left out is not listed,
//! and a login with it is an unknown provider.
//!
//! Per-request admission is a method of the served set rather than of the trait, in two parts.
//! [`LoginProviders::admit`] is the database part, run in the session check's transaction: a
//! token session's static login token must still admit it, and a github session is admitted by
//! its organisation or its login still being listed, or by a fresh cached role that meets the
//! provider's `role`. When only a role read could admit it, it asks for one, and
//! [`LoginProviders::admit_remote`] reads the role after that transaction has ended. An oidc
//! session is admitted while its provider is served: its claim rule admitted it at login, and
//! the plane holds no issuer token to ask again.

use std::collections::BTreeMap;
use std::fmt;

use deadpool_postgres::Pool;
use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_domain::auth::{LoginTokenRefusal, Session, SessionLimits, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, CompleteLoginRequest, CredentialsExpected, Provider,
    ProviderKind as WireKind, begin_login_response,
};

use super::check::Clock;
use super::github::{GitHubLogin, GitHubProvider, listed};
use super::oidc::{OidcLogin, OidcProvider};
use super::repo_roles::{RefreshError, meets};
use crate::auth_store::{AuthStoreError, login_tokens};
use crate::ext::{AuthError, AuthProvider, PgTx, VerifiedSubject};

/// The message of a login the plane's database could not serve; it names no credential.
const DATABASE_FAILED: &str = "the plane's database failed";

/// The token login provider: it expects a static login token with `CompleteLogin`, and verifies
/// it by its SHA-256 against `login_tokens`. A token that is unknown, revoked or expired is
/// [`AuthError::WrongCredentials`]; the subject it verifies is the token's name, with the token's
/// expiry.
#[derive(Clone)]
pub struct TokenProvider {
    id: ProviderId,
    pool: Pool,
    clock: Clock,
}

impl fmt::Debug for TokenProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenProvider")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl TokenProvider {
    /// The token provider `id`, reading `login_tokens` on `pool` and judging expiry by `clock`.
    pub fn new(id: ProviderId, pool: Pool, clock: Clock) -> Self {
        Self { id, pool, clock }
    }

    /// The token of `value`, if it is stored for this provider and admits a login at `now`.
    async fn verify(&self, value: &str) -> Result<VerifiedSubject, AuthError> {
        if value.is_empty() {
            return Err(AuthError::WrongCredentials);
        }
        let hash = TokenHash::of(value.as_bytes());
        let unavailable = |_| AuthError::Unavailable(DATABASE_FAILED.to_owned());
        let tx = PgTx::begin(&self.pool).await.map_err(unavailable)?;
        let found = login_tokens::find_by_token_hash(&tx, &self.id, &hash).await;
        // A read-only transaction: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let token = found
            .map_err(|_| AuthError::Unavailable(DATABASE_FAILED.to_owned()))?
            .ok_or(AuthError::WrongCredentials)?;
        let now = (self.clock)();
        if token.revoked_at.is_some() || now >= token.expires_at {
            return Err(AuthError::WrongCredentials);
        }
        Ok(VerifiedSubject {
            subject: token.name.clone(),
            display_name: token.name,
            expires_at: Some(token.expires_at),
        })
    }
}

impl AuthProvider for TokenProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    async fn begin(
        &self,
        _request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        Ok(begin_login_response::Start::Credentials(
            CredentialsExpected {},
        ))
    }

    async fn complete(&self, request: &CompleteLoginRequest) -> Result<VerifiedSubject, AuthError> {
        match &request.credentials {
            Some(Credentials::Token(token)) => self.verify(&token.value).await,
            _ => Err(AuthError::Refused(
                "the token provider takes only a token".to_owned(),
            )),
        }
    }
}

/// A login provider the plane serves.
#[derive(Clone, Debug)]
pub enum ServedProvider {
    /// A token login provider.
    Token(TokenProvider),
    /// A github login provider.
    GitHub(GitHubProvider),
    /// An oidc login provider.
    Oidc(OidcProvider),
}

impl ServedProvider {
    /// Whether the provider takes `credentials` with `CompleteLogin`: a github provider takes
    /// none, since its logins complete by device flow, and an oidc provider a loopback
    /// redirect.
    pub fn takes(&self, credentials: &Credentials) -> bool {
        match self {
            Self::Token(_) => matches!(credentials, Credentials::Token(_)),
            Self::GitHub(_) => false,
            Self::Oidc(_) => matches!(credentials, Credentials::Redirect(_)),
        }
    }

    /// Whether the sessions the provider opens are interactive: false for a token provider, true
    /// for a github or an oidc one, whose person signs in at GitHub or at the issuer.
    pub fn interactive(&self) -> bool {
        match self {
            Self::Token(_) => false,
            Self::GitHub(_) | Self::Oidc(_) => true,
        }
    }

    /// The provider's kind, as `ListProviders` gives it.
    pub fn kind(&self) -> WireKind {
        match self {
            Self::Token(_) => WireKind::Token,
            Self::GitHub(_) => WireKind::Github,
            Self::Oidc(_) => WireKind::Oidc,
        }
    }
}

impl AuthProvider for ServedProvider {
    fn id(&self) -> &ProviderId {
        match self {
            Self::Token(provider) => provider.id(),
            Self::GitHub(provider) => provider.id(),
            Self::Oidc(provider) => provider.id(),
        }
    }

    async fn begin(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        match self {
            Self::Token(provider) => provider.begin(request).await,
            Self::GitHub(provider) => provider.begin(request).await,
            Self::Oidc(provider) => provider.begin(request).await,
        }
    }

    async fn complete(&self, request: &CompleteLoginRequest) -> Result<VerifiedSubject, AuthError> {
        match self {
            Self::Token(provider) => provider.complete(request).await,
            Self::GitHub(provider) => provider.complete(request).await,
            Self::Oidc(provider) => provider.complete(request).await,
        }
    }
}

/// What the database part of per-request admission found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The session is admitted.
    Admitted,
    /// Only a role read of the served repositories in `missing` could admit the session.
    NeedsRoleRead {
        /// The served repositories without a fresh cached role.
        missing: Vec<String>,
    },
}

/// Why a session's login provider no longer admits it.
#[derive(Debug, thiserror::Error)]
pub enum AdmitError {
    /// The session's provider is not served any more.
    #[error("the session's login provider is not served")]
    NotServed,
    /// The static login token the session's identity is bound to is gone.
    #[error("the session's login token is gone")]
    NoToken,
    /// The session's static login token refuses it.
    #[error("the session's login token refuses it")]
    Token(#[source] LoginTokenRefusal),
    /// No rule of the session's github provider admits it any more.
    #[error("the session's github provider no longer admits it")]
    NotAdmitted,
    /// Only a role read could admit the session, and it failed; the session is not ended.
    #[error("the session's role could not be read")]
    RoleUnavailable,
    /// The auth store failed.
    #[error("the auth store failed")]
    Store(#[source] AuthStoreError),
}

/// One served provider with the session limits its sessions are created with.
#[derive(Clone, Debug)]
struct Entry {
    provider: ServedProvider,
    limits: SessionLimits,
}

/// The login providers the plane serves, by id, each with its session limits.
#[derive(Clone, Debug, Default)]
pub struct LoginProviders {
    served: BTreeMap<ProviderId, Entry>,
}

impl LoginProviders {
    /// The served providers of `settings`: each token-kind entry, reading `login_tokens` on
    /// `pool`, each github entry when `github` is given, reading GitHub with it, and each oidc
    /// entry when `oidc` is given, reaching its issuer through it, all judging time by `clock`.
    /// Github entries are left out without `github`, oidc ones without `oidc`, and an oidc entry
    /// whose `client_secret` `oidc` does not hold.
    pub fn new(
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        pool: &Pool,
        clock: &Clock,
        github: Option<&GitHubLogin>,
        oidc: Option<&OidcLogin>,
    ) -> Self {
        let served = settings
            .iter()
            .filter_map(|(id, entry)| {
                let provider = match (&entry.kind, github) {
                    (ProviderKind::Token, _) => ServedProvider::Token(TokenProvider::new(
                        id.clone(),
                        pool.clone(),
                        clock.clone(),
                    )),
                    (ProviderKind::GitHub(admission), Some(login)) => {
                        ServedProvider::GitHub(GitHubProvider::new(
                            id.clone(),
                            admission.clone(),
                            login.clone(),
                            pool.clone(),
                            clock.clone(),
                        ))
                    }
                    (ProviderKind::Oidc(oidc_settings), _) => {
                        ServedProvider::Oidc(OidcProvider::new(
                            id.clone(),
                            oidc_settings,
                            oidc?,
                            pool.clone(),
                            clock.clone(),
                        )?)
                    }
                    (ProviderKind::GitHub(_), None) => return None,
                };
                Some((
                    id.clone(),
                    Entry {
                        provider,
                        limits: entry.session_limits,
                    },
                ))
            })
            .collect();
        Self { served }
    }

    /// The served providers, by id, each with its kind; the display name is the id.
    pub fn list(&self) -> Vec<Provider> {
        self.served
            .iter()
            .map(|(id, entry)| Provider {
                id: id.0.clone(),
                display_name: id.0.clone(),
                kind: entry.provider.kind() as i32,
            })
            .collect()
    }

    /// Whether no provider is served.
    pub fn is_empty(&self) -> bool {
        self.served.is_empty()
    }

    /// The served provider `id`, if there is one.
    pub fn get(&self, id: &ProviderId) -> Option<&ServedProvider> {
        self.served.get(id).map(|entry| &entry.provider)
    }

    /// The session limits of provider `id`, if it is served.
    pub fn limits(&self, id: &ProviderId) -> Option<SessionLimits> {
        self.served.get(id).map(|entry| entry.limits)
    }

    /// Whether provider `id` opens interactive sessions; `None` when it is not served.
    pub fn interactive(&self, id: &ProviderId) -> Option<bool> {
        self.get(id).map(ServedProvider::interactive)
    }

    /// Whether `session`'s provider still admits it at `now`, as far as the database tells,
    /// read in `tx`. For a token provider the static login token its identity is bound to must
    /// still exist and admit it
    /// ([`LoginToken::admits`](mintswarm_domain::auth::LoginToken::admits)). A github session is
    /// admitted while the organisation that admitted it is still listed, its login is still
    /// listed, ignoring ASCII case, or a fresh cached role meets the provider's `role`; when the
    /// provider has a `role` and some served repository has no fresh cached role, it needs a role
    /// read ([`Admission::NeedsRoleRead`]), and otherwise it is not admitted.
    ///
    /// # Errors
    ///
    /// The [`AdmitError`] that refuses it, or [`AdmitError::Store`] when the read fails.
    pub async fn admit(
        &self,
        tx: &PgTx,
        session: &Session,
        now: std::time::SystemTime,
    ) -> Result<Admission, AdmitError> {
        match self.get(&session.provider) {
            None => Err(AdmitError::NotServed),
            Some(ServedProvider::Token(_)) => {
                let token = login_tokens::for_identity(tx, &session.provider, &session.identity)
                    .await
                    .map_err(AdmitError::Store)?
                    .ok_or(AdmitError::NoToken)?;
                token
                    .admits(session.created_at, now)
                    .map_err(AdmitError::Token)?;
                Ok(Admission::Admitted)
            }
            // An oidc session is admitted at its login by the claim rule, and not again.
            Some(ServedProvider::Oidc(_)) => Ok(Admission::Admitted),
            Some(ServedProvider::GitHub(provider)) => {
                let facts = session.github.as_ref().ok_or(AdmitError::NotAdmitted)?;
                let admission = provider.admission();
                let by_organisation = facts
                    .organisation
                    .as_ref()
                    .is_some_and(|organisation| listed(&admission.organisations, organisation));
                if by_organisation || listed(&admission.logins, &facts.login) {
                    return Ok(Admission::Admitted);
                }
                let Some(threshold) = admission.role else {
                    return Err(AdmitError::NotAdmitted);
                };
                let roles = &provider.login().roles;
                let cached = roles
                    .cached(tx, &facts.user, now)
                    .await
                    .map_err(AdmitError::Store)?;
                if cached.iter().any(|(_, role)| meets(*role, threshold)) {
                    return Ok(Admission::Admitted);
                }
                let missing = roles.missing(&cached);
                if missing.is_empty() {
                    Err(AdmitError::NotAdmitted)
                } else {
                    Ok(Admission::NeedsRoleRead { missing })
                }
            }
        }
    }

    /// Whether a role read of `missing` admits `session`, after [`LoginProviders::admit`] asked
    /// for one: it reads outside any transaction, and stores what it read in the RepoRole cache.
    ///
    /// # Errors
    ///
    /// [`AdmitError::NotAdmitted`] when no role read meets the provider's `role`,
    /// [`AdmitError::RoleUnavailable`] when a read failed and none admits, and
    /// [`AdmitError::Store`] when the cache cannot be written.
    pub async fn admit_remote(
        &self,
        session: &Session,
        missing: &[String],
    ) -> Result<(), AdmitError> {
        let Some(ServedProvider::GitHub(provider)) = self.get(&session.provider) else {
            return Err(AdmitError::NotServed);
        };
        let facts = session.github.as_ref().ok_or(AdmitError::NotAdmitted)?;
        let threshold = provider.admission().role.ok_or(AdmitError::NotAdmitted)?;
        let login = mintswarm_domain::tracker::Login(facts.login.clone());
        match provider
            .login()
            .roles
            .refresh(&facts.user, &login, missing, threshold)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(AdmitError::NotAdmitted),
            Err(RefreshError::Read(_)) => Err(AdmitError::RoleUnavailable),
            Err(RefreshError::Store(error)) => Err(AdmitError::Store(error)),
        }
    }
}
