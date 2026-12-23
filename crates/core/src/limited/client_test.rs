//! The [`LimitedClient`] on its own: a call dropped while it waits closes the connection, a
//! client dropped at rest returns it to the pool, a
//! write sent through [`LimitedClient::autocommit`] that gets no answer may have happened, and an
//! owned connection's connect and calls end within their limit and close it.

use std::time::{Duration, Instant};

use tokio_postgres::NoTls;

use super::{AnswerLimit, LimitedClient, StatementError, Unanswered};
use crate::migrations;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};

/// A write that commits by itself, `$1` the project's id and name, which the relay arms on.
const WRITE: &str = "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
     VALUES ($1, $1, 1, 1)";

/// The bound value of [`WRITE`] the relay goes silent on.
const WRITTEN: &str = "autocommitted";

async fn migrated() -> TestDatabase {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    db
}

#[tokio::test]
async fn a_call_dropped_while_it_waits_closes_the_connection() {
    let server = silent_server(GREETING).await;
    let pool = pool(server.config());
    bounded(async {
        let object = pool.get().await.expect("the server accepts connections");
        let client = LimitedClient::new(object, AnswerLimit::new(Duration::from_secs(30)));
        let dropped =
            tokio::time::timeout(Duration::from_millis(200), client.query("SELECT 1", &[])).await;
        assert!(dropped.is_err(), "the server never answers");
        assert_eq!(pool.status().size, 1, "the client holds it");
        drop(client);
        assert_eq!(pool.status().size, 0);
        let heard = server.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
        let _again = pool.get().await.expect("the pool opens another connection");
    })
    .await;
}

#[tokio::test]
async fn a_client_dropped_at_rest_returns_its_connection() {
    let db = pg::database().await.expect("the test database is created");
    let pool = pool(db.config());
    bounded(async {
        let object = pool.get().await.expect("the database accepts connections");
        let client = LimitedClient::new(object, AnswerLimit::new(Duration::from_secs(30)));
        client
            .query("SELECT 1", &[])
            .await
            .expect("the database answers");
        drop(client);
        let status = pool.status();
        assert_eq!((status.size, status.available), (1, 1), "{status:?}");
    })
    .await;
}

#[tokio::test]
async fn an_unanswered_write_may_have_happened_and_an_unanswered_read_did_not() {
    for autocommit in [true, false] {
        let db = migrated().await;
        let relay = Relay::start(db.config(), WRITE, WRITTEN, Last::Held).await;
        let pool = pool(relay.config());
        bounded(async {
            let object = pool.get().await.expect("the relay accepts connections");
            let limit = AnswerLimit::new(Duration::from_secs(30)).with_silence(relay.silence());
            let client = LimitedClient::new(object, limit);
            let statement = client
                .prepare_cached(WRITE)
                .await
                .expect("the relay still answers");
            let sent = if autocommit {
                client
                    .autocommit(client.execute(&statement, &[&WRITTEN]))
                    .await
            } else {
                client.execute(&statement, &[&WRITTEN]).await
            };
            let Err(StatementError::Unanswered(error)) = sent else {
                panic!("autocommit {autocommit}: {sent:?}");
            };
            assert_eq!(error.may_have_committed(), autocommit, "{error:?}");
            if !autocommit {
                assert!(matches!(error, Unanswered::Statement(_)), "{error:?}");
            }
            drop(client);
            assert_eq!(pool.status().size, 0, "autocommit {autocommit}");
        })
        .await;
        // The relay held the write, so it never reached the server.
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let written: i64 = admin
            .query_one(
                "SELECT count(*) FROM mintswarm.projects WHERE project_id = $1",
                &[&WRITTEN],
            )
            .await
            .expect("the test database answers")
            .get(0);
        assert_eq!(written, 0);
    }
}

/// The answer limit of the owned connections' tests.
const SHORT: Duration = Duration::from_millis(300);

#[tokio::test]
async fn an_owned_connect_that_gets_no_greeting_ends_within_its_limit() {
    let server = silent_server(b"").await;
    bounded(async {
        let started = Instant::now();
        let connected =
            LimitedClient::connect(server.config(), SHORT, AnswerLimit::new(SHORT)).await;
        let Err(StatementError::Unanswered(Unanswered::Statement(limit))) = connected else {
            panic!("the connect has no answer: {:?}", connected.err());
        };
        assert_eq!(limit, SHORT);
        assert!(started.elapsed() < SHORT * 3, "{:?}", started.elapsed());
        let heard = server.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn an_owned_call_that_gets_no_answer_closes_the_connection_and_ends_its_task() {
    let server = silent_server(GREETING).await;
    bounded(async {
        let mut client = LimitedClient::connect(server.config(), SHORT, AnswerLimit::new(SHORT))
            .await
            .expect("the server greets");
        let closed = client
            .take_closed()
            .expect("an owned client signals its end");
        let started = Instant::now();
        let answered = client.query("SELECT 1", &[]).await;
        assert!(
            matches!(
                answered,
                Err(StatementError::Unanswered(Unanswered::Statement(_)))
            ),
            "{answered:?}"
        );
        assert!(started.elapsed() < SHORT * 3, "{:?}", started.elapsed());
        let again = client.query("SELECT 1", &[]).await;
        assert!(
            matches!(again, Err(StatementError::Unanswered(_))),
            "{again:?}"
        );
        drop(client);
        let _ = closed.await;
        let heard = server.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn an_owned_call_dropped_while_it_waits_closes_the_connection() {
    let server = silent_server(GREETING).await;
    bounded(async {
        let client = LimitedClient::connect(
            server.config(),
            SHORT,
            AnswerLimit::new(Duration::from_secs(30)),
        )
        .await
        .expect("the server greets");
        let dropped =
            tokio::time::timeout(Duration::from_millis(200), client.query("SELECT 1", &[])).await;
        assert!(dropped.is_err(), "the server never answers");
        assert!(client.is_lost());
        drop(client);
        let heard = server.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn an_owned_client_gets_its_answers_and_finish_ends_its_task() {
    let db = pg::database().await.expect("the test database is created");
    bounded(async {
        let mut client =
            LimitedClient::connect(db.config(), SHORT * 10, AnswerLimit::new(SHORT * 10))
                .await
                .expect("the database accepts connections");
        let mut closed = client
            .take_closed()
            .expect("an owned client signals its end");
        let one: i32 = client
            .query_one("SELECT 1", &[])
            .await
            .expect("the database answers")
            .get(0);
        assert_eq!(one, 1);
        let statement = client
            .prepare_cached("SELECT $1::int + 1")
            .await
            .expect("the database prepares");
        let two: i32 = client
            .query_one(&statement, &[&1_i32])
            .await
            .expect("the database answers")
            .get(0);
        assert_eq!(two, 2);
        assert!(closed.try_recv().is_err(), "the connection is open");
        client.finish().await;
        assert!(closed.try_recv().is_ok(), "the task ended by itself");
    })
    .await;
}
