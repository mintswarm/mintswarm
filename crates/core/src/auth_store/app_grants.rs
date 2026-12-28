//! The envoy's grants cache, in the tables of migration `app_grants`: each envoy installation's
//! granted permissions and whether it is suspended (`app_grants`), the repositories seen in it
//! (`app_grant_repositories`), each row with the time it was read, and the one drop epoch
//! (`app_grant_epoch`).
//!
//! - **The drop epoch.** [`drop_installation`] and [`drop_repository`] take the epoch row
//!   `FOR UPDATE`, raise the epoch, and only then delete. [`store`] takes the same row lock and
//!   writes only when the epoch still equals the one its fill noted before reading GitHub. Either
//!   the store waits for the drop and sees the raised epoch, or the drop waits for the store and
//!   deletes what it wrote, so a drop always wins over a fill that read before it.
//! - **Freshness.** [`for_repository`] answers only from a repository row and an installation row
//!   both read after the given time.
//! - **Refusals.** An installation whose repositories a fill read as refused (404 or 403) is
//!   deleted by [`store`] without raising the epoch, so a fill never voids itself.
//!
//! Repositories are kept in ASCII lower case. Permissions are stored as a JSON object of name to
//! level. No row holds a token.

use std::collections::BTreeMap;
use std::time::SystemTime;

use super::AuthStoreError;
use crate::ext::PgTx;

/// The epoch, read without a lock.
const EPOCH: &str = "SELECT epoch FROM mintswarm.app_grant_epoch";

/// The epoch, its row locked.
const LOCK_EPOCH: &str = "SELECT epoch FROM mintswarm.app_grant_epoch FOR UPDATE";

/// Raises the epoch by one; the caller holds its row lock.
const RAISE_EPOCH: &str = "UPDATE mintswarm.app_grant_epoch SET epoch = epoch + 1";

/// The installations whose repository row for `$1` and own row were both read after `$2`.
const FOR_REPOSITORY: &str = "SELECT g.installation_id, g.app_id, g.suspended, \
     g.permissions::text FROM mintswarm.app_grant_repositories r \
     JOIN mintswarm.app_grants g ON g.installation_id = r.installation_id \
     WHERE r.repository = $1::text AND r.read_at > $2::timestamptz \
     AND g.read_at > $2::timestamptz ORDER BY g.installation_id";

/// Sets installation `$1`'s row: App id `$2`, suspended `$3`, permissions `$4`, read at `$5`.
const UPSERT_INSTALLATION: &str = "INSERT INTO mintswarm.app_grants \
     (installation_id, app_id, suspended, permissions, read_at) \
     VALUES ($1::bigint, $2::bigint, $3::boolean, $4::text::jsonb, $5::timestamptz) \
     ON CONFLICT (installation_id) DO UPDATE SET app_id = EXCLUDED.app_id, \
     suspended = EXCLUDED.suspended, permissions = EXCLUDED.permissions, \
     read_at = EXCLUDED.read_at";

/// Sets the row of repository `$2` in installation `$1` as read at `$3`.
const UPSERT_REPOSITORY: &str = "INSERT INTO mintswarm.app_grant_repositories \
     (installation_id, repository, read_at) VALUES ($1::bigint, $2::text, $3::timestamptz) \
     ON CONFLICT (installation_id, repository) DO UPDATE SET read_at = EXCLUDED.read_at";

/// Deletes installation `$1` and, by the cascade, its repository rows.
const DELETE_INSTALLATION: &str =
    "DELETE FROM mintswarm.app_grants WHERE installation_id = $1::bigint";

/// Deletes every installation that holds a row for repository `$1`, with all their rows: what
/// GitHub refused for one repository may have changed for the installation's others too.
const DELETE_REPOSITORY: &str = "DELETE FROM mintswarm.app_grants WHERE installation_id IN \
     (SELECT installation_id FROM mintswarm.app_grant_repositories WHERE repository = $1::text)";

/// One envoy installation as a fill read it, or as the cache holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The installation's id.
    pub installation: u64,
    /// The id of the App installed.
    pub app_id: u64,
    /// Whether the installation is suspended.
    pub suspended: bool,
    /// The granted permissions, by name, each at its level.
    pub permissions: BTreeMap<String, String>,
}

/// One installation a fill read, with the repositories it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filled {
    /// The installation.
    pub grant: Grant,
    /// The full names (`owner/repo`) of its repositories the reading person can reach.
    pub repositories: Vec<String>,
}

/// The drop epoch now.
///
/// # Errors
///
/// [`AuthStoreError`] when the read fails, or [`AuthStoreError::Corrupt`] without the row.
pub async fn epoch(tx: &PgTx) -> Result<i64, AuthStoreError> {
    let row = tx.limited().query_opt(EPOCH, &[]).await?;
    row.map(|row| row.get(0)).ok_or(AuthStoreError::Corrupt {
        column: "app_grant_epoch.epoch",
    })
}

/// The installations that cover `repository`, whose repository row and own row were both read
/// after `since`, by installation id.
///
/// # Errors
///
/// [`AuthStoreError`] when the read fails or a row is out of range.
pub async fn for_repository(
    tx: &PgTx,
    repository: &str,
    since: SystemTime,
) -> Result<Vec<Grant>, AuthStoreError> {
    let rows = tx
        .limited()
        .query(FOR_REPOSITORY, &[&repository.to_ascii_lowercase(), &since])
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Grant {
                installation: unsigned(row.get(0), "app_grants.installation_id")?,
                app_id: unsigned(row.get(1), "app_grants.app_id")?,
                suspended: row.get(2),
                permissions: serde_json::from_str(row.get(3)).map_err(|_| {
                    AuthStoreError::Corrupt {
                        column: "app_grants.permissions",
                    }
                })?,
            })
        })
        .collect()
}

/// Stores a fill's `installations`, each read at `at`, and deletes `refused`, the installations
/// whose repositories the fill read as refused, when the drop epoch still equals `read_epoch`,
/// the one the fill noted before reading GitHub. It takes the epoch's row lock first and raises
/// nothing. True when it wrote; false when a drop raised the epoch since.
///
/// # Errors
///
/// [`AuthStoreError`] when a statement fails, or [`AuthStoreError::Unrepresentable`] for an id
/// past a `bigint`; the caller rolls back.
pub async fn store(
    tx: &PgTx,
    installations: &[Filled],
    refused: &[u64],
    read_epoch: i64,
    at: SystemTime,
) -> Result<bool, AuthStoreError> {
    let locked = lock_epoch(tx).await?;
    if locked != read_epoch {
        return Ok(false);
    }
    for filled in installations {
        let grant = &filled.grant;
        let installation = signed(grant.installation, "the installation's id")?;
        let app_id = signed(grant.app_id, "the installation's App id")?;
        let permissions = serde_json::to_string(&grant.permissions).map_err(|_| {
            AuthStoreError::Unrepresentable {
                field: "the installation's permissions",
            }
        })?;
        tx.limited()
            .execute(
                UPSERT_INSTALLATION,
                &[&installation, &app_id, &grant.suspended, &permissions, &at],
            )
            .await?;
        for repository in &filled.repositories {
            tx.limited()
                .execute(
                    UPSERT_REPOSITORY,
                    &[&installation, &repository.to_ascii_lowercase(), &at],
                )
                .await?;
        }
    }
    for installation in refused {
        let installation = signed(*installation, "the installation's id")?;
        tx.limited()
            .execute(DELETE_INSTALLATION, &[&installation])
            .await?;
    }
    Ok(true)
}

/// Raises the drop epoch under its row lock, then deletes installation `installation` and its
/// repository rows. True when a row was deleted.
///
/// # Errors
///
/// [`AuthStoreError`] when a statement fails, or [`AuthStoreError::Unrepresentable`] for an id
/// past a `bigint`; the caller rolls back.
pub async fn drop_installation(tx: &PgTx, installation: u64) -> Result<bool, AuthStoreError> {
    let installation = signed(installation, "the installation's id")?;
    raise_epoch(tx).await?;
    Ok(tx
        .limited()
        .execute(DELETE_INSTALLATION, &[&installation])
        .await?
        > 0)
}

/// Raises the drop epoch under its row lock, then deletes every installation that covers
/// `repository`, with all its rows. True when a row was deleted.
///
/// # Errors
///
/// [`AuthStoreError`] when a statement fails; the caller rolls back.
pub async fn drop_repository(tx: &PgTx, repository: &str) -> Result<bool, AuthStoreError> {
    raise_epoch(tx).await?;
    Ok(tx
        .limited()
        .execute(DELETE_REPOSITORY, &[&repository.to_ascii_lowercase()])
        .await?
        > 0)
}

/// Takes the epoch's row lock and gives the epoch.
async fn lock_epoch(tx: &PgTx) -> Result<i64, AuthStoreError> {
    let row = tx.limited().query_opt(LOCK_EPOCH, &[]).await?;
    row.map(|row| row.get(0)).ok_or(AuthStoreError::Corrupt {
        column: "app_grant_epoch.epoch",
    })
}

/// Takes the epoch's row lock and raises the epoch.
async fn raise_epoch(tx: &PgTx) -> Result<(), AuthStoreError> {
    lock_epoch(tx).await?;
    tx.limited().execute(RAISE_EPOCH, &[]).await?;
    Ok(())
}

/// `value` as a `bigint`; [`AuthStoreError::Unrepresentable`] as `field` past its range.
fn signed(value: u64, field: &'static str) -> Result<i64, AuthStoreError> {
    i64::try_from(value).map_err(|_| AuthStoreError::Unrepresentable { field })
}

/// A stored `bigint` as an id; [`AuthStoreError::Corrupt`] as `column` when negative.
fn unsigned(value: i64, column: &'static str) -> Result<u64, AuthStoreError> {
    u64::try_from(value).map_err(|_| AuthStoreError::Corrupt { column })
}
