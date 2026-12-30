//! Device logins, in `device_logins`: one device-flow login of a login provider in progress,
//! until it is granted, refused or expires. `BeginLogin`, the HTTP edge's web device
//! fallback and `BeginLink` start one. The web device fallback's and `BeginLink`'s device login is
//! paired with a pre-session whose key hash is its handle hash, and the pre-session sweep
//! deletes it together with that pre-session.
//!
//! A device login is found by the SHA-256 of the handle its client polls with, which is never
//! stored. The issuer's device code is held only sealed, with the nonce it was sealed under; the key
//! is derived from the handle, so the row alone never reveals the code. [`claim_poll`] takes the
//! next poll in one statement, so of two concurrent polls only one goes to the issuer, and
//! [`consume`] deletes the row and returns it in one statement, so of two concurrent consumes
//! only one finds it.
//!
//! A device login the HTTP edge starts for the web device fallback also keeps what GitHub asked
//! the person to enter, the user code and the verification URL ([`DeviceShown`]), which the edge's
//! poll route shows the browser; columns `user_code` and `verification_uri` of migration
//! `pre_session_provider`.

use std::fmt;
use std::time::{Duration, SystemTime};

use mintswarm_domain::auth::{ClientKindName, TokenHash};
use mintswarm_domain::ids::ProviderId;
use tokio_postgres::Row;

use super::names;
use super::{AuthStoreError, duration, micros, token_hash};
use crate::ext::PgTx;

/// The length of a device login's nonce: XChaCha20-Poly1305's 24 bytes.
pub const NONCE_LEN: usize = 24;

/// One device-flow login in progress. Its `Debug` output redacts the sealed device code.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceLogin {
    /// The SHA-256 of the handle the client polls with.
    pub handle_hash: TokenHash,
    /// The login provider the login goes through.
    pub provider: ProviderId,
    /// The client kind, as its auth.v1 `ClientKind` value name.
    pub client_kind: ClientKindName,
    /// The requesting host; absent when the login named none.
    pub host: Option<String>,
    /// The issuer's device code, sealed under a key derived from the handle.
    pub sealed_code: Vec<u8>,
    /// The nonce the device code was sealed under.
    pub nonce: [u8; NONCE_LEN],
    /// The least time between two polls to the issuer.
    pub interval: Duration,
    /// The earliest time of the next poll to the issuer.
    pub next_poll_at: SystemTime,
    /// When the issuer's device code expires.
    pub expires_at: SystemTime,
    pub created_at: SystemTime,
    /// What the person enters at GitHub, kept for a web device login only.
    pub shown: Option<DeviceShown>,
}

/// What GitHub asks the person of a device login to enter, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceShown {
    /// The user code the person enters.
    pub user_code: String,
    /// The page the person enters it on.
    pub verification_uri: String,
}

impl fmt::Debug for DeviceLogin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceLogin")
            .field("handle_hash", &self.handle_hash)
            .field("provider", &self.provider)
            .field("client_kind", &self.client_kind)
            .field("host", &self.host)
            .field("sealed_code", &"[redacted]")
            .field("interval", &self.interval)
            .field("next_poll_at", &self.next_poll_at)
            .field("expires_at", &self.expires_at)
            .field("created_at", &self.created_at)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

/// The columns of a device login, in order.
macro_rules! columns {
    () => {
        "handle_hash, provider, client_kind, host, sealed_code, nonce, interval_us, \
         next_poll_at, expires_at, created_at, user_code, verification_uri"
    };
}

/// Adds a device login, every column in order.
const INSERT: &str = concat!(
    "INSERT INTO mintswarm.device_logins (",
    columns!(),
    ") VALUES ($1::bytea, $2::text, $3::text, $4::text, $5::bytea, $6::bytea, $7::bigint, \
     $8::timestamptz, $9::timestamptz, $10::timestamptz, $11::text, $12::text)"
);

/// The device login of handle hash `$1`.
const FIND: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM mintswarm.device_logins WHERE handle_hash = $1::bytea"
);

/// Sets the next poll of device login `$1` to `$2` and its interval to `$3` microseconds.
const SET_POLL: &str = "UPDATE mintswarm.device_logins \
     SET next_poll_at = $2::timestamptz, interval_us = $3::bigint WHERE handle_hash = $1::bytea";

/// Moves the next poll of device login `$1` to one interval after `$2`, when it is due at `$2`,
/// returning the login with its new next poll.
const CLAIM_POLL: &str = concat!(
    "UPDATE mintswarm.device_logins \
     SET next_poll_at = $2::timestamptz + interval_us * interval '1 microsecond' \
     WHERE handle_hash = $1::bytea AND next_poll_at <= $2::timestamptz RETURNING ",
    columns!()
);

/// Deletes device login `$1`, returning it.
const CONSUME: &str = concat!(
    "DELETE FROM mintswarm.device_logins WHERE handle_hash = $1::bytea RETURNING ",
    columns!()
);

/// Deletes device login `$1`.
const DELETE: &str = "DELETE FROM mintswarm.device_logins WHERE handle_hash = $1::bytea";

/// Deletes the device logins expired at `$1`.
const DELETE_EXPIRED: &str =
    "DELETE FROM mintswarm.device_logins WHERE expires_at <= $1::timestamptz";

/// Adds `login`. Its client kind is checked before any statement is sent.
pub async fn insert(tx: &PgTx, login: &DeviceLogin) -> Result<(), AuthStoreError> {
    names::client_kind(&login.client_kind.0)?;
    let interval = micros(login.interval, "DeviceLogin::interval")?;
    tx.limited()
        .execute(
            INSERT,
            &[
                &login.handle_hash.0.as_slice(),
                &login.provider.0,
                &login.client_kind.0,
                &login.host,
                &login.sealed_code,
                &login.nonce.as_slice(),
                &interval,
                &login.next_poll_at,
                &login.expires_at,
                &login.created_at,
                &login.shown.as_ref().map(|shown| &shown.user_code),
                &login.shown.as_ref().map(|shown| &shown.verification_uri),
            ],
        )
        .await?;
    Ok(())
}

/// The device login whose handle hashes to `hash`, if there is one.
pub async fn find(tx: &PgTx, hash: &TokenHash) -> Result<Option<DeviceLogin>, AuthStoreError> {
    let row = tx.limited().query_opt(FIND, &[&hash.0.as_slice()]).await?;
    row.map(|row| device_login(&row)).transpose()
}

/// Sets the next poll of the device login of `hash` to `next_poll_at`, with `interval`; false
/// when there is no such login.
pub async fn set_poll(
    tx: &PgTx,
    hash: &TokenHash,
    next_poll_at: SystemTime,
    interval: Duration,
) -> Result<bool, AuthStoreError> {
    let interval = micros(interval, "DeviceLogin::interval")?;
    Ok(tx
        .limited()
        .execute(SET_POLL, &[&hash.0.as_slice(), &next_poll_at, &interval])
        .await?
        == 1)
}

/// Claims the poll of the device login of `hash` due at `now`: its next poll moves to one
/// interval after `now`, and it is given with that next poll. `None` when there is no such login or
/// its next poll is not due, so of two concurrent claims only one gets it.
pub async fn claim_poll(
    tx: &PgTx,
    hash: &TokenHash,
    now: SystemTime,
) -> Result<Option<DeviceLogin>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(CLAIM_POLL, &[&hash.0.as_slice(), &now])
        .await?;
    row.map(|row| device_login(&row)).transpose()
}

/// Deletes the device login of `hash` and gives it, or `None` when there is none: of two
/// concurrent consumes, only one finds it.
pub async fn consume(tx: &PgTx, hash: &TokenHash) -> Result<Option<DeviceLogin>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(CONSUME, &[&hash.0.as_slice()])
        .await?;
    row.map(|row| device_login(&row)).transpose()
}

/// Deletes the device login of `hash`; false when there is none.
pub async fn delete(tx: &PgTx, hash: &TokenHash) -> Result<bool, AuthStoreError> {
    Ok(tx.limited().execute(DELETE, &[&hash.0.as_slice()]).await? == 1)
}

/// Deletes every device login expired at `now`, giving how many.
pub async fn delete_expired(tx: &PgTx, now: SystemTime) -> Result<u64, AuthStoreError> {
    Ok(tx.limited().execute(DELETE_EXPIRED, &[&now]).await?)
}

/// The device login of `row`, in the columns' order.
fn device_login(row: &Row) -> Result<DeviceLogin, AuthStoreError> {
    let client_kind: String = row.get(2);
    names::client_kind(&client_kind)?;
    let nonce = <[u8; NONCE_LEN]>::try_from(row.get::<_, &[u8]>(5)).map_err(|_| {
        AuthStoreError::Corrupt {
            column: "device_logins.nonce",
        }
    })?;
    Ok(DeviceLogin {
        handle_hash: token_hash(row.get(0), "device_logins.handle_hash")?,
        provider: ProviderId(row.get(1)),
        client_kind: ClientKindName(client_kind),
        host: row.get(3),
        sealed_code: row.get(4),
        nonce,
        interval: duration(row.get(6), "device_logins.interval_us")?,
        next_poll_at: row.get(7),
        expires_at: row.get(8),
        created_at: row.get(9),
        shown: match (row.get::<_, Option<String>>(10), row.get(11)) {
            (Some(user_code), Some(verification_uri)) => Some(DeviceShown {
                user_code,
                verification_uri,
            }),
            _ => None,
        },
    })
}
