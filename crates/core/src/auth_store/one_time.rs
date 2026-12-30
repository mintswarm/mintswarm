//! The single-use records: pre-sessions, in `pre_sessions` ([`pre_sessions`]), and host
//! confirmations, in `host_confirmations` ([`host_confirmations`]), each keyed by the SHA-256 of
//! its secret value.
//!
//! Consuming one locks its row with `FOR UPDATE`, applies the domain's own `check` and sets
//! `used_at`, so of two concurrent uses only the first succeeds; the other waits for the row and
//! is then refused as used.
//!
//! The pre-session sweep ([`pre_sessions::delete_expired`]) also deletes, in the same statement,
//! the device login whose handle hash is a swept pre-session's key hash: the device login of the
//! web device fallback, or of a device-flow link, never outlives its pre-session.

use mintswarm_domain::auth::OneTimeRefusal;

/// What consuming a single-use record found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Consumed<T> {
    /// The record could be used, and now is: the record as stored, `used_at` set.
    Taken(T),
    /// The domain refused the record, which stays as it was.
    Refused(OneTimeRefusal),
    /// No record has the hash.
    Missing,
}

/// Pre-sessions. No error shows a pre-session's flow values, and its `Debug` output redacts
/// them.
pub mod pre_sessions {
    use std::time::SystemTime;

    use mintswarm_domain::auth::{ONE_TIME_LIFETIME, PreSession, PreSessionPurpose, TokenHash};
    use mintswarm_domain::ids::{ProviderId, SessionId};
    use tokio_postgres::Row;

    use super::Consumed;
    use crate::auth_store::{AuthStoreError, token_hash};
    use crate::ext::PgTx;

    /// The column of the pre-session's key hash.
    const KEY_HASH: &str = "pre_sessions.cookie_hash";

    /// Adds a pre-session, every column in order.
    const INSERT: &str = "INSERT INTO mintswarm.pre_sessions (cookie_hash, purpose, state, \
         pkce_verifier, nonce, return_to, session, created_at, used_at, provider, redirect_uri) \
         VALUES ($1::bytea, $2::text, $3::text, $4::text, $5::text, $6::text, $7::text, \
         $8::timestamptz, $9::timestamptz, $10::text, $11::text)";

    /// The pre-session keyed by `$1`, locked, every column in order.
    const LOCK: &str = "SELECT cookie_hash, purpose, state, pkce_verifier, nonce, return_to, \
         session, created_at, used_at, provider, redirect_uri FROM mintswarm.pre_sessions \
         WHERE cookie_hash = $1::bytea FOR UPDATE";

    /// The pre-session keyed by `$1`, every column in order, unlocked.
    const FIND: &str = "SELECT cookie_hash, purpose, state, pkce_verifier, nonce, return_to, \
         session, created_at, used_at, provider, redirect_uri FROM mintswarm.pre_sessions \
         WHERE cookie_hash = $1::bytea";

    /// Deletes the pre-sessions used, or [`ONE_TIME_LIFETIME`] old or older, at `$1`, given
    /// the lifetime in microseconds as `$2`, and the device logins whose handle hash is one of
    /// their key hashes, counting the pre-sessions.
    const DELETE_EXPIRED: &str = "WITH swept AS (DELETE FROM mintswarm.pre_sessions \
         WHERE used_at IS NOT NULL \
         OR created_at <= $1::timestamptz - $2::bigint * interval '1 microsecond' \
         RETURNING cookie_hash), \
         paired AS (DELETE FROM mintswarm.device_logins \
         WHERE handle_hash IN (SELECT cookie_hash FROM swept)) \
         SELECT count(*) FROM swept";

    /// Deletes the pre-session keyed by `$1`.
    const DELETE: &str = "DELETE FROM mintswarm.pre_sessions WHERE cookie_hash = $1::bytea";

    /// Marks the pre-session keyed by `$1` used at `$2`.
    const USE: &str = "UPDATE mintswarm.pre_sessions SET used_at = $2::timestamptz \
         WHERE cookie_hash = $1::bytea";

    /// Adds `pre_session`.
    pub async fn insert(tx: &PgTx, pre_session: &PreSession) -> Result<(), AuthStoreError> {
        tx.limited()
            .execute(
                INSERT,
                &[
                    &pre_session.cookie_hash.0.as_slice(),
                    &purpose_name(pre_session.purpose),
                    &pre_session.state,
                    &pre_session.pkce_verifier,
                    &pre_session.nonce,
                    &pre_session.return_to,
                    &pre_session.session.as_ref().map(|session| &session.0),
                    &pre_session.created_at,
                    &pre_session.used_at,
                    &pre_session.provider.0,
                    &pre_session.redirect_uri,
                ],
            )
            .await?;
        Ok(())
    }

    /// The pre-session keyed by `hash` as stored, used or not, without locking it.
    pub async fn find(tx: &PgTx, hash: &TokenHash) -> Result<Option<PreSession>, AuthStoreError> {
        let row = tx.limited().query_opt(FIND, &[&hash.0.as_slice()]).await?;
        row.map(|row| pre_session(&row)).transpose()
    }

    /// Deletes every pre-session used, or [`ONE_TIME_LIFETIME`] old or older, at `now`, giving
    /// how many: the sweep that keeps the table at about one lifetime of flows. In the same
    /// statement it deletes the device login paired with each, the one whose handle hash is the
    /// pre-session's key hash.
    pub async fn delete_expired(tx: &PgTx, now: SystemTime) -> Result<u64, AuthStoreError> {
        let lifetime = i64::try_from(ONE_TIME_LIFETIME.as_micros()).unwrap_or(i64::MAX);
        let swept: i64 = tx
            .limited()
            .query_one(DELETE_EXPIRED, &[&now, &lifetime])
            .await?
            .get(0);
        Ok(u64::try_from(swept).unwrap_or(0))
    }

    /// Deletes the pre-session keyed by `hash`; false when there is none.
    pub async fn delete(tx: &PgTx, hash: &TokenHash) -> Result<bool, AuthStoreError> {
        Ok(tx.limited().execute(DELETE, &[&hash.0.as_slice()]).await? == 1)
    }

    /// Uses the pre-session keyed by `hash` at `now`, if the domain allows it.
    pub async fn consume(
        tx: &PgTx,
        hash: &TokenHash,
        now: SystemTime,
    ) -> Result<Consumed<PreSession>, AuthStoreError> {
        let Some(row) = tx.limited().query_opt(LOCK, &[&hash.0.as_slice()]).await? else {
            return Ok(Consumed::Missing);
        };
        let mut pre_session = pre_session(&row)?;
        if let Err(refusal) = pre_session.check(now) {
            return Ok(Consumed::Refused(refusal));
        }
        tx.limited()
            .execute(USE, &[&hash.0.as_slice(), &now])
            .await?;
        pre_session.used_at = Some(now);
        Ok(Consumed::Taken(pre_session))
    }

    /// The stored name of `purpose`.
    fn purpose_name(purpose: PreSessionPurpose) -> &'static str {
        match purpose {
            PreSessionPurpose::Login => "login",
            PreSessionPurpose::Link => "link",
            PreSessionPurpose::FreshSignIn => "fresh_sign_in",
            PreSessionPurpose::DeviceFallback => "device_fallback",
        }
    }

    /// The pre-session of `row`, in the columns' order.
    fn pre_session(row: &Row) -> Result<PreSession, AuthStoreError> {
        let purpose = match row.get::<_, &str>(1) {
            "login" => PreSessionPurpose::Login,
            "link" => PreSessionPurpose::Link,
            "fresh_sign_in" => PreSessionPurpose::FreshSignIn,
            "device_fallback" => PreSessionPurpose::DeviceFallback,
            _ => {
                return Err(AuthStoreError::Corrupt {
                    column: "pre_sessions.purpose",
                });
            }
        };
        Ok(PreSession {
            cookie_hash: token_hash(row.get(0), KEY_HASH)?,
            provider: ProviderId(row.get(9)),
            purpose,
            state: row.get(2),
            pkce_verifier: row.get(3),
            nonce: row.get(4),
            return_to: row.get(5),
            session: row.get::<_, Option<String>>(6).map(SessionId),
            created_at: row.get(7),
            used_at: row.get(8),
            redirect_uri: row.get(10),
        })
    }
}

/// Host confirmations.
pub mod host_confirmations {
    use std::time::SystemTime;

    use mintswarm_domain::auth::{AdminPurpose, HostConfirmation, TokenHash};
    use mintswarm_domain::ids::SessionId;
    use tokio_postgres::Row;

    use super::Consumed;
    use crate::auth_store::{AuthStoreError, token_hash};
    use crate::ext::PgTx;

    /// Adds a host confirmation, every column in order.
    const INSERT: &str = "INSERT INTO mintswarm.host_confirmations (code_hash, session, purpose, \
         created_at, expires_at, used_at) \
         VALUES ($1::bytea, $2::text, $3::text, $4::timestamptz, $5::timestamptz, \
         $6::timestamptz)";

    /// The host confirmation of code hash `$1`, locked, every column in order.
    const LOCK: &str = "SELECT code_hash, session, purpose, created_at, expires_at, used_at \
         FROM mintswarm.host_confirmations WHERE code_hash = $1::bytea FOR UPDATE";

    /// The host confirmation of code hash `$1`, every column in order, unlocked.
    const FIND: &str = "SELECT code_hash, session, purpose, created_at, expires_at, used_at \
         FROM mintswarm.host_confirmations WHERE code_hash = $1::bytea";

    /// Marks the host confirmation of code hash `$1` used at `$2`.
    const USE: &str = "UPDATE mintswarm.host_confirmations SET used_at = $2::timestamptz \
         WHERE code_hash = $1::bytea";

    /// Adds `confirmation`.
    pub async fn insert(tx: &PgTx, confirmation: &HostConfirmation) -> Result<(), AuthStoreError> {
        tx.limited()
            .execute(
                INSERT,
                &[
                    &confirmation.code_hash.0.as_slice(),
                    &confirmation.session.0,
                    &confirmation.purpose.0,
                    &confirmation.created_at,
                    &confirmation.expires_at,
                    &confirmation.used_at,
                ],
            )
            .await?;
        Ok(())
    }

    /// The host confirmation whose code hashes to `hash` as stored, used or not: it takes no
    /// lock and writes nothing.
    pub async fn find(
        tx: &PgTx,
        hash: &TokenHash,
    ) -> Result<Option<HostConfirmation>, AuthStoreError> {
        let row = tx.limited().query_opt(FIND, &[&hash.0.as_slice()]).await?;
        row.map(|row| confirmation(&row)).transpose()
    }

    /// Uses the host confirmation whose code hashes to `hash` at `now`, if the domain allows it.
    pub async fn consume(
        tx: &PgTx,
        hash: &TokenHash,
        now: SystemTime,
    ) -> Result<Consumed<HostConfirmation>, AuthStoreError> {
        let Some(row) = tx.limited().query_opt(LOCK, &[&hash.0.as_slice()]).await? else {
            return Ok(Consumed::Missing);
        };
        let mut confirmation = confirmation(&row)?;
        if let Err(refusal) = confirmation.check(now) {
            return Ok(Consumed::Refused(refusal));
        }
        tx.limited()
            .execute(USE, &[&hash.0.as_slice(), &now])
            .await?;
        confirmation.used_at = Some(now);
        Ok(Consumed::Taken(confirmation))
    }

    /// The host confirmation of `row`, in the columns' order.
    fn confirmation(row: &Row) -> Result<HostConfirmation, AuthStoreError> {
        Ok(HostConfirmation {
            code_hash: token_hash(row.get(0), "host_confirmations.code_hash")?,
            session: SessionId(row.get(1)),
            purpose: AdminPurpose(row.get(2)),
            created_at: row.get(3),
            expires_at: row.get(4),
            used_at: row.get(5),
        })
    }
}
