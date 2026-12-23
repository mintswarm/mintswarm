//! [`LimitedClient`], a connection that waits only so long for each of the server's answers: that
//! of a [`LockedTx`](crate::queue::LockedTx), a [`Snapshot`](crate::queue::Snapshot), a
//! [`LimitedTx`] or a single statement of a store.
//!
//! The server enforces the lock wait and the idle limit, so a server that has gone silent
//! enforces neither. The client therefore keeps an [`AnswerLimit`] itself, for each call. Once an
//! answer is missing the client is lost: it sends nothing more, and every later call fails at
//! once, so no caller's mistake costs a second wait or sends a late `COMMIT`.
//!
//! Its connection is pooled or owned:
//!
//! - **Pooled.** A connection of a pool, given to [`LimitedClient::new`]. A lost one has a request
//!   in flight, so the client closes it by itself: when it is dropped lost, it takes the
//!   connection out of the pool instead of returning it.
//! - **Owned.** A dedicated connection that [`LimitedClient::connect`] makes, limited as a whole:
//!   a connect whose startup exchange takes longer than its limit gives up and closes the socket.
//!   A task drives the connection, and it would go on waiting for an outstanding answer after the
//!   client is gone, so closing a lost owned client aborts that task, which closes the socket. A
//!   client dropped at rest ends its task by itself, and [`LimitedClient::finish`] waits for that.
//!
//! A call whose future is dropped while it waits for its answer leaves the client lost too, so a
//! caller that gives up a call, the executor's renewal for one, never keeps or returns a
//! connection with a statement still running, whoever the caller is. An owner that ends an open
//! transaction closes the connection itself with [`LimitedClient::close`].
//!
//! A write sent outside a transaction commits by itself, so [`LimitedClient::autocommit`] reads a
//! missing answer, or a connection that failed, as a commit that may have happened.
//!
//! The connection is private to this module, so no statement of a transaction or a single
//! statement can go round the limit. The one exception is
//! [`LimitedClient::batch_execute_unlimited`], for a migration file's statements, which may
//! rightly run for minutes.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use deadpool_postgres::Object;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Config, NoTls, Row, Statement, ToStatement};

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
    /// A statement, a rollback or a connect got no answer within this limit. Nothing it sent was
    /// committed.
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
    pub(crate) fn overdue(&self) -> impl Future<Output = ()> + Send + use<> {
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

/// The connection of a [`LimitedClient`].
enum Connection {
    /// A connection of a pool.
    Pooled(Object),
    /// A dedicated connection, and the task that drives it.
    Owned {
        client: Client,
        task: JoinHandle<()>,
    },
}

impl Connection {
    fn client(&self) -> &Client {
        match self {
            Self::Pooled(object) => object,
            Self::Owned { client, .. } => client,
        }
    }
}

/// A connection that waits for each answer no longer than its [`AnswerLimit`], and that closes
/// its connection when it is dropped lost.
pub(crate) struct LimitedClient {
    /// Always `Some` until [`LimitedClient::close`].
    connection: Option<Connection>,
    limit: AnswerLimit,
    /// Set once a request is in flight with no answer: its answer was overdue, or its call was
    /// dropped while it waited. Set by [`LimitedClient::close`] too. The client sends nothing from
    /// then on.
    lost: AtomicBool,
    /// For an owned connection, resolves once its connection has ended, until it is taken.
    closed: Option<oneshot::Receiver<()>>,
}

impl Drop for LimitedClient {
    /// Closes a lost connection, which has a request in flight.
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
            connection: Some(Connection::Pooled(object)),
            limit,
            lost: AtomicBool::new(false),
            closed: None,
        }
    }

    /// A dedicated connection to the database of `config`, without TLS, waiting at most `limit`
    /// for each answer. The connect, its startup exchange included, gives up with
    /// [`Unanswered::Statement`] after `connect`, which closes its socket.
    pub(crate) async fn connect(
        config: &Config,
        connect: Duration,
        limit: AnswerLimit,
    ) -> Result<Self, StatementError> {
        let overdue = limit.clone().at(connect).overdue();
        let (client, connection) = tokio::select! {
            biased;
            connected = config.connect(NoTls) => connected?,
            () = overdue => return Err(Unanswered::Statement(connect).into()),
        };
        let (closed_tx, closed) = oneshot::channel();
        let task = tokio::spawn(async move {
            // The connection's error reaches the caller through the client's next call; its end
            // is what matters here.
            let _ = connection.await;
            let _ = closed_tx.send(());
        });
        Ok(Self {
            connection: Some(Connection::Owned { client, task }),
            limit,
            lost: AtomicBool::new(false),
            closed: Some(closed),
        })
    }

    /// For an owned connection, the first time: resolves once the connection has ended, or its
    /// task was aborted.
    pub(crate) fn take_closed(&mut self) -> Option<oneshot::Receiver<()>> {
        self.closed.take()
    }

    /// Waits at most `limit` for each answer of the later calls.
    pub(crate) fn limit_to(&mut self, limit: AnswerLimit) {
        self.limit = limit;
    }

    /// Whether an answer went missing, or the client was closed: it sends nothing more.
    pub(crate) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// The connection, or [`Unanswered::Statement`] for a lost or closed client.
    fn client(&self) -> Result<&Client, StatementError> {
        match &self.connection {
            Some(connection) if !self.is_lost() => Ok(connection.client()),
            _ => Err(Unanswered::Statement(self.limit.duration()).into()),
        }
    }

    /// The connection itself, for a test's own statements in the transaction.
    #[cfg(all(test, feature = "pg-tests"))]
    pub(crate) fn raw(&self) -> &Client {
        self.connection
            .as_ref()
            .expect("the connection is taken only by close")
            .client()
    }

    /// The answer of `call`, or [`Unanswered::Statement`] once it is overdue. A lost client
    /// never polls `call`, so it sends nothing. A call dropped before its answer leaves the
    /// client lost.
    async fn answer<T>(
        &self,
        call: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, StatementError> {
        if self.is_lost() {
            return Err(Unanswered::Statement(self.limit.duration()).into());
        }
        // Made before `call` sends anything.
        let overdue = self.limit.overdue();
        let mut in_flight = InFlight {
            lost: &self.lost,
            armed: true,
        };
        let answered = tokio::select! {
            biased;
            answer = call => answer.map_err(StatementError::from),
            () = overdue => {
                self.lost.store(true, Ordering::Relaxed);
                Err(Unanswered::Statement(self.limit.duration()).into())
            }
        };
        in_flight.armed = false;
        answered
    }

    /// Prepares `text`: from the pool's statement cache on a pooled connection, and every time
    /// on an owned one, which has no cache.
    pub(crate) async fn prepare_cached(&self, text: &str) -> Result<Statement, StatementError> {
        match self.connection.as_ref() {
            Some(Connection::Pooled(object)) if !self.is_lost() => {
                self.answer(object.prepare_cached(text)).await
            }
            _ => self.answer(self.client()?.prepare(text)).await,
        }
    }

    pub(crate) async fn batch_execute(&self, text: &str) -> Result<(), StatementError> {
        self.answer(self.client()?.batch_execute(text)).await
    }

    /// Sends `text` and waits for its answer with no limit. Only for a migration file's
    /// statements, which may rightly run for minutes: whoever runs them ends the wait, by
    /// dropping the call. A call dropped while it waits leaves the client lost, as any call does.
    pub(crate) async fn batch_execute_unlimited(&self, text: &str) -> Result<(), StatementError> {
        let client = self.client()?;
        let mut in_flight = InFlight {
            lost: &self.lost,
            armed: true,
        };
        let answered = client.batch_execute(text).await;
        in_flight.armed = false;
        Ok(answered?)
    }

    pub(crate) async fn execute<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, StatementError> {
        self.answer(self.client()?.execute(statement, params)).await
    }

    pub(crate) async fn query<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, StatementError> {
        self.answer(self.client()?.query(statement, params)).await
    }

    pub(crate) async fn query_one<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, StatementError> {
        self.answer(self.client()?.query_one(statement, params))
            .await
    }

    pub(crate) async fn query_opt<S: ?Sized + ToStatement + Sync>(
        &self,
        statement: &S,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, StatementError> {
        self.answer(self.client()?.query_opt(statement, params))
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
        let was_lost = self.is_lost();
        match call.await {
            Err(StatementError::Unanswered(_)) if !was_lost => Err(Unanswered::Commit(None).into()),
            Err(StatementError::Postgres(error)) if !self.rolled_back(&error) => {
                Err(Unanswered::Commit(Some(error)).into())
            }
            ended => ended,
        }
    }

    /// Whether `error` is the server's answer that it rolled back.
    fn rolled_back(&self, error: &tokio_postgres::Error) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|connection| commit_rolled_back(connection.client(), error))
    }

    /// Closes the connection for good and leaves the client lost: a pooled connection is taken
    /// out of the pool, which gets its permit back, and an owned one is dropped with its task
    /// aborted. The server rolls back what is open and releases its locks. Every later call fails
    /// at once with [`Unanswered::Statement`].
    pub(crate) fn close(&mut self) {
        *self.lost.get_mut() = true;
        match self.connection.take() {
            Some(Connection::Pooled(object)) => drop(Object::take(object)),
            Some(Connection::Owned { client, task }) => {
                drop(client);
                task.abort();
            }
            None => {}
        }
    }

    /// Ends the client. A lost one is closed at once. Otherwise the connection is dropped at rest,
    /// and for an owned one the task that drives it is waited for, at most the answer limit, and
    /// then aborted.
    pub(crate) async fn finish(mut self) {
        if self.is_lost() {
            self.close();
            return;
        }
        if let Some(Connection::Owned { client, mut task }) = self.connection.take() {
            drop(client);
            if tokio::time::timeout(self.limit.duration(), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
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
