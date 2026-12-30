//! [`AuthProvider`], a login provider of the control plane (design #634, section 6): it begins a
//! login and completes it, and gives the subject it verified, which the plane binds to an
//! identity as a login binding.
//!
//! A login begins in one of the cases of auth.v1's `BeginLoginResponse`: a redirect to open in a
//! browser, a device-flow challenge, or credentials the client sends with `CompleteLogin`. It
//! completes with the credentials of auth.v1's `CompleteLoginRequest`. No error carries a
//! credential.

use std::future::Future;
use std::time::SystemTime;

use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::{BeginLoginRequest, CompleteLoginRequest, begin_login_response};

/// The subject a provider verified at the end of a login: what a login binding needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSubject {
    /// The provider's own stable id for the person: the GitHub numeric user id as decimal, OIDC
    /// `iss` plus `sub`, the proxy header value, or the token's name.
    pub subject: String,
    /// The name to show for the person, which a new identity takes.
    pub display_name: String,
    /// The verified credential's own expiry, such as a static login token's, when it has one.
    /// The plane caps the absolute expiry of the session it opens at this time.
    pub expires_at: Option<SystemTime>,
}

/// Why a provider did not begin or complete a login. No case carries a credential.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The provider refuses the login, such as a person its admission rule does not admit, or a
    /// client kind it does not serve.
    #[error("the login provider refuses the login: {0}")]
    Refused(String),
    /// The credentials are wrong, expired or already used.
    #[error("the login credentials are not valid")]
    WrongCredentials,
    /// The provider, or the service behind it, cannot be reached or did not answer.
    #[error("the login provider is unavailable: {0}")]
    Unavailable(String),
    /// The provider's own settings refuse the login, such as a GitHub App without device flow
    /// enabled, or a client id GitHub does not accept; the message names the setting.
    #[error("the login provider's settings refuse the login: {0}")]
    Misconfigured(String),
    /// The request lacks what the provider needs, such as an oidc login without a loopback
    /// redirect URI on an issuer that offers no device grant; the message names the field.
    #[error("the login request is not valid: {0}")]
    BadRequest(String),
}

/// A login provider: how a person signs in to the control plane.
pub trait AuthProvider: Send + Sync {
    /// The provider's id, as the server config gives it.
    fn id(&self) -> &ProviderId;

    /// Begins a login for `request`, giving how it continues.
    fn begin(
        &self,
        request: &BeginLoginRequest,
    ) -> impl Future<Output = Result<begin_login_response::Start, AuthError>> + Send;

    /// Completes a login with the credentials of `request`, giving the subject it verified.
    fn complete(
        &self,
        request: &CompleteLoginRequest,
    ) -> impl Future<Output = Result<VerifiedSubject, AuthError>> + Send;
}
