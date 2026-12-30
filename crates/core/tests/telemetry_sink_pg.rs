//! `PgTelemetrySink` against a real database, with received times backdated through an admin
//! client: a write prunes its runner's samples past the window and keeps another runner's only
//! sample, a runner past the expiry is left out of the read and deleted by the next write of any
//! runner, the read is newest first, an export without a point is stored with no latest point,
//! and a sample sent to one instance's development `RunnerService` is read through another
//! instance sharing the database.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::keeper::shape::MemoryHeadShapes;
use mintswarm_core::migrations;
use mintswarm_core::mint::MintError;
use mintswarm_core::queue::PgJobQueue;
use mintswarm_core::runner_service::{BeeTokens, DevelopmentRunnerService, serve_grpc, stopped};
use mintswarm_core::telemetry_sink::{PgTelemetrySink, RunnerSample, TelemetrySink};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::project;
use mintswarm_domain::hosting::GitHost;
use mintswarm_github::KeyStoreError;
use mintswarm_proto::otlp;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::{
    ConnectRequest, Hello, RunnerMode, Telemetry, connect_request, connect_response, hello_ack,
};
use mintswarm_proto::test_fixtures::metrics_export;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio_postgres::{Client, NoTls};
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::Endpoint;

const RUNNER: &str = "runner-a";
const OTHER: &str = "runner-b";
/// A second in nanoseconds: a point a whole number of seconds survives Postgres's microseconds.
const NANOS: u64 = 1_000_000_000;
const DEV: &str = "dev-0193f1c2-0000-7000-8000-000000000001";

struct Setup {
    db: TestDatabase,
    admin: Client,
    sink: PgTelemetrySink,
}

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

impl Setup {
    async fn new() -> Self {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let sink = PgTelemetrySink::new(PgJobQueue::new(pool_on(&db)));
        Self { db, admin, sink }
    }

    /// Writes a sample of `runner` whose export has one point `point` seconds after the epoch,
    /// which tells the samples apart.
    async fn write(&self, runner: &str, point: u64) {
        let sample = otlp::metrics_sample(&metrics_export(&[point * NANOS]));
        self.sink
            .write(RunnerSample {
                runner_id: runner.to_owned(),
                bytes: sample.bytes,
                latest_point: sample.latest_point,
            })
            .await
            .expect("the sample is written");
    }

    /// Moves the received time of `runner`'s sample whose point is at `point` to `minutes`
    /// before now.
    async fn backdate(&self, runner: &str, point: u64, minutes: f64) {
        let bytes = otlp::metrics_sample(&metrics_export(&[point * NANOS])).bytes;
        let updated = self
            .admin
            .execute(
                "UPDATE mintswarm.runner_telemetry \
                 SET received_at = statement_timestamp() - $3::float8 * interval '1 minute' \
                 WHERE runner_id = $1 AND bytes = $2",
                &[&runner, &bytes, &minutes],
            )
            .await
            .expect("the test database answers");
        assert_eq!(updated, 1, "one sample of {runner} at {point}");
    }

    /// The latest points of the samples the read gives, in seconds, in its order, with their
    /// runners.
    async fn read(&self) -> Vec<(String, u64)> {
        self.sink
            .read()
            .await
            .expect("the samples are read")
            .into_iter()
            .map(|sample| {
                let point = sample
                    .latest_point
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |since| since.as_secs());
                (sample.runner_id, point)
            })
            .collect()
    }

    /// How many rows `runner` has in the table.
    async fn rows(&self, runner: &str) -> i64 {
        self.admin
            .query_one(
                "SELECT count(*) FROM mintswarm.runner_telemetry WHERE runner_id = $1",
                &[&runner],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }
}

fn pairs(rows: &[(&str, u64)]) -> Vec<(String, u64)> {
    rows.iter()
        .map(|(runner, point)| ((*runner).to_owned(), *point))
        .collect()
}

#[tokio::test]
async fn a_write_prunes_its_runners_window_and_keeps_another_runners_only_sample() {
    let setup = Setup::new().await;
    setup.write(RUNNER, 1).await;
    setup.write(RUNNER, 2).await;
    setup.write(OTHER, 3).await;
    setup.backdate(RUNNER, 1, 20.0).await;
    setup.backdate(RUNNER, 2, 5.0).await;
    setup.backdate(OTHER, 3, 20.0).await;

    setup.write(RUNNER, 4).await;

    assert_eq!(
        setup.read().await,
        pairs(&[(RUNNER, 4), (RUNNER, 2), (OTHER, 3)])
    );
    assert_eq!(setup.rows(RUNNER).await, 2);
    assert_eq!(setup.rows(OTHER).await, 1);
}

#[tokio::test]
async fn a_runner_past_the_expiry_is_not_read_and_the_next_write_of_any_runner_deletes_it() {
    let setup = Setup::new().await;
    for point in [1, 2, 3] {
        setup.write(DEV, point).await;
    }
    setup.write(OTHER, 9).await;
    setup.backdate(DEV, 1, 180.0).await;
    setup.backdate(DEV, 2, 150.0).await;
    setup.backdate(DEV, 3, 120.0).await;

    assert_eq!(setup.read().await, pairs(&[(OTHER, 9)]));
    assert_eq!(setup.rows(DEV).await, 3);

    setup.write(OTHER, 10).await;
    assert_eq!(setup.read().await, pairs(&[(OTHER, 10), (OTHER, 9)]));
    assert_eq!(setup.rows(DEV).await, 0);
}

#[tokio::test]
async fn the_read_is_newest_first_across_runners() {
    let setup = Setup::new().await;
    setup.write(RUNNER, 1).await;
    setup.write(OTHER, 2).await;
    setup.write(RUNNER, 3).await;
    setup.backdate(RUNNER, 1, 3.0).await;
    setup.backdate(OTHER, 2, 2.0).await;
    setup.backdate(RUNNER, 3, 1.0).await;
    assert_eq!(
        setup.read().await,
        pairs(&[(RUNNER, 3), (OTHER, 2), (RUNNER, 1)])
    );
}

#[tokio::test]
async fn an_export_without_a_point_is_stored_with_no_latest_point() {
    let setup = Setup::new().await;
    let export = metrics_export(&[]);
    let sample = otlp::metrics_sample(&export);
    setup
        .sink
        .write(RunnerSample {
            runner_id: RUNNER.to_owned(),
            bytes: sample.bytes,
            latest_point: sample.latest_point,
        })
        .await
        .expect("the sample is written");
    let stored = setup.sink.read().await.expect("the samples are read");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].latest_point, None);
    assert_eq!(otlp::metrics_from_bytes(&stored[0].bytes), Ok(export));
}

/// A development `RunnerService` on its own pool over `db`, on a loopback port, and the sink it
/// writes; the service stops when the sender is dropped.
async fn instance(db: &TestDatabase) -> (SocketAddr, PgTelemetrySink, watch::Sender<bool>) {
    let sink = PgTelemetrySink::new(PgJobQueue::new(pool_on(db)));
    let record = project::record("widgets", &[("acme/widgets", "main")], "acme/widgets");
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a loopback port");
    let addr = listener.local_addr().expect("the port is bound");
    let (stop, stop_rx) = watch::channel(false);
    let service = DevelopmentRunnerService::new(
        record,
        &GitHost::default(),
        BeeTokens::Unavailable(MintError::KeyEnv(KeyStoreError::NoHome)),
        Arc::new(MemoryHeadShapes::new()),
        Arc::new(sink.clone()),
        stop_rx.clone(),
    );
    tokio::spawn(serve_grpc(listener, service, stopped(stop_rx)));
    (addr, sink, stop)
}

#[tokio::test]
async fn a_sample_sent_to_one_instance_is_read_by_another() {
    let setup = Setup::new().await;
    let (a, _sink_a, _stop_a) = instance(&setup.db).await;
    let (_b, sink_b, _stop_b) = instance(&setup.db).await;

    let channel = Endpoint::from_shared(format!("http://{a}"))
        .expect("a valid address")
        .connect()
        .await
        .expect("instance A accepts connections");
    let mut client = RunnerServiceClient::new(channel);
    let (out, requests) = mpsc::unbounded_channel();
    let mut inbound = client
        .connect(UnboundedReceiverStream::new(requests))
        .await
        .expect("a headerless Connect is accepted")
        .into_inner();
    let send = |body| {
        out.send(ConnectRequest { body: Some(body) })
            .expect("the stream is open");
    };
    send(connect_request::Body::Hello(Hello {
        runner_version: "0.1.0".to_owned(),
        outbox_epoch: "epoch-1".to_owned(),
        mode: RunnerMode::Observer.into(),
        workers_total: 1,
        host: "localhost".to_owned(),
        os: "macos".to_owned(),
        arch: "aarch64".to_owned(),
        ..Hello::default()
    }));
    let ack = tokio::time::timeout(Duration::from_secs(10), inbound.message())
        .await
        .expect("instance A answers in time")
        .expect("the stream does not fail")
        .expect("the stream does not end");
    assert!(matches!(
        ack.body,
        Some(connect_response::Body::HelloAck(ref ack))
            if matches!(ack.result, Some(hello_ack::Result::Accepted(_)))
    ));
    let export = metrics_export(&[1_800_000_000_000_000_000]);
    send(connect_request::Body::Telemetry(Telemetry {
        metrics: Some(export.clone()),
    }));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let stored = loop {
        let stored = sink_b.read().await.expect("instance B reads");
        if !stored.is_empty() {
            break stored;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "instance B reads the sample in time"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert!(stored[0].runner_id.starts_with("dev-"), "{stored:?}");
    assert_eq!(otlp::metrics_from_bytes(&stored[0].bytes), Ok(export));
}
