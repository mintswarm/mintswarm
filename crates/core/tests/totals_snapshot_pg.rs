//! `FactsService.GetTotals` against a real database, served by two plane instances sharing it,
//! each over its own pool: either answers the same bytes, holding both instances' series and
//! every runner's stored samples, and equal to the snapshot `otlp::totals_snapshot` builds from
//! the stamped instances, their last flush, the counts flushed and the samples newest first; an
//! expired instance's series are left out; and each stored sample is its own resources,
//! byte-equal to the export the runner sent. The test reaches the answer's fields only, so it
//! names no OTLP type.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::facts::plane::PLANE_SERVICE_NAME;
use mintswarm_core::facts::{FactsServiceImpl, PgFacts};
use mintswarm_core::migrations;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::telemetry_sink::{PgTelemetrySink, RunnerSample, TelemetrySink};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::totals::{EXPIRY, Instance, Labels, POLLS, PgTotals, REQUEST_DURATION, Totals};
use mintswarm_proto::facts::v1::facts_service_server::FactsService as _;
use mintswarm_proto::facts::v1::{GetTotalsRequest, GetTotalsResponse};
use mintswarm_proto::otlp::{self, TotalsInstance, TotalsSeries, TotalsValue};
use mintswarm_proto::test_fixtures::metrics_export;
use prost::Message as _;
use tokio_postgres::{Client, NoTls};
use tonic::Request;
use uuid::Uuid;

/// A second in nanoseconds, which tells the samples' points apart.
const NANOS: u64 = 1_000_000_000;

/// A pool of up to 4 connections on `db`, connecting on its first checkout.
fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

/// One plane instance on the shared database: its own pool, its stores and its service.
struct Plane {
    totals: PgTotals,
    sink: PgTelemetrySink,
    service: FactsServiceImpl,
}

impl Plane {
    fn on(db: &TestDatabase) -> Self {
        let pool = pool_on(db);
        let totals = PgTotals::new(pool.clone());
        let sink = PgTelemetrySink::new(PgJobQueue::new(pool.clone()));
        let service =
            FactsServiceImpl::new(PgFacts::new(pool), totals.clone(), Arc::new(sink.clone()));
        Self {
            totals,
            sink,
            service,
        }
    }

    async fn get_totals(&self) -> GetTotalsResponse {
        self.service
            .get_totals(Request::new(GetTotalsRequest::default()))
            .await
            .expect("GetTotals answers")
            .into_inner()
    }
}

/// Two instances on one fresh migrated database, and an admin connection.
struct World {
    _db: TestDatabase,
    admin: Client,
    first: Plane,
    second: Plane,
}

impl World {
    async fn new() -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the embedded tree applies");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let first = Plane::on(&db);
        let second = Plane::on(&db);
        Self {
            _db: db,
            admin,
            first,
            second,
        }
    }

    /// The last flush of instance `id`'s rows, as the database holds it.
    async fn last_flush(&self, id: Uuid) -> SystemTime {
        self.admin
            .query_one(
                "SELECT max(last_flush) FROM mintswarm.totals WHERE instance_id = $1",
                &[&id],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }

    /// Sets instance `id`'s last flush back past the expiry.
    async fn expire(&self, id: Uuid) {
        self.admin
            .execute(
                "UPDATE mintswarm.totals \
                 SET last_flush = now() - $2::bigint * interval '1 millisecond' \
                 - interval '1 second' WHERE instance_id = $1",
                &[&id, &i64::try_from(EXPIRY.as_millis()).expect("fits")],
            )
            .await
            .expect("the update runs");
    }
}

/// A flushed instance: its stamp and the series it flushed, as the snapshot gives them.
struct Flushed {
    instance: Instance,
    series: Vec<TotalsSeries>,
}

/// Counts `polls` changed and `durations` on a new accumulator, stamps it and flushes it
/// through `plane`.
async fn flush(plane: &Plane, polls: u64, durations: &[f64]) -> Flushed {
    let totals = Totals::new();
    let poll_labels = Labels::new([("result", "changed"), ("source", "trust_loop")]);
    let duration_labels = Labels::new([("operation", "read"), ("outcome", "ok")]);
    totals.add(&POLLS, poll_labels.clone(), polls);
    let mut counts = vec![0; REQUEST_DURATION.bounds.len() + 1];
    let mut sum = 0.0;
    for duration in durations {
        totals.observe(&REQUEST_DURATION, duration_labels.clone(), *duration);
        counts[REQUEST_DURATION.bucket(*duration)] += 1;
        sum += duration;
    }
    let instance = plane.totals.start(&totals).await.expect("the start stamps");
    plane
        .totals
        .flush(&instance, &totals)
        .await
        .expect("the flush runs");
    // By name: `mintswarm.github.request.duration` comes before `mintswarm.poll`.
    let mut series = Vec::new();
    if !durations.is_empty() {
        series.push(TotalsSeries {
            name: REQUEST_DURATION.name.to_owned(),
            labels: duration_labels.to_owned_map(),
            value: TotalsValue::Histogram {
                bounds: REQUEST_DURATION.bounds.to_vec(),
                counts,
                sum,
            },
        });
    }
    series.push(TotalsSeries {
        name: POLLS.name.to_owned(),
        labels: poll_labels.to_owned_map(),
        value: TotalsValue::Counter(polls),
    });
    Flushed { instance, series }
}

/// The snapshot's plain input of `flushed`, last flushed as the database holds it.
async fn expected(world: &World, flushed: &Flushed) -> TotalsInstance {
    TotalsInstance {
        id: flushed.instance.id.hyphenated().to_string(),
        started: flushed.instance.started,
        flushed: world.last_flush(flushed.instance.id).await,
        series: flushed.series.clone(),
    }
}

/// Writes through `plane` a sample of `runner` holding one resource per entry of `resources`,
/// each with one point at that many seconds after the epoch; gives the bytes written.
async fn write_sample(plane: &Plane, runner: &str, resources: &[u64]) -> Vec<u8> {
    let mut export = metrics_export(&[resources[0] * NANOS]);
    for seconds in &resources[1..] {
        export
            .resource_metrics
            .extend(metrics_export(&[seconds * NANOS]).resource_metrics);
    }
    let sample = otlp::metrics_sample(&export);
    plane
        .sink
        .write(RunnerSample {
            runner_id: runner.to_owned(),
            bytes: sample.bytes.clone(),
            latest_point: sample.latest_point,
        })
        .await
        .expect("the sample is written");
    sample.bytes
}

#[tokio::test]
async fn either_instance_answers_the_same_bytes_with_both_instances_and_every_sample() {
    let world = World::new().await;
    let a = flush(&world.first, 3, &[0.003, 0.2]).await;
    let b = flush(&world.second, 5, &[1.5]).await;
    let older = write_sample(&world.first, "runner-a", &[10]).await;
    let newer = write_sample(&world.second, "runner-b", &[20, 30]).await;

    let first = world.first.get_totals().await;
    let second = world.second.get_totals().await;
    assert_eq!(first.encode_to_vec(), second.encode_to_vec());

    let mut instances = vec![expected(&world, &a).await, expected(&world, &b).await];
    instances.sort_by(|left, right| left.id.cmp(&right.id));
    let samples = [newer, older];
    let built = otlp::totals_snapshot(
        PLANE_SERVICE_NAME,
        &instances,
        samples.iter().map(Vec::as_slice),
    )
    .expect("the snapshot builds");
    assert_eq!(first, built);
    let resources = first.metrics.expect("a request").resource_metrics.len();
    assert_eq!(resources, 2 + 2 + 1);
}

#[tokio::test]
async fn an_expired_instance_is_absent() {
    let world = World::new().await;
    let kept = flush(&world.first, 2, &[0.01]).await;
    let gone = flush(&world.second, 7, &[0.5]).await;
    world.expire(gone.instance.id).await;

    let answer = world.second.get_totals().await;
    let built = otlp::totals_snapshot(
        PLANE_SERVICE_NAME,
        &[expected(&world, &kept).await],
        std::iter::empty(),
    )
    .expect("the snapshot builds");
    assert_eq!(answer, built);
    assert_eq!(answer.encode_to_vec(), built.encode_to_vec());
}

#[tokio::test]
async fn each_stored_sample_is_its_own_resource_byte_equal() {
    let world = World::new().await;
    flush(&world.first, 1, &[0.1]).await;
    write_sample(&world.first, "runner-a", &[10]).await;
    write_sample(&world.second, "runner-b", &[20, 30]).await;
    write_sample(&world.first, "runner-a", &[40]).await;

    let answer = world.first.get_totals().await;
    let served = answer.metrics.expect("a request").resource_metrics;
    let stored = world.first.sink.read().await.expect("the sink reads");
    assert_eq!(stored.len(), 3);
    let mut rest = &served[1..];
    for sample in &stored {
        let mut request = otlp::metrics_from_bytes(&sample.bytes).expect("the sample decodes");
        let (slice, after) = rest.split_at(request.resource_metrics.len());
        request.resource_metrics = slice.to_vec();
        assert_eq!(
            request.encode_to_vec(),
            sample.bytes,
            "{}",
            sample.runner_id
        );
        rest = after;
    }
    assert!(
        rest.is_empty(),
        "every served resource is the plane's or a sample's"
    );
}
