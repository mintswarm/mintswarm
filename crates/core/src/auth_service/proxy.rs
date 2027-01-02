//! The proxy login provider: a browser signs in from the header a trusted proxy sets, at the
//! HTTP edge's proxy start route only. The listeners pass the header's value on, from a trusted
//! proxy address only, as the internal metadata [`metadata_name`] names, and the session check
//! compares it with the session's login binding on every request.

use std::fmt;

use mintswarm_config::{PROXY_METADATA_PREFIX, ProxySettings};
use mintswarm_domain::ids::ProviderId;
use mintswarm_proto::auth::v1::{BeginLoginRequest, CompleteLoginRequest, begin_login_response};

use crate::ext::{AuthError, AuthProvider, VerifiedSubject};

/// The refusal of a login through `BeginLogin` or `CompleteLogin`.
const BROWSER_ONLY: &str = "a proxy provider signs in only in a browser, at the HTTP edge";

/// The internal metadata name a trusted value of `header` is passed on under:
/// `x-mintswarm-proxy-` followed by the header.
pub fn metadata_name(header: &str) -> String {
    format!("{PROXY_METADATA_PREFIX}{header}")
}

/// A proxy login provider: its id and the header and trusted proxy addresses it reads.
#[derive(Clone)]
pub struct ProxyProvider {
    id: ProviderId,
    settings: ProxySettings,
}

impl fmt::Debug for ProxyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyProvider")
            .field("id", &self.id)
            .field("header", &self.settings.header)
            .finish_non_exhaustive()
    }
}

impl ProxyProvider {
    /// The proxy provider `id` with `settings`.
    pub fn new(id: ProviderId, settings: ProxySettings) -> Self {
        Self { id, settings }
    }

    /// The header and trusted proxy addresses it reads.
    pub fn settings(&self) -> &ProxySettings {
        &self.settings
    }

    /// The internal metadata name its trusted value is passed on under.
    pub fn metadata_name(&self) -> String {
        metadata_name(&self.settings.header)
    }
}

impl AuthProvider for ProxyProvider {
    fn id(&self) -> &ProviderId {
        &self.id
    }

    async fn begin(
        &self,
        _request: &BeginLoginRequest,
    ) -> Result<begin_login_response::Start, AuthError> {
        Err(AuthError::Refused(BROWSER_ONLY.to_owned()))
    }

    async fn complete(
        &self,
        _request: &CompleteLoginRequest,
    ) -> Result<VerifiedSubject, AuthError> {
        Err(AuthError::Refused(BROWSER_ONLY.to_owned()))
    }
}
