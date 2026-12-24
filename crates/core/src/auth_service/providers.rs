//! The login providers the plane serves, built from the settings' `providers`, and the token
//! login provider, which admits the static login tokens of `login_tokens`.
//!
//! The login provider trait, [`AuthProvider`], cannot be a `dyn` object, so the served providers
//! are the cases of [`ServedProvider`]. Only token-kind entries are served yet; a provider of
//! another kind is left out, so it is not listed and a login with it is an unknown provider.
//! Per-request admission, [`LoginProviders::admit`], is a method of the served set rather than of
//! the trait.

use std::collections::BTreeMap;
use std::fmt;

use deadpool_postgres::Pool;
use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_domain::auth::{LoginTokenRefusal, Session, SessionLimits, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, CompleteLoginRequest, CredentialsExpected, Provider, begin_login_response,
};

use super::check::Clock;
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
}

impl ServedProvider {
    /// Whether the provider takes `credentials` with `CompleteLogin`.
    pub fn takes(&self, credentials: &Credentials) -> bool {
        match self {
            Self::Token(_) => matches!(credentials, Credentials::Token(_)),
        }
    }

    /// Whether the sessions the provider opens are interactive: false for a token provider.
    pub fn interactive(&self) -> bool {
        match self {
            Self::Token(_) => false,
        }
    }
}

impl AuthProvider for ServedProvider {
    fn id(&self) -> &ProviderId {
        match self {
            Self::Token(provider) => provider.id(),
        }
    }

    async fn begin(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        match self {
            Self::Token(provider) => provider.begin(request).await,
        }
    }

    async fn complete(&self, request: &CompleteLoginRequest) -> Result<VerifiedSubject, AuthError> {
        match self {
            Self::Token(provider) => provider.complete(request).await,
        }
    }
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
    /// `pool` and judging time by `clock`. Entries of another kind are left out.
    pub fn new(
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        pool: &Pool,
        clock: &Clock,
    ) -> Self {
        let served = settings
            .iter()
            .filter_map(|(id, entry)| match entry.kind {
                ProviderKind::Token => Some((
                    id.clone(),
                    Entry {
                        provider: ServedProvider::Token(TokenProvider::new(
                            id.clone(),
                            pool.clone(),
                            clock.clone(),
                        )),
                        limits: entry.session_limits,
                    },
                )),
                ProviderKind::GitHub(_) => None,
            })
            .collect();
        Self { served }
    }

    /// The served providers, by id; the display name is the id.
    pub fn list(&self) -> Vec<Provider> {
        self.served
            .keys()
            .map(|id| Provider {
                id: id.0.clone(),
                display_name: id.0.clone(),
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

    /// Whether `session`'s provider still admits it at `now`, read in `tx`. For a token provider
    /// the static login token its identity is bound to must still exist and admit it
    /// ([`LoginToken::admits`](mintswarm_domain::auth::LoginToken::admits)).
    ///
    /// # Errors
    ///
    /// The [`AdmitError`] that refuses it, or [`AdmitError::Store`] when the read fails.
    pub async fn admit(
        &self,
        tx: &PgTx,
        session: &Session,
        now: std::time::SystemTime,
    ) -> Result<(), AdmitError> {
        match self.get(&session.provider) {
            None => Err(AdmitError::NotServed),
            Some(ServedProvider::Token(_)) => {
                let token = login_tokens::for_identity(tx, &session.provider, &session.identity)
                    .await
                    .map_err(AdmitError::Store)?
                    .ok_or(AdmitError::NoToken)?;
                token
                    .admits(session.created_at, now)
                    .map_err(AdmitError::Token)
            }
        }
    }
}
