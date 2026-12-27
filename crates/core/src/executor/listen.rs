//! The wakeups of the plane's loops: a connection of its own that runs `LISTEN` on one channel.
//! The executor, the assigner and the runner link listen on [`QUEUE_CHANNEL`], which a locking
//! transaction of the queue notifies before it commits (A3 of #753), unless it is a take that
//! granted nothing; the job-log follower listens on the job log's
//! [`CHANNEL`](crate::job_log::CHANNEL); the runner link's directive feeds listen on
//! [`RUNNER_DIRECTIVE_CHANNEL`], which a transaction that issued a runner directive notifies.
//! Polling is the fallback: a lost notification only
//! delays a pass until the next poll.
//!
//! The connect, its startup exchange included, and the `LISTEN` statement each wait for their
//! answer no longer than the queue's answer limit, 30 s; a missing answer closes the connection.
//! The wait for a notification has no limit: silence is normal there, and every loop also polls.
//! The connection is driven here, not by a task of its own, because that is how it reads its
//! notifications, so dropping the call closes it.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio_postgres::{AsyncMessage, Config, NoTls};

use crate::limited::{AnswerLimit, Unanswered, answer_limit};
use crate::queue::LOCK_WAIT_DEFAULT;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// The channel the job queue's locking transactions notify when they commit, all but a take that
/// granted nothing.
pub const QUEUE_CHANNEL: &str = "msw_jobs";

/// The channel a transaction that issued a runner directive notifies, on any commit; the runner
/// link's directive feeds listen on it.
pub const RUNNER_DIRECTIVE_CHANNEL: &str = "msw_directives";

/// Why the notification connection ended.
#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    /// The connect or the `LISTEN` statement failed, or the connection did.
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    /// The connect or the `LISTEN` statement got no answer in time, and the connection is closed.
    #[error(transparent)]
    Unanswered(#[from] Unanswered),
}

/// Listens for `channel`, a plain lower-case identifier, on the database of `config` and wakes
/// `notify` on each notification, and once after each (re)connection, so nothing sent while it
/// was away is missed for longer than a poll. A failed or closed connection, or a connect or
/// `LISTEN` that got no answer within 30 s, is given to `report`, when there is an error, and
/// opened again after `retry`. It never returns; its task is aborted to stop it.
pub async fn listen(
    config: Config,
    channel: &'static str,
    notify: Arc<Notify>,
    retry: Duration,
    report: impl Fn(&ListenError) + Send + 'static,
) {
    let limit = AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT));
    listen_within(config, channel, notify, retry, limit, report).await;
}

/// [`listen`], with the connect and the `LISTEN` statement waiting at most `limit` each.
pub(crate) async fn listen_within(
    config: Config,
    channel: &'static str,
    notify: Arc<Notify>,
    retry: Duration,
    limit: AnswerLimit,
    report: impl Fn(&ListenError) + Send + 'static,
) {
    loop {
        if let Err(error) = listen_once(&config, channel, &notify, &limit).await {
            report(&error);
        }
        tokio::time::sleep(retry).await;
    }
}

/// One connection: connects, subscribes and forwards notifications until the connection ends.
/// A connect or a `LISTEN` that gets no answer within `limit` ends it; returning drops the
/// connection, which closes it.
async fn listen_once(
    config: &Config,
    channel: &str,
    notify: &Notify,
    limit: &AnswerLimit,
) -> Result<(), ListenError> {
    let overdue = limit.overdue();
    let (client, mut connection) = tokio::select! {
        biased;
        connected = config.connect(NoTls) => connected?,
        () = overdue => return Err(Unanswered::Statement(limit.duration()).into()),
    };
    let subscribe = async {
        let statement = format!("LISTEN {channel}");
        let overdue = limit.overdue();
        tokio::select! {
            biased;
            listened = client.batch_execute(&statement) => listened?,
            () = overdue => return Err(Unanswered::Statement(limit.duration()).into()),
        }
        notify.notify_one();
        // Keeps the client, and so the connection, open while the driver runs: the wait for a
        // notification has no limit.
        std::future::pending::<Result<(), ListenError>>().await
    };
    let drive = async {
        loop {
            match std::future::poll_fn(|cx| connection.poll_message(cx)).await {
                Some(Ok(AsyncMessage::Notification(_))) => notify.notify_one(),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error.into()),
                None => return Ok(()),
            }
        }
    };
    tokio::select! {
        result = subscribe => result,
        result = drive => result,
    }
}
