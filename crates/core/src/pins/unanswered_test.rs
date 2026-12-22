//! [`PgPins::insert_with`] when Postgres stops answering at the events' append or at the commit:
//! the pins and their events are stored together or not at all, and the next call repeats neither.
//!
//! The reads, [`PgPins::project_of`] and [`PgPins::get`], against a server that never answers:
//! each ends with [`PgPinsError::Unanswered`] at the queue's statement limit, 300 ms from a lock
//! wait of 100 ms and a margin of 200 ms on the real timer, and closes its connection, as does a
//! `get` dropped while it waits.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use mintswarm_config::Pins;
use mintswarm_domain::ids::{IssueNumber, ProjectId, RevId, WorkItemId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{JobQueue, NewJob, NewJobScope, NewWorkItem};
use mintswarm_proto::job::v1::{Executor, JobKind, WorkItemKind};
use serde_json::json;
use tokio_postgres::NoTls;

use super::{ItemPins, PgPins, PgPinsError, sql};
use crate::job_log::JobEvents;
use crate::migrations;
use crate::queue::{LOCK_IDLE_DEFAULT, PgJobQueue};
use crate::testing::pg;
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};

/// The queue's lock wait against the server that never answers.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// Its statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// Part of the one statement that stores a job's plane events, and of no other.
const APPEND: &str = "AS a(item_seq, kind, body)";

#[tokio::test]
async fn unanswered_pins_and_their_events_are_stored_together_or_not_at_all() {
    for (trigger, committed) in [(APPEND, false), ("COMMIT", true)] {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        admin
            .batch_execute(
                "INSERT INTO mintswarm.projects (project_id, name, weight, row_version) \
                 VALUES ('p', 'p', 1, 1)",
            )
            .await
            .expect("the project is stored");
        let relay = Relay::start(db.config(), sql::INSERT_PINS, trigger, Last::Passed).await;
        let queue = PgJobQueue::new(pool(relay.config())).with_silence(relay.silence());
        let job: i64 = queue
            .insert(
                vec![NewJob {
                    scope: NewJobScope::Item(NewWorkItem {
                        project: ProjectId("p".to_owned()),
                        issue: IssueNumber(1),
                        kind: WorkItemKind::Implementation,
                        parent: None,
                    }),
                    kind: Kind::Job(JobKind::Pin),
                    executor: Executor::Plane,
                    requirements: json!({}),
                    payload: json!({}),
                    priority: 0,
                    delay: Duration::ZERO,
                    coalesce_key: None,
                }],
                Vec::new(),
            )
            .await
            .expect("the relay still answers")[0]
            .0
            .parse()
            .expect("a decimal id");
        let item: i64 = admin
            .query_one(
                "SELECT work_item_id FROM mintswarm.jobs WHERE id = $1",
                &[&job],
            )
            .await
            .expect("the test database answers")
            .get(0);
        let item = WorkItemId(item.to_string());
        let commit = RevId("1".repeat(40));
        let pins = ItemPins {
            bases: BTreeMap::new(),
            pins: Pins {
                definitions: commit.clone(),
                settings: commit,
            },
            rows: Vec::new(),
            program: None,
            policy: Some("2".repeat(64)),
        };
        let events = JobEvents {
            job_id: job,
            project_id: Some(ProjectId("p".to_owned())),
            issue: Some(IssueNumber(1)),
            attempt: None,
            lease_epoch: None,
            events: vec![("grant_dropped".to_owned(), b"{}".to_vec())],
        };
        let store = PgPins::new(queue.clone());
        bounded(async {
            let ended = store.insert_with(&item, &pins, Some(&events)).await;
            let Err(PgPinsError::Unanswered(error)) = ended else {
                panic!("{trigger}: {ended:?}");
            };
            assert_eq!(error.may_have_committed(), committed, "{trigger}");
            assert_eq!(queue.pool().status().size, 0, "{trigger}");
            // The second call waits for the queue's lock, so it runs after the first has ended.
            let repeated = store
                .insert_with(&item, &pins, Some(&events))
                .await
                .expect("the relay answers again");
            assert_eq!(repeated, !committed, "{trigger}");
            let logged: i64 = admin
                .query_one(
                    "SELECT count(*) FROM mintswarm.job_log WHERE kind = 'grant_dropped'",
                    &[],
                )
                .await
                .expect("the test database answers")
                .get(0);
            assert_eq!(logged, 1, "{trigger}");
        })
        .await;
    }
}

/// A queue against a server that never answers, with the short limits.
fn short_queue(config: &tokio_postgres::Config) -> PgJobQueue {
    PgJobQueue::new(pool(config))
        .with_lock_bounds(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT)
}

#[tokio::test]
async fn an_unanswered_read_ends_at_the_limit() {
    for read in ["project_of", "get"] {
        let server = silent_server(GREETING).await;
        let queue = short_queue(server.config());
        let store = PgPins::new(queue.clone());
        let item = WorkItemId("1".to_owned());
        let sent = Instant::now();
        let ended = bounded(async {
            match read {
                "project_of" => store.project_of(&item).await.map(drop),
                _ => store.get(&item).await.map(drop),
            }
        })
        .await;
        let took = sent.elapsed();
        let Err(PgPinsError::Unanswered(error)) = ended else {
            panic!("{read}: {ended:?}");
        };
        assert!(!error.may_have_committed(), "{read}");
        assert!(took >= STATEMENT_LIMIT, "{read}: {took:?}");
        assert!(took <= STATEMENT_LIMIT + SLACK, "{read}: {took:?}");
        assert_eq!(queue.pool().status().size, 0, "{read}");
    }
}

#[tokio::test]
async fn a_read_dropped_while_it_waits_closes_its_connection() {
    let server = silent_server(GREETING).await;
    let queue = short_queue(server.config());
    let store = PgPins::new(queue.clone());
    let dropped = tokio::time::timeout(
        Duration::from_millis(50),
        store.get(&WorkItemId("1".to_owned())),
    )
    .await;
    assert!(dropped.is_err(), "{dropped:?}");
    assert_eq!(queue.pool().status().size, 0);
}
