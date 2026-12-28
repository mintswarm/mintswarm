//! Sessions, in `sessions`: found by the SHA-256 of their token, which is never stored. A
//! github session also keeps its admission facts: the GitHub user id and login, set together,
//! and the organisation that admitted it, if one did.

use std::time::SystemTime;

use mintswarm_domain::auth::{
    AdminPurpose, ClientKindName, GitHubSessionFacts, Session, TokenHash,
};
use mintswarm_domain::ids::{GitHubUserId, IdentityId, ProviderId, SessionId};
use tokio_postgres::Row;

use super::names;
use super::{AuthStoreError, duration, micros, token_hash};
use crate::ext::PgTx;

/// Adds a session, every column in order.
const INSERT: &str = "INSERT INTO mintswarm.sessions (id, token_hash, identity, provider, \
     client_kind, host, created_at, last_seen, idle_limit_us, absolute_expiry, revoked_at, \
     login_fresh_at, admin_window_at, admin_purpose, admitted_at, interactive, github_user, \
     github_login, admitted_organisation) \
     VALUES ($1::text, $2::bytea, $3::text, $4::text, $5::text, $6::text, $7::timestamptz, \
     $8::timestamptz, $9::bigint, $10::timestamptz, $11::timestamptz, $12::timestamptz, \
     $13::timestamptz, $14::text, $15::timestamptz, $16::boolean, $17::bigint, $18::text, \
     $19::text)";

/// The session whose token hash is `$1`, every column in order.
const FIND_BY_TOKEN_HASH: &str = "SELECT id, token_hash, identity, provider, client_kind, host, \
     created_at, last_seen, idle_limit_us, absolute_expiry, revoked_at, login_fresh_at, \
     admin_window_at, admin_purpose, admitted_at, interactive, github_user, github_login, \
     admitted_organisation FROM mintswarm.sessions WHERE token_hash = $1::bytea";

/// Session `$1`, every column in order.
const FIND: &str = "SELECT id, token_hash, identity, provider, client_kind, host, \
     created_at, last_seen, idle_limit_us, absolute_expiry, revoked_at, login_fresh_at, \
     admin_window_at, admin_purpose, admitted_at, interactive, github_user, github_login, \
     admitted_organisation FROM mintswarm.sessions WHERE id = $1::text";

/// The sessions of identity `$1`, newest first, every column in order.
const LIST_FOR_IDENTITY: &str = "SELECT id, token_hash, identity, provider, client_kind, host, \
     created_at, last_seen, idle_limit_us, absolute_expiry, revoked_at, login_fresh_at, \
     admin_window_at, admin_purpose, admitted_at, interactive, github_user, github_login, \
     admitted_organisation FROM mintswarm.sessions WHERE identity = $1::text ORDER BY created_at DESC, id DESC";

/// Sets session `$1`'s `last_seen` to `$2`.
const TOUCH: &str = "UPDATE mintswarm.sessions SET last_seen = $2::timestamptz WHERE id = $1::text";

/// Revokes session `$1` at `$2`, keeping an earlier revocation.
const REVOKE: &str = "UPDATE mintswarm.sessions \
     SET revoked_at = COALESCE(revoked_at, $2::timestamptz) WHERE id = $1::text";

/// Revokes at `$3` identity `$1`'s unrevoked sessions that organisation `$2` admitted.
const REVOKE_ADMITTED_BY: &str = "UPDATE mintswarm.sessions SET revoked_at = $3::timestamptz \
     WHERE identity = $1::text AND admitted_organisation = $2::text AND revoked_at IS NULL";

/// Revokes at `$3` GitHub user `$1`'s unrevoked sessions whose admitting organisation, its ASCII
/// letters lowered, is `$2`.
const REVOKE_MEMBER_OF: &str = "UPDATE mintswarm.sessions SET revoked_at = $3::timestamptz \
     WHERE github_user = $1::bigint \
     AND translate(admitted_organisation, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', \
     'abcdefghijklmnopqrstuvwxyz') = $2::text AND revoked_at IS NULL";

/// Adds `session`. Its client kind is checked before any statement is sent; a session with the
/// same token hash is [`AuthStoreError::Conflict`] with
/// [`Uniqueness::SessionToken`](super::Uniqueness::SessionToken).
pub async fn insert(tx: &PgTx, session: &Session) -> Result<(), AuthStoreError> {
    names::client_kind(&session.client_kind.0)?;
    let idle_limit = micros(session.idle_limit, "Session::idle_limit")?;
    let facts = session.github.as_ref();
    tx.limited()
        .execute(
            INSERT,
            &[
                &session.id.0,
                &session.token_hash.0.as_slice(),
                &session.identity.0,
                &session.provider.0,
                &session.client_kind.0,
                &session.host,
                &session.created_at,
                &session.last_seen,
                &idle_limit,
                &session.absolute_expiry,
                &session.revoked_at,
                &session.login_fresh_at,
                &session.admin_window_at,
                &session.admin_purpose.as_ref().map(|purpose| &purpose.0),
                &session.admitted_at,
                &session.interactive,
                &facts.map(|facts| facts.user.0),
                &facts.map(|facts| &facts.login),
                &facts.and_then(|facts| facts.organisation.as_ref()),
            ],
        )
        .await?;
    Ok(())
}

/// The session whose token hashes to `hash`, if there is one. Its client kind is checked as it
/// is read.
pub async fn find_by_token_hash(
    tx: &PgTx,
    hash: &TokenHash,
) -> Result<Option<Session>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(FIND_BY_TOKEN_HASH, &[&hash.0.as_slice()])
        .await?;
    row.map(|row| session(&row)).transpose()
}

/// The session `id`, if there is one. Its client kind is checked as it is read.
pub async fn find(tx: &PgTx, id: &SessionId) -> Result<Option<Session>, AuthStoreError> {
    let row = tx.limited().query_opt(FIND, &[&id.0]).await?;
    row.map(|row| session(&row)).transpose()
}

/// The sessions of `identity`, newest first, revoked and expired ones included. Each client kind
/// is checked as it is read.
pub async fn list_for_identity(
    tx: &PgTx,
    identity: &IdentityId,
) -> Result<Vec<Session>, AuthStoreError> {
    let rows = tx
        .limited()
        .query(LIST_FOR_IDENTITY, &[&identity.0])
        .await?;
    rows.iter().map(session).collect()
}

/// Sets session `id`'s `last_seen` to `at`; false when there is no such session.
pub async fn touch(tx: &PgTx, id: &SessionId, at: SystemTime) -> Result<bool, AuthStoreError> {
    Ok(tx.limited().execute(TOUCH, &[&id.0, &at]).await? == 1)
}

/// Revokes session `id` at `at`, keeping an earlier revocation; false when there is no such
/// session.
pub async fn revoke(tx: &PgTx, id: &SessionId, at: SystemTime) -> Result<bool, AuthStoreError> {
    Ok(tx.limited().execute(REVOKE, &[&id.0, &at]).await? == 1)
}

/// Revokes at `at` every unrevoked session of `identity` that `organisation` admitted, keeping
/// each earlier revocation, and gives how many it revoked.
pub async fn revoke_admitted_by(
    tx: &PgTx,
    identity: &IdentityId,
    organisation: &str,
    at: SystemTime,
) -> Result<u64, AuthStoreError> {
    Ok(tx
        .limited()
        .execute(REVOKE_ADMITTED_BY, &[&identity.0, &organisation, &at])
        .await?)
}

/// Revokes at `at` every unrevoked session of the GitHub user `github_user` that
/// `organisation` admitted, comparing the organisation's name ignoring ASCII case only, keeping
/// each earlier revocation, and gives how many it revoked.
pub async fn revoke_member_of(
    tx: &PgTx,
    github_user: &GitHubUserId,
    organisation: &str,
    at: SystemTime,
) -> Result<u64, AuthStoreError> {
    Ok(tx
        .limited()
        .execute(
            REVOKE_MEMBER_OF,
            &[&github_user.0, &organisation.to_ascii_lowercase(), &at],
        )
        .await?)
}

/// The session of `row`, in the columns' order.
fn session(row: &Row) -> Result<Session, AuthStoreError> {
    let client_kind: String = row.get(4);
    names::client_kind(&client_kind)?;
    Ok(Session {
        id: SessionId(row.get(0)),
        token_hash: token_hash(row.get(1), "sessions.token_hash")?,
        identity: IdentityId(row.get(2)),
        provider: ProviderId(row.get(3)),
        client_kind: ClientKindName(client_kind),
        host: row.get(5),
        created_at: row.get(6),
        last_seen: row.get(7),
        idle_limit: duration(row.get(8), "sessions.idle_limit_us")?,
        absolute_expiry: row.get(9),
        revoked_at: row.get(10),
        login_fresh_at: row.get(11),
        admin_window_at: row.get(12),
        admin_purpose: row.get::<_, Option<String>>(13).map(AdminPurpose),
        admitted_at: row.get(14),
        interactive: row.get(15),
        github: github_facts(row)?,
    })
}

/// The github admission facts of `row`, from its last three columns.
fn github_facts(row: &Row) -> Result<Option<GitHubSessionFacts>, AuthStoreError> {
    let organisation: Option<String> = row.get(18);
    match (
        row.get::<_, Option<i64>>(16),
        row.get::<_, Option<String>>(17),
    ) {
        (Some(user), Some(login)) => Ok(Some(GitHubSessionFacts {
            user: GitHubUserId(user),
            login,
            organisation,
        })),
        (None, None) if organisation.is_none() => Ok(None),
        _ => Err(AuthStoreError::Corrupt {
            column: "sessions.github_user",
        }),
    }
}
