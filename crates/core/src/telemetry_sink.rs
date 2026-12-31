//! The telemetry sink: the plane's store of the `Telemetry` samples runners send.
//!
//! A sample is one runner's metrics export, kept as the protobuf bytes and latest data-point time
//! that `proto::otlp::metrics_sample` gives, so the plane never names an OTLP type, under the
//! runner's id and the time the plane received it. The id is plain text with no link to the
//! runner registry, so a development plane's unrecorded `dev-` ids are accepted.
//!
//! - **The clock.** The received time is the Postgres `statement_timestamp()` of the write, and
//!   the window and the expiry are measured against the same clock, so every instance sharing the
//!   database applies them alike.
//! - **The window.** Each write deletes that runner's samples received more than [`WINDOW`]
//!   before it. The sample written is always the runner's newest and stays, so a runner keeps its
//!   latest sample however old it grows, until the expiry.
//! - **The expiry.** Each write, of any runner, also deletes every sample of each runner whose
//!   newest sample was received more than [`EXPIRY`] before it.
//! - **The read** gives every sample of every runner whose newest sample is within the expiry,
//!   newest first, so a runner past the expiry is left out between writes too.
//!
//! [`PgTelemetrySink`] keeps the samples in the `runner_telemetry` table on the job queue's pool.
//! Its write and its read are single statements outside the queue's lock, each waiting for its
//! answer no longer than the queue's statement limit. They take no advisory lock and are never
//! sent inside a transaction that holds the queue's lock or the facts head. A write whose answer
//! is missing may have happened ([`TelemetrySinkError::may_have_committed`]).
//!
//! [`MemoryTelemetrySink`] keeps every sample in memory, for tests: it applies neither the window
//! nor the expiry, which live only in the Postgres statements.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use uuid::Uuid;

use crate::limited::{LimitedClient, StatementError, Unanswered};
use crate::queue::PgJobQueue;

/// How far back a write keeps its runner's samples: 15 minutes.
pub const WINDOW: Duration = Duration::from_secs(15 * 60);

/// How long a runner's samples are kept after its newest one: one hour.
pub const EXPIRY: Duration = Duration::from_secs(60 * 60);

/// One sample a runner sent, as the sink is given it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerSample {
    /// The runner's id.
    pub runner_id: String,
    /// The protobuf bytes of the metrics export.
    pub bytes: Vec<u8>,
    /// The export's latest data-point time, when it has one.
    pub latest_point: Option<SystemTime>,
}

/// One sample as the sink keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSample {
    /// The runner's id.
    pub runner_id: String,
    /// When the plane received it.
    pub received_at: SystemTime,
    /// The export's latest data-point time, when it has one.
    pub latest_point: Option<SystemTime>,
    /// The protobuf bytes of the metrics export.
    pub bytes: Vec<u8>,
}

/// What went wrong in a telemetry sink.
#[derive(Debug, thiserror::Error)]
pub enum TelemetrySinkError {
    /// No connection could be taken from the pool.
    #[error("no database connection: {0}")]
    Pool(#[from] deadpool_postgres::PoolError),
    /// A statement failed.
    #[error("the telemetry sink statement failed: {0}")]
    Postgres(#[from] tokio_postgres::Error),
    /// A statement got no answer in time, and the connection is closed. A write may have
    /// happened all the same.
    #[error("the telemetry sink statement got no answer: {0}")]
    Unanswered(#[source] Unanswered),
}

impl TelemetrySinkError {
    /// Whether a write that failed this way may have happened all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for TelemetrySinkError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Postgres(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// A future a [`TelemetrySink`] returns.
pub type SinkFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, TelemetrySinkError>> + Send + 'a>>;

/// The store of the runners' `Telemetry` samples.
pub trait TelemetrySink: std::fmt::Debug + Send + Sync {
    /// Stores `sample`, pruning as the module doc describes.
    fn write(&self, sample: RunnerSample) -> SinkFuture<'_, ()>;

    /// Every sample of every runner within the expiry, newest first.
    fn read(&self) -> SinkFuture<'_, Vec<StoredSample>>;
}

/// The telemetry sink in Postgres, on the job queue's pool.
#[derive(Clone, Debug)]
pub struct PgTelemetrySink {
    queue: PgJobQueue,
}

impl PgTelemetrySink {
    /// The sink in the database of `queue`.
    pub fn new(queue: PgJobQueue) -> Self {
        Self { queue }
    }

    /// A pooled connection of the queue under its statement limit.
    async fn client(&self) -> Result<LimitedClient, TelemetrySinkError> {
        let object = self.queue.pool().get().await?;
        Ok(LimitedClient::new(
            object,
            self.queue.bounds().statement_limit(),
        ))
    }
}

/// Inserts a sample, deletes its runner's samples older than the window (`$5` seconds) and every
/// sample of each other runner whose newest sample is older than the expiry (`$6` seconds). The
/// deletes see the table as it was before the statement, so the new row is never one of theirs.
const WRITE: &str = "WITH windowed AS ( \
         DELETE FROM mintswarm.runner_telemetry \
         WHERE runner_id = $2 \
         AND received_at < statement_timestamp() - $5::float8 * interval '1 second' \
     ), expired AS ( \
         DELETE FROM mintswarm.runner_telemetry \
         WHERE runner_id <> $2 AND runner_id IN ( \
             SELECT runner_id FROM mintswarm.runner_telemetry GROUP BY runner_id \
             HAVING max(received_at) \
                 < statement_timestamp() - $6::float8 * interval '1 second') \
     ) \
     INSERT INTO mintswarm.runner_telemetry \
     (sample_id, runner_id, received_at, latest_point, bytes) \
     VALUES ($1, $2, statement_timestamp(), $3, $4)";

/// Every sample of each runner whose newest sample is within the expiry (`$1` seconds), newest
/// first.
const READ: &str = "SELECT runner_id, received_at, latest_point, bytes \
     FROM mintswarm.runner_telemetry \
     WHERE runner_id IN ( \
         SELECT runner_id FROM mintswarm.runner_telemetry GROUP BY runner_id \
         HAVING max(received_at) \
             >= statement_timestamp() - $1::float8 * interval '1 second') \
     ORDER BY received_at DESC, sample_id DESC";

impl TelemetrySink for PgTelemetrySink {
    fn write(&self, sample: RunnerSample) -> SinkFuture<'_, ()> {
        Box::pin(async move {
            let client = self.client().await?;
            client
                .autocommit(async {
                    let statement = client.prepare_cached(WRITE).await?;
                    client
                        .execute(
                            &statement,
                            &[
                                &Uuid::now_v7(),
                                &sample.runner_id,
                                &sample.latest_point,
                                &sample.bytes,
                                &WINDOW.as_secs_f64(),
                                &EXPIRY.as_secs_f64(),
                            ],
                        )
                        .await
                })
                .await?;
            Ok(())
        })
    }

    fn read(&self) -> SinkFuture<'_, Vec<StoredSample>> {
        Box::pin(async move {
            let client = self.client().await?;
            let statement = client.prepare_cached(READ).await?;
            let rows = client.query(&statement, &[&EXPIRY.as_secs_f64()]).await?;
            Ok(rows
                .iter()
                .map(|row| StoredSample {
                    runner_id: row.get(0),
                    received_at: row.get(1),
                    latest_point: row.get(2),
                    bytes: row.get(3),
                })
                .collect())
        })
    }
}

/// A telemetry sink in memory, for tests: it keeps every sample written, stamped with the time
/// of the write, and applies neither the window nor the expiry.
#[derive(Clone, Debug, Default)]
pub struct MemoryTelemetrySink {
    samples: Arc<Mutex<Vec<StoredSample>>>,
}

impl MemoryTelemetrySink {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<StoredSample>> {
        self.samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl TelemetrySink for MemoryTelemetrySink {
    fn write(&self, sample: RunnerSample) -> SinkFuture<'_, ()> {
        self.lock().push(StoredSample {
            runner_id: sample.runner_id,
            received_at: SystemTime::now(),
            latest_point: sample.latest_point,
            bytes: sample.bytes,
        });
        Box::pin(async { Ok(()) })
    }

    fn read(&self) -> SinkFuture<'_, Vec<StoredSample>> {
        let samples = self.lock().iter().rev().cloned().collect();
        Box::pin(async move { Ok(samples) })
    }
}
