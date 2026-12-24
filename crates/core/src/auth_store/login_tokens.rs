//! The token login provider's static login tokens, in `login_tokens`: named uniquely across the
//! installation and found by the SHA-256 of their token, which is never stored.

use std::time::SystemTime;

use mintswarm_domain::auth::{LoginToken, TokenHash};
use mintswarm_domain::ids::{IdentityId, ProviderId};
use tokio_postgres::Row;

use super::{AuthStoreError, token_hash};
use crate::ext::PgTx;

/// Adds a token, every column in order.
const INSERT: &str = "INSERT INTO mintswarm.login_tokens \
     (name, provider, token_hash, created_at, expires_at, revoked_at) \
     VALUES ($1::text, $2::text, $3::bytea, $4::timestamptz, $5::timestamptz, $6::timestamptz)";

/// The token of provider `$1` whose hash is `$2`, every column in order.
const FIND_BY_TOKEN_HASH: &str = "SELECT name, provider, token_hash, created_at, expires_at, \
     revoked_at FROM mintswarm.login_tokens WHERE provider = $1::text AND token_hash = $2::bytea";

/// Revokes token `$1` at `$2`, keeping an earlier revocation.
const REVOKE: &str = "UPDATE mintswarm.login_tokens \
     SET revoked_at = COALESCE(revoked_at, $2::timestamptz) WHERE name = $1::text";

/// Removes token `$1`.
const REMOVE: &str = "DELETE FROM mintswarm.login_tokens WHERE name = $1::text";

/// Every token, by name, every column in order.
const LIST: &str = "SELECT name, provider, token_hash, created_at, expires_at, revoked_at \
     FROM mintswarm.login_tokens ORDER BY name";

/// The token of provider `$1` that identity `$2` is bound to: the login binding's subject is the
/// token's name. Every column in order.
const FOR_IDENTITY: &str = "SELECT t.name, t.provider, t.token_hash, t.created_at, \
     t.expires_at, t.revoked_at \
     FROM mintswarm.login_bindings b \
     JOIN mintswarm.login_tokens t ON t.name = b.subject AND t.provider = b.provider \
     WHERE b.provider = $1::text AND b.identity = $2::text \
     ORDER BY t.name LIMIT 1";

/// Adds `token`. A token of the same name is [`AuthStoreError::Conflict`] with
/// [`Uniqueness::LoginTokenName`](super::Uniqueness::LoginTokenName), and one of the same hash
/// with [`Uniqueness::LoginTokenHash`](super::Uniqueness::LoginTokenHash).
pub async fn insert(tx: &PgTx, token: &LoginToken) -> Result<(), AuthStoreError> {
    tx.limited()
        .execute(
            INSERT,
            &[
                &token.name,
                &token.provider.0,
                &token.token_hash.0.as_slice(),
                &token.created_at,
                &token.expires_at,
                &token.revoked_at,
            ],
        )
        .await?;
    Ok(())
}

/// The token of `provider` whose value hashes to `hash`, if there is one.
pub async fn find_by_token_hash(
    tx: &PgTx,
    provider: &ProviderId,
    hash: &TokenHash,
) -> Result<Option<LoginToken>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(FIND_BY_TOKEN_HASH, &[&provider.0, &hash.0.as_slice()])
        .await?;
    row.map(|row| login_token(&row)).transpose()
}

/// Revokes token `name` at `at`, keeping an earlier revocation; false when there is no such
/// token.
pub async fn revoke(tx: &PgTx, name: &str, at: SystemTime) -> Result<bool, AuthStoreError> {
    Ok(tx.limited().execute(REVOKE, &[&name, &at]).await? == 1)
}

/// Removes token `name`; false when there is no such token.
pub async fn remove(tx: &PgTx, name: &str) -> Result<bool, AuthStoreError> {
    Ok(tx.limited().execute(REMOVE, &[&name]).await? == 1)
}

/// Every token, ordered by name.
pub async fn list(tx: &PgTx) -> Result<Vec<LoginToken>, AuthStoreError> {
    let rows = tx.limited().query(LIST, &[]).await?;
    rows.iter().map(login_token).collect()
}

/// The token of `provider` that `identity` is bound to through its login binding, if there is
/// one.
pub async fn for_identity(
    tx: &PgTx,
    provider: &ProviderId,
    identity: &IdentityId,
) -> Result<Option<LoginToken>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(FOR_IDENTITY, &[&provider.0, &identity.0])
        .await?;
    row.map(|row| login_token(&row)).transpose()
}

/// The token of `row`, in the columns' order.
fn login_token(row: &Row) -> Result<LoginToken, AuthStoreError> {
    Ok(LoginToken {
        name: row.get(0),
        provider: ProviderId(row.get(1)),
        token_hash: token_hash(row.get(2), "login_tokens.token_hash")?,
        created_at: row.get(3),
        expires_at: row.get(4),
        revoked_at: row.get(5),
    })
}
