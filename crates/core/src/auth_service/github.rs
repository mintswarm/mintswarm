//! The github login provider (design #634, §6 and §7.2): a device-flow login over the sign-in
//! App's [`UserTokenClient`], admitting by organisation membership, a login list or a role on a
//! served repository.
//!
//! - **Begin.** [`GitHubProvider`]'s `begin` starts GitHub's device flow and stores a device
//!   login, found by the SHA-256 of a fresh 256-bit handle, with GitHub's device code sealed as
//!   the shared device-login bookkeeping in `auth_service/device.rs` seals it.
//! - **Web device fallback.** [`GitHubProvider::begin_web_device`] starts the device flow for
//!   the HTTP edge with the pre-session cookie's value as the handle and the `web` client kind,
//!   and the device login keeps the user code and verification URL the edge's poll route shows.
//! - **Device link.** [`GitHubProvider::begin_link_device`] starts the device flow of
//!   `BeginLink` with a handle the service mints and pairs with a link pre-session.
//! - **Poll.** [`GitHubProvider::poll_tokens`] polls GitHub at most once per call, never before the
//!   stored next poll, and honours `slow_down`. A call first claims the due poll in one statement
//!   (`device_logins::claim_poll`), so of concurrent calls only one goes to GitHub and the others
//!   are pending; once GitHub grants, the next poll moves to the device code's expiry, so no other
//!   call polls the spent code and deletes the device login this call opens its session with. Before a grant the device login is kept while
//!   the flow is pending or the poll itself failed. Once GitHub has granted, the device code is
//!   spent, so the device login is deleted whatever happens next; on success the caller deletes
//!   it in the transaction that opens the session. [`GitHubProvider::poll`] adds admission to
//!   a granted poll; a device link is not admitted, only linked.
//! - **Admission at login.** [`GitHubLogin::admit_login`] reads `GET /user`, then admits by the
//!   login list, ignoring ASCII case, by the person's own active membership of a listed
//!   organisation, read with their own token, or by a role on a served repository through the
//!   RepoRole cache, in that order. A failed membership read admits no one and refuses no one: it
//!   is unavailable only when nothing else admits. An admitted login hands the token pair to its
//!   caller ([`GrantedLogin`]), which keeps it in the GitHub link when the plane serves links and
//!   otherwise drops it; it is stored nowhere else.
//!
//! No error, `Debug` output or log carries a token, a device code or a handle.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_config::GitHubAdmission;
use mintswarm_domain::auth::{ClientKindName, GitHubSessionFacts, TokenHash};
use mintswarm_domain::ids::{GitHubUserId, ProviderId};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_github::{
    DeviceAuthorisation, DevicePoll, OwnMembership, Token, UserTokenClient, UserTokenError,
    UserTokens,
};
use mintswarm_proto::auth::v1::{
    BeginLoginRequest, ClientKind, CompleteLoginRequest, DeviceChallenge, begin_login_response,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::prost_types;

use super::check::Clock;
use super::device::{DATABASE_FAILED, DeviceLogins, DevicePollError, request_description, unseal};
use super::mint_token;
use super::repo_roles::{RefreshError, RepoRoleCache, RoleReader, meets};
use crate::auth_store::device_logins::{DeviceLogin, DeviceShown};
use crate::ext::{AuthError, AuthProvider, VerifiedSubject};

/// The message of a GitHub failure before any grant.
const GITHUB_UNAVAILABLE: &str = "GitHub could not be reached";
/// The message of a failure after GitHub granted, when the device code is spent.
const AFTER_GRANT: &str = "GitHub could not be read after the login was granted; begin a new login";
/// The message of GitHub's `device_flow_disabled`.
const DEVICE_FLOW_DISABLED: &str =
    "the sign-in App does not have Device Flow enabled; enable it in the App's settings";
/// The message of GitHub's `incorrect_client_credentials`.
const CLIENT_REFUSED: &str =
    "GitHub does not accept the sign-in App's client id; check apps.sign-in.client_id";
/// The message of a person who declined the authorisation.
const DECLINED: &str = "the person declined the authorisation";
/// The message of a person the admission rule does not admit.
const NOT_ADMITTED: &str = "the provider's admission rule does not admit the person";
/// What a `slow_down` adds to the interval when GitHub names none.
const SLOW_DOWN_STEP: Duration = Duration::from_secs(5);

/// What a github login provider reads GitHub with: the sign-in App's user-token client and the
/// RepoRole cache. `serve` builds it once and shares it across the github providers.
#[derive(Clone, Debug)]
pub struct GitHubLogin {
    /// The sign-in App's user-token client: the device flow, `GET /user` and the membership
    /// read.
    pub users: Arc<UserTokenClient>,
    /// The RepoRole cache, read with the keeper's limited installation token.
    pub roles: RepoRoleCache,
}

/// What admitted a GitHub login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmittedLogin {
    /// The subject to bind: the GitHub numeric user id as decimal, displayed as the login.
    pub subject: VerifiedSubject,
    /// The admission facts the session keeps.
    pub facts: GitHubSessionFacts,
}

/// An admitted GitHub login and the token pair it was granted, which the GitHub link keeps.
#[derive(Debug)]
pub struct GrantedLogin {
    /// What admitted the login.
    pub admitted: AdmittedLogin,
    /// The token pair. Its `Debug` output is redacted.
    pub tokens: UserTokens,
}

impl GitHubLogin {
    /// What the github providers read GitHub with: `users`, and a RepoRole cache on `pool` that
    /// reads the roles of `served`, each `owner/name`, through `reader`, judging freshness by
    /// `clock`.
    pub fn new(
        users: Arc<UserTokenClient>,
        reader: Arc<dyn RoleReader>,
        served: Vec<String>,
        pool: Pool,
        clock: Clock,
    ) -> Self {
        Self {
            users,
            roles: RepoRoleCache::new(pool, reader, served, clock),
        }
    }

    /// Admits the person `tokens` belong to under `admission`, handing `tokens` back with the
    /// admission: `GET /user`,
    /// then the login list, ignoring ASCII case, then each listed organisation's own membership,
    /// stopping at the first that admits, then a role on a served repository through the RepoRole
    /// cache, only when `admission` sets `role`.
    ///
    /// # Errors
    ///
    /// [`AuthError::Refused`] when no rule admits; [`AuthError::Unavailable`] when `GET /user`
    /// or a role read fails, or a membership read fails and nothing else admits.
    pub async fn admit_login(
        &self,
        admission: &GitHubAdmission,
        tokens: UserTokens,
        now: SystemTime,
    ) -> Result<GrantedLogin, AuthError> {
        // A refused login drops the pair here: it was used for `GET /user` and the membership
        // reads only, and is stored nowhere.
        let admitted = self.decide(admission, tokens.access(), now).await?;
        Ok(GrantedLogin { admitted, tokens })
    }

    /// The admission of the person `access` belongs to.
    async fn decide(
        &self,
        admission: &GitHubAdmission,
        access: &Token,
        now: SystemTime,
    ) -> Result<AdmittedLogin, AuthError> {
        let user = self
            .users
            .user(access)
            .await
            .map_err(|_| AuthError::Unavailable(GITHUB_UNAVAILABLE.to_owned()))?;
        let id = i64::try_from(user.id)
            .map_err(|_| AuthError::Unavailable(GITHUB_UNAVAILABLE.to_owned()))?;
        let admitted = |organisation: Option<String>| AdmittedLogin {
            subject: VerifiedSubject {
                subject: user.id.to_string(),
                display_name: user.login.0.clone(),
                expires_at: None,
            },
            facts: GitHubSessionFacts {
                user: GitHubUserId(id),
                login: user.login.0.clone(),
                organisation,
            },
        };
        if listed(&admission.logins, &user.login.0) {
            return Ok(admitted(None));
        }
        let mut membership_failed = false;
        for organisation in &admission.organisations {
            match self.users.own_membership(access, organisation).await {
                Ok(OwnMembership::Member) => return Ok(admitted(Some(organisation.clone()))),
                Ok(OwnMembership::NotMember) => {}
                Err(error) => {
                    tracing::warn!(organisation, error = %error, "a membership read failed");
                    membership_failed = true;
                }
            }
        }
        if let Some(threshold) = admission.role
            && self
                .role_admits(&GitHubUserId(id), &user.login, threshold, now)
                .await?
        {
            return Ok(admitted(None));
        }
        if membership_failed {
            Err(AuthError::Unavailable(GITHUB_UNAVAILABLE.to_owned()))
        } else {
            Err(AuthError::Refused(NOT_ADMITTED.to_owned()))
        }
    }

    /// Whether `user`'s role on a served repository meets `threshold`: a fresh cached role, or
    /// one read now.
    async fn role_admits(
        &self,
        user: &GitHubUserId,
        login: &Login,
        threshold: RepoRole,
        now: SystemTime,
    ) -> Result<bool, AuthError> {
        let cached = self
            .roles
            .fresh(user, now)
            .await
            .map_err(|_| AuthError::Unavailable(DATABASE_FAILED.to_owned()))?;
        if cached.iter().any(|(_, role)| meets(*role, threshold)) {
            return Ok(true);
        }
        let missing = self.roles.missing(&cached);
        match self.roles.refresh(user, login, &missing, threshold).await {
            Ok(admits) => Ok(admits),
            Err(RefreshError::Read(_)) => {
                Err(AuthError::Unavailable(GITHUB_UNAVAILABLE.to_owned()))
            }
            Err(RefreshError::Store(_)) => Err(AuthError::Unavailable(DATABASE_FAILED.to_owned())),
        }
    }
}

/// Whether `login` is among `logins`, ignoring ASCII case.
pub(super) fn listed(logins: &[String], login: &str) -> bool {
    logins
        .iter()
        .any(|listed| listed.eq_ignore_ascii_case(login))
}

/// A github login provider: one `providers` entry of kind `github`, over the shared
/// [`GitHubLogin`].
#[derive(Clone)]
pub struct GitHubProvider {
    id: ProviderId,
    admission: GitHubAdmission,
    login: GitHubLogin,
    devices: DeviceLogins,
}

impl fmt::Debug for GitHubProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubProvider")
            .field("id", &self.id)
            .field("admission", &self.admission)
            .field("login", &self.login)
            .finish_non_exhaustive()
    }
}

/// What one poll of a device login found.
#[derive(Debug)]
pub enum DevicePollOutcome {
    /// The person has not authorised the App yet; poll again after the interval.
    Pending,
    /// GitHub granted and the person is admitted: the caller opens the session and deletes the
    /// device login of the grant's `handle_hash` in the same transaction.
    Granted(Box<GrantedPoll>),
}

/// A granted, admitted poll of a device login.
#[derive(Debug)]
pub struct GrantedPoll {
    /// What admitted the login.
    pub admitted: AdmittedLogin,
    /// The token pair GitHub granted. Its `Debug` output is redacted.
    pub tokens: UserTokens,
    /// The device login's handle hash.
    pub handle_hash: TokenHash,
}

/// What one poll of a device login found, before any admission.
#[derive(Debug)]
pub enum DeviceTokens {
    /// The person has not authorised the App yet; poll again after the interval.
    Pending,
    /// GitHub granted: the caller deletes the device login of `handle_hash` in the transaction
    /// that uses the pair.
    Granted {
        /// The token pair GitHub granted. Its `Debug` output is redacted.
        tokens: UserTokens,
        /// The device login's handle hash.
        handle_hash: TokenHash,
    },
}

impl GitHubProvider {
    /// The github provider `id`, admitting by `admission` over `login`, keeping its device
    /// logins on `pool` and reading time from `clock`.
    pub fn new(
        id: ProviderId,
        admission: GitHubAdmission,
        login: GitHubLogin,
        pool: Pool,
        clock: Clock,
    ) -> Self {
        Self {
            id,
            admission,
            login,
            devices: DeviceLogins::new(pool, clock),
        }
    }

    /// The provider's admission rule.
    pub fn admission(&self) -> &GitHubAdmission {
        &self.admission
    }

    /// What the provider reads GitHub with.
    pub fn login(&self) -> &GitHubLogin {
        &self.login
    }

    /// Polls the device login `stored`, whose handle is `handle`, at most once against GitHub,
    /// and admits the person once GitHub grants.
    ///
    /// # Errors
    ///
    /// [`DevicePollError::NotFound`] for an expired login or a device code GitHub no longer
    /// knows; [`DevicePollError::Login`] with [`AuthError::Refused`] when the person declined or
    /// is not admitted, [`AuthError::Misconfigured`] for the App's own settings, and
    /// [`AuthError::Unavailable`] when GitHub or the database failed.
    pub async fn poll(
        &self,
        stored: &DeviceLogin,
        handle: &str,
    ) -> Result<DevicePollOutcome, DevicePollError> {
        let (tokens, handle_hash) = match self.poll_tokens(stored, handle).await? {
            DeviceTokens::Pending => return Ok(DevicePollOutcome::Pending),
            DeviceTokens::Granted {
                tokens,
                handle_hash,
            } => (tokens, handle_hash),
        };
        let now = self.devices.now();
        match self.login.admit_login(&self.admission, tokens, now).await {
            Ok(GrantedLogin { admitted, tokens }) => {
                Ok(DevicePollOutcome::Granted(Box::new(GrantedPoll {
                    admitted,
                    tokens,
                    handle_hash,
                })))
            }
            Err(error) => {
                self.devices.forget(&handle_hash).await;
                Err(DevicePollError::Login(match error {
                    AuthError::Unavailable(_) => AuthError::Unavailable(AFTER_GRANT.to_owned()),
                    other => other,
                }))
            }
        }
    }

    /// Polls the device login `stored`, whose handle is `handle`, at most once against GitHub,
    /// giving the token pair once GitHub grants, with no admission.
    ///
    /// # Errors
    ///
    /// [`DevicePollError::NotFound`] for an expired login or a device code GitHub no longer
    /// knows; [`DevicePollError::Login`] with [`AuthError::Refused`] when the person declined,
    /// [`AuthError::Misconfigured`] for the App's own settings, and [`AuthError::Unavailable`]
    /// when GitHub or the database failed.
    pub async fn poll_tokens(
        &self,
        stored: &DeviceLogin,
        handle: &str,
    ) -> Result<DeviceTokens, DevicePollError> {
        let now = self.devices.now();
        if now >= stored.expires_at {
            self.devices.forget(&stored.handle_hash).await;
            return Err(DevicePollError::NotFound);
        }
        // Only the call that claims the due poll goes to GitHub; any other is pending.
        let Some(claimed) = self.devices.claim(&stored.handle_hash, now).await? else {
            return Ok(DeviceTokens::Pending);
        };
        let stored = &claimed;
        let Some(code) = unseal(handle, stored) else {
            self.devices.forget(&stored.handle_hash).await;
            return Err(DevicePollError::NotFound);
        };
        let expires_at = unix_secs(stored.expires_at);
        let device = DeviceAuthorisation {
            device_code: Token::new(code, expires_at),
            user_code: String::new(),
            verification_uri: String::new(),
            interval: stored.interval,
            expires_at,
        };
        let polled = self.login.users.poll_device(&device).await;
        drop(device);
        let tokens = match polled {
            // The claim already moved the next poll one interval on.
            Ok(DevicePoll::Pending) => return Ok(DeviceTokens::Pending),
            Ok(DevicePoll::SlowDown { interval }) => {
                let interval = interval.unwrap_or(stored.interval + SLOW_DOWN_STEP);
                self.devices.next_poll(stored, now, interval).await?;
                return Ok(DeviceTokens::Pending);
            }
            Ok(DevicePoll::Granted(tokens)) => {
                // GitHub has spent the device code: no other call polls it again, so none can
                // delete the device login this call opens its session with. A failed hold ends
                // the login as any failure after the grant does.
                if self.devices.hold(stored).await.is_err() {
                    self.devices.forget(&stored.handle_hash).await;
                    return Err(DevicePollError::Login(AuthError::Unavailable(
                        AFTER_GRANT.to_owned(),
                    )));
                }
                tokens
            }
            Err(UserTokenError::DeviceExpired | UserTokenError::IncorrectDeviceCode) => {
                self.devices.forget(&stored.handle_hash).await;
                return Err(DevicePollError::NotFound);
            }
            Err(UserTokenError::AccessDenied) => {
                self.devices.forget(&stored.handle_hash).await;
                return Err(DevicePollError::Login(AuthError::Refused(
                    DECLINED.to_owned(),
                )));
            }
            Err(
                error @ (UserTokenError::DeviceFlowDisabled
                | UserTokenError::IncorrectClientCredentials),
            ) => {
                self.devices.forget(&stored.handle_hash).await;
                return Err(DevicePollError::Login(misconfigured(&error)));
            }
            Err(error) => {
                tracing::warn!(provider = %self.id.0, error = %error, "a device poll failed");
                return Err(DevicePollError::Login(AuthError::Unavailable(
                    GITHUB_UNAVAILABLE.to_owned(),
                )));
            }
        };
        Ok(DeviceTokens::Granted {
            tokens,
            handle_hash: stored.handle_hash,
        })
    }

    /// Deletes the device login of `hash` once GitHub has spent its device code, as far as the
    /// database allows: one that stays is refused at its next poll, or deleted once expired.
    pub async fn forget_device_login(&self, hash: &TokenHash) {
        self.devices.forget(hash).await;
    }

    /// Starts the device flow for `request` and stores its device login.
    async fn begin_device(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        let client_kind = ClientKind::try_from(request.client_kind)
            .ok()
            .filter(|kind| matches!(kind, ClientKind::Cli | ClientKind::ConsoleMcp))
            .ok_or_else(|| {
                AuthError::Refused("the device flow serves cli and console_mcp only".to_owned())
            })?;
        let handle = mint_token(self.devices.random())
            .map_err(|_| AuthError::Unavailable("no random handle could be made".to_owned()))?;
        let host = Some(request.host.clone()).filter(|host| !host.is_empty());
        let started = self.start_device_login(&handle, client_kind, host).await?;
        Ok(begin_login_response::Start::Device(DeviceChallenge {
            user_code: started.user_code,
            verification_url: started.verification_uri,
            interval: Some(prost_types::Duration::try_from(started.interval).unwrap_or_default()),
            expires_at: Some(prost_types::Timestamp::from(started.expires_at)),
            handle: Some(Secret { value: handle }),
            description: started.description,
        }))
    }

    /// Starts the device flow of the HTTP edge's web device fallback, with `handle`, the
    /// pre-session cookie's value, as the device login's handle and the `web` client kind. The
    /// device login keeps what the person enters, which the edge's poll route shows.
    ///
    /// # Errors
    ///
    /// [`AuthError::Misconfigured`] for the App's own settings, and [`AuthError::Unavailable`]
    /// when GitHub or the database fails.
    pub async fn begin_web_device(&self, handle: &str) -> Result<DeviceStarted, AuthError> {
        self.start_device_login(handle, ClientKind::Web, None).await
    }

    /// Starts the device flow of `BeginLink`, with `handle`, which the service pairs with a link
    /// pre-session, as the device login's handle, for `client_kind` and `host`.
    ///
    /// # Errors
    ///
    /// [`AuthError::Misconfigured`] for the App's own settings, and [`AuthError::Unavailable`]
    /// when GitHub or the database fails.
    pub async fn begin_link_device(
        &self,
        handle: &str,
        client_kind: ClientKind,
        host: Option<String>,
    ) -> Result<DeviceStarted, AuthError> {
        self.start_device_login(handle, client_kind, host).await
    }

    /// Sweeps the expired device logins, starts GitHub's device flow and stores its device
    /// login under the hash of `handle`, for `client_kind` and `host`; a `web` one keeps what it
    /// shows the person.
    async fn start_device_login(
        &self,
        handle: &str,
        client_kind: ClientKind,
        host: Option<String>,
    ) -> Result<DeviceStarted, AuthError> {
        let now = self.devices.now();
        self.devices.sweep(now).await?;
        let device = self
            .login
            .users
            .start_device()
            .await
            .map_err(|error| match error {
                UserTokenError::DeviceFlowDisabled | UserTokenError::IncorrectClientCredentials => {
                    misconfigured(&error)
                }
                other => {
                    tracing::warn!(provider = %self.id.0, error = %other, "the device flow did not start");
                    AuthError::Unavailable(GITHUB_UNAVAILABLE.to_owned())
                }
            })?;
        let description = request_description(client_kind, host.as_deref().unwrap_or(""), now);
        let handle_hash = TokenHash::of(handle.as_bytes());
        let (sealed_code, nonce) = self
            .devices
            .seal(handle, &handle_hash, device.device_code.expose())
            .ok_or_else(|| {
                AuthError::Unavailable("the device code could not be sealed".to_owned())
            })?;
        let expires_at = SystemTime::UNIX_EPOCH + Duration::from_secs(device.expires_at);
        let shown = DeviceShown {
            user_code: device.user_code.clone(),
            verification_uri: device.verification_uri.clone(),
        };
        let stored = DeviceLogin {
            handle_hash,
            provider: self.id.clone(),
            client_kind: ClientKindName(client_kind.as_str_name().to_owned()),
            host,
            sealed_code,
            nonce,
            interval: device.interval,
            next_poll_at: now + device.interval,
            expires_at,
            created_at: now,
            shown: (client_kind == ClientKind::Web).then_some(shown),
        };
        self.devices.insert(&stored).await?;
        Ok(DeviceStarted {
            user_code: device.user_code,
            verification_uri: device.verification_uri,
            interval: device.interval,
            expires_at,
            description,
        })
    }
}

/// What a started device login asks the person to do, and until when.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceStarted {
    /// The user code the person enters.
    pub user_code: String,
    /// The page the person enters it on.
    pub verification_uri: String,
    /// The least time between two polls.
    pub interval: Duration,
    /// When GitHub's device code expires.
    pub expires_at: SystemTime,
    /// The plane's description of the request, naming its client kind, host and start.
    pub description: String,
}

impl AuthProvider for GitHubProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    async fn begin(
        &self,
        request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        self.begin_device(request).await
    }

    async fn complete(
        &self,
        _request: &CompleteLoginRequest,
    ) -> Result<VerifiedSubject, AuthError> {
        Err(AuthError::Refused(
            "the github provider completes its logins by device flow".to_owned(),
        ))
    }
}

/// The [`AuthError::Misconfigured`] of GitHub's refusal `error` of the App's own settings.
fn misconfigured(error: &UserTokenError) -> AuthError {
    AuthError::Misconfigured(
        match error {
            UserTokenError::DeviceFlowDisabled => DEVICE_FLOW_DISABLED,
            _ => CLIENT_REFUSED,
        }
        .to_owned(),
    )
}

/// `at` as whole seconds since the Unix epoch, 0 before it.
fn unix_secs(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
