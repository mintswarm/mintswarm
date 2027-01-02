//! `mintswarm-server login-tokens`: the host commands over the static login tokens of the
//! plane's token login providers, in `login_tokens`.
//!
//! - `login-tokens create` mints a token of 256 random bits for a token provider of the settings,
//!   stores it under its name, unique across the installation, with an expiry `--expires-in`
//!   whole days ahead ([`DEFAULT_EXPIRES_IN_DAYS`] by default), and prints it alone on stdout,
//!   once: only its SHA-256 is stored.
//! - `login-tokens revoke NAME` revokes a token, keeping an earlier revocation, and
//!   `login-tokens remove NAME` removes it; either ends the token's sessions at their next
//!   request, without a restart.
//! - `login-tokens list` prints each token's name, provider, creation, expiry and state, never a
//!   token or a hash.
//!
//! Each gives 0 when done, [`REFUSED`] for a bad argument or a provider that is not a token
//! provider, and [`FAILED`] for a database failure, an unknown name or a name already taken.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::{Duration, SystemTime};

use mintswarm_config::{ProviderKind, ProviderSettings};
use mintswarm_core::auth_service::{host_pool, mint_login_token};
use mintswarm_core::auth_store::{AuthStoreError, Uniqueness, login_tokens};
use mintswarm_core::ext::{PgTx, PgTxError};
use mintswarm_core::plane::Config;
use mintswarm_domain::auth::{LoginToken, TokenHash};
use mintswarm_domain::ids::ProviderId;
use mintswarm_domain::time::format_rfc3339_utc;

use crate::token::error_line;

/// The exit code of a refusal before the database is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure in or after reaching the database.
pub const FAILED: u8 = 1;

/// How many days a new token lasts when `--expires-in` is not given.
pub const DEFAULT_EXPIRES_IN_DAYS: u32 = 90;

/// The most days `--expires-in` takes: 100 years, well inside Postgres's `timestamptz` range.
pub const MAX_EXPIRES_IN_DAYS: u32 = 36_500;

/// One day.
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What is asked for, as given on the command line: one variant per subcommand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// `login-tokens create`.
    Create {
        /// The token provider the token signs in through.
        provider: String,
        /// The token's name.
        name: String,
        /// How many whole days the token lasts, above 0 and at most [`MAX_EXPIRES_IN_DAYS`].
        expires_in_days: u32,
    },
    /// `login-tokens revoke`.
    Revoke {
        /// The token's name.
        name: String,
    },
    /// `login-tokens remove`.
    Remove {
        /// The token's name.
        name: String,
    },
    /// `login-tokens list`.
    List,
}

impl Request {
    /// The subcommand's name, as `login-tokens <sub>`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Create { .. } => "login-tokens create",
            Self::Revoke { .. } => "login-tokens revoke",
            Self::Remove { .. } => "login-tokens remove",
            Self::List => "login-tokens list",
        }
    }
}

/// Why a `login-tokens` subcommand did not finish. No case shows a token.
#[derive(Debug, thiserror::Error)]
enum LoginTokensError {
    #[error("the token name must not be empty")]
    EmptyName,
    #[error("--expires-in must be a whole number of days from 1 to {MAX_EXPIRES_IN_DAYS}")]
    Expiry,
    #[error("the settings name no provider {0:?}")]
    UnknownProvider(String),
    #[error("the provider {0:?} is not a token provider")]
    NotToken(String),
    #[error("no random token could be made")]
    Mint,
    #[error("the database connection pool could not be built")]
    Pool,
    #[error("the plane's database failed")]
    Tx(#[source] PgTxError),
    #[error("the plane's database failed")]
    Store(#[source] AuthStoreError),
    #[error("a login token is already named {0:?}")]
    Taken(String),
    #[error("no login token is named {0:?}")]
    Unknown(String),
    #[error("the output could not be written to stdout")]
    Write,
}

impl LoginTokensError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::EmptyName | Self::Expiry | Self::UnknownProvider(_) | Self::NotToken(_) => {
                REFUSED
            }
            Self::Mint
            | Self::Pool
            | Self::Tx(_)
            | Self::Store(_)
            | Self::Taken(_)
            | Self::Unknown(_)
            | Self::Write => FAILED,
        }
    }
}

/// Runs a `login-tokens` subcommand on the database `config` names, with the login providers of
/// the settings `providers`, writing what it prints to `stdout`. Gives 0 when done; otherwise
/// writes nothing to `stdout` and one `mintswarm-server login-tokens <sub>: ` line to `stderr`,
/// and gives [`REFUSED`] or [`FAILED`] as the module says.
pub async fn run(
    request: &Request,
    providers: &BTreeMap<ProviderId, ProviderSettings>,
    config: &Config,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match execute(request, providers, config, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(request.name(), &error));
            error.exit_code()
        }
    }
}

async fn execute(
    request: &Request,
    providers: &BTreeMap<ProviderId, ProviderSettings>,
    config: &Config,
    stdout: &mut impl Write,
) -> Result<(), LoginTokensError> {
    if let Request::Create {
        provider,
        name,
        expires_in_days,
    } = request
    {
        check_create(providers, provider, name, *expires_in_days)?;
    }
    let pool = host_pool(config).map_err(|_| LoginTokensError::Pool)?;
    let tx = PgTx::begin(&pool).await.map_err(LoginTokensError::Tx)?;
    let done = in_tx(&tx, request).await;
    let output = match done {
        Ok(output) => output,
        Err(error) => {
            // The command fails either way; a failed rollback closes the connection.
            let _ = tx.rollback().await;
            return Err(error);
        }
    };
    tx.commit().await.map_err(LoginTokensError::Tx)?;
    stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| LoginTokensError::Write)
}

/// Refuses a create of `name` for `provider` lasting `days`, before the database is reached,
/// unless the name is not empty, the days are above 0 and the provider is a token provider of
/// `providers`.
fn check_create(
    providers: &BTreeMap<ProviderId, ProviderSettings>,
    provider: &str,
    name: &str,
    days: u32,
) -> Result<(), LoginTokensError> {
    if name.is_empty() {
        return Err(LoginTokensError::EmptyName);
    }
    if days == 0 || days > MAX_EXPIRES_IN_DAYS {
        return Err(LoginTokensError::Expiry);
    }
    match providers.get(&ProviderId(provider.to_owned())) {
        None => Err(LoginTokensError::UnknownProvider(provider.to_owned())),
        Some(settings) => match settings.kind {
            ProviderKind::Token => Ok(()),
            ProviderKind::GitHub(_) | ProviderKind::Oidc(_) | ProviderKind::Proxy(_) => {
                Err(LoginTokensError::NotToken(provider.to_owned()))
            }
        },
    }
}

/// Runs `request` in `tx` and gives what it prints.
async fn in_tx(tx: &PgTx, request: &Request) -> Result<String, LoginTokensError> {
    let now = whole_micros(SystemTime::now());
    match request {
        Request::Create {
            provider,
            name,
            expires_in_days,
        } => {
            let token = mint_login_token().map_err(|_| LoginTokensError::Mint)?;
            let stored = LoginToken {
                name: name.clone(),
                provider: ProviderId(provider.clone()),
                token_hash: TokenHash::of(token.as_bytes()),
                created_at: now,
                expires_at: DAY
                    .checked_mul(*expires_in_days)
                    .and_then(|ahead| now.checked_add(ahead))
                    .ok_or(LoginTokensError::Expiry)?,
                revoked_at: None,
            };
            login_tokens::insert(tx, &stored)
                .await
                .map_err(|error| match error {
                    AuthStoreError::Conflict(Uniqueness::LoginTokenName) => {
                        LoginTokensError::Taken(name.clone())
                    }
                    other => LoginTokensError::Store(other),
                })?;
            Ok(format!("{token}\n"))
        }
        Request::Revoke { name } => {
            if login_tokens::revoke(tx, name, now)
                .await
                .map_err(LoginTokensError::Store)?
            {
                Ok(String::new())
            } else {
                Err(LoginTokensError::Unknown(name.clone()))
            }
        }
        Request::Remove { name } => {
            if login_tokens::remove(tx, name)
                .await
                .map_err(LoginTokensError::Store)?
            {
                Ok(String::new())
            } else {
                Err(LoginTokensError::Unknown(name.clone()))
            }
        }
        Request::List => {
            let tokens = login_tokens::list(tx)
                .await
                .map_err(LoginTokensError::Store)?;
            Ok(tokens
                .iter()
                .map(|token| list_line(token, now))
                .collect::<String>())
        }
    }
}

/// One `list` line of `token` at `now`: its name, provider, creation, expiry and state, tab
/// separated; never the token or its hash.
fn list_line(token: &LoginToken, now: SystemTime) -> String {
    let state = if token.revoked_at.is_some() {
        "revoked"
    } else if now >= token.expires_at {
        "expired"
    } else {
        "active"
    };
    format!(
        "{}\t{}\t{}\t{}\t{state}\n",
        token.name,
        token.provider.0,
        format_rfc3339_utc(token.created_at),
        format_rfc3339_utc(token.expires_at),
    )
}

/// `at` with its sub-microsecond part dropped, the precision `timestamptz` keeps.
fn whole_micros(at: SystemTime) -> SystemTime {
    let since = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    SystemTime::UNIX_EPOCH
        + Duration::from_micros(u64::try_from(since.as_micros()).unwrap_or(u64::MAX))
}
