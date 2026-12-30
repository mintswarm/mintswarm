//! The store of the plane's auth records (design #634 §5): identities and their login bindings,
//! sessions, pre-sessions, host confirmations, accepted ownership states, GitHub links and user
//! action records, in the tables of migration `auth_records`, the token login provider's
//! static login tokens, in the table of migration `login_tokens` ([`login_tokens`]), and the
//! github login provider's device logins ([`device_logins`]) and the RepoRole cache's entries
//! ([`repo_roles`]), in the tables of migration `github_login`. Migration `pre_session_provider`
//! adds a pre-session's login provider and a web device login's user code and verification URL.
//! Migration `app_grants` adds the envoy's grants cache and its drop epoch ([`app_grants`]).
//!
//! - **Transactions.** Every function runs in the caller's [`PgTx`](crate::ext::PgTx), under
//!   its answer limit, so a GitHub link, its token entry in the SecretStore and the rows written
//!   beside them commit or roll back together.
//! - **Uniqueness.** One login binding per provider and subject, at most one link per identity,
//!   a GitHub user id linked to at most one identity per tenant, one session per token hash,
//!   and one static login token per name and per token hash. A write that breaks one is
//!   [`AuthStoreError::Conflict`] naming its rule.
//! - **Tenant.** Only `github_links` carries a tenant, which the caller passes in from its
//!   [`Tenancy`](crate::ext::Tenancy).
//! - **Hashes.** A session token, a static login token, a pre-session's key, a host
//!   confirmation's code and a device login's handle are held only as their SHA-256
//!   ([`TokenHash`]), never as the value.
//! - **auth.v1 names.** The client kind, the link state and the action kind are stored as their
//!   auth.v1 value names and parsed with the generated `from_str_name` on write and on read. A
//!   name that is not one, or the `*_UNSPECIFIED` name, is [`AuthStoreError::UnknownName`].
//!   [`links::insert`] and [`links::update`] write only the link states `active` and
//!   `revoked`; any other is [`AuthStoreError::Unwritable`], and the broken state is written
//!   only by the crate-private `links::set_state`, for the broken-link transition.
//! - **Link lock.** [`links::lock`] takes a link's row with `FOR UPDATE`, waiting at most
//!   [`LINK_LOCK_WAIT`], and fails as [`AuthStoreError::LockTimeout`] after that.
//! - **Session lock.** [`sessions::lock`] takes a session's row with `FOR UPDATE`, waiting at
//!   most [`SESSION_LOCK_WAIT`], and fails as [`AuthStoreError::LockTimeout`] after that. An
//!   admin action's window step re-checks and resets the admin window under it.
//! - **Precision.** Times and durations are kept to the microsecond, the precision of
//!   `timestamptz`.
//! - **Aborted transactions.** After a [`AuthStoreError::Conflict`] or a
//!   [`AuthStoreError::LockTimeout`] the server has aborted the transaction; its session is
//!   intact, so the caller rolls back.
//!
//! No error shows a pre-session's flow values, and the store never logs a row.

use std::time::Duration;

use mintswarm_domain::auth::TokenHash;
use tokio_postgres::error::SqlState;

use crate::ext::PgTxError;
use crate::limited::{SessionFailure, StatementError};
use crate::queue::LOCK_WAIT_DEFAULT;
use crate::watch::PgWatchLogError;

pub mod accepted;
pub mod actions;
pub mod app_grants;
pub mod device_logins;
pub mod identities;
pub mod links;
#[cfg(all(test, feature = "pg-tests"))]
mod links_test;
pub mod login_tokens;
mod names;
#[cfg(test)]
mod names_test;
mod one_time;
pub mod repo_roles;
pub mod sessions;

pub use identities::bindings;
pub use one_time::{Consumed, host_confirmations, pre_sessions};

/// How long [`links::lock`] waits for a GitHub link's row lock: 5 seconds, at most the
/// [`PgTx`](crate::ext::PgTx)'s lock wait, so the server's lock error always comes before the
/// answer limit.
pub const LINK_LOCK_WAIT: Duration = Duration::from_secs(5);

const _: () = assert!(
    LINK_LOCK_WAIT.as_nanos() <= LOCK_WAIT_DEFAULT.as_nanos(),
    "the link lock wait stays within the PgTx lock wait"
);

/// How long [`sessions::lock`] waits for a session's row lock: 5 seconds, at most the
/// [`PgTx`](crate::ext::PgTx)'s lock wait, so the server's lock error always comes before the
/// answer limit.
pub const SESSION_LOCK_WAIT: Duration = Duration::from_secs(5);

const _: () = assert!(
    SESSION_LOCK_WAIT.as_nanos() <= LOCK_WAIT_DEFAULT.as_nanos(),
    "the session lock wait stays within the PgTx lock wait"
);

/// A uniqueness rule of the auth records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uniqueness {
    /// One login binding per provider and subject.
    Binding,
    /// At most one GitHub link per identity.
    LinkIdentity,
    /// A GitHub user id linked to at most one identity per tenant.
    LinkGitHubUser,
    /// One session per token hash.
    SessionToken,
    /// One static login token per name, across the installation.
    LoginTokenName,
    /// One static login token per token hash.
    LoginTokenHash,
    /// One user action record claimed per echo delivery.
    EchoDelivery,
}

impl Uniqueness {
    /// The rule of the constraint `name`, when it is one of these.
    fn of_constraint(name: &str) -> Option<Self> {
        match name {
            "login_bindings_pkey" => Some(Self::Binding),
            "github_links_pkey" => Some(Self::LinkIdentity),
            "github_links_tenant_github_user_key" => Some(Self::LinkGitHubUser),
            "sessions_token_hash_key" => Some(Self::SessionToken),
            "login_tokens_pkey" => Some(Self::LoginTokenName),
            "login_tokens_token_hash_key" => Some(Self::LoginTokenHash),
            "user_actions_echo_delivery_id" => Some(Self::EchoDelivery),
            _ => None,
        }
    }
}

impl std::fmt::Display for Uniqueness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Binding => "one login binding per provider and subject",
            Self::LinkIdentity => "at most one GitHub link per identity",
            Self::LinkGitHubUser => "one identity per GitHub user id in a tenant",
            Self::SessionToken => "one session per token hash",
            Self::LoginTokenName => "one login token per name",
            Self::LoginTokenHash => "one login token per token hash",
            Self::EchoDelivery => "one user action record per echo delivery",
        })
    }
}

/// Why a call of the auth store failed. No case shows a token, a code or a pre-session's flow
/// values.
#[derive(Debug, thiserror::Error)]
pub enum AuthStoreError {
    /// A statement of the transaction failed.
    #[error("the auth store's transaction failed")]
    Tx(#[source] PgTxError),
    /// A name written or read is not a value name of its auth.v1 enum, or is its
    /// `*_UNSPECIFIED` name.
    #[error("{name:?} is not a name of the auth.v1 enum of {column}")]
    UnknownName {
        /// The column, as `table.column`.
        column: &'static str,
        /// The name.
        name: String,
    },
    /// A link state that [`links::insert`] and [`links::update`] do not write: only the
    /// broken-link transition writes it. Nothing is sent.
    #[error("{name:?} in {column} is written only by its own transition")]
    Unwritable {
        /// The column, as `table.column`.
        column: &'static str,
        /// The name.
        name: String,
    },
    /// The write breaks a uniqueness rule; the transaction is aborted.
    #[error("the write breaks the rule of {0}")]
    Conflict(Uniqueness),
    /// A GitHub link's row lock was not granted within [`LINK_LOCK_WAIT`], or a session's within
    /// [`SESSION_LOCK_WAIT`] (SQLSTATE `55P03`); the transaction is aborted, and the call can be
    /// retried in a new one.
    #[error("the GitHub link's or session's row lock was not granted in time")]
    LockTimeout,
    /// A value of a record cannot be stored in its column's range.
    #[error("{field} cannot be stored in its column's range")]
    Unrepresentable {
        /// The record's field.
        field: &'static str,
    },
    /// A stored value is out of its record's range.
    #[error("the stored {column} is out of its record's range")]
    Corrupt {
        /// The column, as `table.column`.
        column: &'static str,
    },
    /// The `availability.link_changed` append in the link write's transaction failed, so the
    /// link write fails with it.
    #[error("the link change's watch event could not be appended")]
    WatchLog(#[source] PgWatchLogError),
}

impl AuthStoreError {
    /// Whether what was sent may have been committed all the same.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Tx(error) => error.may_have_committed(),
            Self::WatchLog(error) => error.may_have_committed(),
            Self::UnknownName { .. }
            | Self::Unwritable { .. }
            | Self::Conflict(_)
            | Self::LockTimeout
            | Self::Unrepresentable { .. }
            | Self::Corrupt { .. } => false,
        }
    }
}

impl From<StatementError> for AuthStoreError {
    /// A unique violation of a rule's constraint is [`AuthStoreError::Conflict`]; anything else
    /// is [`AuthStoreError::Tx`].
    fn from(error: StatementError) -> Self {
        if let StatementError::Postgres(postgres) = &error
            && let Some(db) = postgres.as_db_error()
            && *db.code() == SqlState::UNIQUE_VIOLATION
            && let Some(rule) = db.constraint().and_then(Uniqueness::of_constraint)
        {
            return Self::Conflict(rule);
        }
        Self::Tx(error.into())
    }
}

impl SessionFailure for AuthStoreError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Tx(error) => error.keeps_session(),
            Self::WatchLog(error) => error.keeps_session(),
            Self::UnknownName { .. }
            | Self::Unwritable { .. }
            | Self::Conflict(_)
            | Self::LockTimeout
            | Self::Unrepresentable { .. }
            | Self::Corrupt { .. } => true,
        }
    }
}

/// A lock wait that ran out is [`AuthStoreError::LockTimeout`]; anything else as
/// [`From<StatementError>`] maps it.
fn lock_error(error: StatementError) -> AuthStoreError {
    match &error {
        StatementError::Postgres(postgres)
            if postgres.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) =>
        {
            AuthStoreError::LockTimeout
        }
        _ => error.into(),
    }
}

/// `duration` in whole microseconds, sub-microsecond parts dropped;
/// [`AuthStoreError::Unrepresentable`] as `field` when it does not fit a `bigint`.
fn micros(duration: Duration, field: &'static str) -> Result<i64, AuthStoreError> {
    i64::try_from(duration.as_micros()).map_err(|_| AuthStoreError::Unrepresentable { field })
}

/// The duration of `micros` stored microseconds; [`AuthStoreError::Corrupt`] as `column` when
/// negative.
fn duration(micros: i64, column: &'static str) -> Result<Duration, AuthStoreError> {
    u64::try_from(micros)
        .map(Duration::from_micros)
        .map_err(|_| AuthStoreError::Corrupt { column })
}

/// The hash `bytes` holds; [`AuthStoreError::Corrupt`] as `column` unless it is 32 bytes.
fn token_hash(bytes: &[u8], column: &'static str) -> Result<TokenHash, AuthStoreError> {
    <[u8; 32]>::try_from(bytes)
        .map(TokenHash)
        .map_err(|_| AuthStoreError::Corrupt { column })
}
