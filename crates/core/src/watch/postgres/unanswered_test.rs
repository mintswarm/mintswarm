//! The watch log's calls under the answer limit: each ends with [`PgWatchLogError::Unanswered`]
//! at its limit against a server that never answers, an unanswered commit of an append may have
//! happened, and a delivery whose append got no answer but happened is stored and handed on once.
//!
//! Against the server that never answers, the store has a lock wait of 100 ms and a margin of
//! 200 ms, so a statement limit of 300 ms, on the real timer. Through a relay the store has its
//! default limits, and the relay's signal ends the one wait that can have no answer.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use mintswarm_config::Trust;
use mintswarm_domain::hosting::GitHost;
use mintswarm_proto::watch::v1::WatchEvent;
use serde_json::json;
use tokio::sync::watch;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

use super::{LOCK_SQL, PgWatchLog, PgWatchLogError};
use crate::migrations;
use crate::projects::ProjectRoutes;
use crate::queue::{LOCK_IDLE_DEFAULT, LockBounds};
use crate::testing::pg::silent::{GREETING, Last, Relay, bounded, pool, silent_server};
use crate::testing::pg::{self, TestDatabase};
use crate::testing::project::record;
use crate::watch::{
    AppendOutcome, Filter, Ingest, ProjectSenders, Retention, Senders, WEBHOOK_KIND, WatchLog,
};

/// The lock wait against the server that never answers.
const LOCK_WAIT: Duration = Duration::from_millis(100);

/// The statement limit: the lock wait and a margin of 200 ms.
const STATEMENT_LIMIT: Duration = Duration::from_millis(300);

/// How much later than its limit a call may end.
const SLACK: Duration = Duration::from_secs(1);

/// What only the lock statement of an append holds, which arms the relay.
const LOCK: &str = "pg_advisory_xact_lock";

/// One call of the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Call {
    Open,
    Append,
    ReadAfter,
    Head,
    Oldest,
    Prune,
    FollowJobLog,
}

impl Call {
    const ALL: [Self; 7] = [
        Self::Open,
        Self::Append,
        Self::ReadAfter,
        Self::Head,
        Self::Oldest,
        Self::Prune,
        Self::FollowJobLog,
    ];
}

fn webhooks() -> Filter {
    Filter::new(mintswarm_proto::watch::v1::WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..Default::default()
    })
    .expect("a valid filter")
}

/// An event with no subject.
fn event() -> WatchEvent {
    WatchEvent {
        kind: "plane.test".to_owned(),
        ..WatchEvent::default()
    }
}

/// Makes `call` on a store on `pool` under `bounds`.
async fn call(
    pool: deadpool_postgres::Pool,
    bounds: LockBounds,
    call: Call,
) -> Result<(), PgWatchLogError> {
    if call == Call::Open {
        return PgWatchLog::open(pool, bounds).await.map(drop);
    }
    let log = PgWatchLog::at_epoch(pool, Uuid::nil(), bounds);
    match call {
        Call::Open => unreachable!("opened above"),
        Call::Append => log
            .append(event(), Vec::new(), Some("d".to_owned()), SystemTime::now())
            .await
            .map(drop),
        Call::ReadAfter => log.read_after(None, &webhooks(), 10, false).await.map(drop),
        Call::Head => log.head().await.map(drop),
        Call::Oldest => log.oldest().await.map(drop),
        Call::Prune => {
            let retention =
                Retention::new(Duration::from_secs(3600), 1).expect("a valid retention");
            log.prune(&retention, SystemTime::now()).await.map(drop)
        }
        Call::FollowJobLog => log.follow_job_log(&GitHost::default(), 4).await.map(drop),
    }
}

#[tokio::test]
async fn every_call_ends_unanswered_at_its_limit() {
    let bounds = LockBounds::new(LOCK_WAIT, LOCK_IDLE_DEFAULT)
        .with_answer_margin(STATEMENT_LIMIT - LOCK_WAIT);
    for which in Call::ALL {
        let server = silent_server(GREETING).await;
        let pool = pool(server.config());
        let sent = Instant::now();
        let ended = bounded(call(pool.clone(), bounds.clone(), which)).await;
        let took = sent.elapsed();
        let error = match ended {
            Err(error @ PgWatchLogError::Unanswered(_)) => error,
            ended => panic!("{which:?}: {ended:?}"),
        };
        assert!(!error.may_have_committed(), "{which:?}: {error:?}");
        assert!(took >= STATEMENT_LIMIT, "{which:?}: {took:?}");
        assert!(took <= STATEMENT_LIMIT + SLACK, "{which:?}: {took:?}");
        assert_eq!(pool.status().size, 0, "{which:?}");
    }
}

/// A migrated database and a connection to it that no relay stands before.
async fn setup() -> (TestDatabase, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    (db, admin)
}

/// How many rows the watch log holds with the delivery `delivery`.
async fn stored(admin: &Client, delivery: &str) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.watch_log WHERE delivery = $1",
            &[&delivery],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// A store through a relay that passes on the first `COMMIT` after an append's lock and loses
/// its answer, with the default limits and the relay's signal.
async fn through_relay(db: &TestDatabase) -> (Relay, PgWatchLog) {
    assert!(LOCK_SQL.contains(LOCK));
    let relay = Relay::start(db.config(), LOCK, "COMMIT", Last::Passed).await;
    let bounds = PgWatchLog::default_bounds().with_silence(relay.silence());
    let log = bounded(PgWatchLog::open(pool(relay.config()), bounds))
        .await
        .expect("the store opens");
    (relay, log)
}

#[tokio::test]
async fn an_unanswered_commit_may_have_happened() {
    let (db, admin) = setup().await;
    let (_relay, log) = through_relay(&db).await;
    let ended = bounded(log.append(
        event(),
        Vec::new(),
        Some("d-1".to_owned()),
        SystemTime::now(),
    ))
    .await;
    let Err(error) = ended else {
        panic!("{ended:?}");
    };
    assert!(matches!(error, PgWatchLogError::Unanswered(_)), "{error:?}");
    assert!(error.may_have_committed(), "{error:?}");
    assert_eq!(log.pool.status().size, 0);
    // The relay passed the commit on, so the event is stored.
    assert_eq!(stored(&admin, "d-1").await, 1);
}

#[tokio::test]
async fn an_unanswered_delivery_that_happened_is_stored_and_handed_on_once() {
    let (db, admin) = setup().await;
    let (_relay, log) = through_relay(&db).await;
    let routes = ProjectRoutes::new(&[record("project", &[("owner/name", "main")], "owner/name")])
        .expect("one project");
    let senders = ProjectSenders::new(Senders::new(&Trust::default(), Vec::new()), routes);
    let handed = Arc::new(AtomicUsize::new(0));
    let ingest = Ingest::new(Arc::new(log), Arc::new(watch::channel(None).0), senders)
        .with_hand_off({
            let handed = Arc::clone(&handed);
            Arc::new(move |_, _| {
                handed.fetch_add(1, Ordering::Relaxed);
            })
        });
    let body = serde_json::to_vec(&json!({
        "action": "created",
        "sender": { "login": "someone", "type": "User" },
        "repository": { "full_name": "owner/name" },
    }))
    .expect("the body serialises");
    let outcome =
        bounded(ingest.ingest("d-1", "issue_comment", body, SystemTime::now(), None)).await;
    assert!(
        matches!(outcome, Ok(AppendOutcome::Duplicate)),
        "{outcome:?}"
    );
    assert_eq!(handed.load(Ordering::Relaxed), 1);
    assert_eq!(stored(&admin, "d-1").await, 1);
}
