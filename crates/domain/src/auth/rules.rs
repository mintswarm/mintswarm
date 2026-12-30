//! The session limits, the one-time lifetime of pre-sessions and host confirmations, the admin
//! window rule, the per-request admission of a static login token's sessions, and the rule a
//! browser flow's `return_to` must meet.
//!
//! Every rule takes `now` and its limits, so the server config can set them per provider.
//! Elapsed time saturates at zero when `now` is earlier than the stored instant, so a clock
//! stepped back counts a record as fresh rather than failing.

use std::fmt;
use std::time::{Duration, SystemTime};

use super::{
    AdminPurpose, AdminScope, AdminWindowOpener, AdminWindowState, HostConfirmation, LoginToken,
    PreSession, Session,
};

/// How long a session may stay unused by default: 24 hours.
pub const DEFAULT_IDLE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a session lasts after it was created by default, whatever its activity: 14 days.
pub const DEFAULT_ABSOLUTE_LIMIT: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// The lifetime of a pre-session and of a host confirmation's code: 10 minutes.
pub const ONE_TIME_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// How long an admin window stays open by default: 2 hours.
pub const DEFAULT_ADMIN_WINDOW: Duration = Duration::from_secs(2 * 60 * 60);

/// The idle and absolute limits a session is created with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLimits {
    /// How long a session may stay unused.
    pub idle: Duration,
    /// How long a session lasts after it was created, whatever its activity.
    pub absolute: Duration,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            idle: DEFAULT_IDLE_LIMIT,
            absolute: DEFAULT_ABSOLUTE_LIMIT,
        }
    }
}

/// The absolute expiry of a session created at `created_at`: the earlier of `created_at` plus
/// the absolute limit and the expiry of the token-provider token it was created with, if any.
///
/// When `created_at` plus the limit cannot be represented, the session expires at
/// `created_at`, so an unrepresentable limit fails closed.
#[must_use]
pub fn absolute_expiry(
    created_at: SystemTime,
    limits: &SessionLimits,
    token_expiry: Option<SystemTime>,
) -> SystemTime {
    let limit = created_at
        .checked_add(limits.absolute)
        .unwrap_or(created_at);
    match token_expiry {
        Some(token) if token < limit => token,
        _ => limit,
    }
}

/// Why a session is not valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionInvalid {
    /// The session was revoked.
    Revoked,
    /// The session stayed unused for its idle limit or longer.
    Idle,
    /// The session reached its absolute expiry.
    Expired,
}

impl fmt::Display for SessionInvalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Revoked => "session revoked",
            Self::Idle => "session idle for too long",
            Self::Expired => "session expired",
        })
    }
}

impl std::error::Error for SessionInvalid {}

/// Why a pre-session or a host confirmation is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OneTimeRefusal {
    /// It was already used.
    Used,
    /// Its lifetime is over.
    Expired,
}

impl fmt::Display for OneTimeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Used => "already used",
            Self::Expired => "expired",
        })
    }
}

impl std::error::Error for OneTimeRefusal {}

/// The time from `then` to `now`, zero when `now` is earlier.
fn elapsed(then: SystemTime, now: SystemTime) -> Duration {
    now.duration_since(then).unwrap_or(Duration::ZERO)
}

impl Session {
    /// Whether the session is valid at `now`. The checks run in this order and the first that
    /// matches is returned:
    ///
    /// 1. [`SessionInvalid::Revoked`] when `revoked_at` is set;
    /// 2. [`SessionInvalid::Idle`] when the time since `last_seen` is `idle_limit` or more;
    /// 3. [`SessionInvalid::Expired`] when `now` is at or after `absolute_expiry`.
    ///
    /// # Errors
    ///
    /// The first [`SessionInvalid`] that matches.
    pub fn validity(&self, now: SystemTime) -> Result<(), SessionInvalid> {
        if self.revoked_at.is_some() {
            return Err(SessionInvalid::Revoked);
        }
        if elapsed(self.last_seen, now) >= self.idle_limit {
            return Err(SessionInvalid::Idle);
        }
        if now >= self.absolute_expiry {
            return Err(SessionInvalid::Expired);
        }
        Ok(())
    }

    /// The session's admin window.
    #[must_use]
    pub fn admin_window(&self) -> AdminWindowState {
        AdminWindowState {
            at: self.admin_window_at,
            purpose: self.admin_purpose.clone(),
            opener: self.admin_window_opener,
        }
    }

    /// Whether the admin window holds an action of `purpose` under `scope` at `now`; see
    /// [`AdminWindowState::holds`].
    ///
    /// A window a GitHub fresh sign-in opened holds the endpoint table's admin rows
    /// ([`AdminScope::GitHub`]); a window an OIDC fresh sign-in or a host confirmation opened
    /// holds only plane administration actions ([`AdminScope::Plane`]).
    #[must_use]
    pub fn admin_window_open(
        &self,
        now: SystemTime,
        length: Duration,
        purpose: &AdminPurpose,
        scope: AdminScope,
    ) -> bool {
        self.admin_window().holds(now, length, purpose, scope)
    }
}

impl AdminWindowState {
    /// Whether the window is open at `now`: `at` is set and no more than `length` ago,
    /// inclusive at exactly `length`.
    #[must_use]
    pub fn is_open(&self, now: SystemTime, length: Duration) -> bool {
        self.at.is_some_and(|at| elapsed(at, now) <= length)
    }

    /// When the window closes: `at` plus `length`, or `at` itself when that cannot be
    /// represented; `None` while it was never opened.
    #[must_use]
    pub fn closes_at(&self, length: Duration) -> Option<SystemTime> {
        self.at.map(|at| at.checked_add(length).unwrap_or(at))
    }

    /// The window test: whether the window holds an action of `purpose` under `scope` at
    /// `now`.
    ///
    /// The window must be open (see [`Self::is_open`]) and hold the purpose: a window with no
    /// purpose holds every purpose, and one with a purpose holds only that one. Under
    /// [`AdminScope::GitHub`] it must also have been opened by
    /// [`AdminWindowOpener::GithubFreshSignIn`].
    #[must_use]
    pub fn holds(
        &self,
        now: SystemTime,
        length: Duration,
        purpose: &AdminPurpose,
        scope: AdminScope,
    ) -> bool {
        self.is_open(now, length)
            && self
                .purpose
                .as_ref()
                .is_none_or(|confirmed| confirmed == purpose)
            && match scope {
                AdminScope::GitHub => self.opener == Some(AdminWindowOpener::GithubFreshSignIn),
                AdminScope::Plane => true,
            }
    }
}

impl PreSession {
    /// Whether the pre-session may be used at `now`.
    ///
    /// It is refused as [`OneTimeRefusal::Used`] when `used_at` is set, and as
    /// [`OneTimeRefusal::Expired`] when it is [`ONE_TIME_LIFETIME`] old or older. Exactly
    /// 10 minutes is refused, so the boundary is the same as a host confirmation's
    /// `now >= expires_at`.
    ///
    /// # Errors
    ///
    /// The [`OneTimeRefusal`] that applies, `Used` first.
    pub fn check(&self, now: SystemTime) -> Result<(), OneTimeRefusal> {
        if self.used_at.is_some() {
            return Err(OneTimeRefusal::Used);
        }
        if elapsed(self.created_at, now) >= ONE_TIME_LIFETIME {
            return Err(OneTimeRefusal::Expired);
        }
        Ok(())
    }
}

impl HostConfirmation {
    /// The expiry of a code issued at `created_at`: [`ONE_TIME_LIFETIME`] later, or
    /// `created_at` itself when that cannot be represented, so it fails closed.
    #[must_use]
    pub fn expiry_for(created_at: SystemTime) -> SystemTime {
        created_at
            .checked_add(ONE_TIME_LIFETIME)
            .unwrap_or(created_at)
    }

    /// Whether the code may be used at `now`.
    ///
    /// It is refused as [`OneTimeRefusal::Used`] when `used_at` is set, and as
    /// [`OneTimeRefusal::Expired`] when `now` is at or after `expires_at`. Exactly 10 minutes
    /// after issue is refused, the same boundary as a pre-session's.
    ///
    /// # Errors
    ///
    /// The [`OneTimeRefusal`] that applies, `Used` first.
    pub fn check(&self, now: SystemTime) -> Result<(), OneTimeRefusal> {
        if self.used_at.is_some() {
            return Err(OneTimeRefusal::Used);
        }
        if now >= self.expires_at {
            return Err(OneTimeRefusal::Expired);
        }
        Ok(())
    }
}

/// Why a static login token no longer admits a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginTokenRefusal {
    /// The token was revoked.
    Revoked,
    /// The token reached its expiry.
    Expired,
    /// The token was created after the session, so the session belongs to an earlier token of
    /// the same name.
    Newer,
}

impl fmt::Display for LoginTokenRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Revoked => "login token revoked",
            Self::Expired => "login token expired",
            Self::Newer => "login token created after the session",
        })
    }
}

impl std::error::Error for LoginTokenRefusal {}

impl LoginToken {
    /// Whether the token admits, at `now`, a session created at `session_created_at`. The checks
    /// run in this order and the first that matches is returned:
    ///
    /// 1. [`LoginTokenRefusal::Revoked`] when `revoked_at` is set;
    /// 2. [`LoginTokenRefusal::Expired`] when `now` is at or after `expires_at`;
    /// 3. [`LoginTokenRefusal::Newer`] when `created_at` is after `session_created_at`, so a
    ///    token removed and created again under the same name does not revive the sessions of
    ///    the earlier one.
    ///
    /// # Errors
    ///
    /// The first [`LoginTokenRefusal`] that matches.
    pub fn admits(
        &self,
        session_created_at: SystemTime,
        now: SystemTime,
    ) -> Result<(), LoginTokenRefusal> {
        if self.revoked_at.is_some() {
            return Err(LoginTokenRefusal::Revoked);
        }
        if now >= self.expires_at {
            return Err(LoginTokenRefusal::Expired);
        }
        if self.created_at > session_created_at {
            return Err(LoginTokenRefusal::Newer);
        }
        Ok(())
    }
}

/// The longest `return_to` the edge accepts, in bytes.
pub const RETURN_TO_MAX_LEN: usize = 2048;

/// A validated `return_to`: a path on the plane's own public origin that a browser flow
/// redirects to once it ends. It can never name another origin.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ReturnTo(String);

/// Why a `return_to` is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnToRefusal {
    /// It is empty.
    Empty,
    /// It does not start with `/`, so it is not a path on the plane's origin.
    NotAPath,
    /// It starts with `//`, which a browser reads as another host.
    NetworkPath,
    /// It holds a `\`, which some browsers read as `/`.
    Backslash,
    /// It holds an ASCII control or whitespace character.
    Control,
    /// It holds a character outside ASCII, which no `Location` header can carry as it is; a
    /// client percent-encodes it.
    NotAscii,
    /// Its path part holds `://`, an authority.
    Authority,
    /// Its path part holds `:`, a scheme.
    Scheme,
    /// It is longer than [`RETURN_TO_MAX_LEN`] bytes.
    TooLong,
}

impl fmt::Display for ReturnToRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "return_to is empty",
            Self::NotAPath => "return_to must start with /",
            Self::NetworkPath => "return_to must not start with //",
            Self::Backslash => "return_to must not hold a backslash",
            Self::Control => "return_to must not hold a control or whitespace character",
            Self::NotAscii => "return_to must be ASCII, with any other character percent-encoded",
            Self::Authority => "return_to must not name an authority",
            Self::Scheme => "return_to must not name a scheme",
            Self::TooLong => "return_to is too long",
        })
    }
}

impl std::error::Error for ReturnToRefusal {}

impl ReturnTo {
    /// Validates `value` as a path on the plane's own origin. The checks run in this order
    /// and the first that matches is returned:
    ///
    /// 1. [`ReturnToRefusal::Empty`] for an empty value;
    /// 2. [`ReturnToRefusal::TooLong`] over [`RETURN_TO_MAX_LEN`] bytes;
    /// 3. [`ReturnToRefusal::NotAPath`] when it does not start with `/`;
    /// 4. [`ReturnToRefusal::NetworkPath`] when it starts with `//`;
    /// 5. [`ReturnToRefusal::Backslash`] for any `\`;
    /// 6. [`ReturnToRefusal::Control`] for any ASCII control or whitespace character;
    /// 7. [`ReturnToRefusal::NotAscii`] for any character outside ASCII;
    /// 8. [`ReturnToRefusal::Authority`] when the path part, before the first `?` or `#`,
    ///    holds `://`, and [`ReturnToRefusal::Scheme`] when it holds any other `:`.
    ///
    /// A query or fragment may hold a URL, such as `/search?q=http://x`. A value that passes is
    /// printable ASCII, so it is a valid `Location` path as it stands, and a percent-encoding in
    /// it, such as `%C3%A9` or `%26`, is kept as written.
    ///
    /// # Errors
    ///
    /// The first [`ReturnToRefusal`] that matches.
    pub fn parse(value: &str) -> Result<Self, ReturnToRefusal> {
        if value.is_empty() {
            return Err(ReturnToRefusal::Empty);
        }
        if value.len() > RETURN_TO_MAX_LEN {
            return Err(ReturnToRefusal::TooLong);
        }
        if !value.starts_with('/') {
            return Err(ReturnToRefusal::NotAPath);
        }
        if value.starts_with("//") {
            return Err(ReturnToRefusal::NetworkPath);
        }
        if value.contains('\\') {
            return Err(ReturnToRefusal::Backslash);
        }
        if value
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return Err(ReturnToRefusal::Control);
        }
        if !value.is_ascii() {
            return Err(ReturnToRefusal::NotAscii);
        }
        let path = value.split(['?', '#']).next().unwrap_or_default();
        if path.contains("://") {
            return Err(ReturnToRefusal::Authority);
        }
        if path.contains(':') {
            return Err(ReturnToRefusal::Scheme);
        }
        Ok(Self(value.to_owned()))
    }

    /// The validated path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The validated path, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}
