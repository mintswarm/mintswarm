//! [`stored_trackers`]: the trackers the store's `project_trackers` holds, each with its role, as
//! the keeper's commands read them beside `mintswarm.yaml`'s records.

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{ProjectId, TrackerKey};
use mintswarm_domain::project::TrackerRole;
use tokio_postgres::{Config, Row};

use crate::limited::{AnswerLimit, LimitedClient, StatementError, Unanswered, answer_limit};
use crate::queue::LOCK_WAIT_DEFAULT;

/// Every stored tracker, in key order.
const TRACKERS: &str = "SELECT project_id, tracker_key, kind, locator, role \
     FROM mintswarm.project_trackers ORDER BY project_id, tracker_key";

/// One row of `project_trackers`: a project's tracker with its role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredTracker {
    /// The project the tracker belongs to.
    pub project_id: ProjectId,
    /// The tracker's key in its project.
    pub tracker_key: TrackerKey,
    /// The tracker's kind.
    pub kind: Host,
    /// The tracker's locator, such as `owner/name`.
    pub locator: String,
    /// Whether the factory tracks work on the tracker or only reads it.
    pub role: TrackerRole,
}

/// Why the stored trackers were not read.
#[derive(Debug, thiserror::Error)]
pub enum StoredTrackersError {
    /// No connection to the plane's database could be made.
    #[error("cannot connect to the plane's database")]
    Connect(#[source] tokio_postgres::Error),
    /// The query failed.
    #[error("the plane's database failed")]
    Database(#[source] tokio_postgres::Error),
    /// The database did not answer in time.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// A stored row holds a value no tracker has.
    #[error("a stored tracker row holds {0}")]
    Stored(String),
}

/// Every tracker `project_trackers` holds in the database `config` names, waiting at most 30 s
/// for the connect, its startup exchange included, and for the answer.
pub async fn stored_trackers(config: &Config) -> Result<Vec<StoredTracker>, StoredTrackersError> {
    let limit = AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT));
    let client = LimitedClient::connect(config, limit.duration(), limit)
        .await
        .map_err(|error| match error {
            StatementError::Postgres(error) => StoredTrackersError::Connect(error),
            StatementError::Unanswered(error) => StoredTrackersError::Unanswered(error),
        })?;
    let rows = client.query(TRACKERS, &[]).await;
    client.finish().await;
    let rows = rows.map_err(|error| match error {
        StatementError::Postgres(error) => StoredTrackersError::Database(error),
        StatementError::Unanswered(error) => StoredTrackersError::Unanswered(error),
    })?;
    rows.iter().map(stored).collect()
}

/// The tracker `row` holds.
fn stored(row: &Row) -> Result<StoredTracker, StoredTrackersError> {
    let text = |index: usize| -> Result<String, StoredTrackersError> {
        row.try_get(index).map_err(StoredTrackersError::Database)
    };
    let project_id = ProjectId(text(0)?);
    let key = text(1)?;
    let tracker_key = TrackerKey::new(key.as_str())
        .map_err(|_| StoredTrackersError::Stored(format!("the tracker key {key:?}")))?;
    let kind = text(2)?;
    let kind = [Host::Github]
        .into_iter()
        .find(|host| host.name() == kind)
        .ok_or_else(|| StoredTrackersError::Stored(format!("the kind {kind:?}")))?;
    let role = text(4)?;
    let role = TrackerRole::ALL
        .iter()
        .copied()
        .find(|known| known.as_str() == role)
        .ok_or_else(|| StoredTrackersError::Stored(format!("the role {role:?}")))?;
    Ok(StoredTracker {
        project_id,
        tracker_key,
        kind,
        locator: text(3)?,
        role,
    })
}
