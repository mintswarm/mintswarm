//! The login providers the plane serves, built from the server config's `providers` and from
//! those of the installation document, and the token login provider, which admits the static
//! login tokens of `login_tokens`.
//!
//! The served set has two layers: the server config's providers, fixed when it is built, and
//! the installation document's, which the settings provider reader swaps in at each read
//! ([`LoginProviders::serve_settings`]). Every lookup takes the file layer first, a settings
//! entry whose id the file defines is skipped and kept as the [`ProviderConflict`], and a watch
//! ([`LoginProviders::served_changes`]) tells whether either layer serves a provider.
//!
//! The login provider trait, [`AuthProvider`], cannot be a `dyn` object, so the served providers
//! are the cases of [`ServedProvider`]. Token, github, oidc and proxy entries are served, the
//! github ones only when the plane has a [`GitHubLogin`] to read GitHub with, and the oidc ones
//! only when it has an [`OidcLogin`] holding the client secret each names; an entry left out is
//! not listed, and a login with it is an unknown provider.
//!
//! Per-request admission is a method of the served set rather than of the trait, in two parts.
//! [`LoginProviders::admit`] is the database part, run in the session check's transaction: a
//! token session's static login token must still admit it, and a github session is admitted by
//! its organisation or its login still being listed, or by a fresh cached role that meets the
//! provider's `role`. When only a role read could admit it, it asks for one, and
//! [`LoginProviders::admit_remote`] reads the role after that transaction has ended. An oidc
//! session is admitted while its provider is served: its claim rule admitted it at login, and
//! the plane holds no issuer token to ask again. A proxy session is admitted only while the
//! request presents, under its provider's internal metadata name, a value whose login binding
//! is the session's identity.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use deadpool_postgres::Pool;
use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_domain::auth::{LoginTokenRefusal, Session, SessionLimits, TokenHash};
use mintswarm_domain::ids::{ProviderId, RevId};
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, CompleteLoginRequest, CredentialsExpected, Provider,
    ProviderKind as WireKind, begin_login_response,
};

use super::check::{Clock, Presented};
use super::github::{GitHubLogin, GitHubProvider, listed};
use super::oidc::{ClientSecret, OidcLogin, OidcProvider};
use super::proxy::ProxyProvider;
use super::repo_roles::{RefreshError, meets};
use crate::auth_store::{AuthStoreError, bindings, login_tokens};
use crate::ext::{AuthError, AuthProvider, PgTx, VerifiedSubject};
use tokio::sync::watch;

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
    /// A proxy login provider.
    Proxy(ProxyProvider),
}

impl ServedProvider {
    /// Whether the provider takes `credentials` with `CompleteLogin`: a github provider takes
    /// none, since its logins complete by device flow, an oidc provider a loopback redirect, and
    /// a proxy provider none, since it signs in only at the HTTP edge.
    pub fn takes(&self, credentials: &Credentials) -> bool {
        match self {
            Self::Token(_) => matches!(credentials, Credentials::Token(_)),
            Self::GitHub(_) | Self::Proxy(_) => false,
            Self::Oidc(_) => matches!(credentials, Credentials::Redirect(_)),
        }
    }

    /// Whether the sessions the provider opens are interactive: false for a token provider, true
    /// for a github, an oidc or a proxy one, whose person signs in at GitHub, at the issuer or at
    /// the proxy.
    pub fn interactive(&self) -> bool {
        match self {
            Self::Token(_) => false,
            Self::GitHub(_) | Self::Oidc(_) | Self::Proxy(_) => true,
        }
    }

    /// The provider's kind, as `ListProviders` gives it.
    pub fn kind(&self) -> WireKind {
        match self {
            Self::Token(_) => WireKind::Token,
            Self::GitHub(_) => WireKind::Github,
            Self::Oidc(_) => WireKind::Oidc,
            Self::Proxy(_) => WireKind::Proxy,
        }
    }
}

impl AuthProvider for ServedProvider {
    fn id(&self) -> &ProviderId {
        match self {
            Self::Token(provider) => provider.id(),
            Self::GitHub(provider) => provider.id(),
            Self::Oidc(provider) => provider.id(),
            Self::Proxy(provider) => provider.id(),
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
            Self::Proxy(provider) => provider.begin(request).await,
        }
    }

    async fn complete(&self, request: &CompleteLoginRequest) -> Result<VerifiedSubject, AuthError> {
        match self {
            Self::Token(provider) => provider.complete(request).await,
            Self::GitHub(provider) => provider.complete(request).await,
            Self::Oidc(provider) => provider.complete(request).await,
            Self::Proxy(provider) => provider.complete(request).await,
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
    /// The request presents no value of the session's proxy header, or one whose login binding
    /// is not the session's identity.
    #[error("the session's proxy header is missing or names another person")]
    ProxySubject,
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

/// The settings entries whose ids the server config file already defines, skipped in favour of
/// the file's providers, with the accepted commit of the installation document they were read
/// at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderConflict {
    /// The accepted commit the installation document was read at.
    pub commit: RevId,
    /// The refused ids, sorted.
    pub ids: Vec<ProviderId>,
}

/// The settings layer: the providers built from the installation document, the mapping and
/// the resolved client secrets they were built from, and the provider conflict of the last
/// read.
#[derive(Debug, Default)]
struct SettingsLayer {
    served: BTreeMap<ProviderId, Entry>,
    built_from: Option<(
        BTreeMap<ProviderId, ProviderSettings>,
        BTreeMap<ProviderId, ClientSecret>,
    )>,
    conflict: Option<ProviderConflict>,
}

/// The login providers the plane serves, by id, each with its session limits: the server
/// config's, a fixed file layer, and the installation document's, a settings layer that
/// [`LoginProviders::serve_settings`] swaps in and [`LoginProviders::clear_settings`] empties.
/// Every lookup takes the file layer first, and a settings entry whose id the file defines is
/// never served, so the file's providers always win.
pub struct LoginProviders {
    file: BTreeMap<ProviderId, Entry>,
    /// Every id of the server config's `providers`, served or not.
    file_ids: BTreeSet<ProviderId>,
    pool: Pool,
    clock: Clock,
    github: Option<GitHubLogin>,
    settings: RwLock<SettingsLayer>,
    /// True while either layer serves a provider.
    served: watch::Sender<bool>,
}

impl fmt::Debug for LoginProviders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoginProviders")
            .field("file", &self.file)
            .field("settings", &*self.layer())
            .finish_non_exhaustive()
    }
}

/// The served entries of `settings`, each built as [`LoginProviders::new`] builds them, with
/// each entry left out passed to `left_out` with the reason.
fn build_entries(
    settings: &BTreeMap<ProviderId, ProviderSettings>,
    pool: &Pool,
    clock: &Clock,
    github: Option<&GitHubLogin>,
    oidc: Option<&OidcLogin>,
    mut left_out: impl FnMut(&ProviderId, &'static str),
) -> BTreeMap<ProviderId, Entry> {
    settings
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
                    let built = oidc.and_then(|oidc| {
                        OidcProvider::new(id.clone(), oidc_settings, oidc, pool.clone(), clock.clone())
                    });
                    let Some(provider) = built else {
                        left_out(id, "the plane holds no usable client secret for it");
                        return None;
                    };
                    ServedProvider::Oidc(provider)
                }
                (ProviderKind::Proxy(proxy), _) => {
                    ServedProvider::Proxy(ProxyProvider::new(id.clone(), proxy.clone()))
                }
                (ProviderKind::GitHub(_), None) => {
                    left_out(
                        id,
                        "a github provider is served only with a github provider in the server config",
                    );
                    return None;
                }
            };
            Some((
                id.clone(),
                Entry {
                    provider,
                    limits: entry.session_limits,
                },
            ))
        })
        .collect()
}

impl LoginProviders {
    /// The served providers of `settings`, the server config's: each token-kind entry, reading
    /// `login_tokens` on `pool`, each github entry when `github` is given, reading GitHub with
    /// it, and each oidc entry when `oidc` is given, reaching its issuer through it, all judging
    /// time by `clock`. Github entries are left out without `github`, oidc ones without `oidc`,
    /// and an oidc entry whose `client_secret` `oidc` does not hold. The settings layer starts
    /// empty.
    pub fn new(
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        pool: &Pool,
        clock: &Clock,
        github: Option<&GitHubLogin>,
        oidc: Option<&OidcLogin>,
    ) -> Self {
        let file = build_entries(settings, pool, clock, github, oidc, |_, _| {});
        let (served, _) = watch::channel(!file.is_empty());
        Self {
            file_ids: settings.keys().cloned().collect(),
            file,
            pool: pool.clone(),
            clock: clock.clone(),
            github: github.cloned(),
            settings: RwLock::new(SettingsLayer::default()),
            served,
        }
    }

    fn layer(&self) -> RwLockReadGuard<'_, SettingsLayer> {
        // A writer swaps whole values in, so a poisoned layer is still consistent.
        self.settings.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn layer_mut(&self) -> RwLockWriteGuard<'_, SettingsLayer> {
        self.settings
            .write()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Serves the providers of `settings`, the installation document's `providers` read at the
    /// accepted commit `commit`, in place of the settings layer, and gives the ids it refused.
    ///
    /// Every id the server config defines is refused and kept as the provider conflict, with
    /// one warning naming the ids and the commit. The rest are built as [`LoginProviders::new`]
    /// builds them, oidc ones reaching their issuers through `oidc`, whose client secrets are
    /// `secrets`, a github entry only when the server config's providers give a github login;
    /// each entry left out is logged. When `settings` and `secrets` are those of the last call,
    /// the built entries are kept and only the conflict changes.
    pub fn serve_settings(
        &self,
        settings: &BTreeMap<ProviderId, ProviderSettings>,
        oidc: Option<&OidcLogin>,
        secrets: &BTreeMap<ProviderId, ClientSecret>,
        commit: &RevId,
    ) -> Vec<ProviderId> {
        let refused: Vec<ProviderId> = settings
            .keys()
            .filter(|id| self.file_ids.contains(*id))
            .cloned()
            .collect();
        if !refused.is_empty() {
            let ids: Vec<&str> = refused.iter().map(|id| id.0.as_str()).collect();
            tracing::warn!(
                commit = %commit.0,
                ids = %ids.join(", "),
                "installation.yaml defines login providers that the server config file already defines; the file's are kept"
            );
        }
        let conflict = (!refused.is_empty()).then(|| ProviderConflict {
            commit: commit.clone(),
            ids: refused.clone(),
        });
        let mut layer = self.layer_mut();
        let unchanged = layer
            .built_from
            .as_ref()
            .is_some_and(|(last, last_secrets)| last == settings && last_secrets == secrets);
        if !unchanged {
            let usable: BTreeMap<ProviderId, ProviderSettings> = settings
                .iter()
                .filter(|(id, _)| !self.file_ids.contains(*id))
                .map(|(id, entry)| (id.clone(), entry.clone()))
                .collect();
            layer.served = build_entries(
                &usable,
                &self.pool,
                &self.clock,
                self.github.as_ref(),
                oidc,
                |id, reason| {
                    tracing::warn!(
                        provider = %id.0,
                        commit = %commit.0,
                        "a login provider of installation.yaml is left out: {reason}"
                    );
                },
            );
            layer.built_from = Some((settings.clone(), secrets.clone()));
        }
        layer.conflict = conflict;
        self.mark_served(&layer);
        drop(layer);
        refused
    }

    /// Empties the settings layer, the mapping and secrets it was built from, and the provider
    /// conflict: only the server config's providers are served.
    pub fn clear_settings(&self) {
        let mut layer = self.layer_mut();
        *layer = SettingsLayer::default();
        self.mark_served(&layer);
    }

    /// Sends whether a provider is served on the served watch, while the caller holds the write
    /// lock, so a receiver sees a new value only once the swap is visible.
    fn mark_served(&self, layer: &SettingsLayer) {
        let serves = !self.file.is_empty() || !layer.served.is_empty();
        self.served.send_if_modified(|value| {
            let changed = *value != serves;
            *value = serves;
            changed
        });
    }

    /// The provider conflict of the last read of the installation document, if it had one.
    pub fn conflict(&self) -> Option<ProviderConflict> {
        self.layer().conflict.clone()
    }

    /// A receiver of whether a provider is served, which changes when a swap of the settings
    /// layer first serves one or stops serving the last.
    pub fn served_changes(&self) -> watch::Receiver<bool> {
        self.served.subscribe()
    }

    /// The served providers, by id, each with its kind; the display name is the id.
    pub fn list(&self) -> Vec<Provider> {
        let layer = self.layer();
        let mut entries: Vec<(&ProviderId, &Entry)> =
            self.file.iter().chain(layer.served.iter()).collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        entries
            .into_iter()
            .map(|(id, entry)| Provider {
                id: id.0.clone(),
                display_name: id.0.clone(),
                kind: entry.provider.kind() as i32,
            })
            .collect()
    }

    /// The github providers of the file layer, the server config's, by id: the providers the
    /// GitHub link falls back to, whatever the settings layer serves.
    pub fn file_github(&self) -> Vec<GitHubProvider> {
        self.file
            .values()
            .filter_map(|entry| match &entry.provider {
                ServedProvider::GitHub(github) => Some(github.clone()),
                _ => None,
            })
            .collect()
    }

    /// The served proxy providers, the file layer's first: the headers the listeners pass on
    /// from trusted proxy addresses.
    pub fn proxy_headers(&self) -> Vec<ProxyProvider> {
        let layer = self.layer();
        self.file
            .values()
            .chain(layer.served.values())
            .filter_map(|entry| match &entry.provider {
                ServedProvider::Proxy(proxy) => Some(proxy.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether no provider is served.
    pub fn is_empty(&self) -> bool {
        self.file.is_empty() && self.layer().served.is_empty()
    }

    /// The served entry `id`, the file layer's first.
    fn entry(&self, id: &ProviderId) -> Option<Entry> {
        self.file
            .get(id)
            .cloned()
            .or_else(|| self.layer().served.get(id).cloned())
    }

    /// The served provider `id`, if there is one, the file layer's first.
    pub fn get(&self, id: &ProviderId) -> Option<ServedProvider> {
        self.entry(id).map(|entry| entry.provider)
    }

    /// The session limits of provider `id`, if it is served.
    pub fn limits(&self, id: &ProviderId) -> Option<SessionLimits> {
        self.entry(id).map(|entry| entry.limits)
    }

    /// Whether provider `id` opens interactive sessions; `None` when it is not served.
    pub fn interactive(&self, id: &ProviderId) -> Option<bool> {
        self.get(id).as_ref().map(ServedProvider::interactive)
    }

    /// Whether `session`'s provider still admits it at `now`, as far as the database tells,
    /// read in `tx`. For a token provider the static login token its identity is bound to must
    /// still exist and admit it
    /// ([`LoginToken::admits`](mintswarm_domain::auth::LoginToken::admits)). A github session is
    /// admitted while the organisation that admitted it is still listed, its login is still
    /// listed, ignoring ASCII case, or a fresh cached role meets the provider's `role`; when the
    /// provider has a `role` and some served repository has no fresh cached role, it needs a role
    /// read ([`Admission::NeedsRoleRead`]), and otherwise it is not admitted. A proxy session is
    /// admitted only when `presented` holds a value under its provider's internal metadata name
    /// and the login binding of that provider and value is the session's identity.
    ///
    /// # Errors
    ///
    /// The [`AdmitError`] that refuses it, or [`AdmitError::Store`] when the read fails.
    pub async fn admit(
        &self,
        tx: &PgTx,
        session: &Session,
        presented: &Presented,
        now: std::time::SystemTime,
    ) -> Result<Admission, AdmitError> {
        match self.get(&session.provider) {
            None => Err(AdmitError::NotServed),
            Some(ServedProvider::Proxy(proxy)) => {
                let subject = presented
                    .proxy_value(&proxy.metadata_name())
                    .ok_or(AdmitError::ProxySubject)?;
                let binding = bindings::find(tx, &session.provider, subject)
                    .await
                    .map_err(AdmitError::Store)?;
                match binding {
                    Some(binding) if binding.identity == session.identity => {
                        Ok(Admission::Admitted)
                    }
                    _ => Err(AdmitError::ProxySubject),
                }
            }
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
