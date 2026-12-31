//! The plane's running totals, `PgTotals`, against a real database: two instances writing only
//! their own rows and read apart, a counter read back at its cumulative value and never counted
//! twice, each instance's last flush given by the read, a restarted instance starting at zero
//! beside the old one's series until they expire, an expired series left out of the read and
//! deleted by the next flush of any instance, a histogram's counts and sum surviving a flush and
//! a read with its bounds in code, the start stamped at plane time, the stop flush of
//! `flush_periodically`, a histogram whose counts do not match the code's bounds left out, a
//! refused flush writing nothing, and the routine counters' requests and polls, and the
//! item-less counts, raising only their own instance's series.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::migrations;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::totals::{
    self as totals_api, Counter, EXPIRY, Histogram, Instance, InstanceTotals, Labels, OPERATIONAL,
    Operational, OperationalClass, OperationalSource, PgTotals, PgTotalsError, PollResult,
    PollSource, Polls, REQUEST_DURATION, SeriesValue, Totals, TotalsObserver, UnpairedWhy,
    flush_periodically, itemless,
};
use mintswarm_github::observe::{Observed, Operation, Outcome, RateResource, RequestObserver};
use tokio::sync::{mpsc, watch};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

/// The bound on every wait of a test.
const DEADLINE: Duration = Duration::from_secs(30);

static POLLS: Counter = Counter { name: "polls" };
static LATENCY: Histogram = Histogram {
    name: "latency",
    bounds: &[0.005, 0.05, 0.5, 5.0],
};
/// The same name as [`LATENCY`], with other bounds, as another plane version would have it.
static LATENCY_ELSEWHERE: Histogram = Histogram {
    name: "latency",
    bounds: &[1.0, 10.0],
};
const HISTOGRAMS: &[&Histogram] = &[&LATENCY];

/// A pool of up to 4 connections on `db`. A checkout waits at most 5 seconds, so a lost permit
/// fails instead of hanging. It connects only on its first checkout.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// A fresh database with the embedded tree applied, the store on it and an admin connection.
async fn setup() -> (TestDatabase, PgTotals, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the embedded tree applies");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    let store = PgTotals::new(pool_on(&db));
    (db, store, admin)
}

/// `seconds` after the epoch, plus `micros`, which round-trips through `timestamptz` exactly.
fn at(seconds: u64, micros: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_micros(micros)
}

/// The instance of `totals`, started at `started`.
fn instance(totals: &Totals, started: SystemTime) -> Instance {
    Instance::new(totals.id(), started)
}

fn labels() -> Labels {
    Labels::new([("result", "ok")])
}

async fn rows_of(admin: &Client, id: Uuid) -> i64 {
    admin
        .query_one(
            "SELECT count(*) FROM mintswarm.totals WHERE instance_id = $1",
            &[&id],
        )
        .await
        .expect("the test database answers")
        .get(0)
}

/// The stored value and last flush of instance `id`'s `polls` series.
async fn stored(admin: &Client, id: Uuid) -> (i64, SystemTime) {
    let row = admin
        .query_one(
            "SELECT value, last_flush FROM mintswarm.totals WHERE instance_id = $1 AND name = 'polls'",
            &[&id],
        )
        .await
        .expect("the row is there");
    (row.get(0), row.get(1))
}

async fn now(admin: &Client) -> SystemTime {
    admin
        .query_one("SELECT now()", &[])
        .await
        .expect("the test database answers")
        .get(0)
}

/// Sets instance `id`'s last flush back past the default expiry.
async fn age(admin: &Client, id: Uuid) {
    admin
        .execute(
            "UPDATE mintswarm.totals \
             SET last_flush = now() - $2::bigint * interval '1 millisecond' - interval '1 second' \
             WHERE instance_id = $1",
            &[&id, &i64::try_from(EXPIRY.as_millis()).expect("fits")],
        )
        .await
        .expect("the update runs");
}

/// The live instance `id` of the read.
fn of(read: &[InstanceTotals], id: Uuid) -> &InstanceTotals {
    read.iter()
        .find(|one| one.instance.id == id)
        .expect("the instance is read")
}

/// The value of `polls` under [`labels`] in `totals`.
fn polls(totals: &InstanceTotals) -> SeriesValue {
    totals
        .series
        .iter()
        .find(|series| series.name == "polls" && series.labels == labels().to_owned_map())
        .expect("the series is read")
        .value
        .clone()
}

#[tokio::test]
async fn two_instances_write_only_their_own_rows_and_read_apart() {
    let (_db, store, admin) = setup().await;
    let a = Totals::new();
    let b = Totals::new();
    let a_at = instance(&a, at(1_800_000_000, 123_456));
    let b_at = instance(&b, at(1_800_000_100, 654_321));
    a.add(&POLLS, labels(), 2);
    b.add(&POLLS, labels(), 10);
    store.flush(&a_at, &a).await.expect("A flushes");
    store.flush(&b_at, &b).await.expect("B flushes");
    let b_before = stored(&admin, b.id()).await;
    a.add(&POLLS, labels(), 3);
    store.flush(&a_at, &a).await.expect("A flushes again");
    assert_eq!(
        stored(&admin, b.id()).await,
        b_before,
        "B's row is untouched"
    );
    assert_eq!(stored(&admin, a.id()).await.0, 5);
    assert_eq!(rows_of(&admin, a.id()).await, 1);
    assert_eq!(rows_of(&admin, b.id()).await, 1);
    let a_before = stored(&admin, a.id()).await;
    store.flush(&b_at, &b).await.expect("B flushes again");
    assert_eq!(
        stored(&admin, a.id()).await.0,
        a_before.0,
        "A's value stays"
    );

    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert_eq!(read.instances.len(), 2);
    assert!(read.unpaired.is_empty());
    let read_a = of(&read.instances, a.id());
    let read_b = of(&read.instances, b.id());
    assert_eq!(read_a.instance, a_at);
    assert_eq!(read_b.instance, b_at);
    assert_eq!(polls(read_a), SeriesValue::Counter(5));
    assert_eq!(polls(read_b), SeriesValue::Counter(10));
}

#[tokio::test]
async fn the_read_gives_each_instances_last_flush() {
    let (_db, store, admin) = setup().await;
    let a = Totals::new();
    let b = Totals::new();
    let a_at = instance(&a, at(1_800_000_000, 1));
    let b_at = instance(&b, at(1_800_000_100, 2));
    a.add(&POLLS, labels(), 1);
    a.observe(&LATENCY, labels(), 0.01);
    b.add(&POLLS, labels(), 2);
    store.flush(&a_at, &a).await.expect("A flushes");
    store.flush(&b_at, &b).await.expect("B flushes");

    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert_eq!(read.instances.len(), 2);
    assert_eq!(
        of(&read.instances, a.id()).flushed,
        stored(&admin, a.id()).await.1
    );
    assert_eq!(
        of(&read.instances, b.id()).flushed,
        stored(&admin, b.id()).await.1
    );
}

#[tokio::test]
async fn a_second_flush_raises_the_counter_to_its_cumulative_value_and_never_adds_twice() {
    let (_db, store, _admin) = setup().await;
    let totals = Totals::new();
    let me = instance(&totals, at(1_800_000_000, 1));
    let read = async || {
        let read = store.read(HISTOGRAMS).await.expect("the read answers");
        polls(of(&read.instances, totals.id()))
    };
    totals.add(&POLLS, labels(), 3);
    store.flush(&me, &totals).await.expect("the flush runs");
    assert_eq!(read().await, SeriesValue::Counter(3));
    totals.add(&POLLS, labels(), 2);
    store.flush(&me, &totals).await.expect("the flush runs");
    assert_eq!(read().await, SeriesValue::Counter(5));
    store.flush(&me, &totals).await.expect("the flush runs");
    assert_eq!(read().await, SeriesValue::Counter(5));
}

#[tokio::test]
async fn a_restarted_instance_starts_at_zero_and_the_old_series_stay_until_they_expire() {
    let (_db, store, admin) = setup().await;
    let old = Totals::new();
    let old_at = instance(&old, at(1_800_000_000, 10));
    old.add(&POLLS, labels(), 7);
    store.flush(&old_at, &old).await.expect("the old flushes");
    let new = Totals::new();
    assert_ne!(new.id(), old.id());
    let new_at = instance(&new, at(1_800_000_500, 20));
    new.add(&POLLS, labels(), 1);
    store.flush(&new_at, &new).await.expect("the new flushes");

    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert_eq!(read.instances.len(), 2);
    assert_eq!(of(&read.instances, old.id()).instance, old_at);
    assert_eq!(
        polls(of(&read.instances, old.id())),
        SeriesValue::Counter(7)
    );
    assert_eq!(of(&read.instances, new.id()).instance, new_at);
    assert_eq!(
        polls(of(&read.instances, new.id())),
        SeriesValue::Counter(1)
    );

    age(&admin, old.id()).await;
    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert_eq!(read.instances.len(), 1);
    assert_eq!(read.instances[0].instance, new_at);
}

#[tokio::test]
async fn an_expired_series_is_not_read_and_the_next_flush_of_any_instance_deletes_it() {
    let (_db, store, admin) = setup().await;
    let a = Totals::new();
    let a_at = instance(&a, at(1_800_000_000, 0));
    a.add(&POLLS, labels(), 4);
    store.flush(&a_at, &a).await.expect("A flushes");
    age(&admin, a.id()).await;
    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert!(read.instances.is_empty(), "A is not read");
    assert_eq!(rows_of(&admin, a.id()).await, 1, "A's row is still there");

    let b = Totals::new();
    let flushed = store
        .flush(&instance(&b, at(1_800_000_600, 0)), &b)
        .await
        .expect("B flushes with nothing counted");
    assert_eq!(flushed.written, 0);
    assert_eq!(flushed.expired, 1);
    assert_eq!(
        rows_of(&admin, a.id()).await,
        0,
        "B's flush deleted A's row"
    );
}

#[tokio::test]
async fn an_instance_never_deletes_its_own_rows() {
    let (_db, store, admin) = setup().await;
    let a = Totals::new();
    let a_at = instance(&a, at(1_800_000_000, 0));
    a.add(&POLLS, labels(), 4);
    store.flush(&a_at, &a).await.expect("A flushes");
    age(&admin, a.id()).await;
    let flushed = store.flush(&a_at, &a).await.expect("A flushes again");
    assert_eq!(flushed.expired, 0);
    assert_eq!(flushed.written, 1);
    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert_eq!(polls(of(&read.instances, a.id())), SeriesValue::Counter(4));
}

#[tokio::test]
async fn a_histograms_counts_and_sum_survive_a_flush_and_a_read_with_the_code_bounds() {
    let (_db, store, _admin) = setup().await;
    let totals = Totals::new();
    let me = instance(&totals, at(1_800_000_000, 5));
    for value in [0.001, 0.005, 0.0051, 0.3, 0.5, 4.75, 5.0, 12.5, 1e9] {
        totals.observe(&LATENCY, labels(), value);
    }
    let SeriesValue::Histogram { counts, sum, .. } = totals
        .points()
        .into_iter()
        .find(|point| point.name == "latency")
        .expect("the series")
        .value
    else {
        panic!("a histogram");
    };
    store.flush(&me, &totals).await.expect("the flush runs");
    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    let series = &of(&read.instances, totals.id()).series;
    assert_eq!(series.len(), 1);
    let SeriesValue::Histogram {
        bounds,
        counts: read_counts,
        sum: read_sum,
    } = &series[0].value
    else {
        panic!("a histogram is read");
    };
    assert!(std::ptr::eq(*bounds, LATENCY.bounds), "the code's bounds");
    assert_eq!(*read_counts, counts);
    assert_eq!(read_sum.to_bits(), sum.to_bits());
    assert_eq!(read_counts.iter().sum::<u64>(), 9);
}

#[tokio::test]
async fn the_start_time_is_plane_time() {
    let (_db, store, admin) = setup().await;
    let totals = Totals::new();
    let before = now(&admin).await;
    let started = store.start(&totals).await.expect("the start is read");
    let after = now(&admin).await;
    assert_eq!(started.id, totals.id());
    assert!(before <= started.started && started.started <= after);
}

#[tokio::test]
async fn a_stop_flushes_what_was_counted_since_the_last_tick() {
    let (_db, store, admin) = setup().await;
    let totals = Arc::new(Totals::new());
    let (stop, stop_rx) = watch::channel(false);
    let (failures, mut failed) = mpsc::unbounded_channel();
    totals.add(&POLLS, labels(), 1);
    let task = tokio::spawn(flush_periodically(
        store.clone(),
        Arc::clone(&totals),
        Duration::from_secs(3600),
        stop_rx,
        move |error| {
            let _ = failures.send(error);
        },
    ));
    // The first tick, at once, stamps the instance and flushes.
    let first = tokio::time::timeout(DEADLINE, async {
        loop {
            if rows_of(&admin, totals.id()).await == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(first.is_ok(), "the first tick flushed");
    let started: SystemTime = admin
        .query_one(
            "SELECT started_at FROM mintswarm.totals WHERE instance_id = $1",
            &[&totals.id()],
        )
        .await
        .expect("the row is there")
        .get(0);
    totals.add(&POLLS, labels(), 4);
    stop.send_replace(true);
    tokio::time::timeout(DEADLINE, task)
        .await
        .expect("the loop returns")
        .expect("the loop does not panic");
    assert!(failed.try_recv().is_err(), "nothing failed");
    assert_eq!(stored(&admin, totals.id()).await.0, 5);
    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    assert_eq!(of(&read.instances, totals.id()).instance.started, started);
}

#[tokio::test]
async fn a_stop_before_any_stamp_starts_and_flushes() {
    let (db, store, admin) = setup().await;
    let refuse = format!(
        "ALTER DATABASE \"{}\" WITH ALLOW_CONNECTIONS false",
        db.name()
    );
    let allow = format!(
        "ALTER DATABASE \"{}\" WITH ALLOW_CONNECTIONS true",
        db.name()
    );
    // Postgres refuses to disallow connections to the database a session is on, so the switch
    // is made from the instance's maintenance database.
    let mut maintenance = db.config().clone();
    maintenance.dbname("postgres");
    let (switch, connection) = maintenance
        .connect(NoTls)
        .await
        .expect("the maintenance database accepts connections");
    tokio::spawn(connection);
    // The store's pool has not connected yet, so its first checkout is refused, while the admin
    // connection, already open, stays open.
    switch.batch_execute(&refuse).await.expect("refused");
    let totals = Arc::new(Totals::new());
    let (stop, stop_rx) = watch::channel(false);
    let (failures, mut failed) = mpsc::unbounded_channel();
    let task = tokio::spawn(flush_periodically(
        store.clone(),
        Arc::clone(&totals),
        Duration::from_secs(3600),
        stop_rx,
        move |error| {
            let _ = failures.send(error);
        },
    ));
    totals.add(&POLLS, labels(), 3);
    let failure = tokio::time::timeout(DEADLINE, failed.recv())
        .await
        .expect("the first tick fails in time")
        .expect("a failure is reported");
    assert!(matches!(failure, PgTotalsError::Pool(_)), "{failure:?}");
    let after_failure = now(&admin).await;
    switch.batch_execute(&allow).await.expect("allowed");
    stop.send_replace(true);
    tokio::time::timeout(DEADLINE, task)
        .await
        .expect("the loop returns")
        .expect("the loop does not panic");
    let returned = now(&admin).await;
    assert_eq!(stored(&admin, totals.id()).await.0, 3);
    let read = store.read(HISTOGRAMS).await.expect("the read answers");
    let started = of(&read.instances, totals.id()).instance.started;
    assert!(after_failure <= started && started <= returned);
}

#[tokio::test]
async fn a_histogram_whose_counts_do_not_match_the_code_bounds_is_left_out_and_reported() {
    let (_db, store, _admin) = setup().await;
    let totals = Totals::new();
    totals.observe(&LATENCY, labels(), 0.1);
    totals.add(&POLLS, labels(), 1);
    store
        .flush(&instance(&totals, at(1_800_000_000, 0)), &totals)
        .await
        .expect("the flush runs");
    let read = store
        .read(&[&LATENCY_ELSEWHERE])
        .await
        .expect("the read answers");
    let series = &of(&read.instances, totals.id()).series;
    assert_eq!(series.len(), 1, "only the counter is read");
    assert_eq!(series[0].name, "polls");
    assert_eq!(read.unpaired.len(), 1);
    assert_eq!(read.unpaired[0].instance, totals.id());
    assert_eq!(read.unpaired[0].name, "latency");
    assert_eq!(
        read.unpaired[0].why,
        UnpairedWhy::Buckets {
            stored: 5,
            expected: 3
        }
    );
    let read = store.read(&[]).await.expect("the read answers");
    assert_eq!(read.unpaired[0].why, UnpairedWhy::Unknown);
}

#[tokio::test]
async fn a_failed_flush_writes_nothing() {
    let (_db, store, admin) = setup().await;
    let totals = Totals::new();
    let me = instance(&totals, at(1_800_000_000, 0));
    totals.add(&POLLS, labels(), u64::MAX);
    assert!(matches!(
        store.flush(&me, &totals).await,
        Err(PgTotalsError::Value { name: "polls" })
    ));
    let other = Totals::new();
    other.add(&POLLS, labels(), 1);
    assert!(matches!(
        store
            .flush(&instance(&totals, at(1_800_000_000, 0)), &other)
            .await,
        Err(PgTotalsError::Instance { .. })
    ));
    let count: i64 = admin
        .query_one("SELECT count(*) FROM mintswarm.totals", &[])
        .await
        .expect("the test database answers")
        .get(0);
    assert_eq!(count, 0);
}

/// One REST request of 0.3 s that succeeded, as the request observer is given it.
fn a_request() -> Observed {
    Observed {
        operation: Operation::Rest,
        outcome: Outcome::Success,
        elapsed: Duration::from_millis(300),
        resource: None,
    }
}

/// The routine series of instance `id` in `read`, by name, as `(request count, poll count)`;
/// `None` for a series it lacks, and both `None` for an instance not read.
fn routine_of(read: &[InstanceTotals], id: Uuid) -> (Option<u64>, Option<u64>) {
    let Some(instance) = read.iter().find(|one| one.instance.id == id) else {
        return (None, None);
    };
    let request_labels =
        Labels::new([("operation", "rest"), ("outcome", "success")]).to_owned_map();
    let poll_labels = Labels::new([
        ("source", PollSource::GithubStatusPoll.as_str()),
        ("result", PollResult::Changed.as_str()),
    ])
    .to_owned_map();
    let requests = instance
        .series
        .iter()
        .find(|series| series.name == REQUEST_DURATION.name && series.labels == request_labels)
        .map(|series| match &series.value {
            SeriesValue::Histogram { bounds, counts, .. } => {
                assert!(std::ptr::eq(*bounds, REQUEST_DURATION.bounds));
                counts.iter().sum()
            }
            other => panic!("not a histogram: {other:?}"),
        });
    let polls = instance
        .series
        .iter()
        .find(|series| series.name == totals_api::POLLS.name && series.labels == poll_labels)
        .map(|series| match series.value {
            SeriesValue::Counter(value) => value,
            ref other => panic!("not a counter: {other:?}"),
        });
    (requests, polls)
}

#[tokio::test]
async fn requests_and_polls_on_one_instance_raise_only_its_series() {
    let (_db, store, _admin) = setup().await;
    let a = Arc::new(Totals::new());
    let b = Arc::new(Totals::new());
    let a_at = instance(&a, at(1_800_000_000, 1));
    let b_at = instance(&b, at(1_800_000_000, 2));
    let record = |totals: &Arc<Totals>| {
        TotalsObserver::new(Arc::clone(totals)).observe(&a_request());
        Polls::new(Arc::clone(totals)).record(PollSource::GithubStatusPoll, PollResult::Changed);
    };

    record(&a);
    store.flush(&a_at, &a).await.expect("A flushes");
    store.flush(&b_at, &b).await.expect("B flushes");
    let read = store
        .read(&[&REQUEST_DURATION])
        .await
        .expect("the read answers");
    assert!(read.unpaired.is_empty(), "{:?}", read.unpaired);
    assert_eq!(routine_of(&read.instances, a.id()), (Some(1), Some(1)));
    assert_eq!(routine_of(&read.instances, b.id()), (None, None));

    record(&b);
    record(&b);
    store.flush(&a_at, &a).await.expect("A flushes again");
    store.flush(&b_at, &b).await.expect("B flushes again");
    let read = store
        .read(&[&REQUEST_DURATION])
        .await
        .expect("the read answers");
    assert_eq!(routine_of(&read.instances, a.id()), (Some(1), Some(1)));
    assert_eq!(routine_of(&read.instances, b.id()), (Some(2), Some(2)));
}

/// The `mintswarm.operational` series of instance `id` in `read`, by labels, with their values;
/// empty for an instance not read.
fn operational_of(read: &[InstanceTotals], id: Uuid) -> BTreeMap<BTreeMap<String, String>, u64> {
    let Some(instance) = read.iter().find(|one| one.instance.id == id) else {
        return BTreeMap::new();
    };
    instance
        .series
        .iter()
        .filter(|series| series.name == OPERATIONAL.name)
        .map(|series| match series.value {
            SeriesValue::Counter(value) => (series.labels.clone(), value),
            ref other => panic!("not a counter: {other:?}"),
        })
        .collect()
}

/// The expected series of one item-less `dispatch` and `error` of a `sweep` job and one
/// `rate_limited` on `core` inside its scope, each counted `times`.
fn itemless_series(times: u64) -> BTreeMap<BTreeMap<String, String>, u64> {
    [
        Labels::new([("kind", "dispatch"), ("source", "sweep")]),
        Labels::new([("kind", "error"), ("class", "failed"), ("source", "sweep")]),
        Labels::new([
            ("kind", "rate_limited"),
            ("class", "core"),
            ("source", "sweep"),
        ]),
    ]
    .into_iter()
    .map(|labels| (labels.to_owned_map(), times))
    .collect()
}

#[tokio::test]
async fn an_item_less_event_on_one_instance_raises_only_its_series() {
    let (_db, store, _admin) = setup().await;
    let a = Arc::new(Totals::new());
    let b = Arc::new(Totals::new());
    let a_at = instance(&a, at(1_800_000_000, 1));
    let b_at = instance(&b, at(1_800_000_000, 2));
    let record = async |totals: &Arc<Totals>| {
        let counts = Operational::new(Arc::clone(totals));
        counts.dispatch(OperationalSource::Sweep);
        counts.error(OperationalSource::Sweep, OperationalClass::Failed);
        let observer = TotalsObserver::new(Arc::clone(totals));
        itemless(OperationalSource::Sweep, async {
            observer.observe(&Observed {
                operation: Operation::Rest,
                outcome: Outcome::RateLimited,
                elapsed: Duration::from_millis(5),
                resource: Some(RateResource::Core),
            });
        })
        .await;
    };

    record(&a).await;
    store.flush(&a_at, &a).await.expect("A flushes");
    store.flush(&b_at, &b).await.expect("B flushes");
    let read = store
        .read(&[&REQUEST_DURATION])
        .await
        .expect("the read answers");
    assert_eq!(operational_of(&read.instances, a.id()), itemless_series(1));
    assert_eq!(operational_of(&read.instances, b.id()), BTreeMap::new());

    record(&b).await;
    record(&b).await;
    store.flush(&a_at, &a).await.expect("A flushes again");
    store.flush(&b_at, &b).await.expect("B flushes again");
    let read = store
        .read(&[&REQUEST_DURATION])
        .await
        .expect("the read answers");
    assert_eq!(operational_of(&read.instances, a.id()), itemless_series(1));
    assert_eq!(operational_of(&read.instances, b.id()), itemless_series(2));
}
