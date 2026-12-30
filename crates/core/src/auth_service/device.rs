//! The device-login bookkeeping every login provider with a device flow shares: the github
//! provider's device flow and the oidc provider's device authorisation grant.
//!
//! - **Sweep and store.** [`DeviceLogins::sweep`] deletes the expired device logins before a new
//!   one is stored ([`DeviceLogins::insert`]). The device code is sealed with XChaCha20-Poly1305
//!   under a key derived from the handle with HKDF-SHA256, the handle's hash as associated data
//!   ([`DeviceLogins::seal`], [`unseal`]), so the database alone never reveals it.
//! - **Poll.** [`DeviceLogins::claim`] takes the due poll in one statement
//!   ([`device_logins::claim_poll`]), so of concurrent calls only one goes to the issuer.
//!   [`DeviceLogins::next_poll`] honours a `slow_down`, and [`DeviceLogins::hold`] moves the next
//!   poll to the device code's expiry once the issuer has granted, so no other call polls the
//!   spent code. [`DeviceLogins::forget`] deletes a device login whose code is spent or refused.
//! - **Description.** [`request_description`] is the plane's description of a device-flow login
//!   request, which the client shows beside the user code.
//!
//! No error, `Debug` output or log carries a device code or a handle.

use std::fmt;
use std::time::{Duration, SystemTime};

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use deadpool_postgres::Pool;
use mintswarm_domain::auth::TokenHash;
use mintswarm_proto::auth::v1::ClientKind;
use ring::hkdf;
use ring::rand::{SecureRandom as _, SystemRandom};

use super::check::Clock;
use crate::auth_store::device_logins::{self, DeviceLogin, NONCE_LEN};
use crate::ext::{AuthError, PgTx};

/// The message of a login the plane's database could not serve.
pub(super) const DATABASE_FAILED: &str = "the plane's database failed";
/// The HKDF salt of a device code's sealing key.
const SEAL_SALT: &[u8] = b"mintswarm device login";
/// The HKDF info of a device code's sealing key.
const SEAL_INFO: &[u8] = b"github device code";

/// Why a poll of a device login gave no session. No case carries a credential.
#[derive(Debug, thiserror::Error)]
pub enum DevicePollError {
    /// The handle is unknown or expired, or the issuer no longer knows the device code.
    #[error("the device-flow handle is not known or has expired")]
    NotFound,
    /// The provider refuses or failed the login.
    #[error(transparent)]
    Login(AuthError),
}

/// The device logins of one login provider, on the plane's database.
#[derive(Clone)]
pub(super) struct DeviceLogins {
    pool: Pool,
    clock: Clock,
    random: SystemRandom,
}

impl fmt::Debug for DeviceLogins {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceLogins").finish_non_exhaustive()
    }
}

impl DeviceLogins {
    /// The device logins on `pool`, judging time by `clock`.
    pub(super) fn new(pool: Pool, clock: Clock) -> Self {
        Self {
            pool,
            clock,
            random: SystemRandom::new(),
        }
    }

    /// The time now, by the provider's clock.
    pub(super) fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// The random source handles and seals are made from.
    pub(super) fn random(&self) -> &SystemRandom {
        &self.random
    }

    /// Deletes the device logins expired at `now`.
    pub(super) async fn sweep(&self, now: SystemTime) -> Result<(), AuthError> {
        let unavailable = |_| AuthError::Unavailable(DATABASE_FAILED.to_owned());
        let tx = PgTx::begin(&self.pool).await.map_err(unavailable)?;
        match device_logins::delete_expired(&tx, now).await {
            Ok(_) => tx.commit().await.map_err(unavailable),
            Err(_) => {
                let _ = tx.rollback().await;
                Err(AuthError::Unavailable(DATABASE_FAILED.to_owned()))
            }
        }
    }

    /// Stores `stored`.
    pub(super) async fn insert(&self, stored: &DeviceLogin) -> Result<(), AuthError> {
        let unavailable = |_| AuthError::Unavailable(DATABASE_FAILED.to_owned());
        let tx = PgTx::begin(&self.pool).await.map_err(unavailable)?;
        match device_logins::insert(&tx, stored).await {
            Ok(()) => tx.commit().await.map_err(unavailable),
            Err(_) => {
                let _ = tx.rollback().await;
                Err(AuthError::Unavailable(DATABASE_FAILED.to_owned()))
            }
        }
    }

    /// `code` sealed under the key of `handle`, with `handle_hash` as associated data, and the
    /// nonce.
    pub(super) fn seal(
        &self,
        handle: &str,
        handle_hash: &TokenHash,
        code: &str,
    ) -> Option<(Vec<u8>, [u8; NONCE_LEN])> {
        let mut nonce = [0_u8; NONCE_LEN];
        self.random.fill(&mut nonce).ok()?;
        let sealed = cipher(handle)?
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: code.as_bytes(),
                    aad: &handle_hash.0,
                },
            )
            .ok()?;
        Some((sealed, nonce))
    }

    /// Claims the poll of the device login of `hash` due at `now`, or `None` when it is not due
    /// or another call has claimed it.
    pub(super) async fn claim(
        &self,
        hash: &TokenHash,
        now: SystemTime,
    ) -> Result<Option<DeviceLogin>, DevicePollError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| poll_unavailable())?;
        match device_logins::claim_poll(&tx, hash, now).await {
            Ok(claimed) => {
                tx.commit().await.map_err(|_| poll_unavailable())?;
                Ok(claimed)
            }
            Err(_) => {
                let _ = tx.rollback().await;
                Err(poll_unavailable())
            }
        }
    }

    /// Moves the next poll of `stored` to its expiry, once the issuer has granted, so no other
    /// call claims a poll of it.
    pub(super) async fn hold(&self, stored: &DeviceLogin) -> Result<(), DevicePollError> {
        self.set_next_poll(stored, stored.expires_at, stored.interval)
            .await
    }

    /// Sets the next poll of `stored` to `interval` after `now`.
    pub(super) async fn next_poll(
        &self,
        stored: &DeviceLogin,
        now: SystemTime,
        interval: Duration,
    ) -> Result<(), DevicePollError> {
        self.set_next_poll(stored, now + interval, interval).await
    }

    /// Sets the next poll of `stored` to `at`, with `interval`.
    async fn set_next_poll(
        &self,
        stored: &DeviceLogin,
        at: SystemTime,
        interval: Duration,
    ) -> Result<(), DevicePollError> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| poll_unavailable())?;
        match device_logins::set_poll(&tx, &stored.handle_hash, at, interval).await {
            Ok(_) => tx.commit().await.map_err(|_| poll_unavailable()),
            Err(_) => {
                let _ = tx.rollback().await;
                Err(poll_unavailable())
            }
        }
    }

    /// Deletes the device login of `hash`, as far as the database allows: one that stays is
    /// refused at its next poll, or deleted once expired.
    pub(super) async fn forget(&self, hash: &TokenHash) {
        let Ok(tx) = PgTx::begin(&self.pool).await else {
            return;
        };
        match device_logins::delete(&tx, hash).await {
            Ok(_) => {
                let _ = tx.commit().await;
            }
            Err(_) => {
                let _ = tx.rollback().await;
            }
        }
    }
}

/// The poll error of a failed database call.
fn poll_unavailable() -> DevicePollError {
    DevicePollError::Login(AuthError::Unavailable(DATABASE_FAILED.to_owned()))
}

/// The cipher of a device code, under the key HKDF-SHA256 derives from `handle`.
fn cipher(handle: &str) -> Option<XChaCha20Poly1305> {
    let mut key = [0_u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, SEAL_SALT)
        .extract(handle.as_bytes())
        .expand(&[SEAL_INFO], hkdf::HKDF_SHA256)
        .ok()?
        .fill(&mut key)
        .ok()?;
    Some(XChaCha20Poly1305::new(&key.into()))
}

/// The device code `stored` seals, opened with `handle`; `None` when it does not open.
pub(super) fn unseal(handle: &str, stored: &DeviceLogin) -> Option<String> {
    let code = cipher(handle)?
        .decrypt(
            XNonce::from_slice(&stored.nonce),
            Payload {
                msg: &stored.sealed_code,
                aad: &stored.handle_hash.0,
            },
        )
        .ok()?;
    String::from_utf8(code).ok()
}

/// The longest requesting host, in characters, that a request description names.
const MAX_DESCRIBED_HOST: usize = 255;

/// The plane's description of a device-flow login request by a `kind` client on `host`, started
/// `at`. Control characters are dropped from the host and it is cut at [`MAX_DESCRIBED_HOST`]
/// characters, so the description stays one bounded line; an empty host reads as an unnamed host.
pub(super) fn request_description(kind: ClientKind, host: &str, at: SystemTime) -> String {
    let client = match kind {
        ClientKind::Cli => "the mintswarm CLI",
        ClientKind::Web => "the web sign-in",
        _ => "the console MCP",
    };
    let host: String = host
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DESCRIBED_HOST)
        .collect();
    let host = if host.is_empty() {
        "an unnamed host".to_owned()
    } else {
        format!("host {host}")
    };
    format!(
        "mintswarm login from {client} on {host}, started {}",
        mintswarm_domain::time::format_rfc3339_utc(at)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2027-01-15T08:00:00Z.
    fn start() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    #[test]
    fn describes_a_console_mcp_login() {
        assert_eq!(
            request_description(ClientKind::ConsoleMcp, "laptop", start()),
            "mintswarm login from the console MCP on host laptop, started 2027-01-15T08:00:00.000Z"
        );
    }

    #[test]
    fn describes_a_cli_login() {
        assert_eq!(
            request_description(ClientKind::Cli, "laptop", start()),
            "mintswarm login from the mintswarm CLI on host laptop, started 2027-01-15T08:00:00.000Z"
        );
    }

    #[test]
    fn an_empty_host_reads_as_unnamed() {
        assert_eq!(
            request_description(ClientKind::Cli, "", start()),
            "mintswarm login from the mintswarm CLI on an unnamed host, started 2027-01-15T08:00:00.000Z"
        );
    }

    #[test]
    fn a_web_device_login_is_described_as_the_web_sign_in() {
        assert_eq!(
            request_description(ClientKind::Web, "", start()),
            "mintswarm login from the web sign-in on an unnamed host, started 2027-01-15T08:00:00.000Z"
        );
    }

    #[test]
    fn a_line_break_in_the_host_is_dropped() {
        let described = request_description(ClientKind::Cli, "lap\r\ntop\u{7}", start());
        assert!(described.contains("on host laptop,"), "{described}");
        assert!(!described.chars().any(char::is_control), "{described}");
    }

    #[test]
    fn a_long_host_is_cut() {
        let long = "h".repeat(MAX_DESCRIBED_HOST + 40);
        let described = request_description(ClientKind::ConsoleMcp, &long, start());
        let kept = "h".repeat(MAX_DESCRIBED_HOST);
        assert!(
            described.contains(&format!("on host {kept},")),
            "{described}"
        );
    }

    #[test]
    fn a_host_made_only_of_control_characters_reads_as_unnamed() {
        let described = request_description(ClientKind::Cli, "\n\t", start());
        assert!(described.contains("on an unnamed host,"), "{described}");
    }
}
