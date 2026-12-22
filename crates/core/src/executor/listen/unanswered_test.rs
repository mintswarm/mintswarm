//! The notification connection reports a connect or a `LISTEN` that got no answer, closes the
//! connection and connects again, and keeps a connection that is only quiet.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Notify, mpsc};
use tokio_postgres::NoTls;

use super::{ListenError, listen_within};
use crate::limited::{AnswerLimit, Unanswered};
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, bounded, silent_server};

/// The answer limit of the tests against a silent server.
const LIMIT: Duration = Duration::from_millis(200);

/// The retry time of the tests.
const RETRY: Duration = Duration::from_millis(50);

/// The channel the tests listen on, in their own databases.
const CHANNEL: &str = "msw_listen_test";

/// A listener on `config` with `limit`, its reports, whether each was a missing answer, on the
/// receiver, and its task.
fn listener(
    config: &tokio_postgres::Config,
    limit: Duration,
    notify: Arc<Notify>,
) -> (mpsc::UnboundedReceiver<bool>, tokio::task::JoinHandle<()>) {
    let (sink, reports) = mpsc::unbounded_channel();
    let task = tokio::spawn(listen_within(
        config.clone(),
        CHANNEL,
        notify,
        RETRY,
        AnswerLimit::new(limit),
        move |error: &ListenError| {
            let unanswered = matches!(error, ListenError::Unanswered(Unanswered::Statement(_)));
            let _ = sink.send(unanswered);
        },
    ));
    (reports, task)
}

#[tokio::test]
async fn a_connect_with_no_greeting_is_reported_and_tried_again() {
    let server = silent_server(b"").await;
    let (mut reports, task) = listener(server.config(), LIMIT, Arc::new(Notify::new()));
    bounded(async {
        let started = Instant::now();
        assert_eq!(reports.recv().await, Some(true));
        assert!(started.elapsed() < LIMIT * 3, "{:?}", started.elapsed());
        assert_eq!(reports.recv().await, Some(true), "it connected again");
        let heard = server.heard_closed(2).await;
        assert!(heard.closed >= 2, "{heard:?}");
    })
    .await;
    task.abort();
}

#[tokio::test]
async fn a_listen_with_no_answer_is_reported_and_closes_the_connection() {
    let server = silent_server(GREETING).await;
    let (mut reports, task) = listener(server.config(), LIMIT, Arc::new(Notify::new()));
    bounded(async {
        let started = Instant::now();
        assert_eq!(reports.recv().await, Some(true));
        assert!(started.elapsed() < LIMIT * 3, "{:?}", started.elapsed());
        let heard = server.heard().await;
        assert!(
            heard
                .messages
                .iter()
                .any(|message| message.contains("LISTEN")),
            "{heard:?}"
        );
        assert!(heard.closed >= 1, "{heard:?}");
    })
    .await;
    task.abort();
}

#[tokio::test]
async fn a_quiet_connection_stays_open_and_a_later_notification_wakes_its_loop() {
    let db = pg::database().await.expect("the test database is created");
    let notify = Arc::new(Notify::new());
    let limit = Duration::from_millis(100);
    let (mut reports, task) = listener(db.config(), limit, Arc::clone(&notify));
    bounded(async {
        notify.notified().await;
        tokio::time::sleep(limit * 5).await;
        assert!(reports.try_recv().is_err(), "nothing is reported");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        admin
            .batch_execute(&format!("NOTIFY {CHANNEL}"))
            .await
            .expect("the test database answers");
        notify.notified().await;
        assert!(reports.try_recv().is_err(), "nothing is reported");
    })
    .await;
    task.abort();
}
