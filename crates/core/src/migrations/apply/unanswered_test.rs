//! The migration run against a database that does not answer: its connect and the statements it
//! sends itself end within the limit and close the connection, an unanswered `COMMIT` or ledger
//! insert outside a transaction is an unknown outcome, and a file's own statements may take
//! longer than the limit.

use std::time::{Duration, Instant};

use tokio_postgres::NoTls;

use super::{ApplyError, apply_within};
use crate::limited::{AnswerLimit, Unanswered};
use crate::migrations::{LEDGER_SCHEMA, LEDGER_TABLE};
use crate::testing::merge_reads::unscripted_floors;
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, silent_server};

/// The answer limit of the tests against a silent server.
const LIMIT: Duration = Duration::from_millis(300);

/// A transactional file, whose text arms the relay.
const ARMED: (&str, &[u8]) = (
    "mintswarm/migrations/20260101000000_armed.up.sql",
    b"CREATE TABLE armed_file (id int);",
);

/// A no-transaction file, whose text arms the relay.
const OUTSIDE: (&str, &[u8]) = (
    "mintswarm/migrations/20260101000000_outside.up.sql",
    b"-- migrate: no-transaction\nCREATE TABLE outside_file (id int);\n",
);

/// What only the ledger insert holds.
const LEDGER_INSERT: &str = "INSERT INTO mintswarm_migrations.ledger";

#[tokio::test]
async fn a_run_against_a_server_that_does_not_answer_ends_within_the_limit() {
    for greeting in [b"".as_slice(), GREETING] {
        let server = silent_server(greeting).await;
        bounded(async {
            let started = Instant::now();
            let run = apply_within(
                server.config(),
                &[ARMED],
                AnswerLimit::new(LIMIT),
                &unscripted_floors(),
            )
            .await;
            assert!(
                matches!(
                    run,
                    Err(ApplyError::Unanswered {
                        file: None,
                        source: Unanswered::Statement(_)
                    })
                ),
                "{run:?}"
            );
            assert!(started.elapsed() < LIMIT * 3, "{:?}", started.elapsed());
            let heard = server.heard().await;
            assert_eq!(heard.closed, 1, "{heard:?}");
        })
        .await;
    }
}

#[tokio::test]
async fn an_unanswered_ledger_insert_in_a_file_stops_the_run() {
    let db = pg::database().await.expect("the test database is created");
    let relay = Relay::start(db.config(), "armed_file", LEDGER_INSERT, Last::Passed).await;
    bounded(async {
        let limit = AnswerLimit::new(Duration::from_secs(30)).with_silence(relay.silence());
        let run = apply_within(relay.config(), &[ARMED], limit, &unscripted_floors()).await;
        let Err(ApplyError::Unanswered {
            file: Some(file),
            source,
        }) = run
        else {
            panic!("the ledger insert has no answer: {run:?}");
        };
        assert_eq!(file, ARMED.0);
        assert!(!source.may_have_committed(), "{source:?}");
        let heard = relay.heard().await;
        assert_eq!(heard.closed, 1, "{heard:?}");
    })
    .await;
}

#[tokio::test]
async fn an_unanswered_commit_or_ledger_insert_outside_a_transaction_is_an_unknown_outcome() {
    for (file, arming, trigger) in [
        (ARMED, "armed_file", "COMMIT"),
        (OUTSIDE, "outside_file", LEDGER_INSERT),
    ] {
        let db = pg::database().await.expect("the test database is created");
        let relay = Relay::start(db.config(), arming, trigger, Last::Passed).await;
        bounded(async {
            let limit = AnswerLimit::new(Duration::from_secs(30)).with_silence(relay.silence());
            let run = apply_within(relay.config(), &[file], limit, &unscripted_floors()).await;
            let Err(ApplyError::OutcomeUnknown {
                file: named,
                source,
            }) = run
            else {
                panic!("{trigger}: the outcome is unknown: {run:?}");
            };
            assert_eq!(named, file.0);
            assert!(source.may_have_committed(), "{source:?}");
            let heard = relay.heard().await;
            assert_eq!(heard.closed, 1, "{trigger}: {heard:?}");
        })
        .await;
    }
}

#[tokio::test]
async fn a_file_that_runs_longer_than_the_limit_is_applied() {
    let db = pg::database().await.expect("the test database is created");
    let tree: &[(&str, &[u8])] = &[
        (
            "mintswarm/migrations/20260101000000_slow.up.sql",
            b"SELECT pg_sleep(1);",
        ),
        (
            "mintswarm/migrations/20260102000000_slow_outside.up.sql",
            b"-- migrate: no-transaction\nSELECT pg_sleep(1);\n",
        ),
    ];
    let outcome = bounded(apply_within(
        db.config(),
        tree,
        AnswerLimit::new(Duration::from_millis(200)),
        &unscripted_floors(),
    ))
    .await
    .expect("both files are applied");
    assert_eq!(outcome.applied.len(), 2, "{outcome:?}");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let recorded: i64 = admin
        .query_one(
            &format!("SELECT count(*) FROM {LEDGER_SCHEMA}.{LEDGER_TABLE}"),
            &[],
        )
        .await
        .expect("the ledger is readable")
        .get(0);
    assert_eq!(recorded, 2);
}
