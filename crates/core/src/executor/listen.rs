//! The executor's wakeups: a connection of its own that runs `LISTEN msw_jobs`, which every
//! locking transaction of the queue notifies before it commits (A3 of #753). Polling is the
//! fallback: a lost notification only delays a take until the next poll.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use tokio_postgres::{AsyncMessage, Config, NoTls};

/// The statement that subscribes the connection to the queue's notifications.
const LISTEN: &str = "LISTEN msw_jobs";

/// Listens for `msw_jobs` on the database of `config` and wakes `notify` on each notification,
/// and once after each (re)connection, so nothing sent while it was away is missed for longer
/// than a poll. A failed or closed connection is given to `report`, when there is an error, and
/// opened again after `retry`. It never returns; its task is aborted to stop it.
pub async fn listen(
    config: Config,
    notify: Arc<Notify>,
    retry: Duration,
    report: impl Fn(&tokio_postgres::Error) + Send + 'static,
) {
    loop {
        if let Err(error) = listen_once(&config, &notify).await {
            report(&error);
        }
        tokio::time::sleep(retry).await;
    }
}

/// One connection: connects, subscribes and forwards notifications until the connection ends.
async fn listen_once(config: &Config, notify: &Notify) -> Result<(), tokio_postgres::Error> {
    let (client, mut connection) = config.connect(NoTls).await?;
    let subscribe = async {
        client.batch_execute(LISTEN).await?;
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
