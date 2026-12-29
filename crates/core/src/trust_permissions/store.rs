//! The collaborator permission cache's entries, in `trust_permissions`: a person's permission on
//! a project's tracker, keyed by the project, the tracker key and the login, in ASCII lower case,
//! with the time it was read.
//!
//! The permission is stored as its snake_case name (`admin`, `maintain`, `write`, `triage`,
//! `read` or `no_access`); a stored name outside those is [`PermissionStoreError::Corrupt`].
//! Every plane instance reads the same entries. No error carries a token.

use std::time::SystemTime;

use mintswarm_domain::ids::{ProjectId, TrackerKey};
use mintswarm_domain::tracker::{Login, RepoRole};

use crate::ext::{PgTx, PgTxError};
use crate::limited::StatementError;

/// The permission of project `$1`, tracker `$2` and login `$3`, read after `$4`.
const FRESH: &str = "SELECT permission FROM mintswarm.trust_permissions \
     WHERE project_id = $1::text AND tracker_key = $2::text AND login = $3::text \
     AND read_at > $4::timestamptz";

/// Sets the entry of project `$1`, tracker `$2` and login `$3` to permission `$4` read at `$5`.
const UPSERT: &str = "INSERT INTO mintswarm.trust_permissions \
     (project_id, tracker_key, login, permission, read_at) \
     VALUES ($1::text, $2::text, $3::text, $4::text, $5::timestamptz) \
     ON CONFLICT (project_id, tracker_key, login) \
     DO UPDATE SET permission = EXCLUDED.permission, read_at = EXCLUDED.read_at";

/// Why the cache's table could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum PermissionStoreError {
    /// A statement of the transaction failed.
    #[error("the collaborator permission cache's transaction failed")]
    Tx(#[source] PgTxError),
    /// A stored value is not one the cache writes.
    #[error("the stored {column} is out of its range")]
    Corrupt {
        /// The column, as `table.column`.
        column: &'static str,
    },
}

impl From<StatementError> for PermissionStoreError {
    fn from(error: StatementError) -> Self {
        Self::Tx(error.into())
    }
}

/// The permission of `login` on `project`'s tracker `tracker_key` read after `since`, or `None`
/// when no entry that fresh is stored.
pub(super) async fn fresh(
    tx: &PgTx,
    project: &ProjectId,
    tracker_key: &TrackerKey,
    login: &Login,
    since: SystemTime,
) -> Result<Option<RepoRole>, PermissionStoreError> {
    let row = tx
        .limited()
        .query_opt(
            FRESH,
            &[
                &project.0,
                &tracker_key.as_str(),
                &login.0.to_ascii_lowercase(),
                &since,
            ],
        )
        .await?;
    row.map(|row| permission_of(row.get(0))).transpose()
}

/// Sets the entry of `login` on `project`'s tracker `tracker_key` to `permission`, read at
/// `read_at`.
pub(super) async fn upsert(
    tx: &PgTx,
    project: &ProjectId,
    tracker_key: &TrackerKey,
    login: &Login,
    permission: RepoRole,
    read_at: SystemTime,
) -> Result<(), PermissionStoreError> {
    tx.limited()
        .execute(
            UPSERT,
            &[
                &project.0,
                &tracker_key.as_str(),
                &login.0.to_ascii_lowercase(),
                &permission_name(permission),
                &read_at,
            ],
        )
        .await?;
    Ok(())
}

/// The stored name of `permission`.
pub(crate) fn permission_name(permission: RepoRole) -> &'static str {
    match permission {
        RepoRole::Admin => "admin",
        RepoRole::Maintain => "maintain",
        RepoRole::Write => "write",
        RepoRole::Triage => "triage",
        RepoRole::Read => "read",
        RepoRole::NoAccess => "no_access",
    }
}

/// The permission a stored `name` names, `None` for a name [`permission_name`] never gives.
pub(crate) fn permission_named(name: &str) -> Option<RepoRole> {
    Some(match name {
        "admin" => RepoRole::Admin,
        "maintain" => RepoRole::Maintain,
        "write" => RepoRole::Write,
        "triage" => RepoRole::Triage,
        "read" => RepoRole::Read,
        "no_access" => RepoRole::NoAccess,
        _ => return None,
    })
}

/// The permission a stored `name` names.
fn permission_of(name: &str) -> Result<RepoRole, PermissionStoreError> {
    permission_named(name).ok_or(PermissionStoreError::Corrupt {
        column: "trust_permissions.permission",
    })
}
