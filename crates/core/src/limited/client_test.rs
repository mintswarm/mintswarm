//! The [`LimitedClient`] on its own: a call dropped while it waits closes the connection, for a
//! limited and an unlimited client alike, a client dropped at rest returns it to the pool, and a
//! write sent through [`LimitedClient::autocommit`] that gets no answer may have happened.

use std::time::Duration;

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
    for limited in [true, false] {
        let server = silent_server(GREETING).await;
        let pool = pool(server.config());
        bounded(async {
            let object = pool.get().await.expect("the server accepts connections");
            let client = if limited {
                LimitedClient::new(object, AnswerLimit::new(Duration::from_secs(30)))
            } else {
                LimitedClient::unlimited(object)
            };
            let dropped =
                tokio::time::timeout(Duration::from_millis(200), client.query("SELECT 1", &[]))
                    .await;
            assert!(
                dropped.is_err(),
                "limited {limited}: the server never answers"
            );
            assert_eq!(
                pool.status().size,
                1,
                "limited {limited}: the client holds it"
            );
            drop(client);
            assert_eq!(pool.status().size, 0, "limited {limited}");
            let heard = server.heard().await;
            assert_eq!(heard.closed, 1, "limited {limited}: {heard:?}");
            let _again = pool
                .get()
                .await
                .expect("the pool opens another connection");
        })
        .await;
    }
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
