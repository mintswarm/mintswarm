//! The field-id cache's entries, in `field_ids`: the id of a field, keyed by the project, the
//! tracker's host, its field account, in ASCII lower case, and the field's name, with the
//! settings commit of the mapping it was resolved for.
//!
//! A stored id that is not a positive integer is [`FieldIdStoreError::Corrupt`]. Every plane
//! instance reads the same entries. No error carries a token.

use std::collections::BTreeMap;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::tracker::Login;

use crate::ext::{PgTx, PgTxError};
use crate::limited::StatementError;

/// The names and ids of project `$1`, host `$2` and account `$3` among the names `$4`, resolved
/// at settings commit `$5`.
const CURRENT: &str = "SELECT field_name, field_id FROM mintswarm.field_ids \
     WHERE project_id = $1::text AND host = $2::text AND field_account = $3::text \
     AND field_name = ANY($4::text[]) AND settings_commit = $5::text";

/// Sets the entry of project `$1`, host `$2`, account `$3` and name `$4` to id `$5` resolved at
/// settings commit `$6`.
const UPSERT: &str = "INSERT INTO mintswarm.field_ids \
     (project_id, host, field_account, field_name, field_id, settings_commit) \
     VALUES ($1::text, $2::text, $3::text, $4::text, $5::bigint, $6::text) \
     ON CONFLICT (project_id, host, field_account, field_name) \
     DO UPDATE SET field_id = EXCLUDED.field_id, settings_commit = EXCLUDED.settings_commit, \
     resolved_at = now()";

/// Deletes the entry of project `$1`, host `$2`, account `$3` and name `$4` while it holds id
/// `$5`.
const FORGET: &str = "DELETE FROM mintswarm.field_ids \
     WHERE project_id = $1::text AND host = $2::text AND field_account = $3::text \
     AND field_name = $4::text AND field_id = $5::bigint";

/// The highest admitted issue of project `$1` in repository `$2`.
const ADMITTED_ISSUE: &str = "SELECT max(issue) FROM mintswarm.item_dag_nodes \
     WHERE project_id = $1::text AND repository = $2::text AND admitted";

/// Why the cache's table could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum FieldIdStoreError {
    /// A statement of the transaction failed.
    #[error("the field-id cache's transaction failed")]
    Tx(#[source] PgTxError),
    /// A stored value is not one the cache writes.
    #[error("the stored {column} is out of its range")]
    Corrupt {
        /// The column, as `table.column`.
        column: &'static str,
    },
}

impl From<StatementError> for FieldIdStoreError {
    fn from(error: StatementError) -> Self {
        Self::Tx(error.into())
    }
}

/// The stored ids of `names` under `project`, `host` and `account` resolved at `commit`, by
/// name; a name without such an entry is absent.
pub(super) async fn current(
    tx: &PgTx,
    project: &ProjectId,
    host: Host,
    account: &Login,
    names: &[String],
    commit: &RevId,
) -> Result<BTreeMap<String, u64>, FieldIdStoreError> {
    let rows = tx
        .limited()
        .query(
            CURRENT,
            &[
                &project.0,
                &host.name(),
                &account.0.to_ascii_lowercase(),
                &names,
                &commit.0,
            ],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let id: i64 = row.get(1);
            let id =
                u64::try_from(id)
                    .ok()
                    .filter(|id| *id > 0)
                    .ok_or(FieldIdStoreError::Corrupt {
                        column: "field_ids.field_id",
                    })?;
            Ok((row.get::<_, String>(0), id))
        })
        .collect()
}

/// Sets the entry of `name` under `project`, `host` and `account` to `id`, resolved at
/// `commit`.
pub(super) async fn upsert(
    tx: &PgTx,
    project: &ProjectId,
    host: Host,
    account: &Login,
    name: &str,
    id: u64,
    commit: &RevId,
) -> Result<(), FieldIdStoreError> {
    let id = i64::try_from(id).map_err(|_| FieldIdStoreError::Corrupt {
        column: "field_ids.field_id",
    })?;
    tx.limited()
        .execute(
            UPSERT,
            &[
                &project.0,
                &host.name(),
                &account.0.to_ascii_lowercase(),
                &name,
                &id,
                &commit.0,
            ],
        )
        .await?;
    Ok(())
}

/// Deletes the entry of `name` under `project`, `host` and `account` while it still holds `id`,
/// so an id resolved again since is kept.
pub(super) async fn forget(
    tx: &PgTx,
    project: &ProjectId,
    host: Host,
    account: &Login,
    name: &str,
    id: u64,
) -> Result<(), FieldIdStoreError> {
    let Ok(id) = i64::try_from(id) else {
        // No entry holds an id out of `bigint`'s range.
        return Ok(());
    };
    tx.limited()
        .execute(
            FORGET,
            &[
                &project.0,
                &host.name(),
                &account.0.to_ascii_lowercase(),
                &name,
                &id,
            ],
        )
        .await?;
    Ok(())
}

/// The highest admitted issue of `project` in `repository`, `owner/name` compared in ASCII lower
/// case, or `None` when it has none.
pub(super) async fn admitted_issue(
    tx: &PgTx,
    project: &ProjectId,
    repository: &str,
) -> Result<Option<u64>, FieldIdStoreError> {
    let row = tx
        .limited()
        .query_one(
            ADMITTED_ISSUE,
            &[&project.0, &repository.to_ascii_lowercase()],
        )
        .await?;
    row.get::<_, Option<i64>>(0)
        .map(|issue| {
            u64::try_from(issue).map_err(|_| FieldIdStoreError::Corrupt {
                column: "item_dag_nodes.issue",
            })
        })
        .transpose()
}
