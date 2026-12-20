//! The open warnings (design #1892, §5): the conditions the plane has noticed and a person should
//! know about, read from the state that already records them. Nothing here opens, closes or
//! stores a warning.
//!
//! [`WarningReads::open_warnings`] reads both sources in one lock-free snapshot:
//!
//! - **Field drift**: the active entries of `field_maps.drift` ([`crate::field_maps`]) of the
//!   trackers the project still has. The rows of a removed tracker stay in `field_maps`, so the
//!   read joins `project_trackers` and leaves them out.
//! - **GitHub outages**: the `github_outages` rows with no end, each with its component's row
//!   ([`crate::github_status`]). They are plane-wide, so every project is served them.
//!
//! A stored drift entry that cannot be read back fails the whole read with
//! [`WarningsError::Drift`]: a list that left it out would look complete when it is not.
//!
//! [`PgJobQueue`] implements the trait through its pool, as the store the Control API's
//! `ObserveService` already holds; the mapping to the API's messages is in `observe/warnings.rs`.

use std::future::Future;
use std::time::SystemTime;

use mintswarm_domain::ids::ProjectId;
use serde_json::Value;
use tokio_postgres::Row;

use crate::field_maps::{DecodeError, DriftEntry, drift_from_json};
use crate::queue::{LimitedClient, PgJobQueue, PgJobQueueError, StatementError, tx_error};

/// Whether project `$1` exists.
const PROJECT: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.projects WHERE project_id = $1)";

/// The field map rows of project `$1` on the trackers it still has, with their stored drift.
const DRIFT: &str = "SELECT f.tracker_key, f.role, f.config_sha256, f.checked_at, f.drift::text \
     FROM mintswarm.field_maps f \
     JOIN mintswarm.project_trackers t \
     ON t.project_id = f.project_id AND t.tracker_key = f.tracker_key \
     WHERE f.project_id = $1 \
     ORDER BY f.tracker_key, f.role";

/// The outages that have not ended, each with its component's row.
const OUTAGES: &str = "SELECT o.id, o.component, o.began_at, c.status, c.since, c.last_polled_at, \
     c.unreachable_since \
     FROM mintswarm.github_outages o \
     JOIN mintswarm.github_status_components c ON c.component = o.component \
     WHERE o.ended_at IS NULL";

/// Why the open warnings could not be read.
#[derive(Debug, thiserror::Error)]
pub enum WarningsError {
    /// The database could not be read.
    #[error(transparent)]
    Read(#[from] PgJobQueueError),
    /// A stored drift entry cannot be read back.
    #[error("the drift of role {role} on tracker {tracker} cannot be read: {error}")]
    Drift {
        /// The tracker's key.
        tracker: String,
        /// The role's name.
        role: String,
        /// What is wrong with the entry.
        error: DecodeError,
    },
}

/// One active drift entry, with its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenDrift {
    /// The tracker's key in the project record.
    pub tracker: String,
    /// The role's name.
    pub role: String,
    /// The sha256 of the mapping entry the drift was found under.
    pub config_sha256: String,
    /// When a read, write or operator check of the role was last recorded.
    pub checked_at: Option<SystemTime>,
    /// The entry.
    pub entry: DriftEntry,
}

/// One outage that has not ended, with its component's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenOutage {
    /// The outage's id.
    pub id: i64,
    /// The component's name on the status page.
    pub component: String,
    /// When the component left operational.
    pub began_at: SystemTime,
    /// The component's last known status.
    pub status: Option<String>,
    /// When that status began.
    pub status_since: Option<SystemTime>,
    /// When the component was last polled, readable or not.
    pub last_polled_at: SystemTime,
    /// Since when the polls have not read the component; `None` while they do.
    pub unreachable_since: Option<SystemTime>,
}

/// What is open for a project, in no set order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenWarnings {
    /// Whether the project exists.
    pub known: bool,
    /// The project's active drift entries.
    pub drift: Vec<OpenDrift>,
    /// The plane's open outages.
    pub outages: Vec<OpenOutage>,
}

/// The lock-free read of the open warnings for the Control API.
pub trait WarningReads: Send + Sync {
    /// The warnings open for `project`, plane-wide ones included, from one snapshot.
    fn open_warnings(
        &self,
        project: &ProjectId,
    ) -> impl Future<Output = Result<OpenWarnings, WarningsError>> + Send;
}

/// The rows of one read, the drift still as stored.
struct Stored {
    known: bool,
    roles: Vec<Row>,
    outages: Vec<Row>,
}

/// Reads the three statements on `client`, a snapshot's connection.
async fn read(client: &LimitedClient, project: &ProjectId) -> Result<Stored, StatementError> {
    Ok(Stored {
        known: client.query_one(PROJECT, &[&project.0]).await?.try_get(0)?,
        roles: client.query(DRIFT, &[&project.0]).await?,
        outages: client.query(OUTAGES, &[]).await?,
    })
}

/// The active entries of the [`DRIFT`] row `row`.
fn active_drift(row: &Row) -> Result<Vec<OpenDrift>, WarningsError> {
    let column = PgJobQueueError::Postgres;
    let tracker: String = row.try_get(0).map_err(column)?;
    let role: String = row.try_get(1).map_err(column)?;
    let config_sha256: String = row.try_get(2).map_err(column)?;
    let checked_at: Option<SystemTime> = row.try_get(3).map_err(column)?;
    let stored: String = row.try_get(4).map_err(column)?;
    let entries = serde_json::from_str::<Value>(&stored)
        .map_err(|_| DecodeError(format!("drift is not JSON: {stored}")))
        .and_then(|value| drift_from_json(&value))
        .map_err(|error| WarningsError::Drift {
            tracker: tracker.clone(),
            role: role.clone(),
            error,
        })?;
    Ok(entries
        .into_iter()
        .filter(DriftEntry::is_active)
        .map(|entry| OpenDrift {
            tracker: tracker.clone(),
            role: role.clone(),
            config_sha256: config_sha256.clone(),
            checked_at,
            entry,
        })
        .collect())
}

/// The outage of the [`OUTAGES`] row `row`.
fn open_outage(row: &Row) -> Result<OpenOutage, tokio_postgres::Error> {
    Ok(OpenOutage {
        id: row.try_get(0)?,
        component: row.try_get(1)?,
        began_at: row.try_get(2)?,
        status: row.try_get(3)?,
        status_since: row.try_get(4)?,
        last_polled_at: row.try_get(5)?,
        unreachable_since: row.try_get(6)?,
    })
}

impl WarningReads for PgJobQueue {
    async fn open_warnings(&self, project: &ProjectId) -> Result<OpenWarnings, WarningsError> {
        let snapshot = self.begin_snapshot().await.map_err(PgJobQueueError::from)?;
        let result = read(snapshot.client(), project)
            .await
            .map_err(|error| PgJobQueueError::from(tx_error(error)));
        let stored = snapshot.end(result).await?;
        let mut drift = Vec::new();
        for row in &stored.roles {
            drift.extend(active_drift(row)?);
        }
        Ok(OpenWarnings {
            known: stored.known,
            drift,
            outages: stored
                .outages
                .iter()
                .map(open_outage)
                .collect::<Result<_, _>>()
                .map_err(PgJobQueueError::Postgres)?,
        })
    }
}
