//! The plane's side of an observer runner against a real database, driven by a local fake
//! observer: events and records stored with an acknowledgement equal to the highest committed
//! seq, replay after a reconnect without duplicates, a claim refused after an observe-mode
//! hello, ingest stopped at the first item whose blobs the plane lacks, a rolled-back event
//! neither stored nor acknowledged, a malformed digest refused after the earlier seqs commit,
//! ingest refused for a runner that is not observing, a revocation during ingest, and the
//! `runner_service` migration's revert.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::future::Future;
use std::time::{Duration, Instant, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::blob::DEFAULT_MAX_BLOB_BYTES;
use mintswarm_core::migrations;
use mintswarm_core::queue::{PgJobQueue, PgJobQueueError};
use mintswarm_core::runner_link::{
    ClaimAnswer, ClaimRefusal, DEFAULT_MAX_IN_FLIGHT_BYTES, DEFAULT_MAX_IN_FLIGHT_EVENTS,
    DEFAULT_MAX_MESSAGE_BYTES, EventError, HelloOutcome, Ingested, LinkSettings, NeedBlobs,
    ObservedEvent, RecordMeta, RunnerLink, RunnerLinkError, SessionLimits,
};
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::ids::{AttemptId, JobId, LeaseEpoch, ProjectId, RunnerId};
use mintswarm_domain::records::RecordKind;
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::runner::v1::{Harness, Hello, RunnerMode, StepKind};
use tokio_postgres::{Client, NoTls};

const PROJECT: &str = "p";
const LEASE: Duration = Duration::from_secs(60);
const CLAIM_WAIT: Duration = Duration::from_millis(50);

/// The bound on every wait.
const DEADLINE: Duration = Duration::from_secs(15);

const UP: &str =
    include_str!("../migrations/mintswarm/migrations/20261204014144_runner_service.up.sql");
const DOWN: &str =
    include_str!("../migrations/mintswarm/migrations/20261204014144_runner_service.down.sql");

fn pool_on(db: &TestDatabase) -> Pool {
    Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(8)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

async fn connect(db: &TestDatabase) -> Client {
    let (client, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    client
}

/// A migrated database with project [`PROJECT`], a runner link on it, a pool and an admin
/// connection.
async fn setup() -> (TestDatabase, RunnerLink, Pool, Client) {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let admin = connect(&db).await;
    admin
        .execute(
            "INSERT INTO mintswarm.projects \
             (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
            &[&PROJECT],
        )
        .await
        .expect("the test database answers");
    let pool = pool_on(&db);
    let link = RunnerLink::start(
        PgJobQueue::new(pool.clone()),
        db.config().clone(),
        "i-1",
        LinkSettings {
            lease: LEASE,
            claim_wait: CLAIM_WAIT,
            poll: Duration::from_millis(50),
        },
        RetrySettings::default(),
        |_| {},
    )
    .with_sources(
        [(ProjectId(PROJECT.into()), Ok(ResolvedSources::default()))]
            .into_iter()
            .collect(),
    );
    (db, link, pool, admin)
}

/// An observer runner, with its outbox and the blobs its items name.
struct FakeObserver {
    runner: RunnerId,
    epoch: String,
    outbox: Vec<ObservedEvent>,
    blobs: Vec<(String, Vec<u8>)>,
}

impl FakeObserver {
    fn new(name: &str, epoch: &str) -> Self {
        Self {
            runner: RunnerId(name.to_owned()),
            epoch: epoch.to_owned(),
            outbox: Vec::new(),
            blobs: Vec::new(),
        }
    }

    /// The seq the next item gets.
    fn next_seq(&self) -> u64 {
        self.outbox.len() as u64 + 1
    }

    /// An item of `kind` at the next seq, about runner job `job` when given.
    fn item(&self, kind: &str, job: Option<&str>) -> ObservedEvent {
        ObservedEvent {
            seq: self.next_seq(),
            at: Some(SystemTime::now()),
            job: job.map(|job| JobId(job.to_owned())),
            attempt: job.map(|_| AttemptId("a-1".to_owned())),
            lease_epoch: job.map(|_| LeaseEpoch(3)),
            kind: kind.to_owned(),
            body: format!("{{\"kind\":\"{kind}\"}}").into_bytes(),
            blobs: Vec::new(),
            record: None,
        }
    }

    /// Adds an event of `kind`, runner-level or about runner job `job`.
    fn event(&mut self, kind: &str, job: Option<&str>) -> u64 {
        let item = self.item(kind, job);
        self.outbox.push(item);
        self.outbox.len() as u64
    }

    /// Adds a record put of `record`, whose bytes it keeps.
    fn record(&mut self, record: &Record) -> u64 {
        let kind = serde_json::to_value(record.kind)
            .expect("a record kind serialises")
            .as_str()
            .expect("a record kind is a string")
            .to_owned();
        let mut item = self.item("record_put", Some(&record.job.0));
        item.attempt = Some(record.attempt.clone());
        item.lease_epoch = Some(record.lease_epoch.clone());
        item.blobs = vec![record.sha256.clone()];
        item.record = Some(RecordMeta {
            kind,
            version: record.version,
            sha256: record.sha256.clone(),
        });
        self.keep(&record.sha256, &record.bytes);
        self.outbox.push(item);
        self.outbox.len() as u64
    }

    /// Adds an artefact put of `bytes` for runner job `job`.
    fn artefact(&mut self, job: &str, bytes: &[u8]) -> u64 {
        let sha256 = sha256_hex(bytes);
        let mut item = self.item("artefact_put", Some(job));
        item.blobs = vec![sha256.clone()];
        self.keep(&sha256, bytes);
        self.outbox.push(item);
        self.outbox.len() as u64
    }

    /// Adds an `AttemptSuspended` naming each of `files` as a checkpoint file.
    fn suspended(&mut self, job: &str, files: &[&[u8]]) -> u64 {
        let mut item = self.item("attempt_suspended", Some(job));
        for bytes in files {
            let sha256 = sha256_hex(bytes);
            item.blobs.push(sha256.clone());
            self.keep(&sha256, bytes);
        }
        self.outbox.push(item);
        self.outbox.len() as u64
    }

    fn keep(&mut self, sha256: &str, bytes: &[u8]) {
        if !self.blobs.iter().any(|(kept, _)| kept == sha256) {
            self.blobs.push((sha256.to_owned(), bytes.to_vec()));
        }
    }

    /// The item at `seq`.
    fn at(&self, seq: u64) -> ObservedEvent {
        self.outbox[usize::try_from(seq - 1).expect("a seq fits")].clone()
    }

    fn hello_message(mode: RunnerMode) -> Hello {
        Hello {
            runner_version: "0.1.0".into(),
            host: "host".into(),
            harnesses: vec![Harness {
                id: "claude".into(),
                version: "1".into(),
                models: vec!["opus".into()],
                ..Harness::default()
            }],
            workers_total: 1,
            mode: mode.into(),
            step_kinds: vec![StepKind::Gates.into()],
            ..Hello::default()
        }
    }

    async fn register(&self, pool: &Pool) {
        register_runner(pool, &ProjectId(PROJECT.into()), &self.runner)
            .await
            .expect("the runner registers");
    }

    /// Says hello in observe mode from its outbox epoch.
    async fn hello(&self, link: &RunnerLink) -> HelloOutcome {
        link.hello(
            &self.runner,
            &Self::hello_message(RunnerMode::Observer),
            &[],
            &self.epoch,
        )
        .await
        .expect("the hello is answered")
    }

    /// The acknowledged seq its hello answers.
    async fn reconnect(&self, link: &RunnerLink) -> u64 {
        match self.hello(link).await {
            HelloOutcome::Accepted { acked_seq, .. } => acked_seq,
            other => panic!("expected an accepted hello, got {other:?}"),
        }
    }

    /// Puts the bytes of every blob it keeps.
    async fn upload(&self, link: &RunnerLink) {
        for (sha256, bytes) in &self.blobs {
            link.put_blob(&self.runner, sha256, bytes)
                .await
                .expect("the blob is stored");
        }
    }

    /// Puts the bytes of the blob `sha256` only.
    async fn upload_one(&self, link: &RunnerLink, sha256: &str) {
        let (_, bytes) = self
            .blobs
            .iter()
            .find(|(kept, _)| kept == sha256)
            .expect("the blob is kept");
        link.put_blob(&self.runner, sha256, bytes)
            .await
            .expect("the blob is stored");
    }

    /// Ingests `items` in one call.
    async fn send(&self, link: &RunnerLink, items: Vec<ObservedEvent>) -> Ingested {
        link.ingest(&self.runner, &self.epoch, items)
            .await
            .expect("the ingest is answered")
    }

    /// Ingests its outbox from seq `from` in batches of `batch`, each answer checked to
    /// acknowledge its batch, and gives the last answer.
    async fn drain(&self, link: &RunnerLink, from: u64, batch: usize) -> Ingested {
        let items: Vec<ObservedEvent> =
            self.outbox[usize::try_from(from - 1).expect("a seq fits")..].to_vec();
        let mut last = None;
        for chunk in items.chunks(batch) {
            let answer = self.send(link, chunk.to_vec()).await;
            assert!(answer.need_blobs.is_none(), "{answer:?}");
            assert!(answer.failed.is_none(), "{answer:?}");
            assert_eq!(
                answer.acked_seq,
                chunk.last().expect("a chunk is not empty").seq
            );
            last = Some(answer);
        }
        last.expect("the outbox is not empty")
    }
}

/// A record a fake runner puts: its job and fence, its kind and version, and its bytes with
/// their sha256.
struct Record {
    job: JobId,
    attempt: AttemptId,
    lease_epoch: LeaseEpoch,
    kind: RecordKind,
    version: u32,
    sha256: String,
    bytes: Vec<u8>,
}

/// A record of `kind` for runner job `job` with `bytes`.
fn record(job: &str, kind: RecordKind, version: u32, bytes: &[u8]) -> Record {
    Record {
        job: JobId(job.to_owned()),
        attempt: AttemptId("a-1".to_owned()),
        lease_epoch: LeaseEpoch(3),
        kind,
        version,
        sha256: sha256_hex(bytes),
        bytes: bytes.to_vec(),
    }
}

/// The job log's rows from `runner`'s outbox as (seq, kind, runner job, attempt, lease epoch,
/// job id, project), by seq.
type LogRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

async fn log_rows(admin: &Client, runner: &RunnerId) -> Vec<LogRow> {
    admin
        .query(
            "SELECT runner_seq, kind, runner_job, attempt, lease_epoch, job_id, project_id \
             FROM mintswarm.job_log WHERE runner_id = $1 AND runner_seq IS NOT NULL \
             ORDER BY runner_seq",
            &[&runner.0],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
                row.get(6),
            )
        })
        .collect()
}

/// The seqs of `runner`'s outbox events in the job log, in order.
async fn logged_seqs(admin: &Client, runner: &RunnerId) -> Vec<i64> {
    log_rows(admin, runner)
        .await
        .into_iter()
        .map(|row| row.0)
        .collect()
}

/// The `records` rows of `runner` as (seq, kind, version, sha256, runner job, attempt, lease
/// epoch, source, project), by seq.
type RecordRow = (
    i64,
    String,
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<i64>,
    String,
    Option<String>,
);

async fn record_rows(admin: &Client, runner: &RunnerId) -> Vec<RecordRow> {
    admin
        .query(
            "SELECT runner_seq, kind, version, sha256, runner_job, attempt, lease_epoch, \
                    source, project_id \
             FROM mintswarm.records WHERE runner_id = $1 ORDER BY runner_seq",
            &[&runner.0],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                row.get(4),
                row.get(5),
                row.get(6),
                row.get(7),
                row.get(8),
            )
        })
        .collect()
}

async fn count(admin: &Client, sql: &str, runner: &RunnerId) -> i64 {
    admin
        .query_one(sql, &[&runner.0])
        .await
        .expect("the test database answers")
        .get(0)
}

/// How many job log and `records` rows `runner` has.
async fn row_counts(admin: &Client, runner: &RunnerId) -> (i64, i64) {
    (
        count(
            admin,
            "SELECT count(*) FROM mintswarm.job_log WHERE runner_id = $1",
            runner,
        )
        .await,
        count(
            admin,
            "SELECT count(*) FROM mintswarm.records WHERE runner_id = $1",
            runner,
        )
        .await,
    )
}

async fn blob(admin: &Client, sha256: &str) -> Option<Vec<u8>> {
    admin
        .query_opt(
            "SELECT content FROM mintswarm.blobs WHERE sha256 = $1",
            &[&sha256],
        )
        .await
        .expect("the test database answers")
        .map(|row| row.get(0))
}

/// The expected job log row of an item about runner job `job` with attempt `a-1`, epoch 3.
fn job_row(seq: i64, kind: &str, job: &str) -> LogRow {
    (
        seq,
        kind.to_owned(),
        Some(job.to_owned()),
        Some("a-1".to_owned()),
        Some(3),
        None,
        Some(PROJECT.to_owned()),
    )
}

/// An observer, registered and having said hello, with an outbox of a runner-level event, a
/// job event, two record puts, an artefact put and a closing job event.
async fn full_observer(link: &RunnerLink, pool: &Pool, name: &str) -> FakeObserver {
    let mut fake = FakeObserver::new(name, "epoch-1");
    fake.register(pool).await;
    fake.event("runner_state", None);
    fake.event("attempt_started", Some("j-1"));
    fake.record(&record(
        "j-1",
        RecordKind::Floor,
        2,
        b"{\"floor\":\"clean\"}",
    ));
    fake.record(&record(
        "j-1",
        RecordKind::Decision,
        1,
        b"{\"decision\":\"approve\"}",
    ));
    fake.artefact("j-1", b"# Plan\n");
    fake.event("attempt_ended", Some("j-1"));
    assert_eq!(fake.reconnect(link).await, 0);
    fake
}

#[tokio::test]
async fn a_fake_observers_events_and_records_are_stored_and_acknowledged() {
    let (_db, link, pool, admin) = setup().await;
    let mut fake = FakeObserver::new("o", "epoch-1");
    fake.register(&pool).await;
    match fake.hello(&link).await {
        HelloOutcome::Accepted {
            acked_seq, limits, ..
        } => {
            assert_eq!(acked_seq, 0);
            assert_eq!(
                limits,
                SessionLimits {
                    max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
                    max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
                    max_in_flight_events: DEFAULT_MAX_IN_FLIGHT_EVENTS,
                    max_in_flight_bytes: DEFAULT_MAX_IN_FLIGHT_BYTES,
                    claim_wait: CLAIM_WAIT,
                }
            );
        }
        other => panic!("expected an accepted hello, got {other:?}"),
    }
    // An observer never claims.
    assert_eq!(
        link.claim(&fake.runner, 1).await.unwrap(),
        ClaimAnswer::Refused(ClaimRefusal::Observer)
    );

    let floor = record("j-1", RecordKind::Floor, 2, b"{\"floor\":\"clean\"}");
    let decision = record(
        "j-1",
        RecordKind::Decision,
        1,
        b"{\"decision\":\"approve\"}",
    );
    let artefact: &[u8] = b"# Plan\n";
    fake.event("runner_state", None);
    fake.event("attempt_started", Some("j-1"));
    fake.record(&floor);
    fake.record(&decision);
    fake.artefact("j-1", artefact);
    fake.event("attempt_ended", Some("j-1"));
    fake.upload(&link).await;
    let last = fake.drain(&link, 1, 2).await;
    assert_eq!(last.acked_seq, 6);

    assert_eq!(
        log_rows(&admin, &fake.runner).await,
        [
            (
                1,
                "runner_state".to_owned(),
                None,
                None,
                None,
                None,
                Some(PROJECT.to_owned())
            ),
            job_row(2, "attempt_started", "j-1"),
            job_row(3, "record_put", "j-1"),
            job_row(4, "record_put", "j-1"),
            job_row(5, "artefact_put", "j-1"),
            job_row(6, "attempt_ended", "j-1"),
        ]
    );
    let outbox_epochs: Vec<String> = admin
        .query(
            "SELECT DISTINCT outbox_epoch FROM mintswarm.job_log WHERE runner_id = 'o' \
             AND runner_seq IS NOT NULL",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(outbox_epochs, ["epoch-1"]);
    let record_row = |seq: i64, kind: &str, version: i64, sha256: &str| {
        (
            seq,
            kind.to_owned(),
            version,
            sha256.to_owned(),
            Some("j-1".to_owned()),
            Some("a-1".to_owned()),
            Some(3),
            "runner".to_owned(),
            Some(PROJECT.to_owned()),
        )
    };
    assert_eq!(
        record_rows(&admin, &fake.runner).await,
        [
            record_row(3, "floor", 2, &floor.sha256),
            record_row(4, "decision", 1, &decision.sha256),
        ]
    );
    assert_eq!(blob(&admin, &floor.sha256).await, Some(floor.bytes.clone()));
    assert_eq!(
        blob(&admin, &decision.sha256).await,
        Some(decision.bytes.clone())
    );
    assert_eq!(
        blob(&admin, &sha256_hex(artefact)).await,
        Some(artefact.to_vec())
    );
    // The next hello answers the same acknowledgement.
    assert_eq!(fake.reconnect(&link).await, 6);
}

#[tokio::test]
async fn replaying_acknowledged_events_after_a_reconnect_stores_no_duplicates() {
    let (_db, link, pool, admin) = setup().await;
    let fake = full_observer(&link, &pool, "o").await;
    fake.upload(&link).await;
    let all: Vec<ObservedEvent> = fake.outbox.clone();
    assert_eq!(fake.send(&link, all.clone()).await.acked_seq, 6);
    let counts = row_counts(&admin, &fake.runner).await;
    assert_eq!(counts.1, 2);

    // Reconnect with the same epoch, then replay the whole outbox.
    assert_eq!(fake.reconnect(&link).await, 6);
    let replayed = fake.send(&link, all).await;
    assert_eq!(replayed.acked_seq, 6);
    assert!(replayed.need_blobs.is_none() && replayed.failed.is_none());
    assert_eq!(row_counts(&admin, &fake.runner).await, counts);
    assert_eq!(fake.reconnect(&link).await, 6);

    // A new epoch starts from nothing.
    let fresh = FakeObserver::new("o", "epoch-2");
    assert_eq!(fresh.reconnect(&link).await, 0);
}

#[tokio::test]
async fn the_acknowledgement_stops_at_the_first_item_whose_blobs_are_missing() {
    let (_db, link, pool, admin) = setup().await;
    let mut fake = FakeObserver::new("o", "epoch-1");
    fake.register(&pool).await;
    assert_eq!(fake.reconnect(&link).await, 0);
    let floor = record("j-1", RecordKind::Floor, 1, b"{\"floor\":\"clean\"}");
    let artefact: &[u8] = b"artefact bytes";
    let files: [&[u8]; 2] = [b"checkpoint one", b"checkpoint two"];
    fake.event("attempt_started", Some("j-1"));
    fake.artefact("j-1", artefact);
    fake.record(&floor);
    fake.suspended("j-1", &files);
    fake.event("attempt_ended", Some("j-1"));

    let first = fake.send(&link, fake.outbox.clone()).await;
    assert_eq!(first.acked_seq, 1);
    assert_eq!(
        first.need_blobs,
        Some(NeedBlobs {
            seq: 2,
            sha256: vec![sha256_hex(artefact)],
        })
    );
    assert!(first.failed.is_none());
    assert_eq!(logged_seqs(&admin, &fake.runner).await, [1]);

    fake.upload_one(&link, &sha256_hex(artefact)).await;
    let second = fake.send(&link, fake.outbox[1..].to_vec()).await;
    assert_eq!(second.acked_seq, 2);
    assert_eq!(
        second.need_blobs,
        Some(NeedBlobs {
            seq: 3,
            sha256: vec![floor.sha256.clone()],
        })
    );
    assert_eq!(logged_seqs(&admin, &fake.runner).await, [1, 2]);
    assert!(record_rows(&admin, &fake.runner).await.is_empty());

    fake.upload_one(&link, &floor.sha256).await;
    let third = fake.send(&link, fake.outbox[2..].to_vec()).await;
    assert_eq!(third.acked_seq, 3);
    assert_eq!(
        third.need_blobs,
        Some(NeedBlobs {
            seq: 4,
            sha256: files.iter().map(|bytes| sha256_hex(bytes)).collect(),
        }),
        "every missing digest is named"
    );
    assert_eq!(logged_seqs(&admin, &fake.runner).await, [1, 2, 3]);

    fake.upload(&link).await;
    let last = fake.send(&link, fake.outbox[3..].to_vec()).await;
    assert_eq!(last.acked_seq, 5);
    assert!(last.need_blobs.is_none() && last.failed.is_none());

    // A gap holds the acknowledgement back until it is filled.
    let mut gapped = FakeObserver::new("o", "epoch-2");
    for kind in ["one", "two", "three", "four"] {
        gapped.event(kind, None);
    }
    let held = gapped
        .send(&link, vec![gapped.at(1), gapped.at(2), gapped.at(4)])
        .await;
    assert_eq!(held.acked_seq, 2);
    assert!(held.need_blobs.is_none() && held.failed.is_none());
    // The watermark moves one seq at a time, so the runner replays from the acknowledgement:
    // the stored seq 4 comes again as a duplicate and is acknowledged then.
    assert_eq!(gapped.send(&link, vec![gapped.at(3)]).await.acked_seq, 3);
    assert_eq!(gapped.send(&link, vec![gapped.at(4)]).await.acked_seq, 4);
    assert_eq!(
        count(
            &admin,
            "SELECT count(*) FROM mintswarm.job_log WHERE runner_id = $1 \
             AND outbox_epoch = 'epoch-2'",
            &gapped.runner,
        )
        .await,
        4
    );
}

#[tokio::test]
async fn a_rolled_back_event_is_neither_stored_nor_acknowledged() {
    let (_db, link, pool, admin) = setup().await;
    let mut fake = FakeObserver::new("o", "epoch-1");
    fake.register(&pool).await;
    assert_eq!(fake.reconnect(&link).await, 0);
    admin
        .batch_execute(
            "CREATE FUNCTION mintswarm.refuse_record_put() RETURNS trigger \
             LANGUAGE plpgsql AS $$ BEGIN \
               IF NEW.kind = 'record_put' THEN RAISE EXCEPTION 'injected'; END IF; \
               RETURN NEW; END $$; \
             CREATE TRIGGER refuse BEFORE INSERT ON mintswarm.job_log \
             FOR EACH ROW EXECUTE FUNCTION mintswarm.refuse_record_put();",
        )
        .await
        .expect("the fault is injected");
    let floor = record("j-1", RecordKind::Floor, 1, b"{\"floor\":\"clean\"}");
    fake.event("attempt_started", Some("j-1"));
    fake.record(&floor);
    fake.event("attempt_ended", Some("j-1"));
    fake.upload(&link).await;

    let answer = fake.send(&link, fake.outbox.clone()).await;
    assert_eq!(answer.acked_seq, 1);
    let failed = answer.failed.expect("the record put failed");
    assert_eq!(failed.seq, 2);
    assert!(matches!(failed.error, EventError::Log(_)), "{failed:?}");
    assert!(answer.need_blobs.is_none());
    assert_eq!(logged_seqs(&admin, &fake.runner).await, [1]);
    assert!(
        record_rows(&admin, &fake.runner).await.is_empty(),
        "the records row rolled back with its event"
    );

    admin
        .batch_execute("DROP TRIGGER refuse ON mintswarm.job_log")
        .await
        .expect("the fault is removed");
    let retried = fake.send(&link, fake.outbox[1..].to_vec()).await;
    assert_eq!(retried.acked_seq, 3);
    assert!(retried.failed.is_none());
    assert_eq!(record_rows(&admin, &fake.runner).await.len(), 1);
}

#[tokio::test]
async fn a_malformed_digest_is_refused_after_the_earlier_seqs_commit() {
    let (_db, link, pool, admin) = setup().await;
    let mut fake = FakeObserver::new("o", "epoch-1");
    fake.register(&pool).await;
    assert_eq!(fake.reconnect(&link).await, 0);
    fake.event("runner_state", None);
    fake.event("attempt_started", Some("j-1"));
    let mut bad = record("j-1", RecordKind::Floor, 1, b"{}");
    bad.sha256 = "NOT-A-DIGEST".to_owned();
    fake.record(&bad);
    let answer = fake.send(&link, fake.outbox.clone()).await;
    assert_eq!(answer.acked_seq, 2);
    let failed = answer.failed.expect("the record put is refused");
    assert_eq!(failed.seq, 3);
    assert!(
        matches!(&failed.error, EventError::MalformedDigest(digest) if digest == "NOT-A-DIGEST"),
        "{failed:?}"
    );
    assert_eq!(logged_seqs(&admin, &fake.runner).await, [1, 2]);
    assert!(record_rows(&admin, &fake.runner).await.is_empty());
}

#[tokio::test]
async fn ingest_from_a_worker_runner_is_refused() {
    let (_db, link, pool, admin) = setup().await;
    let mut fake = FakeObserver::new("w", "epoch-1");
    fake.register(&pool).await;
    fake.event("runner_state", None);

    // A runner that never said hello has the default worker mode.
    let silent = link
        .ingest(&fake.runner, &fake.epoch, fake.outbox.clone())
        .await;
    assert!(
        matches!(&silent, Err(RunnerLinkError::NotObserving(runner)) if runner.0 == "w"),
        "{silent:?}"
    );

    let accepted = link
        .hello(
            &fake.runner,
            &FakeObserver::hello_message(RunnerMode::Worker),
            &[],
            &fake.epoch,
        )
        .await
        .unwrap();
    assert!(
        matches!(accepted, HelloOutcome::Accepted { .. }),
        "{accepted:?}"
    );
    let refused = link
        .ingest(&fake.runner, &fake.epoch, fake.outbox.clone())
        .await;
    assert!(
        matches!(&refused, Err(RunnerLinkError::NotObserving(runner)) if runner.0 == "w"),
        "{refused:?}"
    );
    assert_eq!(row_counts(&admin, &fake.runner).await.1, 0);
    assert!(logged_seqs(&admin, &fake.runner).await.is_empty());

    let unknown = link
        .ingest(&RunnerId("nobody".into()), "epoch-1", Vec::new())
        .await;
    assert!(
        matches!(unknown, Err(RunnerLinkError::UnknownRunner(_))),
        "{unknown:?}"
    );
}

/// Runs `call` while a revocation of `runner` holds the runner's row in an open transaction on a
/// connection of its own, and commits the revocation once `call` waits on that row's lock.
async fn revoked_while_waiting<T>(
    db: &TestDatabase,
    admin: &Client,
    runner: &RunnerId,
    call: impl Future<Output = T>,
) -> T {
    let revoker = connect(db).await;
    revoker
        .execute("BEGIN", &[])
        .await
        .expect("the test database answers");
    revoker
        .execute(
            "UPDATE mintswarm.runners \
             SET revoked_at = statement_timestamp(), connected_instance = NULL \
             WHERE runner_id = $1",
            &[&runner.0],
        )
        .await
        .expect("the revocation is written");
    let commit = async {
        let start = Instant::now();
        loop {
            let waiting: i64 = admin
                .query_one(
                    "SELECT count(*) FROM pg_stat_activity \
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                    &[],
                )
                .await
                .expect("the test database answers")
                .get(0);
            if waiting > 0 {
                break;
            }
            assert!(
                start.elapsed() < DEADLINE,
                "timed out waiting for the lock wait"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        revoker
            .execute("COMMIT", &[])
            .await
            .expect("the revocation commits");
    };
    let (result, ()) = tokio::join!(call, commit);
    result
}

#[tokio::test]
async fn a_revocation_during_ingest_stops_it_with_the_committed_watermark() {
    let (db, link, pool, admin) = setup().await;
    let mut fake = FakeObserver::new("o", "epoch-1");
    fake.register(&pool).await;
    assert_eq!(fake.reconnect(&link).await, 0);
    fake.event("runner_state", None);
    fake.event("attempt_started", Some("j-1"));
    fake.event("attempt_ended", Some("j-1"));
    assert_eq!(fake.send(&link, vec![fake.at(1)]).await.acked_seq, 1);

    let answer = revoked_while_waiting(
        &db,
        &admin,
        &fake.runner,
        fake.send(&link, fake.outbox[1..].to_vec()),
    )
    .await;
    assert_eq!(answer.acked_seq, 1);
    let failed = answer.failed.expect("the event after the revocation fails");
    assert_eq!(failed.seq, 2);
    assert!(matches!(failed.error, EventError::Revoked), "{failed:?}");
    assert_eq!(logged_seqs(&admin, &fake.runner).await, [1]);

    let refused = link
        .ingest(&fake.runner, &fake.epoch, vec![fake.at(2)])
        .await;
    assert!(
        matches!(&refused, Err(RunnerLinkError::Revoked(runner)) if runner.0 == "o"),
        "{refused:?}"
    );
}

// The migration.

/// The `mintswarm` schema as the catalog holds it: its relations, their columns, constraints
/// and indexes, each as one line, sorted. Column positions are left out: a re-added column
/// takes a new one.
async fn catalog(admin: &Client) -> Vec<String> {
    admin
        .query(
            "SELECT 'relation ' || c.relname || ' ' || c.relkind::text \
             FROM pg_class c WHERE c.relnamespace = 'mintswarm'::regnamespace \
             UNION ALL \
             SELECT 'column ' || c.relname || '.' || a.attname || ' ' \
                 || format_type(a.atttypid, a.atttypmod) || ' ' || a.attnotnull::text || ' ' \
                 || a.attidentity::text || ' ' || coalesce(pg_get_expr(d.adbin, d.adrelid), '') \
             FROM pg_attribute a \
             JOIN pg_class c ON c.oid = a.attrelid \
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
             WHERE c.relnamespace = 'mintswarm'::regnamespace AND c.relkind = 'r' \
                 AND a.attnum > 0 AND NOT a.attisdropped \
             UNION ALL \
             SELECT 'constraint ' || c.relname || '.' || k.conname || ' ' \
                 || pg_get_constraintdef(k.oid) \
             FROM pg_constraint k JOIN pg_class c ON c.oid = k.conrelid \
             WHERE k.connamespace = 'mintswarm'::regnamespace \
             UNION ALL \
             SELECT 'index ' || indexdef FROM pg_indexes WHERE schemaname = 'mintswarm' \
             ORDER BY 1",
            &[],
        )
        .await
        .expect("the test database answers")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

/// Runs migration text `sql` on `admin` in one transaction, in the `mintswarm` schema.
async fn run_migration(admin: &Client, sql: &str, what: &str) {
    admin
        .batch_execute(&format!(
            "BEGIN; SET LOCAL search_path TO mintswarm; {sql} COMMIT;"
        ))
        .await
        .unwrap_or_else(|error| panic!("{what} applies: {error:?}"));
}

#[tokio::test]
async fn the_runner_service_migration_reverts_and_applies_again() {
    let (db, link, pool, admin) = setup().await;
    // Rows in every changed table, which the down migration must clear or keep.
    let fake = full_observer(&link, &pool, "o").await;
    fake.upload(&link).await;
    assert_eq!(fake.send(&link, fake.outbox.clone()).await.acked_seq, 6);
    let queue = PgJobQueue::new(pool_on(&db));
    queue.schema_ready().await.expect("the schema is ready");
    let before = catalog(&admin).await;
    for round in 0..2 {
        run_migration(&admin, DOWN, "the down migration").await;
        assert!(
            matches!(
                queue.schema_ready().await,
                Err(PgJobQueueError::NotMigrated)
            ),
            "round {round}"
        );
        assert!(
            !catalog(&admin).await.iter().any(|line| {
                line.starts_with("relation records")
                    || line.contains("runner_job")
                    || line.contains("runners.revoked_at")
            }),
            "round {round}"
        );
        run_migration(&admin, UP, "the up migration").await;
        assert_eq!(catalog(&admin).await, before, "round {round}");
        queue.schema_ready().await.expect("the schema is ready");
    }
}
