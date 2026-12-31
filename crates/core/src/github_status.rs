//! The GitHub status store: the last known status of each GitHub component the plane depends on,
//! and the outages found when a reading changes, in the `github_status_components` and
//! `github_outages` tables the embedded migration tree creates.
//!
//! Every write, [`PgGithubStatus::record`] of a good read of the status page and
//! [`PgGithubStatus::mark_unreachable`] alike, is one transaction: it seeds the missing component
//! rows, locks the watched rows `FOR UPDATE` in one bytewise order, then reads the clock once as
//! `statement_timestamp()` and stamps every write with that one reading, so a poll that waited
//! on another's lock stamps later than it and `last_polled_at` never goes back. A reading is
//! compared with the stored last known status under the lock, so of two instances polling one
//! change exactly one sees the edge: leaving `operational` opens an outage, returning to it
//! closes the open one. A partial unique index keeps a second open outage of one component out.
//!
//! A component the read could not give, and every component after
//! [`PgGithubStatus::mark_unreachable`], is flagged unreachable: `last_poll_ok` false and
//! `unreachable_since` set. The flag never moves `status` or `since` and never opens or closes
//! an outage; the next good reading clears it. A flagged component's status is only the last
//! known one, and `ListWarnings` keeps its open outage listed with `unreachable_since` set.
//!
//! A write is a [`LimitedTx`] with the job queue's default lock wait, so a long wait for another
//! poll's rows ends with the server's lock error, and every answer waits no longer than the
//! statement limit. An error that leaves the session healthy rolls back; a missing answer closes
//! the connection. A commit with no answer may have recorded the reading
//! ([`PgGithubStatusError::may_have_committed`]). Recording the reading again is safe: it sees the
//! stored status under the lock, so it leaves one open outage, not two. The reads wait the
//! statement limit too.

use std::time::SystemTime;

use deadpool_postgres::{Pool, PoolError};
use mintswarm_github::status_page::{ComponentReading, WatchedComponent};

use crate::limited::{
    Ending, LimitedClient, LimitedTx, SessionFailure, StatementError, Unanswered,
};
use crate::queue::LockBounds;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// The status a component reports when it works.
pub const OPERATIONAL: &str = "operational";

/// Seeds the rows of the components in `$1`, in the array's order, each flagged unreachable
/// with no status, stamped by this statement's clock; gives the components it inserted.
const SEED: &str = "INSERT INTO mintswarm.github_status_components \
     (component, status, since, last_polled_at, last_poll_ok, unreachable_since) \
     SELECT component, NULL, NULL, statement_timestamp(), false, statement_timestamp() \
     FROM unnest($1::text[]) WITH ORDINALITY AS watched (component, position) \
     ORDER BY position \
     ON CONFLICT (component) DO NOTHING \
     RETURNING component";

/// Locks the rows of the components in `$1`, in one bytewise order, and gives their statuses.
const LOCK: &str = "SELECT component, status FROM mintswarm.github_status_components \
     WHERE component = ANY($1::text[]) \
     ORDER BY component COLLATE \"C\" FOR UPDATE";

/// The transaction's one clock reading, taken after the lock.
const CLOCK: &str = "SELECT statement_timestamp()";

/// A good reading of component `$1` at `$2`: the flag cleared, and the status `$3` with `since`
/// at `$2` when `$4` says the status changed.
const READ_OK: &str = "UPDATE mintswarm.github_status_components \
     SET last_polled_at = $2, last_poll_ok = true, unreachable_since = NULL, \
         status = CASE WHEN $4 THEN $3 ELSE status END, \
         since = CASE WHEN $4 THEN $2 ELSE since END \
     WHERE component = $1";

/// Component `$1` unread at `$2`: flagged, keeping an earlier `unreachable_since` unless `$3`
/// says the row was seeded in this transaction.
const READ_MISSING: &str = "UPDATE mintswarm.github_status_components \
     SET last_polled_at = $2, last_poll_ok = false, \
         unreachable_since = CASE WHEN $3 THEN $2 ELSE coalesce(unreachable_since, $2) END \
     WHERE component = $1";

/// Opens an outage of component `$1` at `$2`.
const OPEN: &str = "INSERT INTO mintswarm.github_outages (component, began_at) VALUES ($1, $2)";

/// Closes the open outage of component `$1` at `$2`.
const CLOSE: &str = "UPDATE mintswarm.github_outages SET ended_at = $2 \
     WHERE component = $1 AND ended_at IS NULL";

/// Every component row, in bytewise order of the name.
const COMPONENTS: &str = "SELECT component, status, since, last_polled_at, last_poll_ok, \
     unreachable_since FROM mintswarm.github_status_components \
     ORDER BY component COLLATE \"C\"";

/// Every outage, oldest first.
const OUTAGES: &str = "SELECT id, component, began_at, ended_at FROM mintswarm.github_outages \
     ORDER BY id";

/// Why a [`PgGithubStatus`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum PgGithubStatusError {
    /// No connection could be taken from the pool.
    #[error("no connection to the GitHub status database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed; a lock wait that ran out
    /// (SQLSTATE `55P03`) too.
    #[error("the GitHub status database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit with no
    /// answer may have recorded the reading all the same.
    #[error(transparent)]
    Unanswered(Unanswered),
}

impl PgGithubStatusError {
    /// Whether a write that failed this way may have recorded its reading all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for PgGithubStatusError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl SessionFailure for PgGithubStatusError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Query(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
        }
    }
}

/// One stored component row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentState {
    /// The component's name on the status page.
    pub component: String,
    /// Its last known status; `None` before any good reading.
    pub status: Option<String>,
    /// When the last known status began; `None` before any good reading.
    pub since: Option<SystemTime>,
    /// When the component was last polled, readable or not.
    pub last_polled_at: SystemTime,
    /// Whether the last poll read the component.
    pub last_poll_ok: bool,
    /// Since when the polls have not read the component; `None` while they do.
    pub unreachable_since: Option<SystemTime>,
}

/// One stored outage: a span in which a component reported a status other than operational.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outage {
    /// The outage's id.
    pub id: i64,
    /// The component's name on the status page.
    pub component: String,
    /// When the component left operational.
    pub began_at: SystemTime,
    /// When it returned to operational; `None` while the outage lasts.
    pub ended_at: Option<SystemTime>,
}

/// The GitHub status store over one database.
#[derive(Clone, Debug)]
pub struct PgGithubStatus {
    pool: Pool,
    bounds: LockBounds,
}

/// The watched components' names, sorted bytewise: the one order every write takes the rows in.
fn watched_names() -> Vec<&'static str> {
    let mut names: Vec<_> = WatchedComponent::ALL.iter().map(|c| c.name()).collect();
    names.sort_unstable();
    names
}

/// Whether `status` counts as an outage: any known status other than operational.
fn is_outage(status: Option<&str>) -> bool {
    status.is_some_and(|status| status != OPERATIONAL)
}

impl PgGithubStatus {
    /// The store over `pool`'s database, with the job queue's default lock wait and limits.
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

    /// Records one good read of the status page, one reading per watched component, in one
    /// transaction stamped by one clock reading taken after the rows are locked. A watched
    /// component without a reading in `readings` is flagged unreachable. Answers whether any
    /// watched component's status moved under the lock, its first known status included; a
    /// flag of unreachable, set or cleared, moves no status.
    pub async fn record(&self, readings: &[ComponentReading]) -> Result<bool, PgGithubStatusError> {
        let object = self.pool.get().await.map_err(PgGithubStatusError::Pool)?;
        let tx = LimitedTx::begin(object, &self.bounds.tx_limits(false)).await?;
        let outcome = Self::write(&tx, readings).await;
        tx.end(outcome).await
    }

    /// The statements of [`PgGithubStatus::record`] in `tx`.
    async fn write(
        tx: &LimitedTx,
        readings: &[ComponentReading],
    ) -> Result<Ending<bool>, PgGithubStatusError> {
        let names = watched_names();
        let seeded: Vec<String> = tx
            .query(SEED, &[&names])
            .await?
            .iter()
            .map(|row| row.get(0))
            .collect();
        let stored: Vec<(String, Option<String>)> = tx
            .query(LOCK, &[&names])
            .await?
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let now: SystemTime = tx.query_one(CLOCK, &[]).await?.get(0);
        let mut moved = false;
        for (name, before) in &stored {
            let reading = readings
                .iter()
                .find(|reading| reading.component.name() == name)
                .and_then(|reading| reading.status.as_deref());
            let Some(status) = reading else {
                let fresh = seeded.contains(name);
                tx.execute(READ_MISSING, &[name, &now, &fresh]).await?;
                continue;
            };
            let changed = before.as_deref() != Some(status);
            moved |= changed;
            tx.execute(READ_OK, &[name, &now, &status, &changed])
                .await?;
            match (is_outage(before.as_deref()), is_outage(Some(status))) {
                (false, true) => {
                    tx.execute(OPEN, &[name, &now]).await?;
                }
                (true, false) => {
                    tx.execute(CLOSE, &[name, &now]).await?;
                }
                _ => {}
            }
        }
        Ok(Ending::Commit(moved))
    }

    /// Flags every watched component as unreachable: the status page could not be read, or its
    /// body was unreadable. The same transaction as [`PgGithubStatus::record`] with no
    /// readings, so its stamp is read after the rows are locked; no status, `since` or outage
    /// changes.
    pub async fn mark_unreachable(&self) -> Result<(), PgGithubStatusError> {
        self.record(&[]).await.map(|_| ())
    }

    /// Every stored component row, in bytewise order of the name.
    pub async fn components(&self) -> Result<Vec<ComponentState>, PgGithubStatusError> {
        let rows = self.read(COMPONENTS).await?;
        Ok(rows
            .iter()
            .map(|row| ComponentState {
                component: row.get(0),
                status: row.get(1),
                since: row.get(2),
                last_polled_at: row.get(3),
                last_poll_ok: row.get(4),
                unreachable_since: row.get(5),
            })
            .collect())
    }

    /// The rows of `text`, a read with no parameters, under the statement limit.
    async fn read(&self, text: &str) -> Result<Vec<tokio_postgres::Row>, PgGithubStatusError> {
        let object = self.pool.get().await.map_err(PgGithubStatusError::Pool)?;
        let client = LimitedClient::new(object, self.bounds.statement_limit());
        let statement = client.prepare_cached(text).await?;
        Ok(client.query(&statement, &[]).await?)
    }

    /// Every stored outage, oldest first.
    pub async fn outages(&self) -> Result<Vec<Outage>, PgGithubStatusError> {
        let rows = self.read(OUTAGES).await?;
        Ok(rows
            .iter()
            .map(|row| Outage {
                id: row.get(0),
                component: row.get(1),
                began_at: row.get(2),
                ended_at: row.get(3),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CLOCK, CLOSE, COMPONENTS, LOCK, OPEN, OUTAGES, READ_MISSING, READ_OK, SEED, is_outage,
        watched_names,
    };

    #[test]
    fn the_rows_are_taken_in_bytewise_order() {
        assert_eq!(
            watched_names(),
            ["API Requests", "Actions", "Pull Requests", "Webhooks"]
        );
    }

    #[test]
    fn only_a_known_status_other_than_operational_is_an_outage() {
        assert!(!is_outage(None));
        assert!(!is_outage(Some("operational")));
        assert!(is_outage(Some("major_outage")));
        assert!(is_outage(Some("degraded_performance")));
        assert!(is_outage(Some("under_maintenance")));
    }

    #[test]
    fn the_store_reads_no_now() {
        for text in [
            SEED,
            LOCK,
            CLOCK,
            READ_OK,
            READ_MISSING,
            OPEN,
            CLOSE,
            COMPONENTS,
            OUTAGES,
        ] {
            assert!(!text.contains("now()"), "{text}");
        }
    }
}
