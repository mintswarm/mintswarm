//! [`LimitedClient`], the pooled connection of a [`LockedTx`](super::LockedTx) or a
//! [`Snapshot`](super::Snapshot), which waits only so long for each of the server's answers.
//!
//! The server enforces the lock wait and the idle limit, so a server that has gone silent
//! enforces neither. The client therefore keeps an [`AnswerLimit`] itself, for each call. Once an
//! answer is missing the client is silent: it sends nothing more, and every later call fails at
//! once, so no caller's mistake costs a second wait or sends a late `COMMIT`. Its connection has a
//! request in flight, so its owner takes it out of the pool with [`LimitedClient::close`].
//!
//! The pooled connection is private to this module, so no statement of either transaction can go
//! round the limit.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use deadpool_postgres::Object;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Row, Statement, ToStatement};

use super::sql;
use crate::migrations::commit_rolled_back;

/// The database gave no answer to what a transaction sent, whose connection is closed.
#[derive(Debug, thiserror::Error)]
pub enum Unanswered {
    /// A statement or a rollback got no answer within this limit. Nothing was committed.
    #[error("the database did not answer within {0:?}")]
    Statement(Duration),
    /// A commit got no answer, because the limit ran out or, with the error, because the
    /// connection failed. It may have happened.
    #[error("the database did not answer the commit, which may have happened")]
    Commit(#[source] Option<tokio_postgres::Error>),
}

impl Unanswered {
    /// Whether the transaction may have been committed all the same.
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

/// A pooled connection that waits for each answer no longer than its [`AnswerLimit`].
pub(crate) struct LimitedClient {
    /// Always `Some` until [`LimitedClient::close`].
    object: Option<Object>,
    /// `None` for no limit.
    limit: Option<AnswerLimit>,
    /// Set once an answer is missing; nothing is sent from then on.
    silent: AtomicBool,
}

impl LimitedClient {
    /// `object`, waiting at most `limit` for each answer.
    pub(crate) fn new(object: Object, limit: AnswerLimit) -> Self {
        Self {
            object: Some(object),
            limit: Some(limit),
            silent: AtomicBool::new(false),
        }
    }

    /// `object` with no limit, for the watch log's own transactions until #2125 limits them.
    pub(crate) fn unlimited(object: Object) -> Self {
        Self {
            object: Some(object),
            limit: None,
            silent: AtomicBool::new(false),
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

    /// The answer of `call`, or [`Unanswered::Statement`] once it is overdue. A silent client
    /// never polls `call`, so it sends nothing.
    async fn answer<T>(
        &self,
        call: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, StatementError> {
        let Some(limit) = &self.limit else {
            return Ok(call.await?);
        };
        if self.silent.load(Ordering::Relaxed) {
            return Err(Unanswered::Statement(limit.duration()).into());
        }
        // Made before `call` sends anything.
        let overdue = limit.overdue();
        tokio::select! {
            biased;
            answer = call => Ok(answer?),
            () = overdue => {
                self.silent.store(true, Ordering::Relaxed);
                Err(Unanswered::Statement(limit.duration()).into())
            }
        }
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
    /// back, which is the server's error, or the client was silent already: then no commit was
    /// sent, which is [`Unanswered::Statement`].
    pub(crate) async fn commit(&self) -> Result<(), StatementError> {
        let was_silent = self.silent.load(Ordering::Relaxed);
        match self.batch_execute(sql::COMMIT).await {
            Err(StatementError::Unanswered(_)) if !was_silent => {
                Err(Unanswered::Commit(None).into())
            }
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
