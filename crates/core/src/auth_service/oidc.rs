//! The oidc login provider (design #634, §6): a person signs in at an OpenID Connect issuer and
//! is admitted by the provider's claim rule. Its client of the issuer is in `oidc/issuer.rs`
//! ([`Issuer`]).
//!
//! - **Begin.** [`OidcProvider`]'s `begin` reads the issuer's metadata. When it names a
//!   `device_authorization_endpoint`, the provider starts the device grant and stores a device
//!   login, as the github provider does. Otherwise the client's `loopback_redirect_uri` must be
//!   `http://127.0.0.1:<port>/<path>` ([`loopback_uri`]), or the call is
//!   [`AuthError::BadRequest`]; the provider mints `state`, a PKCE verifier and a nonce, sweeps
//!   the used and expired pre-sessions and stores a `login` pre-session keyed by the SHA-256 of
//!   `state`, with that `redirect_uri`, in one transaction, and answers the authorise URL.
//! - **Begin a fresh sign-in.** The same two flows serve `BeginFreshSignIn` on a session of
//!   this provider, each asking the issuer for a new login (`prompt=login`, `max_age=0`).
//!   [`OidcProvider::begin_fresh_device`] starts the device grant and stores its device login
//!   under the hash of a handle the service pairs with a `fresh_sign_in` pre-session, as the
//!   github provider's device link does. [`OidcProvider::begin_fresh_loopback`] checks the
//!   `loopback_redirect_uri` as `begin` does and stores a `fresh_sign_in` pre-session bound to
//!   the calling session, keyed by the SHA-256 of `state`, with the verifier, the nonce and that
//!   `redirect_uri`, and answers the authorise URL.
//! - **Complete.** `complete` takes the loopback redirect's `code` and `state`. It uses the
//!   pre-session of the hash of `state`, which must be unused, unexpired, this provider's, a
//!   `login` one with a `redirect_uri`, and whose `state` matches in constant time; any refusal
//!   is [`AuthError::WrongCredentials`] and changes nothing. Once the pre-session is committed
//!   as used, the code is exchanged with the stored verifier and `redirect_uri`, the ID token is
//!   checked with the stored nonce, and the claim rule admits.
//! - **Complete a fresh sign-in.** [`OidcProvider::take_fresh_loopback`] runs the same steps on
//!   a `fresh_sign_in` pre-session of this provider bound to the calling session, so a login
//!   pre-session never completes a fresh sign-in, nor a fresh sign-in's a login. It gives the
//!   checked ID token's claims and the pre-session's creation time, and applies no claim rule:
//!   the fresh sign-in's core (`auth_service/fresh_sign_in.rs`) checks the claims.
//! - **Poll.** [`OidcProvider::poll`] polls the token endpoint's device-code grant at most once
//!   per call over the shared device-login bookkeeping, checks the ID token without a nonce, and
//!   applies the claim rule. [`OidcProvider::poll_claims`] is the same poll without the claim
//!   rule, giving the checked claims, for a device fresh sign-in.
//! - **The subject.** `<iss>#<sub>`, displayed as `name`, else `preferred_username`, else
//!   `email`, else `sub`. It has no expiry of its own, and no GitHub facts: an oidc login never
//!   writes a GitHub link.
//!
//! No error, `Debug` output or log carries a code, a verifier, a nonce, a device code, a handle,
//! a token or a client secret.

mod issuer;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::SystemTime;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use deadpool_postgres::Pool;
use mintswarm_config::{ClaimRule, OidcSettings};
use mintswarm_domain::auth::{ClientKindName, PreSession, PreSessionPurpose, SecretRef, TokenHash};
use mintswarm_domain::ids::{ProviderId, SessionId};
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, CompleteLoginRequest, DeviceChallenge, Redirect,
    begin_login_response,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub(crate) use issuer::LEEWAY;
pub use issuer::{
    ClientSecret, DeviceAnswer, DeviceGrant, Issuer, IssuerHttp, IssuerHttpError, Metadata,
};

use super::check::Clock;
use super::device::{DATABASE_FAILED, DeviceLogins, DevicePollError, request_description, unseal};
use super::{mint_token, same};
use crate::auth_store::device_logins::DeviceLogin;
use crate::auth_store::{Consumed, pre_sessions};
use crate::ext::{AuthError, AuthProvider, PgSecretStore, PgTx, SecretStore as _, VerifiedSubject};

/// The message of a failure after the issuer granted, when the device code is spent.
const AFTER_GRANT: &str =
    "the OpenID Connect issuer could not be read after the login was granted; begin a new login";
/// The message of a person who declined the authorisation.
const DECLINED: &str = "the person declined the authorisation";
/// The message of a person the claim rule does not admit.
const NOT_ADMITTED: &str = "the provider's claim rule does not admit the person";

/// Why a provider's client secret, an entry in the store of secrets, cannot be used.
#[derive(Debug, thiserror::Error)]
pub enum SecretUnusable {
    /// The store holds no entry of that name.
    #[error("its entry is missing")]
    Missing,
    /// The entry is empty.
    #[error("its entry is empty")]
    Empty,
    /// The entry's bytes are not UTF-8.
    #[error("it is not UTF-8")]
    NotText,
    /// The entry could not be read; the read's error, with its sources.
    #[error("{0}")]
    Unreadable(String),
}

/// The client secret held in the store of secrets `store` as `reference`, read on `pool` in
/// a read-only transaction. It reads whatever `reference` it is given: its callers bound it.
///
/// # Errors
///
/// [`SecretUnusable`] when the entry is missing, empty, not UTF-8 or unreadable.
pub async fn read_client_secret(
    store: &PgSecretStore,
    pool: &Pool,
    reference: &SecretRef,
) -> Result<ClientSecret, SecretUnusable> {
    let tx = PgTx::begin(pool)
        .await
        .map_err(|error| SecretUnusable::Unreadable(chain(&error)))?;
    let read = store.read(&tx, reference).await;
    // Read only: a failed rollback closes the connection, and nothing is lost.
    let _ = tx.rollback().await;
    let entry = read
        .map_err(|error| SecretUnusable::Unreadable(chain(&error)))?
        .ok_or(SecretUnusable::Missing)?;
    if entry.value.expose().is_empty() {
        return Err(SecretUnusable::Empty);
    }
    String::from_utf8(entry.value.expose().to_vec())
        .map(ClientSecret::new)
        .map_err(|_| SecretUnusable::NotText)
}

/// `error` with each of its sources, separated by `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}

/// What the oidc providers reach their issuers with: one HTTP client, and the client secret of
/// each provider that names one. `serve` builds it once for the server config's providers, and
/// the settings provider reader at each read for the installation document's.
#[derive(Clone, Debug)]
pub struct OidcLogin {
    http: IssuerHttp,
    secrets: BTreeMap<ProviderId, ClientSecret>,
}

impl OidcLogin {
    /// The oidc providers' issuers, reached with `http`, holding no client secret yet.
    #[must_use]
    pub fn new(http: IssuerHttp) -> Self {
        Self {
            http,
            secrets: BTreeMap::new(),
        }
    }

    /// Holds `secret` as provider `provider`'s client secret.
    #[must_use]
    pub fn with_secret(mut self, provider: ProviderId, secret: ClientSecret) -> Self {
        self.secrets.insert(provider, secret);
        self
    }
}

/// An oidc login provider: one `providers` entry of kind `oidc`.
#[derive(Clone)]
pub struct OidcProvider {
    id: ProviderId,
    issuer: Arc<Issuer>,
    pool: Pool,
    devices: DeviceLogins,
}

impl fmt::Debug for OidcProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcProvider")
            .field("id", &self.id)
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

/// What one poll of an oidc device login found.
#[derive(Debug)]
pub enum OidcPoll {
    /// The person has not authorised yet; poll again after the interval.
    Pending,
    /// The issuer granted and the claim rule admits: the caller opens the session and deletes
    /// the device login of `handle_hash` in the same transaction.
    Granted {
        /// The subject to bind.
        subject: VerifiedSubject,
        /// The device login's handle hash.
        handle_hash: TokenHash,
    },
}

/// What one poll of an oidc device login found, before any claim rule.
#[derive(Debug)]
pub(crate) enum OidcClaimsPoll {
    /// The person has not authorised yet; poll again after the interval.
    Pending,
    /// The issuer granted: the checked ID token's claims, and the device login's handle hash.
    Granted {
        /// The checked ID token's claims.
        claims: Map<String, Value>,
        /// The device login's handle hash.
        handle_hash: TokenHash,
    },
}

impl OidcProvider {
    /// The oidc provider `id` set by `settings`, reaching its issuer through `login`, keeping
    /// its flows on `pool` and reading time from `clock`. `None` when `settings` names a client
    /// secret that `login` does not hold.
    #[must_use]
    pub fn new(
        id: ProviderId,
        settings: &OidcSettings,
        login: &OidcLogin,
        pool: Pool,
        clock: Clock,
    ) -> Option<Self> {
        let secret = match &settings.client_secret {
            None => None,
            Some(_) => Some(login.secrets.get(&id)?.clone()),
        };
        Some(Self {
            issuer: Arc::new(Issuer::new(
                id.clone(),
                settings.clone(),
                secret,
                login.http.clone(),
            )),
            id,
            devices: DeviceLogins::new(pool.clone(), clock),
            pool,
        })
    }

    /// The provider's issuer.
    #[must_use]
    pub fn issuer(&self) -> &Issuer {
        &self.issuer
    }

    /// The provider's claim rule.
    #[must_use]
    pub fn claim_rule(&self) -> &ClaimRule {
        &self.issuer.settings().admission
    }

    /// The time now, by the provider's clock.
    pub(super) fn now(&self) -> SystemTime {
        self.devices.now()
    }

    /// A fresh random value of 256 bits, as base64url.
    pub(super) fn mint(&self) -> Result<String, AuthError> {
        mint_token(self.devices.random())
            .map_err(|_| AuthError::Unavailable("no random value could be made".to_owned()))
    }

    /// Starts the device grant for `request` and stores its device login.
    async fn begin_device(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        let client_kind = ClientKind::try_from(request.client_kind)
            .ok()
            .filter(|kind| matches!(kind, ClientKind::Cli | ClientKind::ConsoleMcp))
            .ok_or_else(|| {
                AuthError::Refused("the device grant serves cli and console_mcp only".to_owned())
            })?;
        let handle = self.mint()?;
        let host = Some(request.host.clone()).filter(|host| !host.is_empty());
        let challenge = self
            .start_device_login(&handle, client_kind, host, false)
            .await?;
        Ok(begin_login_response::Start::Device(challenge))
    }

    /// Starts the device grant of a fresh sign-in with `handle`, which the service pairs with a
    /// `fresh_sign_in` pre-session, as the device login's handle, for the calling session's
    /// `client_kind` and `host`, asking the issuer for a new login. The challenge carries no
    /// description.
    ///
    /// # Errors
    ///
    /// [`AuthError::Misconfigured`] when the issuer offers no device grant or refuses the
    /// plane's client, and [`AuthError::Unavailable`] when the issuer or the database fails.
    pub(crate) async fn begin_fresh_device(
        &self,
        handle: &str,
        client_kind: ClientKind,
        host: Option<String>,
    ) -> Result<DeviceChallenge, AuthError> {
        let challenge = self
            .start_device_login(handle, client_kind, host, true)
            .await?;
        Ok(DeviceChallenge {
            description: String::new(),
            ..challenge
        })
    }

    /// Sweeps the expired device logins, starts the issuer's device grant, asking for a new
    /// login when `fresh`, and stores its device login under the hash of `handle`, for
    /// `client_kind` and `host`; gives the challenge to show.
    async fn start_device_login(
        &self,
        handle: &str,
        client_kind: ClientKind,
        host: Option<String>,
        fresh: bool,
    ) -> Result<DeviceChallenge, AuthError> {
        let now = self.now();
        self.devices.sweep(now).await?;
        let grant = self.issuer.start_device(fresh).await?;
        let handle_hash = TokenHash::of(handle.as_bytes());
        let (sealed_code, nonce) = self
            .devices
            .seal(handle, &handle_hash, &grant.device_code)
            .ok_or_else(|| {
                AuthError::Unavailable("the device code could not be sealed".to_owned())
            })?;
        let expires_at = now + grant.expires_in;
        let stored = DeviceLogin {
            handle_hash,
            provider: self.id.clone(),
            client_kind: ClientKindName(client_kind.as_str_name().to_owned()),
            host: host.clone(),
            sealed_code,
            nonce,
            interval: grant.interval,
            next_poll_at: now + grant.interval,
            expires_at,
            created_at: now,
            shown: None,
        };
        self.devices.insert(&stored).await?;
        Ok(DeviceChallenge {
            user_code: grant.user_code,
            verification_url: grant.verification_uri,
            interval: Some(prost_types::Duration::try_from(grant.interval).unwrap_or_default()),
            expires_at: Some(prost_types::Timestamp::from(expires_at)),
            handle: Some(Secret {
                value: handle.to_owned(),
            }),
            description: request_description(client_kind, host.as_deref().unwrap_or_default(), now),
        })
    }

    /// Starts the loopback redirect of `request`.
    async fn begin_loopback(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        let redirect_uri = loopback_uri(&request.loopback_redirect_uri).ok_or_else(|| {
            AuthError::BadRequest(
                "the issuer offers no device grant, so the login needs a loopback_redirect_uri of the form http://127.0.0.1:<port>/<path>".to_owned(),
            )
        })?;
        let url = self.start_loopback(redirect_uri, None).await?;
        Ok(begin_login_response::Start::Redirect(Redirect { url }))
    }

    /// Starts the loopback redirect of a fresh sign-in of `session` returning to
    /// `redirect_uri`, asking the issuer for a new login: the authorise URL.
    ///
    /// # Errors
    ///
    /// [`AuthError::BadRequest`] when `redirect_uri` is not `http://127.0.0.1:<port>/<path>`,
    /// what the issuer client gives, and [`AuthError::Unavailable`] when the database fails.
    pub(crate) async fn begin_fresh_loopback(
        &self,
        session: &SessionId,
        redirect_uri: &str,
    ) -> Result<Redirect, AuthError> {
        let redirect_uri = loopback_uri(redirect_uri).ok_or_else(|| {
            AuthError::BadRequest(
                "the issuer offers no device grant, so the fresh sign-in needs a loopback_redirect_uri of the form http://127.0.0.1:<port>/<path>".to_owned(),
            )
        })?;
        let url = self.start_loopback(redirect_uri, Some(session)).await?;
        Ok(Redirect { url })
    }

    /// Mints `state`, a verifier and a nonce, sweeps the used and expired pre-sessions and
    /// stores the pre-session of a loopback redirect to `redirect_uri` in one transaction: a
    /// `login` one without `session`, and a `fresh_sign_in` one bound to `session`, whose
    /// authorise URL asks for a new login. Gives the authorise URL.
    async fn start_loopback(
        &self,
        redirect_uri: &str,
        session: Option<&SessionId>,
    ) -> Result<String, AuthError> {
        let state = self.mint()?;
        let verifier = self.mint()?;
        let nonce = self.mint()?;
        let fresh = session.is_some();
        let url = self
            .issuer
            .authorise_url(redirect_uri, &state, &nonce, &challenge(&verifier), fresh)
            .await?;
        let now = self.now();
        let pre_session = PreSession {
            cookie_hash: TokenHash::of(state.as_bytes()),
            provider: self.id.clone(),
            purpose: if fresh {
                PreSessionPurpose::FreshSignIn
            } else {
                PreSessionPurpose::Login
            },
            state: Some(state),
            pkce_verifier: Some(verifier),
            nonce: Some(nonce),
            return_to: None,
            session: session.cloned(),
            created_at: now,
            used_at: None,
            redirect_uri: Some(redirect_uri.to_owned()),
        };
        let unavailable = |_| AuthError::Unavailable(DATABASE_FAILED.to_owned());
        let tx = PgTx::begin(&self.pool).await.map_err(unavailable)?;
        let stored = async {
            pre_sessions::delete_expired(&tx, now).await?;
            pre_sessions::insert(&tx, &pre_session).await
        }
        .await;
        if stored.is_err() {
            let _ = tx.rollback().await;
            return Err(AuthError::Unavailable(DATABASE_FAILED.to_owned()));
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(url)
    }

    /// The authorise URL of a browser's code flow returning to `redirect_uri`; a fresh sign-in's
    /// (`fresh`) asks the issuer for a new login.
    pub(super) async fn authorise_url(
        &self,
        redirect_uri: &str,
        state: &str,
        nonce: &str,
        verifier: &str,
        fresh: bool,
    ) -> Result<String, AuthError> {
        self.issuer
            .authorise_url(redirect_uri, state, nonce, &challenge(verifier), fresh)
            .await
    }

    /// Redeems the authorisation `code` of a code flow: the exchange with `verifier` and
    /// `redirect_uri`, the ID token checked with `nonce`, then the claim rule.
    ///
    /// # Errors
    ///
    /// [`AuthError::WrongCredentials`] for a refused code or ID token, [`AuthError::Refused`]
    /// when the claim rule does not admit, and what the issuer client gives otherwise.
    pub(super) async fn redeem(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> Result<VerifiedSubject, AuthError> {
        let claims = self
            .redeem_claims(code, verifier, redirect_uri, nonce)
            .await?;
        self.admit(&claims)
    }

    /// Redeems the authorisation `code` of a code flow as [`OidcProvider::redeem`] does, giving
    /// the checked ID token's claims without applying the claim rule.
    ///
    /// # Errors
    ///
    /// [`AuthError::WrongCredentials`] for a refused code or ID token, and what the issuer
    /// client gives otherwise.
    pub(super) async fn redeem_claims(
        &self,
        code: &str,
        verifier: &str,
        redirect_uri: &str,
        nonce: &str,
    ) -> Result<Map<String, Value>, AuthError> {
        let id_token = self
            .issuer
            .exchange_code(code, verifier, redirect_uri)
            .await?;
        self.issuer
            .verify_id_token(&id_token, Some(nonce), self.now())
            .await
    }

    /// The subject of the checked ID token `claims`, once the claim rule admits them.
    fn admit(&self, claims: &Map<String, Value>) -> Result<VerifiedSubject, AuthError> {
        if !self.claim_rule().admits(claims) {
            return Err(AuthError::Refused(NOT_ADMITTED.to_owned()));
        }
        let text = |key: &str| claim_text(claims, key);
        let (Some(subject), Some(sub)) = (subject_of(claims), text("sub")) else {
            return Err(AuthError::WrongCredentials);
        };
        let display_name = text("name")
            .or_else(|| text("preferred_username"))
            .or_else(|| text("email"))
            .unwrap_or(sub);
        Ok(VerifiedSubject {
            subject,
            display_name: display_name.to_owned(),
            expires_at: None,
        })
    }

    /// Completes the loopback redirect of `code` and `state`.
    async fn complete_loopback(
        &self,
        code: &str,
        state: &str,
    ) -> Result<VerifiedSubject, AuthError> {
        let taken = self.take_loopback(code, state, None).await?;
        let (Some(verifier), Some(nonce), Some(redirect_uri)) = (
            taken.pkce_verifier.as_deref(),
            taken.nonce.as_deref(),
            taken.redirect_uri.as_deref(),
        ) else {
            return Err(AuthError::WrongCredentials);
        };
        self.redeem(code, verifier, redirect_uri, nonce).await
    }

    /// Completes the loopback redirect of a fresh sign-in of `session` with `code` and `state`,
    /// as the module docs say: the checked ID token's claims and the pre-session's creation time.
    ///
    /// # Errors
    ///
    /// [`AuthError::WrongCredentials`] for a pre-session that is not a live `fresh_sign_in` one
    /// of this provider and `session` with a `redirect_uri` and that `state`, changing nothing,
    /// or for a refused code or ID token; what the issuer client gives otherwise, and
    /// [`AuthError::Unavailable`] when the database fails.
    pub(crate) async fn take_fresh_loopback(
        &self,
        session: &SessionId,
        code: &str,
        state: &str,
    ) -> Result<(Map<String, Value>, SystemTime), AuthError> {
        let taken = self.take_loopback(code, state, Some(session)).await?;
        let (Some(verifier), Some(nonce), Some(redirect_uri)) = (
            taken.pkce_verifier.as_deref(),
            taken.nonce.as_deref(),
            taken.redirect_uri.as_deref(),
        ) else {
            return Err(AuthError::WrongCredentials);
        };
        let claims = self
            .redeem_claims(code, verifier, redirect_uri, nonce)
            .await?;
        Ok((claims, taken.created_at))
    }

    /// Takes the loopback pre-session of `state`, committed as used: a `login` one without
    /// `session`, and a `fresh_sign_in` one bound to `session` with it. It must be unused,
    /// unexpired, this provider's, with a `redirect_uri`, and its `state` must match in
    /// constant time; any refusal is [`AuthError::WrongCredentials`] and changes nothing.
    async fn take_loopback(
        &self,
        code: &str,
        state: &str,
        session: Option<&SessionId>,
    ) -> Result<PreSession, AuthError> {
        if code.is_empty() || state.is_empty() {
            return Err(AuthError::WrongCredentials);
        }
        let purpose = if session.is_some() {
            PreSessionPurpose::FreshSignIn
        } else {
            PreSessionPurpose::Login
        };
        let hash = TokenHash::of(state.as_bytes());
        let now = self.now();
        let unavailable = |_| AuthError::Unavailable(DATABASE_FAILED.to_owned());
        let tx = PgTx::begin(&self.pool).await.map_err(unavailable)?;
        let taken = match pre_sessions::consume(&tx, &hash, now).await {
            Ok(Consumed::Taken(taken))
                if taken.provider == self.id
                    && taken.purpose == purpose
                    && taken.session.as_ref() == session
                    && taken.redirect_uri.is_some()
                    && taken
                        .state
                        .as_deref()
                        .is_some_and(|stored| same(stored, state)) =>
            {
                taken
            }
            Ok(_) => {
                let _ = tx.rollback().await;
                return Err(AuthError::WrongCredentials);
            }
            Err(_) => {
                let _ = tx.rollback().await;
                return Err(AuthError::Unavailable(DATABASE_FAILED.to_owned()));
            }
        };
        // From here the pre-session is spent, whatever happens next.
        tx.commit().await.map_err(unavailable)?;
        Ok(taken)
    }

    /// Polls the device login `stored`, whose handle is `handle`, at most once against the
    /// issuer, and admits the person once it grants.
    ///
    /// # Errors
    ///
    /// [`DevicePollError::NotFound`] for an expired login or a device code the issuer no longer
    /// knows; [`DevicePollError::Login`] with [`AuthError::Refused`] when the person declined or
    /// the claim rule does not admit, [`AuthError::WrongCredentials`] for a refused ID token,
    /// [`AuthError::Misconfigured`] for the provider's own settings, and
    /// [`AuthError::Unavailable`] when the issuer or the database failed.
    pub async fn poll(
        &self,
        stored: &DeviceLogin,
        handle: &str,
    ) -> Result<OidcPoll, DevicePollError> {
        let (claims, handle_hash) = match self.poll_claims(stored, handle).await? {
            OidcClaimsPoll::Pending => return Ok(OidcPoll::Pending),
            OidcClaimsPoll::Granted {
                claims,
                handle_hash,
            } => (claims, handle_hash),
        };
        match self.admit(&claims) {
            Ok(subject) => Ok(OidcPoll::Granted {
                subject,
                handle_hash,
            }),
            Err(error) => {
                self.devices.forget(&handle_hash).await;
                Err(DevicePollError::Login(error))
            }
        }
    }

    /// Polls the device login `stored`, whose handle is `handle`, as [`OidcProvider::poll`]
    /// does, giving the checked ID token's claims once the issuer grants, without applying the
    /// claim rule. A refused ID token deletes the device login.
    ///
    /// # Errors
    ///
    /// As [`OidcProvider::poll`], but for the claim rule.
    pub(crate) async fn poll_claims(
        &self,
        stored: &DeviceLogin,
        handle: &str,
    ) -> Result<OidcClaimsPoll, DevicePollError> {
        let now = self.now();
        if now >= stored.expires_at {
            self.devices.forget(&stored.handle_hash).await;
            return Err(DevicePollError::NotFound);
        }
        let Some(claimed) = self.devices.claim(&stored.handle_hash, now).await? else {
            return Ok(OidcClaimsPoll::Pending);
        };
        let Some(code) = unseal(handle, &claimed) else {
            self.devices.forget(&claimed.handle_hash).await;
            return Err(DevicePollError::NotFound);
        };
        let answered = self.issuer.poll_device(&code, claimed.interval).await;
        drop(code);
        let id_token = match answered {
            Ok(DeviceAnswer::Pending) => return Ok(OidcClaimsPoll::Pending),
            Ok(DeviceAnswer::SlowDown(interval)) => {
                self.devices.next_poll(&claimed, now, interval).await?;
                return Ok(OidcClaimsPoll::Pending);
            }
            Ok(DeviceAnswer::Granted(id_token)) => id_token,
            Ok(DeviceAnswer::Denied) => {
                self.devices.forget(&claimed.handle_hash).await;
                return Err(DevicePollError::Login(AuthError::Refused(
                    DECLINED.to_owned(),
                )));
            }
            Ok(DeviceAnswer::Expired) => {
                self.devices.forget(&claimed.handle_hash).await;
                return Err(DevicePollError::NotFound);
            }
            Err(error @ AuthError::Misconfigured(_)) => {
                self.devices.forget(&claimed.handle_hash).await;
                return Err(DevicePollError::Login(error));
            }
            Err(error) => return Err(DevicePollError::Login(error)),
        };
        // The issuer has spent the device code: no other call polls it again.
        if self.devices.hold(&claimed).await.is_err() {
            self.devices.forget(&claimed.handle_hash).await;
            return Err(DevicePollError::Login(AuthError::Unavailable(
                AFTER_GRANT.to_owned(),
            )));
        }
        match self.issuer.verify_id_token(&id_token, None, now).await {
            Ok(claims) => Ok(OidcClaimsPoll::Granted {
                claims,
                handle_hash: claimed.handle_hash,
            }),
            Err(error) => {
                self.devices.forget(&claimed.handle_hash).await;
                Err(DevicePollError::Login(match error {
                    AuthError::Unavailable(_) => AuthError::Unavailable(AFTER_GRANT.to_owned()),
                    other => other,
                }))
            }
        }
    }

    /// Deletes the device login of `hash` once the issuer has spent its device code, as far as
    /// the database allows.
    pub async fn forget_device_login(&self, hash: &TokenHash) {
        self.devices.forget(hash).await;
    }
}

impl AuthProvider for OidcProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    async fn begin(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        let metadata = self.issuer.metadata().await?;
        if metadata.device_authorization_endpoint.is_some() {
            self.begin_device(request).await
        } else {
            self.begin_loopback(request).await
        }
    }

    async fn complete(&self, request: &CompleteLoginRequest) -> Result<VerifiedSubject, AuthError> {
        match &request.credentials {
            Some(Credentials::Redirect(redirect)) => {
                let code = redirect
                    .code
                    .as_ref()
                    .map(|code| code.value.as_str())
                    .unwrap_or_default();
                self.complete_loopback(code, &redirect.state).await
            }
            _ => Err(AuthError::Refused(
                "the oidc provider takes only a loopback redirect".to_owned(),
            )),
        }
    }
}

/// The non-empty text claim `key` of `claims`.
fn claim_text<'a>(claims: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    claims
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

/// The subject a binding of checked ID token `claims` is keyed on, `<iss>#<sub>`; `None` without
/// both.
pub(crate) fn subject_of(claims: &Map<String, Value>) -> Option<String> {
    let (Some(iss), Some(sub)) = (claim_text(claims, "iss"), claim_text(claims, "sub")) else {
        return None;
    };
    Some(format!("{iss}#{sub}"))
}

/// The S256 PKCE challenge of `verifier`.
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// `uri` when it is a loopback listener a native client opened: `http://127.0.0.1:<port>/<path>`
/// with a port of 1 or more, and no user info, query or fragment.
#[must_use]
pub fn loopback_uri(uri: &str) -> Option<&str> {
    let rest = uri.strip_prefix("http://127.0.0.1:")?;
    let (port, path) = rest.split_at(rest.find('/')?);
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    if port == 0 || path.contains(['?', '#']) || path.contains(char::is_whitespace) {
        return None;
    }
    Some(uri)
}

#[cfg(test)]
mod tests {
    use super::loopback_uri;

    #[test]
    fn only_a_127_0_0_1_listener_with_a_port_and_a_path_is_a_loopback_uri() {
        for uri in [
            "http://127.0.0.1:49152/callback",
            "http://127.0.0.1:1/",
            "http://127.0.0.1:65535/a/b",
        ] {
            assert_eq!(loopback_uri(uri), Some(uri), "{uri}");
        }
        for uri in [
            "",
            "http://127.0.0.1/callback",
            "http://127.0.0.1:0/callback",
            "http://127.0.0.1:49152",
            "http://127.0.0.1:65536/callback",
            "http://localhost:49152/callback",
            "https://127.0.0.1:49152/callback",
            "http://user@127.0.0.1:49152/callback",
            "http://127.0.0.1:49152/callback?x=1",
            "http://127.0.0.1:49152/callback#f",
            "http://127.0.0.1:+80/callback",
            "http://127.0.0.2:49152/callback",
        ] {
            assert_eq!(loopback_uri(uri), None, "{uri}");
        }
    }
}
