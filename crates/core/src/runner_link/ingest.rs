//! Observe-mode ingest (design §4.2 of #155): an observer's outbox events, stored in the job log
//! in order, one READ COMMITTED transaction each, and the records among them indexed in
//! `records`, in the same transaction as their event.
//!
//! - **Blobs first.** An item that names a blob the plane lacks stops ingest at its seq, and the
//!   answer names every missing digest. Nothing is stored or acknowledged for that seq or any
//!   after it, so the acknowledgement never covers bytes the plane does not hold.
//! - **Acknowledgement.** The answer always carries the committed watermark, read back after
//!   the last transaction, whichever way ingest stopped. An event whose transaction failed is
//!   reported with its error beside it, and the watermark never covers it.
//! - **Revocation.** Each event's transaction locks the runner's row `FOR SHARE` before any
//!   other lock. A revocation that commits during the call stops ingest at the next event, which
//!   is reported as failed with [`EventError::Revoked`]; the call does not fail, so the answer
//!   still carries the watermark of what committed before.
//! - **Fences.** An observer's attempts are its own: the plane holds no lease for them. Observed
//!   events and records are stored with their attempt and lease epoch as given, without the
//!   stale-fence drop that serve mode applies, and only a runner whose last `Hello` was in
//!   observe mode may send them.
//! - **Rows.** An observed event has no plane job: it is a runner-level row of the job log with
//!   the runner's own job id in `runner_job`, which retention never folds.

use std::time::SystemTime;

use deadpool_postgres::PoolError;
use mintswarm_domain::ids::{AttemptId, JobId, LeaseEpoch, RunnerId};
use mintswarm_proto::runner::v1::RunnerMode;

use super::{RunnerLink, RunnerLinkError};
use crate::blob::{BlobStore, PgBlobError, well_formed};
use crate::job_log::{NewEvent, PgJobLog, PgJobLogError, Source};
use crate::limited::{Ending, LimitedTx, SessionFailure};
use crate::queue::StatementError;
use crate::registry::RunnerRegistration;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// Locks the row of runner `$1` `FOR SHARE` when it is not revoked; no row otherwise.
const SHARE_LIVE_RUNNER: &str = "SELECT 1 FROM mintswarm.runners \
     WHERE runner_id = $1::text AND revoked_at IS NULL FOR SHARE";

/// Stores the record put at runner `$7`'s outbox position `$8`, `$9`, unless that position is
/// stored already: its sha256 `$1`, runner job `$2`, project `$3`, kind `$4`, version `$5`,
/// attempt `$6` and lease epoch `$10`.
const INSERT_RECORD: &str = "INSERT INTO mintswarm.records \
     (sha256, job_id, runner_job, project_id, kind, version, source, runner_id, outbox_epoch, \
      runner_seq, attempt, lease_epoch) \
     VALUES ($1::text, NULL, $2::text, $3::text, $4::text, $5::bigint, 'runner', $7::text, \
             $8::text, $9::bigint, $6::text, $10::bigint) \
     ON CONFLICT (runner_id, outbox_epoch, runner_seq) DO NOTHING";

/// The record an observed item puts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordMeta {
    /// The record's kind, as the wire names it.
    pub kind: String,
    /// The record's schema version.
    pub version: u32,
    /// The sha256 of the record's bytes, which the blob store must hold.
    pub sha256: String,
}

/// One item of an observer's outbox, as the transport received it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedEvent {
    /// Its position in the runner's outbox, from 1.
    pub seq: u64,
    /// When the runner says it happened.
    pub at: Option<SystemTime>,
    /// The runner's own job id, when the item is about a job.
    pub job: Option<JobId>,
    /// The attempt it belongs to, as given.
    pub attempt: Option<AttemptId>,
    /// The attempt's lease epoch, as given.
    pub lease_epoch: Option<LeaseEpoch>,
    /// The name of the wire's body case.
    pub kind: String,
    /// The body, as received.
    pub body: Vec<u8>,
    /// Every sha256 the item names, which the plane must hold before it is stored: a record
    /// put's or an artefact put's digest, or each checkpoint file of an `AttemptSuspended`. The
    /// transport fills it.
    pub blobs: Vec<String>,
    /// The record a record put puts; its sha256 is also among `blobs`.
    pub record: Option<RecordMeta>,
}

/// Why one event was not stored.
#[derive(Debug, thiserror::Error)]
pub enum EventError {
    /// A digest the item names is not 64 lowercase hex characters.
    #[error("the digest {0:?} is not 64 lowercase hex characters")]
    MalformedDigest(String),
    /// The job log failed, or the event's transaction did.
    #[error("the job log failed")]
    Log(#[source] PgJobLogError),
    /// The record's row could not be stored.
    #[error("the records table failed")]
    Records(#[source] tokio_postgres::Error),
    /// No connection could be taken from the pool.
    #[error("no connection to the plane's database")]
    Pool(#[source] PoolError),
    /// The blob store failed.
    #[error("the blob store failed")]
    Blob(#[source] PgBlobError),
    /// The runner was revoked during the call; nothing was stored for this event.
    #[error("the runner was revoked")]
    Revoked,
}

impl EventError {
    /// Whether the event may have been stored all the same: its transaction's commit got no
    /// answer.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Log(error) => error.may_have_committed(),
            _ => false,
        }
    }
}

impl From<StatementError> for EventError {
    /// A statement's error as the job log's, which the event's transaction is.
    fn from(error: StatementError) -> Self {
        Self::Log(error.into())
    }
}

impl SessionFailure for EventError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Log(error) => error.keeps_session(),
            Self::Records(error) => error.code().is_some(),
            Self::Pool(_) => false,
            Self::Revoked | Self::MalformedDigest(_) | Self::Blob(_) => true,
        }
    }
}

/// The first item whose blobs the plane lacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedBlobs {
    /// Its seq.
    pub seq: u64,
    /// Every digest it names that the plane lacks, in the order it names them.
    pub sha256: Vec<String>,
}

/// The event whose transaction failed.
#[derive(Debug)]
pub struct FailedEvent {
    /// Its seq.
    pub seq: u64,
    /// Why.
    pub error: EventError,
}

/// What an ingest did.
#[derive(Debug)]
pub struct Ingested {
    /// The committed acknowledgement watermark of the runner's outbox epoch, 0 when nothing is
    /// acknowledged.
    pub acked_seq: u64,
    /// The item ingest stopped at because the plane lacks blobs it names, if any.
    pub need_blobs: Option<NeedBlobs>,
    /// The event ingest stopped at because it failed, if any.
    pub failed: Option<FailedEvent>,
}

/// Why ingest stopped at an event.
enum Stop {
    NeedBlobs(NeedBlobs),
    Failed(FailedEvent),
}

/// Every digest `event` names, its record's included, each once, in order.
fn digests(event: &ObservedEvent) -> Vec<&str> {
    let mut named: Vec<&str> = Vec::new();
    let record = event.record.as_ref().map(|record| record.sha256.as_str());
    for sha256 in event.blobs.iter().map(String::as_str).chain(record) {
        if !named.contains(&sha256) {
            named.push(sha256);
        }
    }
    named
}

/// `value` as a `bigint`, or [`EventError::Log`] with [`PgJobLogError::OutOfRange`] naming
/// `what` above `i64::MAX`.
fn to_bigint(value: u64, what: &'static str) -> Result<i64, EventError> {
    i64::try_from(value).map_err(|_| EventError::Log(PgJobLogError::OutOfRange(what)))
}

impl RunnerLink {
    /// Stores the outbox items `events` of observer `runner`'s outbox epoch `outbox_epoch`, in
    /// order, and answers the committed acknowledgement watermark.
    ///
    /// Fails, having stored nothing, with [`RunnerLinkError::UnknownRunner`] for a runner that
    /// is not registered, [`RunnerLinkError::Revoked`] for a revoked one and
    /// [`RunnerLinkError::NotObserving`] for one whose last `Hello` was not in observe mode,
    /// one that never said hello included. Then, for each event:
    ///
    /// 1. A digest it names that is not 64 lowercase hex stops ingest, reported as failed with
    ///    [`EventError::MalformedDigest`].
    /// 2. When the blob store lacks any digest it names, ingest stops and answers
    ///    [`NeedBlobs`] for its seq with every missing digest; nothing is stored or
    ///    acknowledged for it or any seq after it.
    /// 3. Otherwise one READ COMMITTED transaction stores a record put's `records` row, then
    ///    appends the event to the job log as a runner-level row of the runner's project, with
    ///    the runner's job id in `runner_job`, and commits. A replayed position stores nothing
    ///    new. The transaction first locks the runner's row `FOR SHARE`, before any other lock:
    ///    when the runner was revoked since the call began, it stores nothing and ingest stops,
    ///    reporting the event as failed with [`EventError::Revoked`]. When a statement fails,
    ///    nothing of the event is stored and ingest stops, reporting the event as failed. Each
    ///    answer is waited for no longer than the job queue's lock wait and answer margin.
    ///
    /// A commit that got no answer may have happened all the same: the event is reported as
    /// failed with an error for which [`EventError::may_have_committed`] is true. A resent
    /// event is then stored once, deduplicated by its outbox position, and the watermark read
    /// back counts it.
    ///
    /// The watermark is read back after the last event, so the answer always holds what was
    /// committed.
    pub async fn ingest(
        &self,
        runner: &RunnerId,
        outbox_epoch: &str,
        events: Vec<ObservedEvent>,
    ) -> Result<Ingested, RunnerLinkError> {
        let registration = self.admitted(runner).await?;
        let presence = self
            .queue
            .runner_presence(runner)
            .await?
            .ok_or_else(|| RunnerLinkError::UnknownRunner(runner.clone()))?;
        if presence.mode != RunnerMode::Observer {
            return Err(RunnerLinkError::NotObserving(runner.clone()));
        }
        let mut stop = None;
        for event in events {
            if let Err(stopped) = self
                .ingest_one(runner, outbox_epoch, &registration, event)
                .await
            {
                stop = Some(stopped);
                break;
            }
        }
        let acked_seq = self
            .log
            .acked_seq(runner, outbox_epoch)
            .await
            .map_err(RunnerLinkError::Log)?
            .unwrap_or(0);
        let (need_blobs, failed) = match stop {
            None => (None, None),
            Some(Stop::NeedBlobs(need)) => (Some(need), None),
            Some(Stop::Failed(failed)) => (None, Some(failed)),
        };
        Ok(Ingested {
            acked_seq,
            need_blobs,
            failed,
        })
    }

    /// Checks one event's blobs, then stores it in a transaction of its own.
    async fn ingest_one(
        &self,
        runner: &RunnerId,
        outbox_epoch: &str,
        registration: &RunnerRegistration,
        event: ObservedEvent,
    ) -> Result<(), Stop> {
        let seq = event.seq;
        let failed = |error| Stop::Failed(FailedEvent { seq, error });
        let named = digests(&event);
        if let Some(malformed) = named.iter().find(|sha256| !well_formed(sha256)) {
            return Err(failed(EventError::MalformedDigest((*malformed).to_owned())));
        }
        let mut missing = Vec::new();
        for sha256 in named {
            let held = self
                .blobs
                .contains(sha256)
                .await
                .map_err(|error| failed(EventError::Blob(error)))?;
            if !held {
                missing.push(sha256.to_owned());
            }
        }
        if !missing.is_empty() {
            return Err(Stop::NeedBlobs(NeedBlobs {
                seq,
                sha256: missing,
            }));
        }
        self.store(runner, outbox_epoch, registration, event)
            .await
            .map_err(failed)
    }

    /// Stores `event` and its record, if it puts one, in one READ COMMITTED transaction, and
    /// commits it.
    async fn store(
        &self,
        runner: &RunnerId,
        outbox_epoch: &str,
        registration: &RunnerRegistration,
        event: ObservedEvent,
    ) -> Result<(), EventError> {
        let object = self.queue.pool().get().await.map_err(EventError::Pool)?;
        let tx = LimitedTx::begin(object, &self.queue.bounds().tx_limits(false)).await?;
        let stored = async {
            // The runner's row lock comes first, before the records row and the job log's head
            // lock, so a revocation commits before this event or after it.
            if tx
                .query_opt(SHARE_LIVE_RUNNER, &[&runner.0])
                .await?
                .is_none()
            {
                return Err(EventError::Revoked);
            }
            if let Some(record) = &event.record {
                insert_record(&tx, runner, outbox_epoch, registration, &event, record).await?;
            }
            let new = NewEvent {
                job_id: None,
                project_id: Some(registration.project.clone()),
                issue: None,
                attempt: event.attempt,
                lease_epoch: event.lease_epoch,
                source: Source::Runner {
                    runner_id: runner.clone(),
                    outbox_epoch: outbox_epoch.to_owned(),
                    runner_seq: event.seq,
                },
                at: event.at,
                kind: event.kind,
                body: event.body,
                runner_job: event.job.map(|job| job.0),
            };
            PgJobLog::append_in(&tx, new)
                .await
                .map_err(EventError::Log)?;
            Ok(Ending::Commit(()))
        }
        .await;
        tx.end(stored).await
    }
}

/// Stores `record`, which `event` puts, at its outbox position in `tx`, unless that position is
/// stored already.
async fn insert_record(
    tx: &LimitedTx,
    runner: &RunnerId,
    outbox_epoch: &str,
    registration: &RunnerRegistration,
    event: &ObservedEvent,
    record: &RecordMeta,
) -> Result<(), EventError> {
    let runner_seq = to_bigint(event.seq, "runner_seq")?;
    let lease_epoch = event
        .lease_epoch
        .as_ref()
        .map(|epoch| to_bigint(epoch.0, "lease_epoch"))
        .transpose()?;
    let version = i64::from(record.version);
    let runner_job = event.job.as_ref().map(|job| job.0.as_str());
    let attempt = event.attempt.as_ref().map(|attempt| attempt.0.as_str());
    tx.execute(
        INSERT_RECORD,
        &[
            &record.sha256,
            &runner_job,
            &registration.project.0,
            &record.kind,
            &version,
            &attempt,
            &runner.0,
            &outbox_epoch,
            &runner_seq,
            &lease_epoch,
        ],
    )
    .await
    .map_err(|error| match error {
        StatementError::Postgres(error) => EventError::Records(error),
        error => error.into(),
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{INSERT_RECORD, ObservedEvent, RecordMeta, SHARE_LIVE_RUNNER, digests};

    fn event(blobs: &[&str], record: Option<&str>) -> ObservedEvent {
        ObservedEvent {
            seq: 1,
            at: None,
            job: None,
            attempt: None,
            lease_epoch: None,
            kind: "record_put".to_owned(),
            body: Vec::new(),
            blobs: blobs.iter().map(|sha| (*sha).to_owned()).collect(),
            record: record.map(|sha256| RecordMeta {
                kind: "floor".to_owned(),
                version: 1,
                sha256: sha256.to_owned(),
            }),
        }
    }

    #[test]
    fn every_named_digest_is_checked_once_in_order() {
        assert_eq!(digests(&event(&["b", "a", "b"], Some("a"))), ["b", "a"]);
        assert_eq!(digests(&event(&[], Some("r"))), ["r"]);
        assert!(digests(&event(&[], None)).is_empty());
    }

    #[test]
    fn the_statements_name_their_tables_in_full_and_read_no_clock() {
        assert!(INSERT_RECORD.contains("INTO mintswarm.records"));
        assert!(SHARE_LIVE_RUNNER.contains("FROM mintswarm.runners"));
        for text in [INSERT_RECORD, SHARE_LIVE_RUNNER] {
            assert!(!text.to_ascii_lowercase().contains("now()"), "{text}");
        }
    }
}
