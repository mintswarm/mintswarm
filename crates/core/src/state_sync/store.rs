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
//! `state_sync_checkpoint` table, waiting for each answer no longer than the statement limit. An
//! advance whose answer is missing may have stored the checkpoint
//! ([`CheckpointStore::may_have_committed`]); advancing it again is safe.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Mutex, PoisonError};

use deadpool_postgres::{Pool, PoolError};

use crate::limited::{LimitedClient, StatementError, Unanswered};
use crate::queue::LockBounds;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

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

    /// Whether an advance that failed with `error` may have stored its checkpoint all the same;
    /// false unless the store says otherwise.
    fn may_have_committed(error: &Self::Error) -> bool {
        let _ = error;
        false
    }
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
    /// The database did not answer in time, and the connection is closed. An advance may have
    /// stored the checkpoint all the same.
    #[error(transparent)]
    Unanswered(Unanswered),
}

impl PgCheckpointError {
    /// Whether an advance that failed this way may have stored its checkpoint all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for PgCheckpointError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// Checkpoints in the `state_sync_checkpoint` table, which the embedded migration tree creates.
#[derive(Clone, Debug)]
pub struct PgCheckpoints {
    pool: Pool,
    bounds: LockBounds,
}

impl PgCheckpoints {
    /// The store over `pool`'s database, with the job queue's default limits.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::default(),
        }
    }

    /// The store waiting as `bounds` say.
    #[cfg(all(test, feature = "pg-tests"))]
    #[must_use]
    pub(crate) fn with_bounds(self, bounds: LockBounds) -> Self {
        Self { bounds, ..self }
    }

    /// A pooled connection under the statement limit.
    async fn client(&self) -> Result<LimitedClient, PgCheckpointError> {
        let object = self.pool.get().await.map_err(PgCheckpointError::Pool)?;
        Ok(LimitedClient::new(object, self.bounds.statement_limit()))
    }
}

impl CheckpointStore for PgCheckpoints {
    type Error = PgCheckpointError;

    async fn load(&self, repository: &str) -> Result<Option<String>, Self::Error> {
        let client = self.client().await?;
        let statement = client.prepare_cached(LOAD).await?;
        let row = client.query_opt(&statement, &[&key(repository)]).await?;
        Ok(row.map(|row| row.get(0)))
    }

    async fn advance(&self, repository: &str, since: &str) -> Result<(), Self::Error> {
        let client = self.client().await?;
        client
            .autocommit(async {
                let statement = client.prepare_cached(ADVANCE).await?;
                client
                    .execute(&statement, &[&key(repository), &since])
                    .await
            })
            .await?;
        Ok(())
    }

    fn may_have_committed(error: &Self::Error) -> bool {
        error.may_have_committed()
    }
}
