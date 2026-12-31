//! The private keys of the factory's Apps, the bee and the keeper, as `serve` reads them from the
//! SecretStore entries that `apps.<role>.private_key` names, and the token clients built from
//! them.
//!
//! - **One read.** [`read_app_keys`] reads every wanted entry in one [`PgTx`], which it rolls
//!   back. A role absent from `apps`, or with no `private_key`, is [`AppKeyError::Absent`] and
//!   reads nothing.
//! - **Waiting.** While the database cannot be reached (no connection, no answer, no pooled
//!   connection), or the transaction cannot begin, the whole read is tried again every interval, and reported only when the
//!   failure's class changes. It never gives up on its own, so its caller races it against its
//!   stop. Every other outcome is final for its entry: no version is [`AppKeyError::NoVersion`],
//!   and an answered statement error, such as a missing table, or a version that does not decrypt
//!   is [`AppKeyError::Read`].
//! - **Clients.** [`app_token_client`] checks that an entry's bytes sign an App JWT as the App id
//!   `apps.<role>.id`, then builds the [`TokenClient`] that mints from them held in memory, as
//!   that App id. It sends no request.
//! - **Logins.** [`bot_login`] is an App's bot login, `<slug>[bot]`.
//!
//! No error carries or shows key bytes: each names the role's `apps` key and the entry only.

use std::collections::BTreeMap;
use std::mem::{Discriminant, discriminant};
use std::time::Duration;

use deadpool_postgres::Pool;
use mintswarm_config::AppSettings;
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::project::AppRole;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{Clock, JwtError, Sources, TokenClient, TokenError, app_id_jwt};

use crate::ext::{PgSecretStore, PgTx, PgTxError, SecretEntry, SecretStore, SecretStoreError};
use crate::limited::SessionFailure;

/// Why an App's key could not be read, or its token client built. It names the role's `apps`
/// key, and the entry when there is one, and never carries key bytes.
#[derive(Debug, thiserror::Error)]
pub enum AppKeyError {
    /// The role is absent from `apps`, or has no `private_key`.
    #[error("apps.{role} is absent, or names no private_key")]
    Absent {
        /// The App's role.
        role: AppRole,
    },
    /// The entry `apps.<role>.private_key` names has no version.
    #[error("the secret entry `{}` that apps.{role}.private_key names has no version", .entry.0)]
    NoVersion {
        /// The App's role.
        role: AppRole,
        /// The entry.
        entry: SecretRef,
    },
    /// The entry could not be read: a statement the database answered with an error, or a
    /// version that does not decrypt.
    #[error("the secret entry `{}` that apps.{role}.private_key names cannot be read", .entry.0)]
    Read {
        /// The App's role.
        role: AppRole,
        /// The entry.
        entry: SecretRef,
        /// Why.
        source: SecretStoreError,
    },
    /// The entry's bytes do not sign an App JWT.
    #[error(
        "the secret entry `{}` that apps.{role}.private_key names does not hold a key that signs \
         an App JWT",
        .entry.0
    )]
    KeyCheck {
        /// The App's role.
        role: AppRole,
        /// The entry.
        entry: SecretRef,
        /// Why.
        source: JwtError,
    },
    /// The token client could not be built.
    #[error("cannot build the token client of apps.{role}")]
    Client {
        /// The App's role.
        role: AppRole,
        /// Why.
        source: TokenError,
    },
}

/// The entry of each of `roles` that `apps` names, read with `store` in one transaction on
/// `pool`, as the module doc describes. While the database cannot be reached it calls `report`
/// whenever the failure's class changes, waits `interval` and reads again; it never gives up on
/// its own. Every role of `roles` has a result.
pub async fn read_app_keys(
    pool: &Pool,
    store: &PgSecretStore,
    apps: &BTreeMap<AppRole, AppSettings>,
    roles: &[AppRole],
    interval: Duration,
    mut report: impl FnMut(&SecretStoreError) + Send,
) -> BTreeMap<AppRole, Result<SecretEntry, AppKeyError>> {
    let mut reported: Option<Discriminant<PgTxError>> = None;
    loop {
        match read_once(pool, store, apps, roles).await {
            Ok(read) => return read,
            Err(error) => {
                let class = match &error {
                    SecretStoreError::Tx(tx) => Some(discriminant(tx)),
                    SecretStoreError::Encrypt { .. } | SecretStoreError::Decrypt { .. } => None,
                };
                if reported.is_none() || reported != class {
                    reported = class;
                    report(&error);
                }
                tokio::time::sleep(interval).await;
            }
        }
    }
}

/// One try of [`read_app_keys`]: its results, or the failure that shows the database cannot be
/// reached.
async fn read_once(
    pool: &Pool,
    store: &PgSecretStore,
    apps: &BTreeMap<AppRole, AppSettings>,
    roles: &[AppRole],
) -> Result<BTreeMap<AppRole, Result<SecretEntry, AppKeyError>>, SecretStoreError> {
    let mut read = BTreeMap::new();
    let mut wanted = Vec::new();
    for &role in roles {
        match apps.get(&role).and_then(|app| app.private_key.as_ref()) {
            Some(entry) => wanted.push((role, entry)),
            None => {
                read.insert(role, Err(AppKeyError::Absent { role }));
            }
        }
    }
    if wanted.is_empty() {
        return Ok(read);
    }
    // A transaction that cannot begin is waited out, as no entry has been read on it.
    let tx = PgTx::begin(pool).await.map_err(SecretStoreError::Tx)?;
    // A statement error aborts the transaction, so an entry read after it fails too, final all
    // the same; a version that does not decrypt leaves the transaction usable.
    for (role, entry) in wanted {
        let result = match store.read(&tx, entry).await {
            Ok(Some(value)) => Ok(value),
            Ok(None) => Err(AppKeyError::NoVersion {
                role,
                entry: entry.clone(),
            }),
            Err(error) if !error.keeps_session() => return Err(error),
            Err(source) => Err(AppKeyError::Read {
                role,
                entry: entry.clone(),
                source,
            }),
        };
        read.insert(role, result);
    }
    // Nothing was written: a failed rollback closes the connection, and the server rolls back.
    let _ = tx.rollback().await;
    Ok(read)
}

/// The token client of the App `apps.<role>` that `app` gives, on the API at `api_base`, minting
/// as the App id `app.id` from the bytes of `entry` held in memory, on `clock`. The bytes are
/// first checked to sign an App JWT at `clock`'s time. The client carries `sources`, the token
/// sources of the caller's project records. It sends no request.
///
/// # Errors
///
/// [`AppKeyError::KeyCheck`] when the bytes do not sign, naming the entry `app.private_key`
/// gives, and [`AppKeyError::Client`] when the client cannot be built.
pub fn app_token_client(
    api_base: &str,
    role: AppRole,
    app: &AppSettings,
    entry: &SecretEntry,
    clock: Clock,
    sources: Sources,
) -> Result<TokenClient, AppKeyError> {
    app_id_jwt(app.id, &entry.value, clock.now()).map_err(|source| AppKeyError::KeyCheck {
        role,
        entry: app
            .private_key
            .clone()
            .unwrap_or_else(|| SecretRef(String::new())),
        source,
    })?;
    TokenClient::with_app_key(api_base, app.id, entry.value.clone(), clock, sources)
        .map_err(|source| AppKeyError::Client { role, source })
}

/// The bot login of the App `app`: its slug and `[bot]`.
pub fn bot_login(app: &AppSettings) -> Login {
    Login(format!("{}[bot]", app.slug))
}
