//! The sweep's checkpoint per repository, design §10: the `Date` of the first listing response
//! of the last sweep that completed cleanly, the `since` of the next sweep's listings.
//!
//! Values are `YYYY-MM-DDTHH:MM:SSZ` strings, the form of
//! [`IssueList::date`](mintswarm_github::IssueList) and
//! [`IssueQuery::since`](mintswarm_github::IssueQuery), so core does no time conversion. A
//! repository is keyed by its `owner/name` lowercased, so one repository has one checkpoint
//! however it is spelt. A checkpoint only ever moves forward: a [`CheckpointStore::advance`] to
//! an earlier value than the stored one leaves it, so a second instance, or a leader that lost
//! its lock, cannot move it back.
//!
//! [`MemoryCheckpoints`] keeps them in memory, for tests; [`PgCheckpoints`] keeps them in the
//! `state_sync_checkpoint` table.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Mutex, PoisonError};

use deadpool_postgres::{Pool, PoolError};

/// Where the sweep keeps its checkpoints.
pub trait CheckpointStore: Send + Sync {
    /// Why a call failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// `repository`'s checkpoint, `None` when it has none.
    fn load(
        &self,
        repository: &str,
    ) -> impl Future<Output = Result<Option<String>, Self::Error>> + Send;

    /// Stores `since` as `repository`'s checkpoint, unless the stored one is later.
    fn advance(
        &self,
        repository: &str,
        since: &str,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

/// The key of `repository`: its `owner/name` lowercased.
fn key(repository: &str) -> String {
    repository.to_ascii_lowercase()
}

/// Checkpoints in memory, for tests.
#[derive(Debug, Default)]
pub struct MemoryCheckpoints {
    since: Mutex<HashMap<String, String>>,
}

impl MemoryCheckpoints {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn since(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        // The map holds plain values, so a panic elsewhere leaves nothing half-written.
        self.since.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CheckpointStore for MemoryCheckpoints {
    type Error = std::convert::Infallible;

    async fn load(&self, repository: &str) -> Result<Option<String>, Self::Error> {
        Ok(self.since().get(&key(repository)).cloned())
    }

    async fn advance(&self, repository: &str, since: &str) -> Result<(), Self::Error> {
        // String order is time order in the fixed `YYYY-MM-DDTHH:MM:SSZ` form.
        let mut map = self.since();
        let stored = map
            .entry(key(repository))
            .or_insert_with(|| since.to_owned());
        if since > stored.as_str() {
            since.clone_into(stored);
        }
        Ok(())
    }
}

/// The `state_sync_checkpoint` table's checkpoint read.
const LOAD: &str = "SELECT to_char(since AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') \
     FROM mintswarm.state_sync_checkpoint WHERE repository = $1";

/// The monotone checkpoint write: a later value replaces the stored one, an earlier one is
/// kept out.
const ADVANCE: &str = "INSERT INTO mintswarm.state_sync_checkpoint (repository, since) \
     VALUES ($1, $2::text::timestamptz) \
     ON CONFLICT (repository) DO UPDATE \
     SET since = GREATEST(mintswarm.state_sync_checkpoint.since, EXCLUDED.since)";

/// Why a [`PgCheckpoints`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgCheckpointError {
    /// No connection could be taken from the pool.
    #[error("no connection to the checkpoint's database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the checkpoint's database failed")]
    Query(#[source] tokio_postgres::Error),
}

/// Checkpoints in the `state_sync_checkpoint` table, which the embedded migration tree creates.
#[derive(Clone, Debug)]
pub struct PgCheckpoints {
    pool: Pool,
}

impl PgCheckpoints {
    /// The store over `pool`'s database.
    pub fn new(pool: Pool) -> Self {
        Self { pool }
    }
}

impl CheckpointStore for PgCheckpoints {
    type Error = PgCheckpointError;

    async fn load(&self, repository: &str) -> Result<Option<String>, Self::Error> {
        let client = self.pool.get().await.map_err(PgCheckpointError::Pool)?;
        let row = client
            .query_opt(LOAD, &[&key(repository)])
            .await
            .map_err(PgCheckpointError::Query)?;
        Ok(row.map(|row| row.get(0)))
    }

    async fn advance(&self, repository: &str, since: &str) -> Result<(), Self::Error> {
        let client = self.pool.get().await.map_err(PgCheckpointError::Pool)?;
        client
            .execute(ADVANCE, &[&key(repository), &since])
            .await
            .map_err(PgCheckpointError::Query)?;
        Ok(())
    }
}
