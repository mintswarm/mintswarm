//! [`LimitedClient`], a pooled connection that waits only so long for each of the server's
//! answers: that of a [`LockedTx`](crate::queue::LockedTx), a [`Snapshot`](crate::queue::Snapshot)
//! or a single statement of a store.
//!
//! The server enforces the lock wait and the idle limit, so a server that has gone silent
//! enforces neither. The client therefore keeps an [`AnswerLimit`] itself, for each call. Once an
//! answer is missing the client is lost: it sends nothing more, and every later call fails at
//! once, so no caller's mistake costs a second wait or sends a late `COMMIT`.
//!
//! A lost connection has a request in flight, so the client closes it by itself: when it is
//! dropped lost, it takes the connection out of the pool instead of returning it. A call whose
//! future is dropped while it waits for its answer leaves the client lost too, so a caller that
//! gives up a call, the executor's renewal for one, never returns a connection with a statement
//! still running, whoever the caller is. An owner that ends an open transaction closes the
//! connection itself with [`LimitedClient::close`].
//!
//! A write sent outside a transaction commits by itself, so [`LimitedClient::autocommit`] reads a
//! missing answer, or a connection that failed, as a commit that may have happened.
//!
//! The pooled connection is private to this module, so no statement of a transaction or a single
//! statement can go round the limit.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use deadpool_postgres::Object;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Row, Statement, ToStatement};

use crate::migrations::commit_rolled_back;
use crate::queue::ANSWER_MARGIN;

#[cfg(all(test, feature = "pg-tests"))]
mod client_test;
pub(crate) mod sql;
mod tx;
#[cfg(all(test, feature = "pg-tests"))]
mod tx_test;

pub(crate) use tx::{Ending, LimitedTx, SessionFailure, TxLimits};

/// `duration` in whole milliseconds, rounded up, at least 1 (Postgres reads 0 as no limit) and
/// at most `i32::MAX`, the settings' range, as the settings' text.
pub(crate) fn millis(duration: Duration) -> String {
    whole_millis(duration).to_string()
}

/// `duration` in whole milliseconds, as [`millis`] gives it.
pub(crate) fn whole_millis(duration: Duration) -> u32 {
    let ms = duration.as_nanos().div_ceil(1_000_000);
    u32::try_from(ms)
        .unwrap_or(u32::MAX)
        .clamp(1, i32::MAX as u32)
}

/// How long a call whose lock wait is `lock_wait` waits for each answer: the lock wait as the
/// server applies it and [`ANSWER_MARGIN`], so the server's own lock error always comes first.
pub(crate) fn answer_limit(lock_wait: Duration) -> Duration {
    Duration::from_millis(whole_millis(lock_wait).into()) + ANSWER_MARGIN
}

/// The database gave no answer to what a store sent, whose connection is closed.
#[derive(Debug, thiserror::Error)]
pub enum Unanswered {
    /// A statement or a rollback got no answer within this limit. Nothing it sent was committed.
    #[error("the database did not answer within {0:?}")]
    Statement(Duration),
    /// A commit, or a write that commits by itself outside a transaction, got no answer, because
    /// the limit ran out or, with the error, because the connection failed. It may have happened.
    #[error(
        "the database did not answer a commit or a write that commits by itself, which may have happened"
    )]
    Commit(#[source] Option<tokio_postgres::Error>),
}

impl Unanswered {
    /// Whether what was sent may have been committed all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Commit(_))
    }
}

/// Why a call of a [`LimitedClient`] failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StatementError {
    /// The database refused the statement, or the connection failed.
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    /// The answer is missing.
    #[error(transparent)]
    Unanswered(#[from] Unanswered),
}

/// How long a [`LimitedClient`] waits for one answer.
#[derive(Clone, Debug)]
pub(crate) struct AnswerLimit {
    limit: Duration,
    /// A test relay's signal that it has gone silent, which ends the waits in flight.
    #[cfg(all(test, feature = "pg-tests"))]
    silence: Option<std::sync::Arc<tokio::sync::Notify>>,
}

impl AnswerLimit {
    /// A limit of `limit`.
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            limit,
            #[cfg(all(test, feature = "pg-tests"))]
            silence: None,
        }
    }

    /// The same limit at `limit`.
    #[must_use]
    pub(crate) fn at(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    /// The limit, which `silence` also ends for the waits in flight when it is given.
    #[cfg(all(test, feature = "pg-tests"))]
    #[must_use]
    pub(crate) fn with_silence(self, silence: std::sync::Arc<tokio::sync::Notify>) -> Self {
        Self {
            silence: Some(silence),
            ..self
        }
    }

    /// The limit's length.
    pub(crate) fn duration(&self) -> Duration {
        self.limit
    }

    /// Ends once an answer awaited from this call on is overdue. The wait begins with the call,
    /// not with the first poll.
    fn overdue(&self) -> impl Future<Output = ()> + Send + use<> {
        let limit = tokio::time::sleep(self.limit);
        #[cfg(all(test, feature = "pg-tests"))]
        let silence = self
            .silence
            .clone()
            .map(tokio::sync::Notify::notified_owned);
        async move {
            #[cfg(all(test, feature = "pg-tests"))]
            if let Some(silence) = silence {
                tokio::select! {
                    () = limit => {}
                    () = silence => {}
                }
                return;
            }
            limit.await;
        }
    }
}

/// A pooled connection that waits for each answer no longer than its [`AnswerLimit`], and that
/// closes its connection when it is dropped lost.
pub(crate) struct LimitedClient {
    /// Always `Some` until [`LimitedClient::close`].
    object: Option<Object>,
    /// `None` for no limit.
    limit: Option<AnswerLimit>,
    /// Set once a request is in flight with no answer: its answer was overdue, or its call was
    /// dropped while it waited. A limited client sends nothing from then on.
    lost: AtomicBool,
}

impl Drop for LimitedClient {
    /// Takes a lost connection out of the pool, which has a request in flight.
    fn drop(&mut self) {
        if *self.lost.get_mut() {
            self.close();
        }
    }
}

/// Marks its client lost when it is dropped armed: a call's future dropped while it waits.
struct InFlight<'a> {
    lost: &'a AtomicBool,
    armed: bool,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.lost.store(true, Ordering::Relaxed);
        }
    }
}

impl LimitedClient {
    /// `object`, waiting at most `limit` for each answer.
    pub(crate) fn new(object: Object, limit: AnswerLimit) -> Self {
        Self {
            object: Some(object),
            limit: Some(limit),
            lost: AtomicBool::new(false),
        }
    }

    /// `object` with no limit, for the watch log's own transactions until #2203 limits them. It
    /// still closes its connection when a call is dropped while it waits.
    pub(crate) fn unlimited(object: Object) -> Self {
        Self {
            object: Some(object),
            limit: None,
            lost: AtomicBool::new(false),
        }
    }

    fn object(&self) -> &Object {
        self.object
            .as_ref()
            .expect("the connection is taken only by close, when its owner is dropped")
    }

    /// The connection itself, for a test's own statements in the transaction.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn raw(&self) -> &tokio_postgres::Client {
        self.object()
    }

    /// The answer of `call`, or [`Unanswered::Statement`] once it is overdue. A lost limited
    /// client never polls `call`, so it sends nothing. A call dropped before its answer leaves the
    /// client lost.
    async fn answer<T>(
        &self,
        call: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, StatementError> {
        if let Some(limit) = &self.limit
            && self.lost.load(Ordering::Relaxed)
        {
            return Err(Unanswered::Statement(limit.duration()).into());
        }
        // Made before `call` sends anything.
        let overdue = self.limit.as_ref().map(AnswerLimit::overdue);
        let mut in_flight = InFlight {
            lost: &self.lost,
            armed: true,
        };
        let answered = match (overdue, &self.limit) {
            (Some(overdue), Some(limit)) => tokio::select! {
                biased;
                answer = call => answer.map_err(StatementError::from),
                () = overdue => {
                    self.lost.store(true, Ordering::Relaxed);
                    Err(Unanswered::Statement(limit.duration()).into())
                }
            },
            _ => call.await.map_err(StatementError::from),
        };
        in_flight.armed = false;
        answered
    }

    pub(crate) async fn prepare_cached(&self, text: &str) -> Result<Statement, StatementError> {
        self.answer(self.object().prepare_cached(text)).await
    }

    pub(crate) async fn batch_execute(&self, text: &str) -> Result<(), StatementError> {
        self.answer(self.object().batch_execute(text)).await
    }

    pub(crate) async fn execute<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, StatementError> {
        self.answer(self.object().execute(statement, params)).await
    }

    pub(crate) async fn query<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, StatementError> {
        self.answer(self.object().query(statement, params)).await
    }

    pub(crate) async fn query_one<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, StatementError> {
        self.answer(self.object().query_one(statement, params))
            .await
    }

    pub(crate) async fn query_opt<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, StatementError> {
        self.answer(self.object().query_opt(statement, params))
            .await
    }

    /// Sends `COMMIT`. It is [`Unanswered::Commit`] unless the server answered that it rolled
    /// back, which is the server's error, or the client was lost already: then no commit was
    /// sent, which is [`Unanswered::Statement`].
    pub(crate) async fn commit(&self) -> Result<(), StatementError> {
        self.autocommit(self.batch_execute(sql::COMMIT)).await
    }

    /// The result of `call`, a write sent outside a transaction, which commits by itself. Its
    /// missing answer is [`Unanswered::Commit`], since it may have happened, unless the client
    /// was lost already, so that nothing was sent: that stays [`Unanswered::Statement`]. A
    /// failure that is not the server's answer that it rolled back, a broken connection for one,
    /// is [`Unanswered::Commit`] with the error.
    pub(crate) async fn autocommit<T>(
        &self,
        call: impl Future<Output = Result<T, StatementError>>,
    ) -> Result<T, StatementError> {
        let was_lost = self.lost.load(Ordering::Relaxed);
        match call.await {
            Err(StatementError::Unanswered(_)) if !was_lost => Err(Unanswered::Commit(None).into()),
            Err(StatementError::Postgres(error)) if !commit_rolled_back(self.object(), &error) => {
                Err(Unanswered::Commit(Some(error)).into())
            }
            ended => ended,
        }
    }

    /// Takes the connection out of the pool for good and closes it: the server rolls back what is
    /// open and releases its locks, and the pool gets its permit back. No call may follow.
    pub(crate) fn close(&mut self) {
        if let Some(object) = self.object.take() {
            drop(Object::take(object));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::millis;

    #[test]
    fn bounds_round_up_and_clamp() {
        assert_eq!(millis(Duration::from_nanos(1)), "1");
        assert_eq!(millis(Duration::from_micros(1500)), "2");
        assert_eq!(millis(Duration::MAX), i32::MAX.to_string());
        assert_eq!(millis(Duration::ZERO), "1");
    }
}
