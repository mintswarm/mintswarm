//! The wakeups of the plane's loops: a connection of its own that runs `LISTEN` on one channel.
//! The executor, the assigner and the runner link listen on [`QUEUE_CHANNEL`], which a locking
//! transaction of the queue notifies before it commits (A3 of #753), unless it is a take that
//! granted nothing; the job-log follower listens on the job log's
//! [`CHANNEL`](crate::job_log::CHANNEL). Polling is the fallback: a lost notification only
//! delays a pass until the next poll.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio_postgres::{AsyncMessage, Config, NoTls};

/// The channel the job queue's locking transactions notify when they commit, all but a take that
/// granted nothing.
pub const QUEUE_CHANNEL: &str = "msw_jobs";

/// Listens for `channel`, a plain lower-case identifier, on the database of `config` and wakes
/// `notify` on each notification, and once after each (re)connection, so nothing sent while it
/// was away is missed for longer than a poll. A failed or closed connection is given to
/// `report`, when there is an error, and opened again after `retry`. It never returns; its task
/// is aborted to stop it.
pub async fn listen(
    config: Config,
    channel: &'static str,
    notify: Arc<Notify>,
    retry: Duration,
    report: impl Fn(&tokio_postgres::Error) + Send + 'static,
) {
    loop {
        if let Err(error) = listen_once(&config, channel, &notify).await {
            report(&error);
        }
        tokio::time::sleep(retry).await;
    }
}

/// One connection: connects, subscribes and forwards notifications until the connection ends.
async fn listen_once(
    config: &Config,
    channel: &str,
    notify: &Notify,
) -> Result<(), tokio_postgres::Error> {
    let (client, mut connection) = config.connect(NoTls).await?;
    let subscribe = async {
        client.batch_execute(&format!("LISTEN {channel}")).await?;
        notify.notify_one();
        // Keeps the client, and so the connection, open while the driver runs.
        std::future::pending::<Result<(), tokio_postgres::Error>>().await
    };
    let drive = async {
        loop {
            match std::future::poll_fn(|cx| connection.poll_message(cx)).await {
                Some(Ok(AsyncMessage::Notification(_))) => notify.notify_one(),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(error),
                None => return Ok(()),
            }
        }
    };
    tokio::select! {
        result = subscribe => result,
        result = drive => result,
    }
}
