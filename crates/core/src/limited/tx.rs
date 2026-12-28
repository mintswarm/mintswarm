//! [`LimitedTx`], a READ COMMITTED transaction on a [`LimitedClient`], for the stores whose writes
//! do not take the job queue's lock. Its contract, which the stores rely on:
//!
//! - **Lock wait.** [`LimitedTx::begin`] sends `BEGIN` and then a local `lock_timeout` of the
//!   caller's [`TxLimits`], always. A long wait for a row therefore ends with the server's lock
//!   error (SQLSTATE `55P03`), not with a missing answer.
//! - **Answer limit.** Each statement, the commit and the rollback wait for their answer no
//!   longer than the caller's [`AnswerLimit`]: the statement limit, or the longer limit when the
//!   caller asks for it. [`TxLimits::new`] keeps it above the lock wait, whatever is given.
//! - **Dropped while open.** A transaction dropped before its commit or rollback succeeded,
//!   whether a call is waiting or not, takes its connection out of the pool and closes it, so the
//!   server rolls back and releases its row locks.
//! - **Rollback.** [`LimitedTx::rollback`] ends the transaction and returns the connection to the
//!   pool. A caller that ends early with nothing to commit rolls back this way, and so does one
//!   whose error leaves the session healthy. [`LimitedTx::end`] follows this rule in one place:
//!   a store's transaction body gives an [`Ending`] or an error, and `end` commits, rolls back,
//!   or leaves a broken session to the drop.
//! - **Commit.** A commit with no answer is [`Unanswered::Commit`](super::Unanswered::Commit),
//!   since it may have happened.
//! - **Borrowed client.** [`LimitedTx::begin_on`] runs the transaction on a client its caller
//!   keeps, such as the CLA store's own connection, under that client's answer limit. Dropped
//!   while open, it closes that client's connection, and the client's later calls fail at once
//!   with [`Unanswered`](super::Unanswered).

use std::borrow::BorrowMut;
use std::time::Duration;

use deadpool_postgres::Object;
use tokio_postgres::Row;
use tokio_postgres::types::ToSql;

use super::{AnswerLimit, LimitedClient, StatementError, sql, whole_millis};

/// An error of a store on a [`LimitedTx`], which says whether its session can still roll back.
pub(crate) trait SessionFailure {
    /// Whether the connection still answers, so the transaction can roll back and return it to
    /// the pool: false for a missing answer, a failed connection and a pool error.
    fn keeps_session(&self) -> bool;
}

/// How a [`LimitedTx`] whose body succeeded ends, with the body's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ending<T> {
    /// The body wrote what it means to keep: commit.
    Commit(T),
    /// The body wrote nothing to keep, an ordinary refusal or a write that changed nothing: roll
    /// back.
    Rollback(T),
}

/// The lock wait and the answer limit of a [`LimitedTx`], the answer limit above the lock wait.
#[derive(Clone, Debug)]
pub(crate) struct TxLimits {
    /// The lock wait, rounded up to whole milliseconds as the server applies it.
    lock_wait: Duration,
    answer: AnswerLimit,
}

impl TxLimits {
    /// A lock wait of `lock_wait`, rounded up to whole milliseconds, at least 1 and at most
    /// `i32::MAX`, and the answer limit `answer`, raised to at least 1 ms above that lock wait.
    pub(crate) fn new(lock_wait: Duration, answer: AnswerLimit) -> Self {
        let lock_wait = Duration::from_millis(whole_millis(lock_wait).into());
        let least = lock_wait + Duration::from_millis(1);
        let limit = answer.duration().max(least);
        Self {
            lock_wait,
            answer: answer.at(limit),
        }
    }

    /// The lock wait, as the server applies it.
    #[cfg(test)]
    pub(crate) fn lock_wait(&self) -> Duration {
        self.lock_wait
    }

    /// The answer limit's length.
    #[cfg(test)]
    pub(crate) fn answer(&self) -> Duration {
        self.answer.duration()
    }
}

/// A READ COMMITTED transaction on a pooled connection, under the limits of its [`TxLimits`], or
/// on a borrowed client, under that client's answer limit.
pub(crate) struct LimitedTx<C: BorrowMut<LimitedClient> = LimitedClient> {
    client: C,
    /// Set from before `BEGIN` is sent until `COMMIT` or `ROLLBACK` succeeds.
    open: bool,
}

impl<C: BorrowMut<LimitedClient>> Drop for LimitedTx<C> {
    fn drop(&mut self) {
        if self.open {
            self.client.borrow_mut().close();
        }
    }
}

impl LimitedTx {
    /// Begins a transaction on `object`: `BEGIN` and the local lock wait of `limits`. A failure
    /// leaves the transaction open, so its drop closes the connection.
    pub(crate) async fn begin(object: Object, limits: &TxLimits) -> Result<Self, StatementError> {
        Self::open(object, limits, sql::BEGIN).await
    }

    /// Begins a transaction as [`LimitedTx::begin`] does, with `begin` in place of the READ
    /// COMMITTED `BEGIN`, for the tests of a store that refuses any other isolation level.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) async fn begin_with(
        object: Object,
        limits: &TxLimits,
        begin: &str,
    ) -> Result<Self, StatementError> {
        Self::open(object, limits, begin).await
    }

    /// Sends `begin` and the local lock wait of `limits` on `object`.
    async fn open(object: Object, limits: &TxLimits, begin: &str) -> Result<Self, StatementError> {
        let tx = Self {
            client: LimitedClient::new(object, limits.answer.clone()),
            open: true,
        };
        tx.start(begin, limits.lock_wait).await?;
        Ok(tx)
    }
}

impl<'a> LimitedTx<&'a mut LimitedClient> {
    /// Begins a transaction on `client`, which its caller keeps: the READ COMMITTED `BEGIN` and a
    /// local lock wait of `lock_wait`, rounded up to whole milliseconds. Each answer waits the
    /// client's own limit, which the caller keeps above the lock wait. The rules for the commit,
    /// the rollback, [`LimitedTx::end`] and the drop are those of [`LimitedTx::begin`]; a drop
    /// while open closes `client`.
    pub(crate) async fn begin_on(
        client: &'a mut LimitedClient,
        lock_wait: Duration,
    ) -> Result<Self, StatementError> {
        let tx = Self { client, open: true };
        tx.start(sql::BEGIN, lock_wait).await?;
        Ok(tx)
    }
}

impl<C: BorrowMut<LimitedClient>> LimitedTx<C> {
    /// The client the transaction runs on, for a statement helper that takes a client, such as
    /// the watch log's in-transaction append.
    pub(crate) fn client(&self) -> &LimitedClient {
        self.client.borrow()
    }

    /// Sends `begin` and the local lock wait `lock_wait`.
    async fn start(&self, begin: &str, lock_wait: Duration) -> Result<(), StatementError> {
        let client = self.client();
        client.batch_execute(begin).await?;
        let lock_wait = whole_millis(lock_wait).to_string();
        let statement = client.prepare_cached(sql::LOCK_TIMEOUT).await?;
        client.execute(&statement, &[&lock_wait]).await?;
        Ok(())
    }

    pub(crate) async fn query(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, StatementError> {
        let statement = self.client().prepare_cached(text).await?;
        self.client().query(&statement, params).await
    }

    pub(crate) async fn query_opt(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, StatementError> {
        let statement = self.client().prepare_cached(text).await?;
        self.client().query_opt(&statement, params).await
    }

    pub(crate) async fn query_one(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, StatementError> {
        let statement = self.client().prepare_cached(text).await?;
        self.client().query_one(&statement, params).await
    }

    pub(crate) async fn execute(
        &self,
        text: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, StatementError> {
        let statement = self.client().prepare_cached(text).await?;
        self.client().execute(&statement, params).await
    }

    /// Commits. A commit that fails or has no answer leaves the transaction open, so the drop
    /// closes the connection; with no answer the error is
    /// [`Unanswered::Commit`](super::Unanswered::Commit), since it may have happened.
    pub(crate) async fn commit(mut self) -> Result<(), StatementError> {
        self.client().commit().await?;
        self.open = false;
        Ok(())
    }

    /// Rolls back and returns the connection to the pool. A failed rollback leaves the
    /// transaction open, so the drop closes the connection.
    pub(crate) async fn rollback(mut self) -> Result<(), StatementError> {
        self.client().batch_execute(sql::ROLLBACK).await?;
        self.open = false;
        Ok(())
    }

    /// Ends the transaction as its body's `outcome` says: commits on [`Ending::Commit`], rolls
    /// back on [`Ending::Rollback`], and gives the value. After an error it rolls back while the
    /// error keeps the session, ignoring how the rollback ends, and gives the error back; an
    /// error that does not keep it leaves the transaction open, so the drop closes the
    /// connection. A commit or rollback that fails gives its own error.
    pub(crate) async fn end<T, E>(self, outcome: Result<Ending<T>, E>) -> Result<T, E>
    where
        E: SessionFailure + From<StatementError>,
    {
        match outcome {
            Ok(Ending::Commit(value)) => {
                self.commit().await?;
                Ok(value)
            }
            Ok(Ending::Rollback(value)) => {
                self.rollback().await?;
                Ok(value)
            }
            Err(error) => {
                if error.keeps_session() {
                    let _ = self.rollback().await;
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{AnswerLimit, TxLimits};

    #[test]
    fn the_answer_limit_is_always_above_the_lock_wait() {
        for wait in [
            Duration::ZERO,
            Duration::from_micros(1500),
            Duration::from_secs(10),
            Duration::from_secs(600),
            Duration::MAX,
        ] {
            let rounded = TxLimits::new(wait, AnswerLimit::new(Duration::ZERO)).lock_wait();
            for given in [Duration::ZERO, rounded, rounded + Duration::from_secs(30)] {
                let limits = TxLimits::new(wait, AnswerLimit::new(given));
                assert_eq!(limits.lock_wait(), rounded, "{wait:?}");
                assert!(limits.answer() > limits.lock_wait(), "{wait:?} {given:?}");
                assert_eq!(
                    limits.answer(),
                    given.max(rounded + Duration::from_millis(1)),
                    "{wait:?} {given:?}"
                );
            }
        }
    }
}
