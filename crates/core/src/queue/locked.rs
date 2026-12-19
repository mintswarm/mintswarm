//! [`LockedTx`], the one locked transaction every store under [`JOB_QUEUE_LOCK_KEY`] writes in,
//! and [`Snapshot`], the one read-only snapshot each of their lock-free reads runs in: the job
//! queue's, the work-item DAG's and the ticket drafts'. The SQL texts of the transactions
//! themselves are in `sql.rs`.
//!
//! A transaction owns its pooled connection and sends `BEGIN`, `COMMIT` and `ROLLBACK` itself.
//! [`LockedTx::begin`] sends `BEGIN`, the local lock wait and idle limit, the lock as the first
//! statement that reads or writes, and the clock reading; holding a `LockedTx` therefore
//! proves the lock was taken. [`LockedTx::commit`] and a successful [`LockedTx::finish`] send
//! `NOTIFY msw_jobs` and `COMMIT`; [`LockedTx::commit_quiet`], for a take that granted nothing,
//! sends `COMMIT` alone.
//!
//! An error that leaves the session healthy rolls back and returns the connection to the pool;
//! a transport error, a failed `ROLLBACK` or a transaction dropped while open takes the
//! connection out of the pool and closes it, so the server rolls back and releases the lock.
//!
//! A [`Snapshot`] is one `REPEATABLE READ READ ONLY` transaction on a pooled connection, taking
//! no lock, so every statement of a lock-free read sees one committed state. It ends with
//! `ROLLBACK`; when that fails, or the read's error leaves the session unhealthy, or the
//! snapshot is dropped while open, the connection is taken out of the pool and closed, so no
//! transaction is left open on a pooled connection.

use std::sync::Arc;
use std::time::{Duration, Instant};

use deadpool_postgres::{Object, Pool, PoolError};
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;

use super::{JOB_QUEUE_LOCK_KEY, LOCK_IDLE_DEFAULT, LOCK_WAIT_DEFAULT, sql};

/// Why a statement of a [`LockedTx`] failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TxError {
    /// No connection could be taken from the pool.
    #[error("no connection to the database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The lock wait ran out (SQLSTATE `55P03`); the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
}

impl TxError {
    /// Whether the session is still healthy after this error, so a rollback can return the
    /// connection to the pool.
    pub(crate) fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) => false,
        }
    }

    /// The SQLSTATE and constraint of a refused statement.
    pub(crate) fn refusal(&self) -> Option<(&SqlState, Option<&str>)> {
        match self {
            Self::Postgres(error) => error.as_db_error().map(|db| (db.code(), db.constraint())),
            _ => None,
        }
    }
}

/// A Postgres error as a [`TxError`]: [`TxError::Lock`] for a lock wait that ran out.
pub(crate) fn pg(error: tokio_postgres::Error) -> TxError {
    if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) {
        TxError::Lock(error)
    } else {
        TxError::Postgres(error)
    }
}

/// The error of a store that runs its writes in a [`LockedTx`].
pub(crate) trait TxFailure: From<TxError> {
    /// Whether the session is still healthy after this error, so a rollback can return the
    /// connection to the pool.
    fn keeps_session(&self) -> bool;
}

impl TxFailure for TxError {
    fn keeps_session(&self) -> bool {
        TxError::keeps_session(self)
    }
}

/// `duration` in whole milliseconds, rounded up, at least 1 (Postgres reads 0 as no limit) and
/// at most `i32::MAX`, the settings' range, as the settings' text.
fn millis(duration: Duration) -> String {
    let ms = duration.as_nanos().div_ceil(1_000_000);
    i32::try_from(ms).unwrap_or(i32::MAX).max(1).to_string()
}

/// How long one locked transaction waited for [`JOB_QUEUE_LOCK_KEY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockWait {
    /// The time from sending the lock statement to its answer.
    pub waited: Duration,
    /// Whether the lock was granted; false when the store's lock wait ran out.
    pub granted: bool,
}

/// What a store calls with the [`LockWait`] of each of its locked transactions.
///
/// The callback runs while the transaction holds [`JOB_QUEUE_LOCK_KEY`], or right after its wait
/// ran out, so whatever it does adds to how long the lock is held: it must not block and must not
/// panic, and should only hand the wait on. A panic unwinds out of the transaction's `begin`, so
/// the caller gets the panic instead of its result, and the transaction's connection is closed,
/// which rolls it back and releases the lock.
#[derive(Clone)]
pub struct LockReport(Arc<dyn Fn(LockWait) + Send + Sync>);

impl LockReport {
    /// A report that calls `report` with each wait; `report` must not block and must not panic.
    pub fn new(report: impl Fn(LockWait) + Send + Sync + 'static) -> Self {
        Self(Arc::new(report))
    }

    fn report(&self, wait: LockWait) {
        (self.0)(wait);
    }
}

impl std::fmt::Debug for LockReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LockReport").finish_non_exhaustive()
    }
}

/// A locked transaction's lock wait and idle limit, as the settings' text, and the report its
/// lock wait goes to.
#[derive(Clone, Debug)]
pub(crate) struct LockBounds {
    lock_wait: String,
    idle: String,
    report: Option<LockReport>,
}

impl Default for LockBounds {
    fn default() -> Self {
        Self::new(LOCK_WAIT_DEFAULT, LOCK_IDLE_DEFAULT)
    }
}

impl LockBounds {
    /// A lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to whole
    /// milliseconds, at least 1 and at most `i32::MAX`, with no report.
    pub(crate) fn new(lock_wait: Duration, idle: Duration) -> Self {
        Self {
            lock_wait: millis(lock_wait),
            idle: millis(idle),
            report: None,
        }
    }

    /// These bounds with a lock wait of `lock_wait` and an idle limit of `idle`, rounded as
    /// [`LockBounds::new`] rounds them, keeping the report.
    #[must_use]
    pub(crate) fn with_limits(self, lock_wait: Duration, idle: Duration) -> Self {
        Self {
            report: self.report,
            ..Self::new(lock_wait, idle)
        }
    }

    /// These bounds reporting each lock wait to `report`.
    #[must_use]
    pub(crate) fn with_report(self, report: LockReport) -> Self {
        Self {
            report: Some(report),
            ..self
        }
    }

    /// The lock wait in milliseconds, as text.
    pub(crate) fn lock_wait(&self) -> &str {
        &self.lock_wait
    }

    /// The idle limit in milliseconds, as text.
    pub(crate) fn idle(&self) -> &str {
        &self.idle
    }

    /// The report each lock wait goes to, if any.
    pub(crate) fn report(&self) -> Option<&LockReport> {
        self.report.as_ref()
    }

    /// Hands `wait` to the report, if any.
    fn report_wait(&self, wait: LockWait) {
        if let Some(report) = &self.report {
            report.report(wait);
        }
    }
}

/// A READ COMMITTED transaction holding [`JOB_QUEUE_LOCK_KEY`], owning its pooled connection.
pub(crate) struct LockedTx {
    /// Always `Some` until `Drop` takes it.
    object: Option<Object>,
    /// Set from before `BEGIN` is sent until `COMMIT` or `ROLLBACK` succeeds.
    open: bool,
}

impl Drop for LockedTx {
    fn drop(&mut self) {
        if self.open
            && let Some(object) = self.object.take()
        {
            // Out of the pool for good: dropping the client closes its connection, the server
            // rolls back and releases the lock, and the pool gets its permit back.
            drop(Object::take(object));
        }
    }
}

impl LockedTx {
    /// Begins a transaction on a connection from `pool`: `BEGIN`, the local lock wait and idle
    /// limit of `bounds`, the lock as the first statement that reads or writes, and the clock
    /// reading the transaction stamps with, in that order. A failed prologue rolls back.
    ///
    /// The lock statement is prepared first and its execution timed alone, from sending it to
    /// its answer, and the wait goes to the report of `bounds`, if any: granted once the lock is
    /// held, and not granted when the lock wait ran out, before that error is returned unchanged.
    /// A transaction that failed before asking for the lock, or whose lock statement failed
    /// otherwise, reports nothing.
    pub(crate) async fn begin(pool: &Pool, bounds: &LockBounds) -> Result<Self, TxError> {
        let object = pool.get().await.map_err(TxError::Pool)?;
        let tx = Self {
            object: Some(object),
            open: true,
        };
        let prologue = async {
            tx.batch(sql::BEGIN).await?;
            tx.execute(sql::SETTINGS, &[&bounds.lock_wait(), &bounds.idle()])
                .await?;
            // Prepared before the timer starts, so the wait counts no prepare round trip.
            let lock = tx.object().prepare_cached(sql::LOCK).await.map_err(pg)?;
            let asked = Instant::now();
            let locked = tx
                .object()
                .execute(&lock, &[&JOB_QUEUE_LOCK_KEY])
                .await
                .map_err(pg);
            let waited = asked.elapsed();
            match &locked {
                Ok(_) => bounds.report_wait(LockWait {
                    waited,
                    granted: true,
                }),
                Err(TxError::Lock(_)) => bounds.report_wait(LockWait {
                    waited,
                    granted: false,
                }),
                Err(_) => {}
            }
            locked?;
            tx.execute(sql::CLOCK, &[]).await?;
            Ok::<_, TxError>(())
        }
        .await;
        match prologue {
            Ok(()) => Ok(tx),
            Err(error) => tx.finish(Err(error)).await,
        }
    }

    fn object(&self) -> &Object {
        self.object
            .as_ref()
            .expect("the connection is taken only by Drop")
    }

    /// The transaction's connection, for statements that map their own errors. A statement
    /// sent on it runs inside the transaction, under the lock.
    pub(crate) fn client(&self) -> &Object {
        self.object()
    }

    pub(crate) async fn batch(&self, text: &str) -> Result<(), TxError> {
        self.object().batch_execute(text).await.map_err(pg)
    }

    pub(crate) async fn execute(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, TxError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.execute(&statement, params).await.map_err(pg)
    }

    pub(crate) async fn query(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, TxError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.query(&statement, params).await.map_err(pg)
    }

    pub(crate) async fn query_one(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, TxError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.query_one(&statement, params).await.map_err(pg)
    }

    pub(crate) async fn query_opt(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, TxError> {
        let object = self.object();
        let statement = object.prepare_cached(text).await.map_err(pg)?;
        object.query_opt(&statement, params).await.map_err(pg)
    }

    /// Wakes every listener once the transaction commits, and commits. A failure rolls back
    /// when the session stays healthy, and otherwise leaves the transaction open, so the drop
    /// takes the connection out of the pool.
    pub(crate) async fn commit(self) -> Result<(), TxError> {
        self.finish(Ok(())).await
    }

    /// Commits without waking any listener, for a transaction that changed nothing a listener
    /// acts on. A failed commit leaves the transaction open, so the drop takes the connection
    /// out of the pool.
    pub(crate) async fn commit_quiet(mut self) -> Result<(), TxError> {
        self.batch(sql::COMMIT).await?;
        self.open = false;
        Ok(())
    }

    /// Rolls the transaction back. A failed rollback leaves it open, so the drop takes the
    /// connection out of the pool.
    pub(crate) async fn rollback(mut self) -> Result<(), TxError> {
        self.batch(sql::ROLLBACK).await?;
        self.open = false;
        Ok(())
    }

    /// Ends the transaction after `result`: notify and commit on success, rollback on an error
    /// that leaves the session healthy. Any other error, or a failed notification, commit or
    /// rollback, leaves it open, so the drop takes the connection out of the pool.
    pub(crate) async fn finish<T, E: TxFailure>(mut self, result: Result<T, E>) -> Result<T, E> {
        let error = match result {
            Ok(value) => match self.batch(sql::NOTIFY).await {
                Ok(()) => {
                    self.batch(sql::COMMIT).await?;
                    self.open = false;
                    return Ok(value);
                }
                Err(error) => E::from(error),
            },
            Err(error) => error,
        };
        if error.keeps_session() && self.batch(sql::ROLLBACK).await.is_ok() {
            self.open = false;
        }
        Err(error)
    }
}

/// A read-only snapshot on a pooled connection, taking no lock: the transaction of every
/// lock-free read of the job queue, the work-item DAG and the ticket drafts.
pub(crate) struct Snapshot {
    /// Always `Some` until `Drop` takes it.
    object: Option<Object>,
    /// Set from before `BEGIN` is sent until `ROLLBACK` succeeds.
    open: bool,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if self.open
            && let Some(object) = self.object.take()
        {
            // Out of the pool for good: dropping the client closes its connection and the
            // server ends the snapshot.
            drop(Object::take(object));
        }
    }
}

impl Snapshot {
    /// Begins a snapshot on a connection from `pool`. A failed `BEGIN` ends it as
    /// [`Snapshot::end`] does.
    pub(crate) async fn begin(pool: &Pool) -> Result<Self, TxError> {
        let object = pool.get().await.map_err(TxError::Pool)?;
        let snapshot = Self {
            object: Some(object),
            open: true,
        };
        match snapshot.client().batch_execute(sql::SNAPSHOT_BEGIN).await {
            Ok(()) => Ok(snapshot),
            Err(error) => snapshot.end(Err(pg(error))).await,
        }
    }

    /// The snapshot's connection; a statement sent on it reads the snapshot.
    pub(crate) fn client(&self) -> &Object {
        self.object
            .as_ref()
            .expect("the connection is taken only by Drop")
    }

    /// Ends the snapshot after `result`. A failed rollback, or an error that leaves the
    /// session unhealthy, leaves it open, so the drop takes the connection out of the pool.
    pub(crate) async fn end<T, E: TxFailure>(mut self, result: Result<T, E>) -> Result<T, E> {
        if result.as_ref().err().is_none_or(E::keeps_session) {
            match self.client().batch_execute(sql::ROLLBACK).await {
                Ok(()) => self.open = false,
                Err(error) => return Err(result.err().unwrap_or_else(|| E::from(pg(error)))),
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use std::sync::{Arc, Mutex};

    use super::{LockBounds, LockReport, LockWait, millis};

    #[test]
    fn bounds_round_up_and_clamp() {
        assert_eq!(millis(Duration::from_nanos(1)), "1");
        assert_eq!(millis(Duration::from_micros(1500)), "2");
        assert_eq!(millis(Duration::MAX), i32::MAX.to_string());
        assert_eq!(millis(Duration::ZERO), "1");
    }

    #[test]
    fn bounds_keep_both_limits() {
        let bounds = LockBounds::new(Duration::from_millis(100), Duration::from_secs(5));
        assert_eq!(bounds.lock_wait(), "100");
        assert_eq!(bounds.idle(), "5000");
    }

    #[test]
    fn new_limits_keep_the_report() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let report = LockReport::new(move |wait| sink.lock().unwrap().push(wait));
        let bounds = LockBounds::default()
            .with_report(report)
            .with_limits(Duration::from_millis(100), Duration::from_secs(5));
        assert_eq!(bounds.lock_wait(), "100");
        assert_eq!(bounds.idle(), "5000");
        assert!(bounds.report().is_some());
        let wait = LockWait {
            waited: Duration::from_millis(3),
            granted: true,
        };
        bounds.report_wait(wait);
        assert_eq!(*seen.lock().unwrap(), vec![wait]);
        assert!(LockBounds::default().report().is_none());
    }
}
