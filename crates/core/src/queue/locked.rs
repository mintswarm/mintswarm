//! [`LockedTx`], the one locked transaction every store under [`JOB_QUEUE_LOCK_KEY`] writes in,
//! and [`Snapshot`], the one read-only snapshot each of their lock-free reads runs in: the job
//! queue's, the work-item DAG's and the ticket drafts'. The SQL texts of the transactions
//! themselves are in `sql.rs`.
//!
//! A transaction owns its pooled connection and sends `BEGIN`, `COMMIT` and `ROLLBACK` itself.
//! [`LockedTx::begin`] sends `BEGIN`, the local lock wait and idle limit, the lock as the first
//! statement that reads or writes, and the clock reading; holding a `LockedTx` therefore
//! proves the lock was taken. [`LockedTx::commit`] and a successful [`LockedTx::finish`] append
//! the job-log rows of the transaction's interaction changes and send `NOTIFY msw_jobs` and
//! `COMMIT`; [`LockedTx::commit_quiet`], for a take that granted nothing, sends `COMMIT` alone.
//!
//! The operations report each interaction they open, end, leave with no blocker or replace the
//! content of ([`LockedTx::interaction_opened`] and its siblings). The transaction keeps them in
//! memory and appends their rows only once it has succeeded, so the job log's head row is the last
//! lock it takes, however many operations a caller composes, and a transaction without such a
//! change never takes it.
//!
//! Both transactions send everything through a [`LimitedClient`], which waits for each answer no
//! longer than the answer limit of their [`LockBounds`]: the lock wait and
//! [`ANSWER_MARGIN`](super::ANSWER_MARGIN). A missing answer is [`TxError::Unanswered`], after
//! which nothing more is sent. A commit with no answer may have happened, and its error says so
//! ([`Unanswered::Commit`]).
//!
//! An error that leaves the session healthy rolls back and returns the connection to the pool;
//! a transport error, a missing answer, a failed `ROLLBACK` or a transaction dropped while open
//! takes the connection out of the pool and closes it, so the server rolls back and releases the
//! lock.
//!
//! A [`Snapshot`] is one `REPEATABLE READ READ ONLY` transaction on a pooled connection, taking
//! no lock, so every statement of a lock-free read sees one committed state. It ends with
//! `ROLLBACK`; when that fails, or the read's error leaves the session unhealthy, or the
//! snapshot is dropped while open, the connection is taken out of the pool and closed, so no
//! transaction is left open on a pooled connection.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::ids::JobId;
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::ToSql;

use super::rows::job_id;
use super::{JOB_QUEUE_LOCK_KEY, LOCK_IDLE_DEFAULT, LOCK_WAIT_DEFAULT, LONG_ANSWER_LIMIT, sql};
use crate::job_log::append_interactions_in;
use crate::limited::{
    AnswerLimit, LimitedClient, StatementError, TxLimits, Unanswered, answer_limit, millis,
    whole_millis,
};

/// The job-log row kind of an interaction that opened.
pub(crate) const INTERACTION_OPENED: &str = "interaction_opened";

/// The job-log row kind of an open interaction that lost its last blocker.
pub(crate) const INTERACTION_UNBLOCKED: &str = "interaction_unblocked";

/// The job-log row kind of an interaction that ended.
pub(crate) const INTERACTION_ENDED: &str = "interaction_ended";

/// The job-log row kind of an open interaction whose content was replaced, such as a notice raised
/// again with other content.
pub(crate) const INTERACTION_CHANGED: &str = "interaction_changed";

/// Why a statement of a [`LockedTx`] failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TxError {
    /// No connection could be taken from the pool.
    #[error("no connection to the database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed.
    #[error("the database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The wait for the queue's lock, or for the job log's head row, ran out (SQLSTATE `55P03`);
    /// the call can be retried.
    #[error("the job queue's lock was not granted in time")]
    Lock(#[source] tokio_postgres::Error),
    /// The database did not answer; a commit may have happened.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// No `item_seq` can be made for the transaction's job-log rows.
    #[error("cannot append to the job log: {0}")]
    LogId(String),
}

impl TxError {
    /// Whether the session is still healthy after this error, so a rollback can return the
    /// connection to the pool.
    pub(crate) fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) | Self::Lock(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            Self::LogId(_) => true,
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

impl From<StatementError> for TxError {
    /// [`TxError::Lock`] for a lock wait that ran out.
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error)
                if error.code() == Some(&SqlState::LOCK_NOT_AVAILABLE) =>
            {
                Self::Lock(error)
            }
            StatementError::Postgres(error) => Self::Postgres(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// A statement's error, or a Postgres error, as a [`TxError`]: [`TxError::Lock`] for a lock wait
/// that ran out.
pub(crate) fn pg(error: impl Into<StatementError>) -> TxError {
    error.into().into()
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

/// A locked transaction's lock wait and idle limit, as the settings' text, the report its lock
/// wait goes to, and how long it, or a snapshot, waits for each answer. Every limit the queue
/// sets on a call comes from here: the statement limit, the longer limit of
/// [`LONG_ANSWER_LIMIT`] and the limits of a [`LimitedTx`](crate::limited::LimitedTx).
#[derive(Clone, Debug)]
pub(crate) struct LockBounds {
    lock_wait: String,
    /// The lock wait as the server applies it.
    lock_wait_applied: Duration,
    idle: String,
    answer: AnswerLimit,
    /// The longer limit, never below `answer`.
    long: AnswerLimit,
    report: Option<LockReport>,
}

impl Default for LockBounds {
    fn default() -> Self {
        Self::new(LOCK_WAIT_DEFAULT, LOCK_IDLE_DEFAULT)
    }
}

impl LockBounds {
    /// A lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to whole
    /// milliseconds, at least 1 and at most `i32::MAX`, with no report. The answer limit is that
    /// lock wait and [`ANSWER_MARGIN`](super::ANSWER_MARGIN), and the longer limit
    /// [`LONG_ANSWER_LIMIT`], or the answer limit when that is longer.
    pub(crate) fn new(lock_wait: Duration, idle: Duration) -> Self {
        let answer = answer_limit(lock_wait);
        Self {
            lock_wait: millis(lock_wait),
            lock_wait_applied: Duration::from_millis(whole_millis(lock_wait).into()),
            idle: millis(idle),
            answer: AnswerLimit::new(answer),
            long: AnswerLimit::new(LONG_ANSWER_LIMIT.max(answer)),
            report: None,
        }
    }

    /// These bounds with a lock wait of `lock_wait` and an idle limit of `idle`, rounded as
    /// [`LockBounds::new`] rounds them, with the answer limits that follow, keeping the report.
    #[must_use]
    pub(crate) fn with_limits(self, lock_wait: Duration, idle: Duration) -> Self {
        let answer = answer_limit(lock_wait);
        Self {
            report: self.report,
            answer: self.answer.at(answer),
            long: self.long.at(LONG_ANSWER_LIMIT.max(answer)),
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

    /// These bounds with `margin` in place of [`ANSWER_MARGIN`](super::ANSWER_MARGIN), and a
    /// longer limit raised to the new answer limit when it is below it.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_answer_margin(self, margin: Duration) -> Self {
        let limit = self.answer.duration() - super::ANSWER_MARGIN + margin;
        let long = self.long.duration().max(limit);
        Self {
            answer: self.answer.at(limit),
            long: self.long.at(long),
            ..self
        }
    }

    /// These bounds with a longer limit of `long`, or the answer limit when that is longer.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_long_answer_limit(self, long: Duration) -> Self {
        let long = long.max(self.answer.duration());
        Self {
            long: self.long.at(long),
            ..self
        }
    }

    /// These bounds, where `silence` also ends the waits in flight when it is given, under every
    /// limit.
    #[cfg(all(test, feature = "pg-tests"))]
    #[must_use]
    pub(crate) fn with_silence(self, silence: Arc<tokio::sync::Notify>) -> Self {
        Self {
            answer: self.answer.with_silence(Arc::clone(&silence)),
            long: self.long.with_silence(silence),
            ..self
        }
    }

    /// The limit of a single statement: the answer limit.
    pub(crate) fn statement_limit(&self) -> AnswerLimit {
        self.answer.clone()
    }

    /// The limit of a statement whose work grows with the data: the longer limit.
    pub(crate) fn long_limit(&self) -> AnswerLimit {
        self.long.clone()
    }

    /// The limits of a [`LimitedTx`](crate::limited::LimitedTx): this lock wait, and the longer limit when `long` is true,
    /// the answer limit otherwise.
    pub(crate) fn tx_limits(&self, long: bool) -> TxLimits {
        let limit = if long { &self.long } else { &self.answer };
        TxLimits::new(self.lock_wait_applied, limit.clone())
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

/// The interaction changes of one transaction, as its operations report them.
#[derive(Debug, Default)]
struct InteractionChanges {
    /// The jobs of the interactions that opened or ended, with the row kind, in order.
    written: Vec<(i64, &'static str)>,
    /// The jobs of the interactions that a deleted job or edge left with no blocker.
    freed: BTreeSet<i64>,
}

/// A READ COMMITTED transaction holding [`JOB_QUEUE_LOCK_KEY`], owning its pooled connection.
pub(crate) struct LockedTx {
    client: LimitedClient,
    /// Set from before `BEGIN` is sent until `COMMIT` or `ROLLBACK` succeeds.
    open: bool,
    /// What [`LockedTx::finish`] appends to the job log; never locked across an `await`.
    changes: Mutex<InteractionChanges>,
}

impl Drop for LockedTx {
    fn drop(&mut self) {
        if self.open {
            self.client.close();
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
            client: LimitedClient::new(object, bounds.answer.clone()),
            open: true,
            changes: Mutex::default(),
        };
        let prologue = async {
            tx.batch(sql::BEGIN).await?;
            tx.execute(sql::SETTINGS, &[&bounds.lock_wait(), &bounds.idle()])
                .await?;
            // Prepared before the timer starts, so the wait counts no prepare round trip.
            let lock = tx.client.prepare_cached(sql::LOCK).await.map_err(pg)?;
            let asked = Instant::now();
            let locked = tx
                .client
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

    /// The transaction's connection, for statements that map their own errors. A statement
    /// sent on it runs inside the transaction, under the lock.
    pub(crate) fn client(&self) -> &LimitedClient {
        &self.client
    }

    pub(crate) async fn batch(&self, text: &str) -> Result<(), TxError> {
        self.client.batch_execute(text).await.map_err(pg)
    }

    pub(crate) async fn execute(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, TxError> {
        let statement = self.client.prepare_cached(text).await.map_err(pg)?;
        self.client.execute(&statement, params).await.map_err(pg)
    }

    pub(crate) async fn query(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, TxError> {
        let statement = self.client.prepare_cached(text).await.map_err(pg)?;
        self.client.query(&statement, params).await.map_err(pg)
    }

    pub(crate) async fn query_one(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, TxError> {
        let statement = self.client.prepare_cached(text).await.map_err(pg)?;
        self.client.query_one(&statement, params).await.map_err(pg)
    }

    pub(crate) async fn query_opt(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, TxError> {
        let statement = self.client.prepare_cached(text).await.map_err(pg)?;
        self.client.query_opt(&statement, params).await.map_err(pg)
    }

    /// Runs `change` on the kept interaction changes.
    fn with_changes<T>(&self, change: impl FnOnce(&mut InteractionChanges) -> T) -> T {
        change(&mut self.changes.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Reports that the interaction of job `key`, which has a record, opened in this transaction.
    pub(super) fn interaction_opened(&self, key: i64) {
        self.with_changes(|changes| changes.written.push((key, INTERACTION_OPENED)));
    }

    /// Reports that the interaction of job `key` ended in this transaction.
    pub(super) fn interaction_ended(&self, key: i64) {
        self.with_changes(|changes| changes.written.push((key, INTERACTION_ENDED)));
    }

    /// Reports that the content of the open interaction of job `key` was replaced in this
    /// transaction.
    pub(super) fn interaction_changed(&self, key: i64) {
        self.with_changes(|changes| changes.written.push((key, INTERACTION_CHANGED)));
    }

    /// Reports that the interactions of the jobs `keys`, which have records, were left with no
    /// blocker. Whether one gets a row is decided by how it stands when the transaction finishes.
    pub(super) fn interactions_freed(&self, keys: impl IntoIterator<Item = i64>) {
        self.with_changes(|changes| changes.freed.extend(keys));
    }

    /// The interactions this transaction made answerable so far, by their jobs in order, each
    /// blocked by nothing now, without taking the kept changes: first those it freed and did not
    /// open or end, then those it opened and did not end. It sends no statement when there are
    /// neither.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(dead_code, reason = "only the tests call the writer until #1253 lands")
    )]
    pub(crate) async fn answerable_now(&self) -> Result<(Vec<JobId>, Vec<JobId>), TxError> {
        let (freed, opened) = self.with_changes(|changes| {
            let ended: BTreeSet<i64> = changes
                .written
                .iter()
                .filter(|(_, kind)| *kind == INTERACTION_ENDED)
                .map(|(key, _)| *key)
                .collect();
            let opened: BTreeSet<i64> = changes
                .written
                .iter()
                .filter(|(key, kind)| *kind == INTERACTION_OPENED && !ended.contains(key))
                .map(|(key, _)| *key)
                .collect();
            let freed: BTreeSet<i64> = changes
                .freed
                .iter()
                .filter(|key| {
                    !changes.written.iter().any(|(written, kind)| {
                        written == *key && matches!(*kind, INTERACTION_OPENED | INTERACTION_ENDED)
                    })
                })
                .copied()
                .collect();
            (freed, opened)
        });
        if freed.is_empty() && opened.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let keys: Vec<i64> = freed.union(&opened).copied().collect();
        let (mut unblocked_freed, mut unblocked_opened) = (Vec::new(), Vec::new());
        for row in self.query(sql::UNBLOCKED, &[&keys]).await? {
            let key: i64 = row.try_get(0).map_err(pg)?;
            if freed.contains(&key) {
                unblocked_freed.push(job_id(key));
            } else {
                unblocked_opened.push(job_id(key));
            }
        }
        Ok((unblocked_freed, unblocked_opened))
    }

    /// Appends the job-log rows of the transaction's interaction changes: one for each that opened,
    /// ended or had its content replaced, in the order they did, then one, in order of job, for
    /// each freed interaction that neither opened nor ended here, still exists and is still blocked by nothing. Locks the job log's head
    /// row when there is a row to append, and no statement follows but the notification and the
    /// commit.
    async fn log_changes(&self) -> Result<(), TxError> {
        let InteractionChanges { written, mut freed } = self.with_changes(std::mem::take);
        for (key, kind) in &written {
            if matches!(*kind, INTERACTION_OPENED | INTERACTION_ENDED) {
                freed.remove(key);
            }
        }
        let mut rows = written;
        if !freed.is_empty() {
            let freed: Vec<i64> = freed.into_iter().collect();
            for row in self.query(sql::UNBLOCKED, &[&freed]).await? {
                let key = row.try_get(0).map_err(pg)?;
                rows.push((key, INTERACTION_UNBLOCKED));
            }
        }
        append_interactions_in(&self.client, &rows).await
    }

    /// Appends the job-log rows of the transaction's interaction changes, wakes every listener
    /// once the transaction commits, and commits. A failure rolls back when the session stays
    /// healthy, and otherwise leaves the transaction open, so the drop takes the connection out
    /// of the pool.
    pub(crate) async fn commit(self) -> Result<(), TxError> {
        self.finish(Ok(())).await
    }

    /// Commits without waking any listener, for a transaction that changed nothing a listener
    /// acts on, and so no interaction. A failed commit leaves the transaction open, so the drop
    /// takes the connection out of the pool.
    pub(crate) async fn commit_quiet(mut self) -> Result<(), TxError> {
        debug_assert!(
            self.with_changes(|changes| changes.written.is_empty() && changes.freed.is_empty()),
            "a quiet commit loses the job-log rows of its interaction changes"
        );
        self.send_commit().await
    }

    /// Sends `COMMIT`. A commit that fails or has no answer leaves the transaction open, so the
    /// drop takes the connection out of the pool; with no answer the error is
    /// [`Unanswered::Commit`], since it may have happened.
    async fn send_commit(&mut self) -> Result<(), TxError> {
        self.client.commit().await?;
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

    /// What a successful transaction sends before its commit.
    async fn log_and_notify(&self) -> Result<(), TxError> {
        self.log_changes().await?;
        self.batch(sql::NOTIFY).await
    }

    /// Ends the transaction after `result`. On success it appends the job-log rows of the
    /// interaction changes, with the job log's head row as the transaction's last lock, notifies
    /// and commits. On an error, or when the append or the notification fails, it rolls back if
    /// the session stays healthy. Any other error, or a failed commit or rollback, leaves it open,
    /// so the drop takes the connection out of the pool. A commit with no answer is
    /// [`TxError::Unanswered`], since it may have happened.
    ///
    /// The wait for the head row has the transaction's lock wait, and one that runs out is
    /// [`TxError::Lock`], as for the queue's lock.
    pub(crate) async fn finish<T, E: TxFailure>(mut self, result: Result<T, E>) -> Result<T, E> {
        let error = match result {
            Ok(value) => match self.log_and_notify().await {
                Ok(()) => {
                    self.send_commit().await?;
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
    client: LimitedClient,
    /// Set from before `BEGIN` is sent until `ROLLBACK` succeeds.
    open: bool,
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        if self.open {
            self.client.close();
        }
    }
}

impl Snapshot {
    /// Begins a snapshot on a connection from `pool`, under the answer limit of `bounds`. A failed
    /// `BEGIN` ends it as [`Snapshot::end`] does.
    pub(crate) async fn begin(pool: &Pool, bounds: &LockBounds) -> Result<Self, TxError> {
        let object = pool.get().await.map_err(TxError::Pool)?;
        let snapshot = Self {
            client: LimitedClient::new(object, bounds.answer.clone()),
            open: true,
        };
        match snapshot.client.batch_execute(sql::SNAPSHOT_BEGIN).await {
            Ok(()) => Ok(snapshot),
            Err(error) => snapshot.end(Err(pg(error))).await,
        }
    }

    /// The snapshot's connection; a statement sent on it reads the snapshot.
    pub(crate) fn client(&self) -> &LimitedClient {
        &self.client
    }

    /// Ends the snapshot after `result`. A failed rollback, or an error that leaves the
    /// session unhealthy, leaves it open, so the drop takes the connection out of the pool.
    pub(crate) async fn end<T, E: TxFailure>(mut self, result: Result<T, E>) -> Result<T, E> {
        if result.as_ref().err().is_none_or(E::keeps_session) {
            match self.client.batch_execute(sql::ROLLBACK).await {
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

    use super::{
        AnswerLimit, LOCK_IDLE_DEFAULT, LOCK_WAIT_DEFAULT, LONG_ANSWER_LIMIT, LockBounds,
        LockReport, LockWait, TxError, Unanswered,
    };

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn bounds_keep_both_limits() {
        let bounds = LockBounds::new(Duration::from_millis(100), Duration::from_secs(5));
        assert_eq!(bounds.lock_wait(), "100");
        assert_eq!(bounds.idle(), "5000");
    }

    #[test]
    fn the_answer_limit_is_the_lock_wait_and_a_margin() {
        let limit = |bounds: &LockBounds| AnswerLimit::duration(&bounds.answer);
        assert_eq!(limit(&LockBounds::default()), Duration::from_secs(30));
        for wait in [
            Duration::ZERO,
            Duration::from_micros(1500),
            LOCK_WAIT_DEFAULT,
            Duration::from_secs(600),
            Duration::MAX,
        ] {
            let bounds = LockBounds::default().with_limits(wait, Duration::from_secs(5));
            let applied = Duration::from_millis(bounds.lock_wait().parse().unwrap());
            assert_eq!(limit(&bounds), applied + Duration::from_secs(20));
        }
    }

    #[test]
    fn the_statement_and_long_limits_follow_the_lock_wait() {
        let bounds = LockBounds::default();
        assert_eq!(bounds.statement_limit().duration(), Duration::from_secs(30));
        assert_eq!(bounds.long_limit().duration(), Duration::from_secs(300));
        assert_eq!(LONG_ANSWER_LIMIT, Duration::from_secs(300));
        for wait in [
            Duration::ZERO,
            Duration::from_micros(1500),
            LOCK_WAIT_DEFAULT,
            Duration::from_secs(600),
            Duration::MAX,
        ] {
            let bounds = LockBounds::default().with_limits(wait, Duration::from_secs(5));
            let statement = bounds.statement_limit().duration();
            let long = bounds.long_limit().duration();
            assert!(long >= statement, "{wait:?}");
            assert!(long >= LONG_ANSWER_LIMIT, "{wait:?}");
        }
    }

    #[test]
    fn a_shorter_margin_and_long_limit_reach_every_limit() {
        let short = LockBounds::new(MS(100), LOCK_IDLE_DEFAULT).with_answer_margin(MS(200));
        assert_eq!(short.statement_limit().duration(), MS(300));
        assert_eq!(short.long_limit().duration(), LONG_ANSWER_LIMIT);
        let limits = short.tx_limits(false);
        assert_eq!(limits.lock_wait(), MS(100));
        assert_eq!(limits.answer(), MS(300));
        let short = short.with_long_answer_limit(Duration::from_secs(1));
        assert_eq!(short.statement_limit().duration(), MS(300));
        assert_eq!(short.long_limit().duration(), Duration::from_secs(1));
        let limits = short.tx_limits(true);
        assert_eq!(limits.lock_wait(), MS(100));
        assert_eq!(limits.answer(), Duration::from_secs(1));
    }

    #[test]
    fn the_long_limit_is_never_below_the_statement_limit() {
        let bounds = LockBounds::default()
            .with_answer_margin(MS(200))
            .with_long_answer_limit(Duration::from_secs(1));
        assert_eq!(bounds.statement_limit().duration(), MS(10_200));
        assert_eq!(bounds.long_limit().duration(), MS(10_200));
        assert_eq!(bounds.tx_limits(true).answer(), MS(10_200));
    }

    #[test]
    fn the_transaction_limits_stay_above_the_lock_wait() {
        for wait in [
            Duration::ZERO,
            Duration::from_micros(1500),
            LOCK_WAIT_DEFAULT,
            Duration::from_secs(600),
            Duration::MAX,
        ] {
            let bounds = LockBounds::default().with_limits(wait, LOCK_IDLE_DEFAULT);
            let applied = Duration::from_millis(bounds.lock_wait().parse().unwrap());
            let statement = bounds.tx_limits(false);
            assert_eq!(statement.lock_wait(), applied, "{wait:?}");
            assert!(statement.answer() > applied, "{wait:?}");
            let long = bounds.tx_limits(true);
            assert_eq!(long.lock_wait(), applied, "{wait:?}");
            assert!(long.answer() > applied, "{wait:?}");
            assert!(long.answer() >= LONG_ANSWER_LIMIT, "{wait:?}");
        }
    }

    #[test]
    fn a_missing_answer_loses_the_session_and_only_a_commit_may_have_happened() {
        let statement = Unanswered::Statement(Duration::from_secs(30));
        assert!(!statement.may_have_committed());
        assert!(!TxError::Unanswered(statement).keeps_session());
        let commit = Unanswered::Commit(None);
        assert!(commit.may_have_committed());
        let error = TxError::Unanswered(commit);
        assert!(!error.keeps_session());
        assert!(error.to_string().contains("may have happened"), "{error}");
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
