//! GitHub links, in `github_links`: at most one per identity, and a GitHub user id linked to at
//! most one identity per tenant, the tenant passed in by the caller. The link's tokens live in
//! the SecretStore entry `token_ref` names.
//!
//! [`lock`] takes the link's row lock, `FOR UPDATE`, under a local lock wait of
//! [`LINK_LOCK_WAIT`], and restores the [`PgTx`]'s own lock wait once the lock is held, so the
//! transaction's later statements keep their bound. [`lock_within`] takes it under a shorter
//! wait, never a longer one.
//!
//! [`insert`] and [`update`] write only the states `active` and `revoked`, and refuse any other
//! as [`AuthStoreError::Unwritable`]. The broken state, `refresh_failed`, is written only by
//! the crate-private [`set_state`], which `mark_link_broken` alone calls, so no code outside
//! this crate can write it.

use std::time::Duration;

use mintswarm_domain::auth::{GitHubLink, LinkStateName, SecretRef};
use mintswarm_domain::ids::{GitHubUserId, IdentityId};
use mintswarm_proto::auth::v1::LinkState;
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;

use super::names;
use super::{AuthStoreError, LINK_LOCK_WAIT};
use crate::ext::{PgTx, TenantId};
use crate::limited::{StatementError, millis, sql};
use crate::queue::LockBounds;

/// The column of a link's App id.
const APP_ID: &str = "github_links.app_id";

/// Adds the link of identity `$1` in tenant `$2`, every column in order.
const INSERT: &str = "INSERT INTO mintswarm.github_links (identity, tenant, github_user, login, \
     app_id, token_ref, authorised_at, state) \
     VALUES ($1::text, $2::text, $3::bigint, $4::text, $5::bigint, $6::text, $7::timestamptz, \
     $8::text)";

/// The columns of a link, in the order [`link`] reads them.
macro_rules! columns {
    () => {
        "identity, github_user, login, app_id, token_ref, authorised_at, state"
    };
}

/// The link of identity `$1`.
const FIND: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM mintswarm.github_links WHERE identity = $1::text"
);

/// The link of GitHub user `$2` in tenant `$1`.
const FIND_BY_GITHUB_USER: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM mintswarm.github_links WHERE tenant = $1::text AND github_user = $2::bigint"
);

/// The link of identity `$1`, its row locked.
const LOCK: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM mintswarm.github_links WHERE identity = $1::text FOR UPDATE"
);

/// Sets every column of identity `$1`'s link but its identity and tenant.
const UPDATE: &str = "UPDATE mintswarm.github_links SET github_user = $2::bigint, \
     login = $3::text, app_id = $4::bigint, token_ref = $5::text, \
     authorised_at = $6::timestamptz, state = $7::text WHERE identity = $1::text";

/// Sets identity `$1`'s link's state to `$2`.
const SET_STATE: &str =
    "UPDATE mintswarm.github_links SET state = $2::text WHERE identity = $1::text";

/// Deletes identity `$1`'s link.
const DELETE: &str = "DELETE FROM mintswarm.github_links WHERE identity = $1::text";

/// Adds `link` in `tenant`. Its state is checked before any statement is sent: one other than
/// `active` or `revoked` is [`AuthStoreError::Unwritable`]. A second link of
/// the identity is [`AuthStoreError::Conflict`] with
/// [`Uniqueness::LinkIdentity`](super::Uniqueness::LinkIdentity), and a link of a GitHub user
/// already linked in the tenant with
/// [`Uniqueness::LinkGitHubUser`](super::Uniqueness::LinkGitHubUser).
pub async fn insert(tx: &PgTx, tenant: &TenantId, link: &GitHubLink) -> Result<(), AuthStoreError> {
    writable_state(&link.state.0)?;
    let app_id = app_id(link.app_id)?;
    tx.limited()
        .execute(
            INSERT,
            &[
                &link.identity.0,
                &tenant.0,
                &link.github_user.0,
                &link.login,
                &app_id,
                &link.token_ref.0,
                &link.authorised_at,
                &link.state.0,
            ],
        )
        .await?;
    Ok(())
}

/// The link of `identity`, if there is one.
pub async fn find(tx: &PgTx, identity: &IdentityId) -> Result<Option<GitHubLink>, AuthStoreError> {
    let row = tx.limited().query_opt(FIND, &[&identity.0]).await?;
    row.map(|row| link(&row)).transpose()
}

/// The link of `github_user` in `tenant`, if there is one.
pub async fn find_by_github_user(
    tx: &PgTx,
    tenant: &TenantId,
    github_user: GitHubUserId,
) -> Result<Option<GitHubLink>, AuthStoreError> {
    let row = tx
        .limited()
        .query_opt(FIND_BY_GITHUB_USER, &[&tenant.0, &github_user.0])
        .await?;
    row.map(|row| link(&row)).transpose()
}

/// The link of `identity` with its row locked until the transaction ends, if there is one.
///
/// It waits for the lock at most [`LINK_LOCK_WAIT`], and then fails as
/// [`AuthStoreError::LockTimeout`], which aborts the transaction. Once the lock is held, the
/// [`PgTx`]'s own lock wait applies again.
pub async fn lock(tx: &PgTx, identity: &IdentityId) -> Result<Option<GitHubLink>, AuthStoreError> {
    lock_within(tx, identity, LINK_LOCK_WAIT).await
}

/// The link of `identity` with its row locked until the transaction ends, if there is one,
/// waiting for the lock at most `wait`, capped at [`LINK_LOCK_WAIT`].
///
/// A wait that runs out fails as [`AuthStoreError::LockTimeout`], which aborts the transaction.
/// Once the lock is held, the [`PgTx`]'s own lock wait applies again.
pub async fn lock_within(
    tx: &PgTx,
    identity: &IdentityId,
    wait: Duration,
) -> Result<Option<GitHubLink>, AuthStoreError> {
    let limited = tx.limited();
    limited
        .execute(sql::LOCK_TIMEOUT, &[&millis(wait.min(LINK_LOCK_WAIT))])
        .await?;
    let row = limited
        .query_opt(LOCK, &[&identity.0])
        .await
        .map_err(lock_error)?;
    let own = LockBounds::default();
    limited
        .execute(sql::LOCK_TIMEOUT, &[&own.lock_wait()])
        .await?;
    row.map(|row| link(&row)).transpose()
}

/// Updates the link of `link.identity` to `link`, its tenant kept; false when the identity has
/// no link. Its state is checked before any statement is sent: one other than `active` or
/// `revoked` is [`AuthStoreError::Unwritable`].
pub async fn update(tx: &PgTx, link: &GitHubLink) -> Result<bool, AuthStoreError> {
    writable_state(&link.state.0)?;
    let app_id = app_id(link.app_id)?;
    let updated = tx
        .limited()
        .execute(
            UPDATE,
            &[
                &link.identity.0,
                &link.github_user.0,
                &link.login,
                &app_id,
                &link.token_ref.0,
                &link.authorised_at,
                &link.state.0,
            ],
        )
        .await?;
    Ok(updated == 1)
}

/// Sets the state of `identity`'s link to `state`, whatever it is; false when the identity has
/// no link. Only `mark_link_broken` calls it, for the broken-link transition.
pub(crate) async fn set_state(
    tx: &PgTx,
    identity: &IdentityId,
    state: LinkState,
) -> Result<bool, AuthStoreError> {
    let updated = tx
        .limited()
        .execute(SET_STATE, &[&identity.0, &state.as_str_name()])
        .await?;
    Ok(updated == 1)
}

/// Deletes the link of `identity`; false when it has none.
pub async fn delete(tx: &PgTx, identity: &IdentityId) -> Result<bool, AuthStoreError> {
    Ok(tx.limited().execute(DELETE, &[&identity.0]).await? == 1)
}

/// Checks that `state` is an auth.v1 link state that [`insert`] and [`update`] write: `active`
/// or `revoked`. The broken state is [`AuthStoreError::Unwritable`]: only [`set_state`] writes
/// it.
fn writable_state(state: &str) -> Result<(), AuthStoreError> {
    match names::link_state(state)? {
        LinkState::Active | LinkState::Revoked => Ok(()),
        _ => Err(AuthStoreError::Unwritable {
            column: names::LINK_STATE,
            name: state.to_owned(),
        }),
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

/// `app_id` as a `bigint`; [`AuthStoreError::Unrepresentable`] above `i64::MAX`.
fn app_id(app_id: u64) -> Result<i64, AuthStoreError> {
    i64::try_from(app_id).map_err(|_| AuthStoreError::Unrepresentable {
        field: "GitHubLink::app_id",
    })
}

/// The link of `row`, in the order of `columns!`. Its state is checked as it is read.
fn link(row: &Row) -> Result<GitHubLink, AuthStoreError> {
    let state: String = row.get(6);
    names::link_state(&state)?;
    let app_id = u64::try_from(row.get::<_, i64>(3))
        .map_err(|_| AuthStoreError::Corrupt { column: APP_ID })?;
    Ok(GitHubLink {
        identity: IdentityId(row.get(0)),
        github_user: GitHubUserId(row.get(1)),
        login: row.get(2),
        app_id,
        token_ref: SecretRef(row.get(4)),
        authorised_at: row.get(5),
        state: LinkStateName(state),
    })
}
