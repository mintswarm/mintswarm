//! Web sign-in (design #634, §7.1, §8.1 and §13): the flows of the HTTP edge's `/auth/` routes,
//! free of HTTP. [`WebSignIn`] starts a browser flow, completes GitHub's or an OpenID Connect
//! issuer's redirect, signs a browser in from a trusted proxy's header, polls the web device
//! fallback and logs out; `crates/server` parses the requests, reads the peer address, and
//! writes the cookies, redirects and JSON shapes around it.
//!
//! - **Start.** [`WebSignIn::start`] refuses a public origin on which browsers drop the
//!   `Secure` cookies ([`InstallationSettings::drops_secure_cookies`]), sweeps the used and
//!   expired pre-sessions, validates `return_to` ([`ReturnTo`]), the provider and the purpose,
//!   and mints the pre-session cookie's value. With the sign-in App's client secret it stores a
//!   pre-session with `state` and a Proof Key for Code Exchange verifier and gives GitHub's
//!   authorise URL, whose `redirect_uri` is the public origin followed by [`CALLBACK_PATH`].
//!   Without it, the web device fallback: it starts GitHub's device flow with the cookie's value
//!   as the device login's handle and gives the public origin followed by `return_to`. A `link`
//!   needs an interactive session: a non-interactive one is refused with
//!   `NON_INTERACTIVE_SESSION`, as `BeginLink` refuses it. A `fresh_sign_in` is refused before
//!   any pre-session is stored as `BeginFreshSignIn` refuses it: `NON_INTERACTIVE_SESSION` for a
//!   non-interactive session, `PROVIDER_INVALID` for a provider neither the session's own nor
//!   the github provider of its GitHub link, and `FAILED_PRECONDITION` for a linked session of
//!   another kind on a plane that serves no links or whose link is not active. The session a
//!   `link` or `fresh_sign_in` names is checked as a gRPC call's is, with the trusted proxy
//!   header values the edge passes in [`StartRequest::proxy`], so a proxy session whose header is
//!   still the same passes, and one whose header is missing or changed is revoked.
//! - **Proxy start.** [`WebSignIn::start_proxy`] refuses an insecure public origin and a bad
//!   `return_to` as [`WebSignIn::start`] does, takes only the `login` purpose
//!   (`PURPOSE_INVALID` otherwise) and a served proxy provider, the single one when none is
//!   named (`PROVIDER_UNKNOWN` otherwise), and refuses a request that carries no trusted value
//!   of its header with `UNAUTHENTICATED` and `PROXY_HEADER_MISSING`, writing nothing. It then
//!   opens a `web` session of the value, as both the subject and the display name, with no
//!   pre-session, since the header is the whole sign-in ([`SignedIn`]).
//! - **The callbacks' pre-session check.** Both callbacks run one check, in this order: the
//!   cookie is present and its pre-session is taken, locked, unused and unexpired; its purpose
//!   is `login`, `link` or `fresh_sign_in`; it has no `redirect_uri`, so a CLI or console MCP loopback
//!   pre-session never completes in a browser; `state` matches in constant time; and a
//!   pre-session whose provider is served with another kind than the route's is refused. Only
//!   then is it marked used, so every refusal of the check changes nothing.
//! - **Callback.** [`WebSignIn::callback`] runs the check for github providers. For a `login`
//!   pre-session it then exchanges the code and opens a
//!   `web` session, which keeps the token pair in the GitHub link when the plane serves links.
//!   For a `link` pre-session it refuses a plane that serves no links (`LINKS_UNAVAILABLE`),
//!   exchanges the code, then checks the pre-session's session again, which must still be found,
//!   not revoked, valid and interactive, reads `GET /user`, and writes the session identity's link in its own
//!   transaction, run once more after a link conflict. It opens no session: the outcome is a
//!   redirect to `return_to` ([`CallbackOutcome::Linked`]). A GitHub account linked to another
//!   identity is refused with `GITHUB_ACCOUNT_LINKED`, and a GitHub user id other than the
//!   link's with `DIFFERENT_GITHUB_ACCOUNT` (the same-account check), each storing nothing. For
//!   a `fresh_sign_in` pre-session it exchanges the code and runs the fresh sign-in's shared
//!   core (`auth_service/fresh_sign_in.rs`) on the pre-session's session, which opens that
//!   session's admin window as `github_fresh_sign_in` and opens no session: the outcome is a
//!   redirect to `return_to` ([`CallbackOutcome::WindowOpened`]), the session cookie kept. Its
//!   refusals are `SESSION_REQUIRED` for a session no longer valid, `DIFFERENT_GITHUB_ACCOUNT`
//!   for another account, `GITHUB_ACCOUNT_LINKED`, and `NOT_ADMITTED` for a removal from the
//!   admitting organisation, which ends the sessions it admitted.
//! - **Oidc start.** [`WebSignIn::start_oidc`] refuses an insecure public origin and a bad
//!   `return_to` as [`WebSignIn::start`] does, and sweeps the same way. It takes the `login` and
//!   `fresh_sign_in` purposes (`PURPOSE_INVALID` otherwise) and a served oidc provider, stores a
//!   pre-session with `state`, a PKCE verifier and a nonce, and gives the issuer's authorise URL,
//!   whose `redirect_uri` is the public origin followed by [`OIDC_CALLBACK_PATH`]. A
//!   `fresh_sign_in` needs the session cookie's session and is refused before any pre-session
//!   is stored as `BeginFreshSignIn` refuses it, `PROVIDER_INVALID` for an oidc provider that is
//!   not the session's own; its pre-session is bound to that session, and its authorise URL
//!   asks the issuer for a new login (`prompt=login`, `max_age=0`).
//! - **Oidc callback.** [`WebSignIn::oidc_callback`] runs the check for oidc providers, then
//!   exchanges the code and checks the ID token with the stored nonce. For a `login` pre-session
//!   it applies the claim rule and opens a `web` session, which writes no GitHub link
//!   ([`CallbackOutcome::SignedIn`]). For a `fresh_sign_in` pre-session it runs the OIDC fresh
//!   sign-in's core (`auth_service/fresh_sign_in.rs`) with the pre-session's creation time,
//!   which opens the pre-session's session's admin window at `auth_time` as
//!   `oidc_fresh_sign_in` and opens no session: the outcome is a redirect to `return_to`
//!   ([`CallbackOutcome::WindowOpened`]), the session cookie kept. Its refusals are
//!   `SESSION_REQUIRED` for a session no longer valid, `NOT_ADMITTED` for the claim rule,
//!   `DIFFERENT_SUBJECT` for another subject and `NOT_REAUTHENTICATED` for an `auth_time` that
//!   shows no new login.
//! - **Poll.** [`WebSignIn::poll_device`] needs the live device-fallback pre-session of the
//!   cookie, answers pending with what GitHub asked the person to enter, and once GitHub grants
//!   consumes the pre-session and the device login in the transaction that opens the session.
//! - **Logout.** [`WebSignIn::logout`] revokes the session the session cookie names.
//!
//! No outcome is serialisable, and the session and pre-session cookies' values are
//! [`CookieValue`]s, whose `Debug` output is redacted.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_config::InstallationSettings;
use mintswarm_domain::auth::{ClientKindName, PreSession, PreSessionPurpose, ReturnTo, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_github::{SecretBytes, UserTokenClient, UserTokenError};
use mintswarm_proto::auth::v1::{ClientKind, ProviderKind as WireKind, SessionGrant};
use sha2::{Digest, Sha256};
use tonic::Code;
use tonic::metadata::{MetadataMap, MetadataValue};

use super::check::{database_unavailable, store_status};
use super::device::DevicePollError;
use super::fresh_sign_in::{FreshProvider, FreshRefusal};
use super::github::{DevicePollOutcome, GitHubProvider, GrantedLogin, GrantedPoll};
use super::links::{self, LinkOutcome};
use super::oidc::OidcProvider;
use super::proxy::{ProxyProvider, metadata_name};
use super::{AuthServiceImpl, OpenedLogin, ServedProvider, mint_token, same};
use crate::auth_store::{Consumed, device_logins, pre_sessions, sessions};
use crate::ext::{AuthError, AuthProvider, PgTx, VerifiedSubject};

/// The header a state-changing request that carries the session cookie must also carry.
pub const CSRF_HEADER: &str = "x-mintswarm-csrf";

/// The path of GitHub's return to the edge.
pub const CALLBACK_PATH: &str = "/auth/github/callback";

/// The path of an OpenID Connect issuer's return to the edge.
pub const OIDC_CALLBACK_PATH: &str = "/auth/oidc/callback";

/// The session cookie's name on a loopback `http` origin.
pub const SESSION_COOKIE: &str = "mintswarm_session";

/// The session cookie's name on an `https` origin: host-prefixed, so another host of the site
/// cannot set it.
pub const SESSION_COOKIE_HOST: &str = "__Host-mintswarm_session";

/// The pre-session cookie's name on a loopback `http` origin.
pub const PRE_SESSION_COOKIE: &str = "mintswarm_pre_session";

/// The pre-session cookie's name on an `https` origin: host-prefixed, so another host of the
/// site cannot set it.
pub const PRE_SESSION_COOKIE_HOST: &str = "__Host-mintswarm_pre_session";

/// The `return_to` of a flow that names none.
const DEFAULT_RETURN_TO: &str = "/";

/// The message of a pre-session that is missing, unknown, used, expired or for another flow.
const PRE_SESSION_INVALID: &str =
    "the sign-in flow is not known, was used or has expired; start it again";

/// The names of the edge's two cookies on one public origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CookieNames {
    /// The session cookie's name.
    pub session: &'static str,
    /// The pre-session cookie's name.
    pub pre_session: &'static str,
}

impl CookieNames {
    /// The names on `installation`'s public origin: [`SESSION_COOKIE_HOST`] and
    /// [`PRE_SESSION_COOKIE_HOST`] on an `https` origin, [`SESSION_COOKIE`] and
    /// [`PRE_SESSION_COOKIE`] otherwise.
    #[must_use]
    pub fn of(installation: &InstallationSettings) -> Self {
        if installation.public_origin.starts_with("https://") {
            Self {
                session: SESSION_COOKIE_HOST,
                pre_session: PRE_SESSION_COOKIE_HOST,
            }
        } else {
            Self {
                session: SESSION_COOKIE,
                pre_session: PRE_SESSION_COOKIE,
            }
        }
    }
}

/// A cookie's secret value, a session token or a pre-session's key. Its `Debug` output is
/// redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct CookieValue(String);

impl CookieValue {
    /// The value, for the `Set-Cookie` header alone.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CookieValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CookieValue([redacted])")
    }
}

/// Why a web flow is refused: a gRPC code, a fixed `ErrorInfo` reason and a message. None
/// carries a credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebRefusal {
    /// The code, which the edge answers with its HTTP status.
    pub code: Code,
    /// The `ErrorInfo` reason, such as `INSECURE_PUBLIC_ORIGIN`.
    pub reason: &'static str,
    /// The message.
    pub message: String,
}

impl WebRefusal {
    fn new(code: Code, reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            reason,
            message: message.into(),
        }
    }

    /// The refusal of a pre-session that cannot be used.
    fn pre_session() -> Self {
        Self::new(
            Code::PermissionDenied,
            "PRE_SESSION_INVALID",
            PRE_SESSION_INVALID,
        )
    }

    /// The refusal of a failed database call.
    fn database() -> Self {
        Self::of_status(&database_unavailable())
    }

    /// The refusal of a gRPC status the shared session code gave.
    fn of_status(status: &tonic::Status) -> Self {
        let reason = match status.code() {
            Code::Unavailable => "UNAVAILABLE",
            Code::PermissionDenied => "PERMISSION_DENIED",
            Code::Unauthenticated => "UNAUTHENTICATED",
            Code::NotFound => "NOT_FOUND",
            Code::FailedPrecondition => "FAILED_PRECONDITION",
            Code::InvalidArgument => "INVALID_ARGUMENT",
            _ => "INTERNAL",
        };
        Self::new(status.code(), reason, status.message())
    }

    /// The refusal of a login provider's error.
    fn of_login(error: &AuthError) -> Self {
        match error {
            AuthError::Refused(_) | AuthError::WrongCredentials => Self::new(
                Code::PermissionDenied,
                "NOT_ADMITTED",
                "the login provider refuses the login",
            ),
            AuthError::Misconfigured(message) => {
                Self::new(Code::FailedPrecondition, "MISCONFIGURED", message.clone())
            }
            AuthError::Unavailable(message) => {
                Self::new(Code::Unavailable, "UNAVAILABLE", message.clone())
            }
            AuthError::BadRequest(message) => {
                Self::new(Code::InvalidArgument, "INVALID_ARGUMENT", message.clone())
            }
        }
    }
}

impl fmt::Display for WebRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WebRefusal {}

/// What the start route was asked: each a query parameter, absent when not given.
#[derive(Clone, Copy, Debug, Default)]
pub struct StartRequest<'a> {
    /// `return_to`; `/` when absent.
    pub return_to: Option<&'a str>,
    /// `provider`; the single github provider when absent.
    pub provider: Option<&'a str>,
    /// `purpose`: `login` (the default), `link` or `fresh_sign_in`.
    pub purpose: Option<&'a str>,
    /// The session cookie's value, which `link` and `fresh_sign_in` need.
    pub session: Option<&'a str>,
    /// Each served proxy provider's header with the value a trusted proxy set in it, which the
    /// check of the session cookie's session compares; empty when there is none.
    pub proxy: &'a [(String, String)],
}

/// What the proxy start route was asked, and the trusted value of the proxy header.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProxyStartRequest<'a> {
    /// `return_to`; `/` when absent.
    pub return_to: Option<&'a str>,
    /// `provider`; the single proxy provider when absent.
    pub provider: Option<&'a str>,
    /// `purpose`: only `login`, the default.
    pub purpose: Option<&'a str>,
    /// The header's value, when a trusted proxy address sent one the value rule takes.
    pub subject: Option<&'a str>,
}

/// A started flow: the pre-session cookie to set and where to send the browser.
#[derive(Clone, Debug)]
pub struct Started {
    /// The pre-session cookie's value.
    pub pre_session: CookieValue,
    /// GitHub's authorise URL, or in the device fallback the public origin followed by
    /// `return_to`.
    pub location: String,
}

/// What GitHub's return to the callback carries, and the pre-session cookie: each absent when
/// not given.
#[derive(Clone, Copy, Debug, Default)]
pub struct CallbackRequest<'a> {
    /// The pre-session cookie's value.
    pub pre_session: Option<&'a str>,
    /// `state`.
    pub state: Option<&'a str>,
    /// `code`.
    pub code: Option<&'a str>,
    /// `error`, when the person declined or GitHub refused.
    pub error: Option<&'a str>,
}

/// A signed-in browser: the session cookie to set, how long it lasts, and where to send it.
#[derive(Clone, Debug)]
pub struct SignedIn {
    /// The session token, the session cookie's value.
    pub session: CookieValue,
    /// From now to the session's absolute expiry, the session cookie's `Max-Age`.
    pub lifetime: Duration,
    /// The public origin followed by the stored `return_to`.
    pub location: String,
}

/// What a completed GitHub or OpenID Connect issuer redirect gives; an issuer's is never
/// [`CallbackOutcome::Linked`].
#[derive(Clone, Debug)]
pub enum CallbackOutcome {
    /// A login: the browser is signed in.
    SignedIn(SignedIn),
    /// A link: the signed-in identity is linked, and no new session is opened.
    Linked {
        /// The public origin followed by the stored `return_to`.
        location: String,
    },
    /// A fresh sign-in: the signed-in session's admin window is open, and no new session is
    /// opened.
    WindowOpened {
        /// The public origin followed by the stored `return_to`.
        location: String,
    },
}

/// What a poll of the web device fallback found.
#[derive(Clone, Debug)]
pub enum DevicePoll {
    /// The person has not authorised the App yet.
    Pending {
        /// The user code the person enters.
        user_code: String,
        /// The page the person enters it on.
        verification_uri: String,
        /// The least time before the next poll.
        interval: Duration,
        /// From now until the device flow ends, in whole seconds.
        expires_in: Duration,
    },
    /// The person is signed in.
    SignedIn(SignedIn),
}

/// The web sign-in flows of the HTTP edge, over the plane's `AuthService` and its installation
/// settings. Built by [`AuthServiceImpl::web_sign_in`].
#[derive(Clone)]
pub struct WebSignIn {
    service: AuthServiceImpl,
    installation: InstallationSettings,
    code_client: Option<Arc<UserTokenClient>>,
}

impl fmt::Debug for WebSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSignIn")
            .field("public_origin", &self.installation.public_origin)
            .field("redirect", &self.redirects())
            .finish_non_exhaustive()
    }
}

impl AuthServiceImpl {
    /// The web sign-in flows over the service, for the plane whose installation settings are
    /// `installation`. `code_client` is the sign-in App's user-token client with its client
    /// secret, which the redirect flow's code exchange needs; without one, every sign-in uses
    /// the web device fallback.
    #[must_use]
    pub fn web_sign_in(
        &self,
        installation: InstallationSettings,
        code_client: Option<Arc<UserTokenClient>>,
    ) -> WebSignIn {
        WebSignIn {
            service: self.clone(),
            installation,
            code_client,
        }
    }
}

impl WebSignIn {
    /// The names of the cookies on the plane's public origin.
    #[must_use]
    pub fn cookie_names(&self) -> CookieNames {
        CookieNames::of(&self.installation)
    }

    /// Whether sign-in uses GitHub's redirect: the sign-in App's client secret is held.
    #[must_use]
    pub fn redirects(&self) -> bool {
        self.code_client
            .as_ref()
            .is_some_and(|client| client.has_client_secret())
    }

    /// The `redirect_uri`: the public origin followed by [`CALLBACK_PATH`].
    #[must_use]
    pub fn redirect_uri(&self) -> String {
        format!("{}{CALLBACK_PATH}", self.installation.public_origin)
    }

    /// The oidc `redirect_uri`: the public origin followed by [`OIDC_CALLBACK_PATH`].
    #[must_use]
    pub fn oidc_redirect_uri(&self) -> String {
        format!("{}{OIDC_CALLBACK_PATH}", self.installation.public_origin)
    }

    /// The public origin followed by `path`.
    fn on_origin(&self, path: &str) -> String {
        format!("{}{path}", self.installation.public_origin)
    }

    /// Starts a browser flow.
    ///
    /// # Errors
    ///
    /// `FAILED_PRECONDITION` with reason `INSECURE_PUBLIC_ORIGIN` on a public origin that drops
    /// the `Secure` cookies; `INVALID_ARGUMENT` for a bad `return_to`, an unknown provider or
    /// purpose; `UNAUTHENTICATED` for a `link` or `fresh_sign_in` without a valid session;
    /// `PERMISSION_DENIED` with reason `NON_INTERACTIVE_SESSION` for a `link` or `fresh_sign_in`
    /// of a non-interactive session; `INVALID_ARGUMENT` with `PROVIDER_INVALID` for a
    /// `fresh_sign_in` through a provider neither the session's own nor the github provider of
    /// its GitHub link, and `FAILED_PRECONDITION` for one of a linked session of another kind on
    /// a plane that serves no links or whose link is not active;
    /// `FAILED_PRECONDITION` for those purposes in the device fallback, and for the sign-in App's
    /// own settings; `UNAVAILABLE` when the database or GitHub fails.
    pub async fn start(&self, request: StartRequest<'_>) -> Result<Started, WebRefusal> {
        self.secure_origin()?;
        self.sweep().await?;
        let return_to = return_to(request.return_to)?;
        let (provider, github) = self.github_provider(request.provider)?;
        let (provider, github) = (&provider, &github);
        let purpose = match request.purpose.unwrap_or("login") {
            "login" => PreSessionPurpose::Login,
            "link" => PreSessionPurpose::Link,
            "fresh_sign_in" => PreSessionPurpose::FreshSignIn,
            _ => {
                return Err(WebRefusal::new(
                    Code::InvalidArgument,
                    "PURPOSE_INVALID",
                    "the purpose must be login, link or fresh_sign_in",
                ));
            }
        };
        let session = match purpose {
            PreSessionPurpose::Login | PreSessionPurpose::DeviceFallback => None,
            PreSessionPurpose::Link | PreSessionPurpose::FreshSignIn => {
                let caller = self.caller(request.session, request.proxy).await?;
                // Only an interactive session links, as at `BeginLink`.
                if purpose == PreSessionPurpose::Link && !caller.session.interactive {
                    return Err(WebRefusal::new(
                        Code::PermissionDenied,
                        "NON_INTERACTIVE_SESSION",
                        "a non-interactive session cannot link a GitHub account",
                    ));
                }
                // A fresh sign-in is refused as at `BeginFreshSignIn`.
                if purpose == PreSessionPurpose::FreshSignIn {
                    match self.service.fresh_provider(&caller, provider).await {
                        Ok(FreshProvider::GitHub(_)) => {}
                        // This route serves github providers; an oidc one starts at the oidc
                        // start route.
                        Ok(FreshProvider::Oidc(_)) => {
                            return Err(fresh_refused(&FreshRefusal::ProviderInvalid));
                        }
                        Err(refusal) => return Err(fresh_refused(&refusal)),
                    }
                }
                Some(caller.session.id)
            }
        };
        let random = &self.service.random;
        let mint = || {
            mint_token(random).map_err(|_| {
                WebRefusal::new(Code::Internal, "INTERNAL", "no random value could be made")
            })
        };
        let cookie = mint()?;
        let now = (self.service.clock)();
        let mut pre_session = PreSession {
            cookie_hash: TokenHash::of(cookie.as_bytes()),
            provider: provider.clone(),
            purpose,
            state: None,
            pkce_verifier: None,
            nonce: None,
            return_to: Some(return_to.as_str().to_owned()),
            session,
            created_at: now,
            used_at: None,
            redirect_uri: None,
        };
        let location = match &self.code_client {
            Some(client) if client.has_client_secret() => {
                let state = mint()?;
                let verifier = mint()?;
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                let location = client
                    .authorise_url(&self.redirect_uri(), &state, &challenge)
                    .map_err(|_| {
                        WebRefusal::new(
                            Code::FailedPrecondition,
                            "MISCONFIGURED",
                            "github.web is not a URL",
                        )
                    })?;
                pre_session.state = Some(state);
                pre_session.pkce_verifier = Some(verifier);
                self.insert(&pre_session).await?;
                location
            }
            _ => {
                if purpose != PreSessionPurpose::Login {
                    return Err(WebRefusal::new(
                        Code::FailedPrecondition,
                        "REDIRECT_UNAVAILABLE",
                        "linking and a fresh sign-in need the sign-in App's client secret",
                    ));
                }
                pre_session.purpose = PreSessionPurpose::DeviceFallback;
                self.insert(&pre_session).await?;
                github
                    .begin_web_device(&cookie)
                    .await
                    .map_err(|error| WebRefusal::of_login(&error))?;
                self.on_origin(return_to.as_str())
            }
        };
        Ok(Started {
            pre_session: CookieValue(cookie),
            location,
        })
    }

    /// Starts a browser sign-in through an oidc provider.
    ///
    /// # Errors
    ///
    /// `FAILED_PRECONDITION` with reason `INSECURE_PUBLIC_ORIGIN` on a public origin that drops
    /// the `Secure` cookies; `INVALID_ARGUMENT` with `RETURN_TO_INVALID` for a bad `return_to`,
    /// with `PURPOSE_INVALID` for any purpose but `login` and `fresh_sign_in`, and with
    /// `PROVIDER_UNKNOWN` for a provider that is not a served oidc one; for a `fresh_sign_in`,
    /// `UNAUTHENTICATED` with `SESSION_REQUIRED` without a valid session, `PERMISSION_DENIED`
    /// with `NON_INTERACTIVE_SESSION` for a non-interactive one, and `INVALID_ARGUMENT` with
    /// `PROVIDER_INVALID` for a provider that is not the session's own;
    /// `FAILED_PRECONDITION` for the provider's own settings; `UNAVAILABLE` when the database or
    /// the issuer fails.
    pub async fn start_oidc(&self, request: StartRequest<'_>) -> Result<Started, WebRefusal> {
        self.secure_origin()?;
        self.sweep().await?;
        let return_to = return_to(request.return_to)?;
        let purpose = match request.purpose.unwrap_or("login") {
            "login" => PreSessionPurpose::Login,
            "fresh_sign_in" => PreSessionPurpose::FreshSignIn,
            _ => {
                return Err(WebRefusal::new(
                    Code::InvalidArgument,
                    "PURPOSE_INVALID",
                    "an oidc sign-in takes only the login and fresh_sign_in purposes",
                ));
            }
        };
        let (provider, oidc) = self.oidc_provider(request.provider)?;
        let (provider, oidc) = (&provider, &oidc);
        let session = if purpose == PreSessionPurpose::FreshSignIn {
            let caller = self.caller(request.session, request.proxy).await?;
            // A fresh sign-in is refused as at `BeginFreshSignIn`.
            match self.service.fresh_provider(&caller, provider).await {
                Ok(FreshProvider::Oidc(_)) => {}
                Ok(FreshProvider::GitHub(_)) => {
                    return Err(fresh_refused(&FreshRefusal::ProviderInvalid));
                }
                Err(refusal) => return Err(fresh_refused(&refusal)),
            }
            Some(caller.session.id)
        } else {
            None
        };
        let mint = || {
            oidc.mint().map_err(|_| {
                WebRefusal::new(Code::Internal, "INTERNAL", "no random value could be made")
            })
        };
        let cookie = mint()?;
        let state = mint()?;
        let verifier = mint()?;
        let nonce = mint()?;
        let location = oidc
            .authorise_url(
                &self.oidc_redirect_uri(),
                &state,
                &nonce,
                &verifier,
                session.is_some(),
            )
            .await
            .map_err(|error| WebRefusal::of_login(&error))?;
        let pre_session = PreSession {
            cookie_hash: TokenHash::of(cookie.as_bytes()),
            provider: provider.clone(),
            purpose,
            state: Some(state),
            pkce_verifier: Some(verifier),
            nonce: Some(nonce),
            return_to: Some(return_to.as_str().to_owned()),
            session,
            created_at: (self.service.clock)(),
            used_at: None,
            redirect_uri: None,
        };
        self.insert(&pre_session).await?;
        Ok(Started {
            pre_session: CookieValue(cookie),
            location,
        })
    }

    /// Signs a browser in through a proxy provider, from the value a trusted proxy set in its
    /// header.
    ///
    /// # Errors
    ///
    /// `FAILED_PRECONDITION` with reason `INSECURE_PUBLIC_ORIGIN` on a public origin that drops
    /// the `Secure` cookies; `INVALID_ARGUMENT` with `RETURN_TO_INVALID` for a bad `return_to`,
    /// with `PURPOSE_INVALID` for any purpose but `login`, and with `PROVIDER_UNKNOWN` for a
    /// provider that is not a served proxy one; `UNAUTHENTICATED` with `PROXY_HEADER_MISSING`
    /// without a trusted value, writing nothing; `PERMISSION_DENIED` for a disabled identity;
    /// `UNAVAILABLE` when the database fails.
    pub async fn start_proxy(
        &self,
        request: ProxyStartRequest<'_>,
    ) -> Result<SignedIn, WebRefusal> {
        self.secure_origin()?;
        let return_to = return_to(request.return_to)?;
        if request.purpose.unwrap_or("login") != "login" {
            return Err(WebRefusal::new(
                Code::InvalidArgument,
                "PURPOSE_INVALID",
                "a proxy sign-in takes only the login purpose",
            ));
        }
        let proxy = self.proxy_provider(request.provider)?;
        let Some(subject) = request.subject else {
            return Err(WebRefusal::new(
                Code::Unauthenticated,
                "PROXY_HEADER_MISSING",
                "the request carries no value of the proxy provider's header from a trusted proxy address",
            ));
        };
        let verified = VerifiedSubject {
            subject: subject.to_owned(),
            display_name: subject.to_owned(),
            expires_at: None,
        };
        let grant = self
            .service
            .open_session(
                &ServedProvider::Proxy(proxy),
                OpenedLogin {
                    client_kind: web_client_kind(),
                    host: "",
                    subject: &verified,
                    github: None,
                    device: None,
                    pre_session: None,
                    tokens: None,
                },
            )
            .await
            .map_err(|status| WebRefusal::of_status(&status))?;
        self.signed_in(grant, Some(return_to.as_str()))
    }

    /// Takes the pre-session a callback of a provider of `kind` completes, running the check
    /// the module docs describe, and marks it used once every step passes.
    async fn take_pre_session(
        &self,
        request: &CallbackRequest<'_>,
        kind: WireKind,
    ) -> Result<PreSession, WebRefusal> {
        let cookie = request.pre_session.ok_or_else(WebRefusal::pre_session)?;
        let hash = TokenHash::of(cookie.as_bytes());
        let now = (self.service.clock)();
        let tx = PgTx::begin(&self.service.pool)
            .await
            .map_err(|_| WebRefusal::database())?;
        let pre_session = match pre_sessions::consume(&tx, &hash, now).await {
            Ok(Consumed::Taken(pre_session))
                if matches!(
                    pre_session.purpose,
                    PreSessionPurpose::Login
                        | PreSessionPurpose::Link
                        | PreSessionPurpose::FreshSignIn
                ) =>
            {
                pre_session
            }
            Ok(_) => {
                let _ = tx.rollback().await;
                return Err(WebRefusal::pre_session());
            }
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(WebRefusal::of_status(&store_status(&error)));
            }
        };
        if pre_session.redirect_uri.is_some() {
            let _ = tx.rollback().await;
            return Err(WebRefusal::pre_session());
        }
        let matches = match (pre_session.state.as_deref(), request.state) {
            (Some(stored), Some(given)) => same(stored, given),
            _ => false,
        };
        if !matches {
            let _ = tx.rollback().await;
            return Err(WebRefusal::new(
                Code::PermissionDenied,
                "STATE_MISMATCH",
                "the callback's state is not the sign-in flow's",
            ));
        }
        let other_kind = self
            .service
            .providers
            .get(&pre_session.provider)
            .is_some_and(|served| served.kind() != kind);
        if other_kind {
            let _ = tx.rollback().await;
            return Err(WebRefusal::pre_session());
        }
        // From here the pre-session is spent, whatever happens next.
        tx.commit().await.map_err(|_| WebRefusal::database())?;
        Ok(pre_session)
    }

    /// Completes an OpenID Connect issuer's redirect.
    ///
    /// # Errors
    ///
    /// The pre-session check's refusals, as for [`WebSignIn::callback`], all changing nothing;
    /// then, the pre-session used, `PERMISSION_DENIED` with `ISSUER_REFUSED` for an issuer
    /// `error` or a missing `code`, `UNAUTHENTICATED` with `SIGN_IN_INVALID` for a code or ID
    /// token the checks refuse, and `NOT_ADMITTED` when the claim rule refuses. For a fresh
    /// sign-in, `UNAUTHENTICATED` with `SESSION_REQUIRED` when its session is no longer valid,
    /// and `PERMISSION_DENIED` with `NOT_ADMITTED`, `DIFFERENT_SUBJECT` or
    /// `NOT_REAUTHENTICATED`, each ending no session. `UNAVAILABLE` when the issuer or the
    /// database fails.
    pub async fn oidc_callback(
        &self,
        request: CallbackRequest<'_>,
    ) -> Result<CallbackOutcome, WebRefusal> {
        let pre_session = self.take_pre_session(&request, WireKind::Oidc).await?;
        let code = match (request.error, request.code) {
            (None, Some(code)) if !code.is_empty() => code,
            _ => {
                return Err(WebRefusal::new(
                    Code::PermissionDenied,
                    "ISSUER_REFUSED",
                    "the issuer did not authorise the sign-in",
                ));
            }
        };
        let (provider, oidc) = self.served_oidc(&pre_session.provider)?;
        let (provider, oidc) = (&provider, &oidc);
        let (purpose, Some(verifier), Some(nonce)) = (
            pre_session.purpose,
            pre_session.pkce_verifier.as_deref(),
            pre_session.nonce.as_deref(),
        ) else {
            return Err(WebRefusal::pre_session());
        };
        let redeem_refused = |error: AuthError| match error {
            AuthError::WrongCredentials => WebRefusal::new(
                Code::Unauthenticated,
                "SIGN_IN_INVALID",
                "the issuer's answer to the sign-in is not valid",
            ),
            other => WebRefusal::of_login(&other),
        };
        match purpose {
            PreSessionPurpose::Login => {}
            PreSessionPurpose::FreshSignIn => {
                let session = pre_session.session.as_ref().ok_or_else(session_required)?;
                let claims = oidc
                    .redeem_claims(code, verifier, &self.oidc_redirect_uri(), nonce)
                    .await
                    .map_err(redeem_refused)?;
                self.service
                    .oidc_granted(oidc, session, pre_session.created_at, None, &claims)
                    .await
                    .map_err(|refusal| fresh_refused(&refusal))?;
                return Ok(CallbackOutcome::WindowOpened {
                    location: self.on_origin(
                        pre_session
                            .return_to
                            .as_deref()
                            .unwrap_or(DEFAULT_RETURN_TO),
                    ),
                });
            }
            PreSessionPurpose::Link | PreSessionPurpose::DeviceFallback => {
                return Err(WebRefusal::pre_session());
            }
        }
        let subject = oidc
            .redeem(code, verifier, &self.oidc_redirect_uri(), nonce)
            .await
            .map_err(redeem_refused)?;
        let grant = self
            .service
            .open_session(
                provider,
                OpenedLogin {
                    client_kind: web_client_kind(),
                    host: "",
                    subject: &subject,
                    github: None,
                    device: None,
                    pre_session: None,
                    tokens: None,
                },
            )
            .await
            .map_err(|status| WebRefusal::of_status(&status))?;
        self.signed_in(grant, pre_session.return_to.as_deref())
            .map(CallbackOutcome::SignedIn)
    }

    /// Completes GitHub's redirect.
    ///
    /// # Errors
    ///
    /// `PERMISSION_DENIED` with reason `PRE_SESSION_INVALID` for a missing cookie, an unknown,
    /// used or expired pre-session or one of another purpose, and with `STATE_MISMATCH` for a
    /// missing or different `state`, all changing nothing; with `GITHUB_REFUSED` for a GitHub
    /// `error` or a missing `code`, and `NOT_ADMITTED` when admission refuses, the pre-session
    /// then used. For a link, `FAILED_PRECONDITION` with `LINKS_UNAVAILABLE` on a plane that
    /// serves no links, `UNAUTHENTICATED` when its session is no longer valid, `ALREADY_EXISTS`
    /// with `GITHUB_ACCOUNT_LINKED` and `PERMISSION_DENIED` with `DIFFERENT_GITHUB_ACCOUNT`.
    /// For a fresh sign-in, `UNAUTHENTICATED` with `SESSION_REQUIRED` when its session is no
    /// longer valid, `PERMISSION_DENIED` with `DIFFERENT_GITHUB_ACCOUNT` for another account and
    /// with `NOT_ADMITTED` for a removal from the admitting organisation, `ALREADY_EXISTS` with
    /// `GITHUB_ACCOUNT_LINKED`, and `FAILED_PRECONDITION` for a linked session of another kind
    /// whose link is gone or not active.
    /// `UNAVAILABLE` when GitHub or the database fails.
    pub async fn callback(
        &self,
        request: CallbackRequest<'_>,
    ) -> Result<CallbackOutcome, WebRefusal> {
        let pre_session = self.take_pre_session(&request, WireKind::Github).await?;
        let now = (self.service.clock)();
        let code = match (request.error, request.code) {
            (None, Some(code)) if !code.is_empty() => code,
            _ => {
                return Err(WebRefusal::new(
                    Code::PermissionDenied,
                    "GITHUB_REFUSED",
                    "GitHub did not authorise the sign-in",
                ));
            }
        };
        let (provider, github) = self.served_github(&pre_session.provider)?;
        let (provider, github) = (&provider, &github);
        let client = self.code_client.as_ref().ok_or_else(|| {
            WebRefusal::new(
                Code::FailedPrecondition,
                "REDIRECT_UNAVAILABLE",
                "the sign-in App's client secret is not held",
            )
        })?;
        let verifier = pre_session
            .pkce_verifier
            .as_ref()
            .map(|verifier| SecretBytes::new(verifier.clone().into_bytes()));
        let links = match pre_session.purpose {
            PreSessionPurpose::Link => Some(self.service.links.clone().ok_or_else(|| {
                WebRefusal::new(
                    Code::FailedPrecondition,
                    "LINKS_UNAVAILABLE",
                    "the plane does not serve GitHub links",
                )
            })?),
            _ => None,
        };
        let tokens = client
            .exchange_code(
                &SecretBytes::new(code.as_bytes().to_vec()),
                verifier.as_ref(),
                Some(&self.redirect_uri()),
            )
            .await
            .map_err(|error| exchange_refused(&error))?;
        if pre_session.purpose == PreSessionPurpose::FreshSignIn {
            let session = pre_session.session.as_ref().ok_or_else(session_required)?;
            self.service
                .fresh_granted(
                    github,
                    self.service.links.as_deref(),
                    session,
                    None,
                    &tokens,
                )
                .await
                .map_err(|refusal| fresh_refused(&refusal))?;
            drop(tokens);
            return Ok(CallbackOutcome::WindowOpened {
                location: self.on_origin(
                    pre_session
                        .return_to
                        .as_deref()
                        .unwrap_or(DEFAULT_RETURN_TO),
                ),
            });
        }
        if let Some(links) = links {
            self.link(&links, github, &pre_session, &tokens).await?;
            return Ok(CallbackOutcome::Linked {
                location: self.on_origin(
                    pre_session
                        .return_to
                        .as_deref()
                        .unwrap_or(DEFAULT_RETURN_TO),
                ),
            });
        }
        let GrantedLogin { admitted, tokens } = github
            .login()
            .admit_login(github.admission(), tokens, now)
            .await
            .map_err(|error| WebRefusal::of_login(&error))?;
        let grant = self
            .service
            .open_session(
                provider,
                OpenedLogin {
                    client_kind: web_client_kind(),
                    host: "",
                    subject: &admitted.subject,
                    github: Some(admitted.facts.clone()),
                    device: None,
                    pre_session: None,
                    tokens: Some(&tokens),
                },
            )
            .await
            .map_err(|status| WebRefusal::of_status(&status))?;
        drop(tokens);
        self.signed_in(grant, pre_session.return_to.as_deref())
            .map(CallbackOutcome::SignedIn)
    }

    /// Links the identity of `pre_session`'s session with the exchanged `tokens`: the session
    /// checked again, `GET /user` outside any transaction, then the link written in its own
    /// transaction, run once more after a link conflict.
    async fn link(
        &self,
        links: &links::GitHubLinks,
        github: &GitHubProvider,
        pre_session: &PreSession,
        tokens: &mintswarm_github::UserTokens,
    ) -> Result<(), WebRefusal> {
        let session_gone = || {
            WebRefusal::new(
                Code::Unauthenticated,
                "SESSION_REQUIRED",
                "linking needs a signed-in session",
            )
        };
        let session_id = pre_session.session.as_ref().ok_or_else(session_gone)?;
        let now = (self.service.clock)();
        let tx = PgTx::begin(&self.service.pool)
            .await
            .map_err(|_| WebRefusal::database())?;
        let found = sessions::find(&tx, session_id).await;
        // Read only: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let session = found
            .map_err(|error| WebRefusal::of_status(&store_status(&error)))?
            .filter(|session| {
                session.revoked_at.is_none() && session.validity(now).is_ok() && session.interactive
            })
            .ok_or_else(session_gone)?;
        let user = github
            .login()
            .users
            .user(tokens.access())
            .await
            .map_err(|_| {
                WebRefusal::new(
                    Code::Unavailable,
                    "UNAVAILABLE",
                    "GitHub could not be reached",
                )
            })?;
        let user_id = i64::try_from(user.id).map_err(|_| {
            WebRefusal::new(
                Code::Unavailable,
                "UNAVAILABLE",
                "GitHub could not be reached",
            )
        })?;
        for attempt in 0..2 {
            let now = (self.service.clock)();
            let tx = PgTx::begin(&self.service.pool)
                .await
                .map_err(|_| WebRefusal::database())?;
            let written = links
                .store_link(
                    &tx,
                    &session.identity,
                    mintswarm_domain::ids::GitHubUserId(user_id),
                    &user.login.0,
                    tokens,
                    now,
                )
                .await;
            match written {
                Ok(LinkOutcome::Stored(_)) => {
                    return tx.commit().await.map_err(|_| WebRefusal::database());
                }
                Ok(refusal) => {
                    let _ = tx.rollback().await;
                    return Err(link_refused(&refusal));
                }
                Err(error) if links::is_link_conflict(&error) && attempt == 0 => {
                    let _ = tx.rollback().await;
                }
                Err(error) => {
                    let _ = tx.rollback().await;
                    return Err(WebRefusal::of_status(&links::link_status(Err(&error))));
                }
            }
        }
        Err(WebRefusal::of_status(&links::link_changed()))
    }

    /// Polls the web device fallback of the pre-session cookie `pre_session`.
    ///
    /// # Errors
    ///
    /// `PERMISSION_DENIED` with reason `PRE_SESSION_INVALID` for a missing cookie or one with no
    /// live device-fallback pre-session or web device login; `PERMISSION_DENIED` when the person
    /// declines or admission refuses; `FAILED_PRECONDITION` for the App's own settings;
    /// `UNAVAILABLE` when GitHub or the database fails.
    pub async fn poll_device(&self, pre_session: Option<&str>) -> Result<DevicePoll, WebRefusal> {
        let cookie = pre_session.ok_or_else(WebRefusal::pre_session)?;
        let hash = TokenHash::of(cookie.as_bytes());
        let now = (self.service.clock)();
        let tx = PgTx::begin(&self.service.pool)
            .await
            .map_err(|_| WebRefusal::database())?;
        let found = async {
            let pre_session = pre_sessions::find(&tx, &hash).await?;
            let device = device_logins::find(&tx, &hash).await?;
            Ok::<_, crate::auth_store::AuthStoreError>((pre_session, device))
        }
        .await;
        // Read only: a failed rollback closes the connection, and nothing is lost.
        let _ = tx.rollback().await;
        let (pre_session, device) =
            found.map_err(|error| WebRefusal::of_status(&store_status(&error)))?;
        let (Some(pre_session), Some(device)) = (pre_session, device) else {
            return Err(WebRefusal::pre_session());
        };
        if pre_session.purpose != PreSessionPurpose::DeviceFallback
            || pre_session.check(now).is_err()
            || device.client_kind != web_client_kind()
            || device.provider != pre_session.provider
        {
            return Err(WebRefusal::pre_session());
        }
        let (provider, github) = self.served_github(&pre_session.provider)?;
        let (provider, github) = (&provider, &github);
        let (admitted, tokens, handle_hash) = match github.poll(&device, cookie).await {
            Ok(DevicePollOutcome::Pending) => {
                let shown = device
                    .shown
                    .clone()
                    .unwrap_or_else(|| device_logins::DeviceShown {
                        user_code: String::new(),
                        verification_uri: String::new(),
                    });
                return Ok(DevicePoll::Pending {
                    user_code: shown.user_code,
                    verification_uri: shown.verification_uri,
                    interval: device.interval,
                    expires_in: whole_secs(device.expires_at, now),
                });
            }
            Ok(DevicePollOutcome::Granted(granted)) => {
                let GrantedPoll {
                    admitted,
                    tokens,
                    handle_hash,
                } = *granted;
                (admitted, tokens, handle_hash)
            }
            Err(DevicePollError::NotFound) => return Err(WebRefusal::pre_session()),
            Err(DevicePollError::Login(error)) => return Err(WebRefusal::of_login(&error)),
        };
        let opened = self
            .service
            .open_session(
                provider,
                OpenedLogin {
                    client_kind: web_client_kind(),
                    host: "",
                    subject: &admitted.subject,
                    github: Some(admitted.facts.clone()),
                    device: Some(&handle_hash),
                    pre_session: Some(&hash),
                    tokens: Some(&tokens),
                },
            )
            .await;
        drop(tokens);
        let grant = match opened {
            Ok(grant) => grant,
            Err(status) => {
                // GitHub has spent the device code, so the device login goes whatever happened.
                github.forget_device_login(&handle_hash).await;
                return Err(if status.code() == Code::NotFound {
                    WebRefusal::pre_session()
                } else {
                    WebRefusal::of_status(&status)
                });
            }
        };
        self.signed_in(grant, pre_session.return_to.as_deref())
            .map(DevicePoll::SignedIn)
    }

    /// Revokes the session whose token is `session`, the session cookie's value, if it names
    /// one.
    ///
    /// # Errors
    ///
    /// `UNAVAILABLE` when the database fails.
    pub async fn logout(&self, session: Option<&str>) -> Result<(), WebRefusal> {
        let Some(token) = session else {
            return Ok(());
        };
        let hash = TokenHash::of(token.as_bytes());
        let now = (self.service.clock)();
        let tx = PgTx::begin(&self.service.pool)
            .await
            .map_err(|_| WebRefusal::database())?;
        let revoked = async {
            match sessions::find_by_token_hash(&tx, &hash).await? {
                Some(found) if found.revoked_at.is_none() => {
                    sessions::revoke(&tx, &found.id, now).await
                }
                _ => Ok(false),
            }
        }
        .await;
        match revoked {
            Ok(true) => tx.commit().await.map_err(|_| WebRefusal::database()),
            Ok(false) => {
                let _ = tx.rollback().await;
                Ok(())
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(WebRefusal::of_status(&store_status(&error)))
            }
        }
    }

    /// The github provider `named`, or the single one served when none is named.
    fn github_provider(
        &self,
        named: Option<&str>,
    ) -> Result<(ProviderId, GitHubProvider), WebRefusal> {
        let unknown = || {
            WebRefusal::new(
                Code::InvalidArgument,
                "PROVIDER_UNKNOWN",
                "the provider is not a github login provider the plane serves",
            )
        };
        let providers = &self.service.providers;
        let id = match named {
            Some(name) => ProviderId(name.to_owned()),
            None => {
                let mut github = providers
                    .list()
                    .into_iter()
                    .map(|provider| ProviderId(provider.id))
                    .filter(|id| matches!(providers.get(id), Some(ServedProvider::GitHub(_))));
                match (github.next(), github.next()) {
                    (Some(id), None) => id,
                    _ => return Err(unknown()),
                }
            }
        };
        match providers.get(&id) {
            Some(ServedProvider::GitHub(github)) => Ok((github.id().clone(), github)),
            _ => Err(unknown()),
        }
    }

    /// The oidc provider `named`, or the single one served when none is named.
    fn oidc_provider(&self, named: Option<&str>) -> Result<(ProviderId, OidcProvider), WebRefusal> {
        let unknown = || {
            WebRefusal::new(
                Code::InvalidArgument,
                "PROVIDER_UNKNOWN",
                "the provider is not an oidc login provider the plane serves",
            )
        };
        let providers = &self.service.providers;
        let id = match named {
            Some(name) => ProviderId(name.to_owned()),
            None => {
                let mut oidc = providers
                    .list()
                    .into_iter()
                    .map(|provider| ProviderId(provider.id))
                    .filter(|id| matches!(providers.get(id), Some(ServedProvider::Oidc(_))));
                match (oidc.next(), oidc.next()) {
                    (Some(id), None) => id,
                    _ => return Err(unknown()),
                }
            }
        };
        match providers.get(&id) {
            Some(ServedProvider::Oidc(oidc)) => Ok((oidc.id().clone(), oidc)),
            _ => Err(unknown()),
        }
    }

    /// The proxy provider `named`, or the single one served when none is named.
    fn proxy_provider(&self, named: Option<&str>) -> Result<ProxyProvider, WebRefusal> {
        let unknown = || {
            WebRefusal::new(
                Code::InvalidArgument,
                "PROVIDER_UNKNOWN",
                "the provider is not a proxy login provider the plane serves",
            )
        };
        let served = self.service.providers.proxy_headers();
        match named {
            Some(name) => served
                .into_iter()
                .find(|proxy| proxy.id().0 == name)
                .ok_or_else(unknown),
            None => match <[ProxyProvider; 1]>::try_from(served) {
                Ok([proxy]) => Ok(proxy),
                Err(_) => Err(unknown()),
            },
        }
    }

    /// The served oidc provider `id`, as a served provider and as the oidc provider.
    fn served_oidc(&self, id: &ProviderId) -> Result<(ServedProvider, OidcProvider), WebRefusal> {
        match self.service.providers.get(id) {
            Some(ServedProvider::Oidc(oidc)) => Ok((ServedProvider::Oidc(oidc.clone()), oidc)),
            _ => Err(WebRefusal::pre_session()),
        }
    }

    /// Refuses a public origin on which browsers drop the `Secure` cookies.
    fn secure_origin(&self) -> Result<(), WebRefusal> {
        if self.installation.drops_secure_cookies() {
            return Err(WebRefusal::new(
                Code::FailedPrecondition,
                "INSECURE_PUBLIC_ORIGIN",
                format!(
                    "installation.public_origin {}",
                    InstallationSettings::INSECURE_ORIGIN
                ),
            ));
        }
        Ok(())
    }

    /// The served github provider `id`, as a served provider and as the github provider.
    fn served_github(
        &self,
        id: &ProviderId,
    ) -> Result<(ServedProvider, GitHubProvider), WebRefusal> {
        match self.service.providers.get(id) {
            Some(ServedProvider::GitHub(github)) => {
                Ok((ServedProvider::GitHub(github.clone()), github))
            }
            _ => Err(WebRefusal::pre_session()),
        }
    }

    /// The caller of the session cookie's value `session`, checked as a gRPC call's is, with the
    /// trusted proxy header values `proxy` as the listeners pass them on.
    async fn caller(
        &self,
        session: Option<&str>,
        proxy: &[(String, String)],
    ) -> Result<super::Caller, WebRefusal> {
        let unauthenticated = || {
            WebRefusal::new(
                Code::Unauthenticated,
                "SESSION_REQUIRED",
                "linking and a fresh sign-in need a signed-in session",
            )
        };
        let token = session.ok_or_else(unauthenticated)?;
        let value =
            MetadataValue::try_from(format!("Bearer {token}")).map_err(|_| unauthenticated())?;
        let mut metadata = MetadataMap::new();
        metadata.insert("authorization", value);
        for (header, value) in proxy {
            let name = metadata_name(header);
            let (Ok(name), Ok(value)) = (
                tonic::metadata::AsciiMetadataKey::from_bytes(name.as_bytes()),
                MetadataValue::try_from(value.as_str()),
            ) else {
                continue;
            };
            metadata.insert(name, value);
        }
        match self.service.check.authenticate(&metadata).await {
            Ok(caller) => Ok(caller),
            Err(status) if status.code() == Code::Unauthenticated => Err(unauthenticated()),
            Err(status) => Err(WebRefusal::of_status(&status)),
        }
    }

    /// Sweeps the used and expired pre-sessions.
    async fn sweep(&self) -> Result<(), WebRefusal> {
        let now = (self.service.clock)();
        let tx = PgTx::begin(&self.service.pool)
            .await
            .map_err(|_| WebRefusal::database())?;
        match pre_sessions::delete_expired(&tx, now).await {
            Ok(_) => tx.commit().await.map_err(|_| WebRefusal::database()),
            Err(error) => {
                let _ = tx.rollback().await;
                Err(WebRefusal::of_status(&store_status(&error)))
            }
        }
    }

    /// Stores `pre_session`.
    async fn insert(&self, pre_session: &PreSession) -> Result<(), WebRefusal> {
        let tx = PgTx::begin(&self.service.pool)
            .await
            .map_err(|_| WebRefusal::database())?;
        match pre_sessions::insert(&tx, pre_session).await {
            Ok(()) => tx.commit().await.map_err(|_| WebRefusal::database()),
            Err(error) => {
                let _ = tx.rollback().await;
                Err(WebRefusal::of_status(&store_status(&error)))
            }
        }
    }

    /// The signed-in outcome of `grant`, sending the browser to `return_to` on the public
    /// origin.
    fn signed_in(
        &self,
        grant: SessionGrant,
        return_to: Option<&str>,
    ) -> Result<SignedIn, WebRefusal> {
        let internal = || {
            WebRefusal::new(
                Code::Internal,
                "INTERNAL",
                "the session grant is incomplete",
            )
        };
        let token = grant.token.ok_or_else(internal)?.value;
        let expires_at = grant
            .expires_at
            .and_then(|at| SystemTime::try_from(at).ok())
            .ok_or_else(internal)?;
        let now = (self.service.clock)();
        Ok(SignedIn {
            session: CookieValue(token),
            lifetime: whole_secs(expires_at, now),
            location: self.on_origin(return_to.unwrap_or(DEFAULT_RETURN_TO)),
        })
    }
}

/// The validated `return_to` of a start route, `/` when absent.
fn return_to(given: Option<&str>) -> Result<ReturnTo, WebRefusal> {
    ReturnTo::parse(given.unwrap_or(DEFAULT_RETURN_TO)).map_err(|refusal| {
        WebRefusal::new(
            Code::InvalidArgument,
            "RETURN_TO_INVALID",
            refusal.to_string(),
        )
    })
}

/// The whole seconds from `now` to `until`, zero when it has passed.
fn whole_secs(until: SystemTime, now: SystemTime) -> Duration {
    Duration::from_secs(until.duration_since(now).map_or(0, |left| left.as_secs()))
}

/// The `web` client kind's auth.v1 name.
fn web_client_kind() -> ClientKindName {
    ClientKindName(ClientKind::Web.as_str_name().to_owned())
}

/// The refusal of a link write that stored nothing.
fn link_refused(refusal: &LinkOutcome) -> WebRefusal {
    let status = links::link_status(Ok(refusal));
    let reason = match refusal {
        LinkOutcome::LinkedElsewhere => "GITHUB_ACCOUNT_LINKED",
        LinkOutcome::DifferentAccount => "DIFFERENT_GITHUB_ACCOUNT",
        LinkOutcome::Stored(_) => "INTERNAL",
    };
    WebRefusal::new(status.code(), reason, status.message())
}

/// The refusal of a session a fresh sign-in needs that is no longer valid.
fn session_required() -> WebRefusal {
    WebRefusal::new(
        Code::Unauthenticated,
        "SESSION_REQUIRED",
        "a fresh sign-in needs a signed-in session",
    )
}

/// The refusal of a fresh sign-in.
fn fresh_refused(refusal: &FreshRefusal) -> WebRefusal {
    let status = refusal.status();
    let reason = match refusal {
        FreshRefusal::NonInteractive => "NON_INTERACTIVE_SESSION",
        FreshRefusal::ProviderInvalid => "PROVIDER_INVALID",
        FreshRefusal::SessionGone => return session_required(),
        FreshRefusal::DifferentAccount => "DIFFERENT_GITHUB_ACCOUNT",
        FreshRefusal::LinkedElsewhere => "GITHUB_ACCOUNT_LINKED",
        FreshRefusal::NotAdmitted | FreshRefusal::ClaimRuleRefused => "NOT_ADMITTED",
        FreshRefusal::DifferentSubject => "DIFFERENT_SUBJECT",
        FreshRefusal::NotReauthenticated => "NOT_REAUTHENTICATED",
        FreshRefusal::NotFound | FreshRefusal::Status(_) => {
            return WebRefusal::of_status(&status);
        }
    };
    WebRefusal::new(status.code(), reason, status.message())
}

/// The refusal of a failed code exchange.
fn exchange_refused(error: &UserTokenError) -> WebRefusal {
    match error {
        UserTokenError::IncorrectClientCredentials | UserTokenError::NoClientSecret => {
            WebRefusal::new(
                Code::FailedPrecondition,
                "MISCONFIGURED",
                "GitHub does not accept the sign-in App's client credentials; check apps.sign-in.client_id and client_secret",
            )
        }
        UserTokenError::Refused { .. }
        | UserTokenError::AccessDenied
        | UserTokenError::ValidationFailed { .. } => WebRefusal::new(
            Code::PermissionDenied,
            "GITHUB_REFUSED",
            "GitHub did not accept the sign-in's code",
        ),
        other => {
            tracing::warn!(error = %other, "a sign-in's code exchange failed");
            WebRefusal::new(
                Code::Unavailable,
                "UNAVAILABLE",
                "GitHub could not be reached",
            )
        }
    }
}
