//! The watch store specification, `mintswarm_core::testing::watch_log`, run against
//! `PgWatchLog`, and the Postgres store's own guarantees: the migration and the store epoch,
//! ids in commit order across instances, the stored envelope and payload, the advisory lock in
//! the database, connections returned or detached, a recreated store, chunked prunes and
//! bounds Postgres cannot hold.
//!
//! It also passes a verified delivery through `Ingest` into the store and on to a `Subscribe`
//! stream.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::testing::merge_reads::unscripted_floors;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::watch_log as spec;
use mintswarm_core::watch::{
    AppendOutcome, Cursor, Filter, Ingest, PgWatchLog, PgWatchLogError, ProjectSenders, Pruned,
    Retention, Senders, WATCH_LOG_LOCK_KEY, WEBHOOK_KIND, WatchLog, WatchService, serve_grpc,
};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::watch_event::Body;
use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
use mintswarm_proto::watch::v1::{
    Actor, GitHubWebhook, StartAt, Subject, SubscribeRequest, SubscribeResponse, WatchEvent,
    WatchFilter, subscribe_request, subscribe_response,
};
use prost::Message;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// 2027-01-15T08:00:00Z, the suite's prune time.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

/// A pool of up to `max_size` connections on `db`. A checkout waits at most 5 seconds, so a
/// lost permit fails instead of hanging.
fn pool_on(db: &TestDatabase, max_size: usize) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(max_size)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A fresh database with the embedded tree applied.
async fn database() -> TestDatabase {
    pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies")
        .0
}

async fn store_on(db: &TestDatabase, max_size: usize) -> PgWatchLog {
    PgWatchLog::new(pool_on(db, max_size))
        .await
        .expect("the store reads its epoch")
}

/// The factory of the store suite: a store on a fresh database.
async fn postgres() -> PgWatchLog {
    store_on(&database().await, 8).await
}

/// A plain connection to `db`, for checks and for holding the lock.
async fn admin(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// How many sessions hold or wait for [`WATCH_LOG_LOCK_KEY`].
async fn lock_holders(admin: &Client) -> i64 {
    let key = WATCH_LOG_LOCK_KEY as u64;
    let high = i64::try_from(key >> 32).expect("the high half fits");
    let low = i64::try_from(key & 0xffff_ffff).expect("the low half fits");
    admin
        .query_one(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' \
             AND classid::bigint = $1 AND objid::bigint = $2 AND objsubid = 1",
            &[&high, &low],
        )
        .await
        .expect("pg_locks is readable")
        .get(0)
}

async fn take_lock(admin: &Client) {
    admin
        .execute("SELECT pg_advisory_lock($1)", &[&WATCH_LOG_LOCK_KEY])
        .await
        .expect("the lock is taken");
}

async fn release_lock(admin: &Client) {
    admin
        .execute("SELECT pg_advisory_unlock($1)", &[&WATCH_LOG_LOCK_KEY])
        .await
        .expect("the lock is released");
}

/// An event of the made-up kind `plane.job`, with no body.
fn plane_event() -> WatchEvent {
    WatchEvent {
        kind: "plane.job".to_owned(),
        ..WatchEvent::default()
    }
}

/// A filter that matches every event the tests append.
fn everything() -> Filter {
    filter(&["github.*", "plane.*"], &[])
}

fn filter(kinds: &[&str], repositories: &[&str]) -> Filter {
    Filter::new(WatchFilter {
        kinds: kinds.iter().map(|&k| k.to_owned()).collect(),
        repositories: repositories.iter().map(|&r| r.to_owned()).collect(),
        ..WatchFilter::default()
    })
    .expect("a valid filter")
}

async fn append(store: &PgWatchLog, event: WatchEvent, at: SystemTime) -> Uuid {
    match store
        .append(event, Vec::new(), None, at)
        .await
        .expect("append")
    {
        AppendOutcome::Appended(id) => id,
        AppendOutcome::Duplicate => panic!("an append without a delivery is a duplicate"),
    }
}

fn event_id(event: &WatchEvent) -> Uuid {
    Uuid::parse_str(&event.id).expect("an event id is a UUID")
}

fn assert_strictly_increasing(ids: &[Uuid]) {
    assert!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "ids are not strictly increasing: {ids:?}"
    );
}

/// Appends 25 events on each of `a` and `b`, concurrently, and gives every returned id.
fn spawn_appends(a: &PgWatchLog, b: &PgWatchLog) -> Vec<tokio::task::JoinHandle<Uuid>> {
    let mut tasks = Vec::new();
    for store in [a, b] {
        for _ in 0..25 {
            let store = store.clone();
            tasks.push(tokio::spawn(async move {
                append(&store, plane_event(), SystemTime::now()).await
            }));
        }
    }
    tasks
}

async fn joined(tasks: Vec<tokio::task::JoinHandle<Uuid>>) -> BTreeSet<Uuid> {
    let mut ids = BTreeSet::new();
    for task in tasks {
        ids.insert(task.await.expect("the append task succeeds"));
    }
    ids
}

#[tokio::test]
async fn prune_keeps_only_events_within_both_bounds() {
    spec::prune_keeps_only_events_within_both_bounds(postgres).await;
}

#[tokio::test]
async fn cursor_below_pruned_through_is_expired() {
    spec::cursor_below_pruned_through_is_expired(postgres).await;
}

#[tokio::test]
async fn cursor_at_pruned_through_resumes_without_gap() {
    spec::cursor_at_pruned_through_resumes_without_gap(postgres).await;
}

#[tokio::test]
async fn a_read_from_just_before_an_id_gives_that_event_first() {
    spec::a_read_from_just_before_an_id_gives_that_event_first(postgres).await;
}

#[tokio::test]
async fn cursor_of_another_epoch_reports_store_changed() {
    spec::cursor_of_another_epoch_reports_store_changed(postgres).await;
}

#[tokio::test]
async fn read_events_carry_epoch_and_id_cursors() {
    spec::read_events_carry_epoch_and_id_cursors(postgres).await;
}

#[tokio::test]
async fn duplicate_delivery_stores_nothing() {
    spec::duplicate_delivery_stores_nothing(postgres).await;
}

#[tokio::test]
async fn payload_round_trips_and_is_pruned_with_its_event() {
    spec::payload_round_trips_and_is_pruned_with_its_event(postgres).await;
}

#[tokio::test]
async fn read_after_filters_before_the_limit_in_id_order() {
    spec::read_after_filters_before_the_limit_in_id_order(postgres).await;
}

#[tokio::test]
async fn pruned_delivery_is_stored_anew() {
    spec::pruned_delivery_is_stored_anew(postgres).await;
}

#[tokio::test]
async fn empty_store_has_no_head_or_oldest() {
    spec::empty_store_has_no_head_or_oldest(postgres).await;
}

#[tokio::test]
async fn prune_removes_an_id_prefix_when_at_falls() {
    spec::prune_removes_an_id_prefix_when_at_falls(postgres).await;
}

#[tokio::test]
async fn a_prune_that_removes_nothing_leaves_pruned_through_unset() {
    spec::a_prune_that_removes_nothing_leaves_pruned_through_unset(postgres).await;
}

#[tokio::test]
async fn a_prune_that_removes_nothing_keeps_pruned_through() {
    spec::a_prune_that_removes_nothing_keeps_pruned_through(postgres).await;
}

#[tokio::test]
async fn emptied_store_expires_with_no_pruned_before() {
    spec::emptied_store_expires_with_no_pruned_before(postgres).await;
}

#[tokio::test]
async fn append_after_an_emptying_prune_follows_pruned_through() {
    spec::append_after_an_emptying_prune_follows_pruned_through(postgres).await;
}

#[tokio::test]
async fn feed_leaves_out_dropped_and_opt_in_events() {
    spec::feed_leaves_out_dropped_and_opt_in_events(postgres).await;
}

#[tokio::test]
async fn the_embedded_tree_creates_the_watch_tables_once() {
    let (db, outcome) = pg::migrated_database(migrations::embedded()).await.unwrap();
    assert!(
        outcome
            .applied
            .iter()
            .any(|applied| applied.name == "plane"),
        "{:?}",
        outcome.applied
    );
    let admin = admin(&db).await;
    let row = admin
        .query_one(
            "SELECT to_regclass('mintswarm.watch_log') IS NOT NULL, \
             to_regclass('mintswarm.watch_log_meta') IS NOT NULL",
            &[],
        )
        .await
        .unwrap();
    assert!(row.get::<_, bool>(0) && row.get::<_, bool>(1));
    let rows = admin
        .query(
            "SELECT epoch, pruned_through FROM mintswarm.watch_log_meta",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].get::<_, Uuid>(0).is_nil());
    assert_eq!(rows[0].get::<_, Option<Uuid>>(1), None);

    let again = migrations::apply(db.config(), migrations::embedded(), &unscripted_floors())
        .await
        .unwrap();
    assert!(again.applied.is_empty(), "{:?}", again.applied);
}

#[tokio::test]
async fn the_epoch_is_shared_per_database_and_differs_across_databases() {
    let db = database().await;
    let a = store_on(&db, 2).await;
    let b = store_on(&db, 2).await;
    assert_eq!(a.epoch(), b.epoch());
    let stored: Uuid = admin(&db)
        .await
        .query_one("SELECT epoch FROM mintswarm.watch_log_meta", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(a.epoch(), stored);

    let other = postgres().await;
    assert_ne!(other.epoch(), a.epoch());
}

#[tokio::test]
async fn concurrent_appends_from_two_stores_are_all_read_back_in_id_order() {
    let db = database().await;
    let a = store_on(&db, 8).await;
    let b = store_on(&db, 8).await;
    let appended = joined(spawn_appends(&a, &b)).await;
    assert_eq!(appended.len(), 50);

    let reader = store_on(&db, 2).await;
    let page = reader
        .read_after(None, &everything(), usize::MAX, false)
        .await
        .unwrap();
    assert_eq!(page.gap, None);
    let ids: Vec<Uuid> = page.events.iter().map(event_id).collect();
    assert!(ids.iter().all(|id| id.get_version_num() == 7), "{ids:?}");
    assert_strictly_increasing(&ids);
    assert_eq!(ids.into_iter().collect::<BTreeSet<_>>(), appended);
}

#[tokio::test]
async fn a_following_reader_never_sees_a_row_behind_its_cursor() {
    let db = database().await;
    let a = store_on(&db, 8).await;
    let b = store_on(&db, 8).await;
    let reader = store_on(&db, 2).await;
    let tasks = spawn_appends(&a, &b);

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    let mut cursor: Option<Cursor> = None;
    while seen.len() < 50 {
        assert!(
            Instant::now() < deadline,
            "the reader saw {} of 50",
            seen.len()
        );
        let page = reader
            .read_after(cursor, &everything(), 7, false)
            .await
            .unwrap();
        assert_eq!(page.gap, None);
        if let Some(last) = page.events.last() {
            cursor = Some(Cursor::parse(&last.cursor).unwrap());
        } else {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        seen.extend(page.events.iter().map(event_id));
    }
    let appended = joined(tasks).await;
    let trailing = reader
        .read_after(cursor, &everything(), usize::MAX, false)
        .await
        .unwrap();
    seen.extend(trailing.events.iter().map(event_id));

    assert_strictly_increasing(&seen);
    assert_eq!(seen.len(), 50);
    assert_eq!(seen.into_iter().collect::<BTreeSet<_>>(), appended);
}

#[tokio::test]
async fn stored_payload_and_envelope_round_trip() {
    let db = database().await;
    let store = store_on(&db, 2).await;
    let body = b"{\"action\":\"created\",\"bytes\":\"\x00\xff\"}".to_vec();
    let event = WatchEvent {
        kind: "github.webhook".to_owned(),
        summary: "a comment".to_owned(),
        subject: Some(Subject {
            repository: "Owner/Repo".to_owned(),
            number: 7,
            ..Subject::default()
        }),
        actor: Some(Actor {
            login: "someone".to_owned(),
            ..Actor::default()
        }),
        body: Some(Body::GithubWebhook(GitHubWebhook {
            delivery: "d-1".to_owned(),
            event: "issue_comment".to_owned(),
            payload: body.clone(),
            ..GitHubWebhook::default()
        })),
        id: "stale".to_owned(),
        cursor: "stale".to_owned(),
        ..WatchEvent::default()
    };
    let at = now();
    store
        .append(event.clone(), body.clone(), Some("d-1".to_owned()), at)
        .await
        .unwrap();

    let row = admin(&db)
        .await
        .query_one("SELECT payload, envelope FROM mintswarm.watch_log", &[])
        .await
        .unwrap();
    assert_eq!(row.get::<_, Vec<u8>>(0), body);
    let decoded = WatchEvent::decode(row.get::<_, &[u8]>(1)).unwrap();
    let mut expected = event;
    expected.id.clear();
    expected.cursor.clear();
    expected.at = Some(Timestamp::from(at));
    if let Some(Body::GithubWebhook(webhook)) = &mut expected.body {
        webhook.payload.clear();
    }
    assert_eq!(decoded, expected);
}

#[tokio::test]
async fn a_waiter_past_the_lock_wait_fails() {
    let db = database().await;
    let admin = admin(&db).await;
    let store = store_on(&db, 2)
        .await
        .with_lock_timeouts(Duration::from_millis(300), Duration::from_secs(5));
    take_lock(&admin).await;
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        store.append(plane_event(), Vec::new(), None, now()),
    )
    .await
    .expect("the lock wait ends the append")
    .unwrap_err();
    assert!(matches!(error, PgWatchLogError::Lock(_)), "{error:?}");
    assert!(error.is_retryable());

    release_lock(&admin).await;
    append(&store, plane_event(), now()).await;
}

#[tokio::test]
async fn an_append_dropped_while_waiting_for_the_lock_releases_it() {
    let db = database().await;
    let admin = admin(&db).await;
    let pool = pool_on(&db, 1);
    let store = PgWatchLog::new(pool.clone()).await.unwrap();
    take_lock(&admin).await;
    tokio::time::timeout(
        Duration::from_millis(200),
        store.append(plane_event(), Vec::new(), None, now()),
    )
    .await
    .unwrap_err();
    // The connection was taken out of the pool, not returned to it.
    assert_eq!(pool.status().size, 0);

    release_lock(&admin).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    while lock_holders(&admin).await != 0 {
        assert!(
            Instant::now() < deadline,
            "the dropped append keeps the lock"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::timeout(Duration::from_secs(2), append(&store, plane_event(), now()))
        .await
        .expect("the next append is not blocked");
}

#[tokio::test]
async fn healthy_paths_return_the_connection() {
    let db = database().await;
    let admin = admin(&db).await;
    let pool = pool_on(&db, 1);
    let store = PgWatchLog::new(pool.clone())
        .await
        .unwrap()
        .with_lock_timeouts(Duration::from_millis(300), Duration::from_secs(5));
    let returned = |what: &str| {
        let status = pool.status();
        assert_eq!((status.size, status.available), (1, 1), "after {what}");
    };

    let outcome = store
        .append(plane_event(), Vec::new(), Some("d".to_owned()), now())
        .await
        .unwrap();
    assert!(matches!(outcome, AppendOutcome::Appended(_)));
    returned("an append");
    let outcome = store
        .append(plane_event(), Vec::new(), Some("d".to_owned()), now())
        .await
        .unwrap();
    assert_eq!(outcome, AppendOutcome::Duplicate);
    returned("a duplicate append");
    store
        .read_after(None, &everything(), usize::MAX, true)
        .await
        .unwrap();
    returned("a read");
    store.head().await.unwrap();
    returned("head");
    store.oldest().await.unwrap();
    returned("oldest");
    let retention = Retention::new(Duration::from_secs(3600), 1).unwrap();
    store.prune(&retention, now()).await.unwrap();
    returned("a prune");

    take_lock(&admin).await;
    let error = store
        .append(plane_event(), Vec::new(), None, now())
        .await
        .unwrap_err();
    assert!(matches!(error, PgWatchLogError::Lock(_)), "{error:?}");
    returned("a lock error");
    release_lock(&admin).await;

    admin
        .execute(
            "UPDATE mintswarm.watch_log_meta SET epoch = gen_random_uuid()",
            &[],
        )
        .await
        .unwrap();
    let error = store
        .read_after(None, &everything(), usize::MAX, false)
        .await
        .unwrap_err();
    assert!(
        matches!(error, PgWatchLogError::StoreRecreated { .. }),
        "{error:?}"
    );
    returned("a recreated store");
}

#[tokio::test]
async fn a_recreated_store_is_reported() {
    let db = database().await;
    let store = store_on(&db, 2).await;
    append(&store, plane_event(), now()).await;
    admin(&db)
        .await
        .execute(
            "UPDATE mintswarm.watch_log_meta SET epoch = gen_random_uuid()",
            &[],
        )
        .await
        .unwrap();
    let recreated = |error: PgWatchLogError| {
        assert!(
            matches!(error, PgWatchLogError::StoreRecreated { cached, .. } if cached == store.epoch()),
            "{error:?}"
        );
    };
    recreated(
        store
            .read_after(None, &everything(), usize::MAX, false)
            .await
            .unwrap_err(),
    );
    recreated(store.head().await.unwrap_err());
    recreated(store.oldest().await.unwrap_err());
}

/// Records each `DELETE` statement's transaction on `mintswarm.watch_log` and each
/// `pruned_through` the meta row is updated to, in side tables of `public`.
const PRUNE_TRIGGERS: &str = "
    CREATE TABLE public.prune_deletes (txid bigint NOT NULL);
    CREATE TABLE public.prune_marks (n serial PRIMARY KEY, pruned_through uuid);
    CREATE FUNCTION public.note_delete() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN INSERT INTO public.prune_deletes VALUES (txid_current()); RETURN NULL; END
    $$;
    CREATE FUNCTION public.note_mark() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN INSERT INTO public.prune_marks (pruned_through) VALUES (NEW.pruned_through);
        RETURN NULL; END
    $$;
    CREATE TRIGGER watch_log_deletes AFTER DELETE ON mintswarm.watch_log
        FOR EACH STATEMENT EXECUTE FUNCTION public.note_delete();
    CREATE TRIGGER watch_log_meta_marks AFTER UPDATE ON mintswarm.watch_log_meta
        FOR EACH ROW EXECUTE FUNCTION public.note_mark();
";

#[tokio::test]
async fn chunked_prunes_agree_and_commit_per_chunk() {
    let start = now() - Duration::from_secs(1000);
    let ats: Vec<SystemTime> = (0..1000).map(|i| start + Duration::from_secs(i)).collect();
    // 400 kept by count; an age bound of 750 s cuts the oldest 250.
    let retention = Retention::new(Duration::from_secs(750), 400).unwrap();
    let mut remaining_ats = None;
    for (chunk, deletes) in [(Some(7), 86), (Some(6), 101), (None, 1)] {
        let db = database().await;
        let mut store = store_on(&db, 2).await;
        if let Some(chunk) = chunk {
            store = store.with_prune_chunk(chunk);
        }
        let mut ids = Vec::new();
        for &at in &ats {
            ids.push(append(&store, plane_event(), at).await);
        }
        let admin = admin(&db).await;
        admin.batch_execute(PRUNE_TRIGGERS).await.unwrap();

        let pruned = store.prune(&retention, now()).await.unwrap();
        assert_eq!(
            pruned,
            Pruned {
                removed: 600,
                pruned_through: Some(ids[599]),
            },
            "chunk {chunk:?}"
        );
        let page = store
            .read_after(None, &everything(), usize::MAX, false)
            .await
            .unwrap();
        let kept: Vec<Timestamp> = page.events.iter().map(|e| e.at.unwrap()).collect();
        assert_eq!(
            kept,
            ats[600..]
                .iter()
                .map(|&at| Timestamp::from(at))
                .collect::<Vec<_>>()
        );
        if let Some(previous) = &remaining_ats {
            assert_eq!(&kept, previous, "chunk {chunk:?}");
        }
        remaining_ats = Some(kept);
        let resumed = store
            .read_after(
                Some(Cursor::new(store.epoch(), ids[599]).unwrap()),
                &everything(),
                usize::MAX,
                false,
            )
            .await
            .unwrap();
        assert_eq!(resumed.gap, None);
        assert_eq!(
            resumed.events.iter().map(event_id).collect::<Vec<_>>(),
            ids[600..]
        );

        let transactions: i64 = admin
            .query_one("SELECT count(DISTINCT txid) FROM public.prune_deletes", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(transactions, deletes, "chunk {chunk:?}");
        let marks: Vec<Option<Uuid>> = admin
            .query(
                "SELECT pruned_through FROM public.prune_marks ORDER BY n",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert!(
            marks.windows(2).all(|pair| pair[0] <= pair[1]),
            "chunk {chunk:?}: {marks:?}"
        );
        assert_eq!(marks.last().copied().flatten(), Some(ids[599]));
    }
}

#[tokio::test]
async fn repository_filters_ignore_case() {
    let store = postgres().await;
    let event = WatchEvent {
        kind: "github.webhook".to_owned(),
        subject: Some(Subject {
            repository: "Owner/Repo".to_owned(),
            number: 1,
            ..Subject::default()
        }),
        ..WatchEvent::default()
    };
    let id = append(&store, event, now()).await;
    for repository in ["owner/repo", "OWNER/REPO"] {
        let page = store
            .read_after(
                None,
                &filter(&["github.*"], &[repository]),
                usize::MAX,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            page.events.iter().map(event_id).collect::<Vec<_>>(),
            [id],
            "{repository}"
        );
    }
}

#[tokio::test]
async fn prunes_with_unrepresentable_bounds_remove_nothing() {
    let store = postgres().await;
    for minutes in [30, 20, 10] {
        append(
            &store,
            plane_event(),
            now() - Duration::from_secs(minutes * 60),
        )
        .await;
    }
    let head = store.head().await.unwrap();
    let oldest = store.oldest().await.unwrap();
    let bounds = [
        Retention::new(Duration::from_secs(86_400), u64::MAX).unwrap(),
        Retention::new(Duration::from_secs(315_576_000_000), 10).unwrap(),
    ];
    for retention in &bounds {
        let pruned = store.prune(retention, now()).await.unwrap();
        assert_eq!(
            pruned,
            Pruned {
                removed: 0,
                pruned_through: None,
            },
            "{retention:?}"
        );
        assert_eq!(store.head().await.unwrap(), head);
        assert_eq!(store.oldest().await.unwrap(), oldest);
    }
}

/// The next message of `stream`, within 5 seconds.
async fn next_message(
    stream: &mut tonic::Streaming<SubscribeResponse>,
) -> subscribe_response::Message {
    tokio::time::timeout(Duration::from_secs(5), stream.message())
        .await
        .expect("a message within 5 seconds")
        .expect("the stream is healthy")
        .expect("the stream is open")
        .message
        .expect("a message body")
}

#[tokio::test]
async fn a_verified_delivery_goes_through_ingest_to_a_subscriber() {
    let store = std::sync::Arc::new(postgres().await);
    let (head, watched) = tokio::sync::watch::channel(None);
    let head = std::sync::Arc::new(head);
    let retention = Retention::new(Duration::from_secs(86_400), 100).unwrap();
    let service = WatchService::new(std::sync::Arc::clone(&store), retention, watched);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_grpc(listener, service, std::future::pending()));

    let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
        .unwrap()
        .connect()
        .await
        .expect("the watch listener accepts");
    let mut client = WatchServiceClient::new(channel);
    let request = SubscribeRequest {
        filter: Some(WatchFilter {
            kinds: vec![WEBHOOK_KIND.to_owned()],
            ..WatchFilter::default()
        }),
        start: Some(subscribe_request::Start::StartAt(StartAt::Oldest.into())),
        ..SubscribeRequest::default()
    };
    let mut stream = client.subscribe(request).await.unwrap().into_inner();
    assert!(
        matches!(
            next_message(&mut stream).await,
            subscribe_response::Message::Mark(_)
        ),
        "the empty store is caught up at once"
    );

    let ingest = Ingest::new(
        std::sync::Arc::clone(&store),
        head,
        ProjectSenders::new(
            Senders::new(&mintswarm_config::Trust::default(), Vec::new()),
            mintswarm_core::projects::ProjectRoutes::default(),
        ),
    );
    let body = br#"{"action":"opened","sender":{"login":"someone","type":"User"}}"#.to_vec();
    let outcome = ingest
        .ingest("d-1", "issues", body, SystemTime::now(), None)
        .await
        .expect("the delivery is stored");
    assert!(matches!(outcome, AppendOutcome::Appended(_)), "{outcome:?}");

    let subscribe_response::Message::Event(event) = next_message(&mut stream).await else {
        panic!("the event comes live");
    };
    assert_eq!(event.kind, WEBHOOK_KIND);
    let id = Uuid::parse_str(&event.id).expect("the id is a UUID");
    assert_eq!(id.get_version_num(), 7);
    let cursor = Cursor::parse(&event.cursor).expect("the cursor parses");
    assert_eq!(cursor.epoch(), store.epoch());
    assert_eq!(cursor.id(), id);
}
