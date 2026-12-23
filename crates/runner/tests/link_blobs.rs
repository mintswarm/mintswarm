//! The link's blob uploads against a `FakePlane` that checks bearer tokens, from a joined runner:
//! `StatBlobs` and `PutBlob` carry the access token, a put record reaches the plane with its
//! bytes, a blob the plane holds is not uploaded again, `need_blobs` is offered and `NeedBlobs`
//! answered after the plane loses a blob, directives and heartbeats flow while a large upload is
//! held, and malformed blob answers are refused, through a stub that forwards to the fake.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test. A test that reads a count
//! first waits for the count it relies on: the fake acknowledges an event before its `PutBlob`
//! answer returns, so an ack alone never implies a count.

#![cfg(test)]

use std::io::Write;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_domain::ids::Seq;
use mintswarm_proto::fakes::plane::{FakePlane, RunningFakePlane};
use mintswarm_proto::prost_types;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use mintswarm_proto::runner::v1::{
    self as wire, BlobPurpose, ProjectRepository, directive, get_blob_response, runner_event,
};
use mintswarm_runner::daemon::session::link::{BlobCounts, UploadPause};
use mintswarm_runner::daemon::session::{Backoff, Credentials, Link, Session, SessionConfig};
use mintswarm_runner::exec::store::{BlobId, OutboxMode, Store, SystemClock};
use mintswarm_runner::join::{self, ConnectionString};
use mintswarm_runner::plane_auth::RunnerIdentity;
use mintswarm_runner::probe;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::metadata::MetadataValue;
use tonic::transport::server::TcpIncoming;
use tonic::transport::{Channel, Endpoint, Server};
use tonic::{Request, Response, Status, Streaming};

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(30);

/// How long a test waits for something that must not happen.
const QUIET_PERIOD: Duration = Duration::from_millis(200);

/// An hour: the ack delay that holds every `Ack` back for the length of a test.
const HOUR: Duration = Duration::from_secs(3600);

/// The registration token the fake is seeded with.
const REGISTRATION: &str = "registration-token";

/// A well-formed sha256 of no stored blob.
const UNKNOWN_SHA256: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn repositories() -> Vec<ProjectRepository> {
    vec![ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }]
}

/// A fake that checks bearer tokens and takes the registration token, with a heartbeat every
/// second.
fn checking() -> FakePlane {
    FakePlane::new("acme", repositories())
        .registration_token(REGISTRATION, SystemTime::now() + HOUR * 24)
        .heartbeat_seconds(1)
}

/// A log the test reads back.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A runner directory joined to `plane`, and the runner id the plane answered.
async fn joined(plane: &RunningFakePlane) -> (TempDir, PathBuf, String) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::create_dir(&dir).unwrap();
    let payload = json!({"url": plane.url(), "token": REGISTRATION}).to_string();
    let connection = format!("{}{}", join::PREFIX, URL_SAFE_NO_PAD.encode(payload));
    let connection = ConnectionString::decode(&connection).unwrap();
    let runner_id = join::join(&dir, &connection).await.unwrap();
    (tmp, dir, runner_id)
}

/// A runner store in a fresh directory under `tmp`.
fn store(tmp: &Path) -> Arc<Mutex<Store>> {
    let store = Store::open(&tmp.join("store"), SystemClock, OutboxMode::Suppressed).unwrap();
    Arc::new(Mutex::new(store))
}

/// A config for `url` with the credentials of the runner directory `dir`, `store`, a backoff
/// of milliseconds and a call timeout of two seconds.
fn config(url: &str, dir: &Path, store: &Arc<Mutex<Store>>) -> SessionConfig {
    let mut config = SessionConfig::new(url);
    config.backoff = Backoff::new(Duration::from_millis(10), Duration::from_millis(50));
    config.call_timeout = Duration::from_secs(2);
    config.credentials = Some(Credentials::new(RunnerIdentity::read(dir).unwrap()));
    config.store = Some(Arc::clone(store));
    config
}

/// Starts a session with `config` and waits until it connects.
async fn connected(config: SessionConfig) -> (Session, Log) {
    let log = Log::default();
    let session = Session::spawn(config, log.clone());
    tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session connects within the bound")
        .expect("the session connects");
    (session, log)
}

/// A runner-level warning saying `message`.
fn warning(message: &str) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        body: Some(runner_event::Body::Warning(wire::Warning {
            message: message.to_owned(),
        })),
        ..wire::RunnerEvent::default()
    }
}

/// A runner-level `RecordPut` of `bytes`.
fn record(bytes: &[u8]) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        body: Some(runner_event::Body::Record(wire::RecordPut {
            kind: "floor".to_owned(),
            version: 1,
            sha256: BlobId::of(bytes).as_str().to_owned(),
            size: bytes.len() as u64,
        })),
        ..wire::RunnerEvent::default()
    }
}

/// Puts a record of `bytes` through `link` and waits for its append.
async fn put(link: &Link, bytes: &[u8]) {
    tokio::time::timeout(BOUND, link.put_record(record(bytes), bytes.to_vec()))
        .await
        .expect("the append within the bound")
        .expect("the record is appended");
}

/// A heartbeat that passes its receive check, with `workers` workers, all free.
fn heartbeat(workers: u32) -> wire::Heartbeat {
    wire::Heartbeat {
        state: wire::RunnerState::Online.into(),
        workers_free: workers,
        workers_total: workers,
        load: Some(wire::LoadSummary::default()),
        capabilities_digest: probe::digest(&[]),
        ..wire::Heartbeat::default()
    }
}

fn cancel() -> directive::Kind {
    directive::Kind::Cancel(directive::Cancel {
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 1,
    })
}

/// Waits, at most [`BOUND`], until `done` holds.
async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} within the bound"));
}

/// Waits, at most [`BOUND`], until the link's counts satisfy `done`, and returns them.
async fn wait_counts(link: &Link, what: &str, done: impl Fn(&BlobCounts) -> bool) -> BlobCounts {
    wait_for(what, || done(&link.blob_counts())).await;
    link.blob_counts()
}

/// Waits, at most [`BOUND`], until every `NeedBlobs` the link dispatched has been answered, as
/// its log shows, and no blob is in flight. An answered `NeedBlobs` has marked its blobs in
/// flight before it logs, so nothing it started is left uncounted.
async fn wait_settled(link: &Link, log: &Log) {
    wait_for("the uploads settle", || {
        let text = log.text();
        text.matches("the plane needs ").count() == text.matches("NeedBlobs for seq ").count()
            && link.blob_counts().in_flight == 0
    })
    .await;
}

/// Waits, at most [`BOUND`], until the link's `acked()` reaches `seq`.
async fn wait_acked(link: &Link, seq: u64) {
    tokio::time::timeout(BOUND, async {
        while link.acked().await.unwrap() < Seq(seq) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("acked reaches {seq} within the bound"));
}

/// The bearer of the link's current access token, as metadata.
async fn bearer(link: &Link) -> MetadataValue<tonic::metadata::Ascii> {
    link.access_token()
        .await
        .unwrap()
        .expect("a joined runner has a token")
        .bearer()
        .clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blob_calls_carry_the_access_token() {
    let plane = checking().start().await.unwrap();
    let (tmp, dir, _runner_id) = joined(&plane).await;
    let store = store(tmp.path());
    let (session, log) = connected(config(plane.url(), &dir, &store)).await;
    let link = session.link();

    // The fake refuses StatBlobs and PutBlob without a valid bearer.
    put(&link, b"a record carried with a token").await;
    let counts = wait_counts(&link, "the blob is uploaded", |counts| counts.uploaded == 1).await;
    assert!(counts.stats >= 1, "{counts:?}");
    assert_eq!((counts.failed, counts.refused), (0, 0), "{counts:?}");

    let token = link.access_token().await.unwrap().expect("a token");
    assert!(
        !log.text().contains(&token.secret().value),
        "{}",
        log.text()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_record_reaches_the_plane_with_its_bytes() {
    let plane = checking().start().await.unwrap();
    let (tmp, dir, runner_id) = joined(&plane).await;
    let store = store(tmp.path());
    let (session, _log) = connected(config(plane.url(), &dir, &store)).await;
    let link = session.link();

    let bytes = br#"{"kind":"floor","version":1}"#.to_vec();
    put(&link, &bytes).await;
    wait_acked(&link, 1).await;
    wait_for("the plane stores the record", || {
        plane
            .events(&runner_id)
            .iter()
            .any(|stored| stored.seq == 1)
    })
    .await;
    let stored = plane.events(&runner_id);
    let Some(runner_event::Body::Record(put)) = &stored[0].event.body else {
        panic!("a RecordPut, not {:?}", stored[0].event.body);
    };

    let channel = Endpoint::from_shared(plane.url().to_owned())
        .unwrap()
        .connect_lazy();
    let mut client = RunnerServiceClient::new(channel);
    let mut request = Request::new(wire::GetBlobRequest {
        sha256: put.sha256.clone(),
        attempt_id: "attempt-1".to_owned(),
        lease_epoch: 1,
        purpose: BlobPurpose::Outbox.into(),
    });
    request
        .metadata_mut()
        .insert("authorization", bearer(&link).await);
    let mut parts = client.get_blob(request).await.unwrap().into_inner();
    let mut held = Vec::new();
    while let Some(part) = parts.message().await.unwrap() {
        if let Some(get_blob_response::Part::Chunk(chunk)) = part.part {
            held.extend_from_slice(&chunk);
        }
    }
    assert_eq!(BlobId::of(&held).as_str(), put.sha256);
    assert_eq!(held, bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_blob_is_not_uploaded_again() {
    let plane = checking().start().await.unwrap();
    let (tmp, dir, _runner_id) = joined(&plane).await;
    let store = store(tmp.path());
    let (session, log) = connected(config(plane.url(), &dir, &store)).await;
    let link = session.link();
    let bytes = b"one record put twice".to_vec();

    put(&link, &bytes).await;
    wait_acked(&link, 1).await;
    wait_counts(&link, "record 1's blob is uploaded", |counts| {
        counts.uploaded == 1
    })
    .await;
    // A NeedBlobs for record 1 comes before its Ack, so every one is dispatched by now; once
    // each has been answered and nothing is in flight, no stat for record 1 is left to count.
    wait_settled(&link, &log).await;

    let before = link.blob_counts();
    put(&link, &bytes).await;
    wait_acked(&link, 2).await;
    wait_counts(&link, "record 2's stat finds the blob held", |counts| {
        counts.stats > before.stats && counts.already_held > before.already_held
    })
    .await;
    wait_settled(&link, &log).await;
    tokio::time::sleep(QUIET_PERIOD).await;
    let counts = link.blob_counts();
    assert_eq!(counts.stats, before.stats + 1, "{counts:?}");
    assert_eq!(counts.already_held, before.already_held + 1, "{counts:?}");
    assert_eq!(counts.uploaded, 1, "{counts:?}");
    assert_eq!((counts.failed, counts.refused), (0, 0), "{counts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn need_blobs_uploads_the_lost_blobs() {
    let plane = checking().start().await.unwrap();
    let (tmp, dir, runner_id) = joined(&plane).await;
    let store = store(tmp.path());
    {
        // 1000 events of about 4.5 KiB: about 4.4 MiB, past the 4 MiB byte window, so the record
        // put after them waits outside the window until the acks come.
        let filler = "x".repeat(4500);
        let mut store = store.lock().unwrap();
        for n in 1..=1000 {
            store
                .append_link_event(&warning(&format!("{n} {filler}")))
                .unwrap();
        }
    }
    plane.delay_acks(&runner_id, HOUR);
    let (session, log) = connected(config(plane.url(), &dir, &store)).await;
    let link = session.link();
    let hello = plane.last_hello(&runner_id).expect("a Hello");
    assert!(
        hello.features.iter().any(|feature| feature == "need_blobs"),
        "{:?}",
        hello.features
    );
    // The accepted generation's scan names no blob, so it can no longer upload the record.
    wait_for("the outbox scan ends", || {
        log.text().contains("the outbox scan found 0 blobs named")
    })
    .await;

    let bytes = b"a record whose blob the plane loses".to_vec();
    put(&link, &bytes).await;
    wait_counts(&link, "the blob is uploaded", |counts| counts.uploaded == 1).await;
    assert_eq!(plane.lose_uncommitted_blobs(), 1);

    plane.delay_acks(&runner_id, Duration::ZERO);
    wait_acked(&link, 1001).await;
    let counts = wait_counts(&link, "NeedBlobs uploads the blob again", |counts| {
        counts.uploaded == 2
    })
    .await;
    assert_eq!((counts.failed, counts.refused), (0, 0), "{counts:?}");
    assert!(
        log.text()
            .contains("NeedBlobs for seq 1001: uploading 1 blobs"),
        "{}",
        log.text()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directives_and_heartbeats_flow_during_a_large_upload() {
    let plane = checking().start().await.unwrap();
    let (tmp, dir, runner_id) = joined(&plane).await;
    let store = store(tmp.path());
    let (session, _log) = connected(config(plane.url(), &dir, &store)).await;
    let link = session.link();

    let pause = UploadPause::new();
    link.pause_next_upload(&pause);
    let bytes: Vec<u8> = (0..8 * 1024 * 1024).map(|n| (n % 251) as u8).collect();
    put(&link, &bytes).await;
    tokio::time::timeout(BOUND, pause.paused())
        .await
        .expect("the upload is held within the bound");

    let id = plane.issue_directive(&runner_id, cancel());
    tokio::time::timeout(BOUND, link.directive_notify().notified())
        .await
        .expect("the directive fires the notify within the bound");
    let directives = tokio::time::timeout(BOUND, link.heartbeat(heartbeat(1)))
        .await
        .expect("the heartbeat returns within the bound")
        .unwrap();
    let ids: Vec<_> = directives.iter().map(|d| d.directive_id.as_str()).collect();
    assert_eq!(ids, [id.as_str()]);

    // At a one-second interval, the plane receives two more heartbeats within three seconds.
    let count = || {
        plane
            .last_heartbeat(&runner_id)
            .map_or(0, |(count, _)| count)
    };
    let before = count();
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(3), async {
        while count() < before + 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "two heartbeats within three seconds: {} after {:?}",
            count() - before,
            started.elapsed()
        )
    });
    assert_eq!(link.blob_counts().uploaded, 0, "the upload is still held");

    pause.release();
    wait_acked(&link, 1).await;
    let counts = wait_counts(&link, "the large blob is uploaded", |counts| {
        counts.uploaded == 1
    })
    .await;
    assert_eq!((counts.failed, counts.refused), (0, 0), "{counts:?}");
}

/// How the stub answers the blob calls.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// `StatBlobs` lists a malformed sha256 as missing.
    MalformedStat,
    /// `StatBlobs` lists every asked blob as missing; `PutBlob` answers a malformed sha256.
    MalformedPut,
    /// `StatBlobs` lists every asked blob as missing; `PutBlob` answers another sha256.
    MismatchedPut,
}

/// A stub plane: `Authenticate` goes to the fake, each blob call is first checked against the
/// fake's bearer check and then answered as its [`Mode`] says, and `Connect` and `GetBlob` are
/// `UNIMPLEMENTED`, so no generation opens.
#[derive(Clone)]
struct Stub {
    fake: RunnerServiceClient<Channel>,
    mode: Mode,
    puts: Arc<Mutex<u64>>,
}

impl Stub {
    /// Refuses the call with the fake's own status unless the fake accepts its `authorization`.
    async fn check_bearer<T>(&self, request: &Request<T>) -> Result<(), Status> {
        let mut check = Request::new(wire::StatBlobsRequest {
            sha256: vec![UNKNOWN_SHA256.to_owned()],
        });
        if let Some(authorization) = request.metadata().get("authorization") {
            check
                .metadata_mut()
                .insert("authorization", authorization.clone());
        }
        self.fake.clone().stat_blobs(check).await.map(|_| ())
    }
}

#[tonic::async_trait]
impl RunnerService for Stub {
    async fn register(
        &self,
        _: Request<wire::RegisterRequest>,
    ) -> Result<Response<wire::RegisterResponse>, Status> {
        Err(Status::unimplemented("stub"))
    }

    async fn authenticate(
        &self,
        request: Request<wire::AuthenticateRequest>,
    ) -> Result<Response<wire::AuthenticateResponse>, Status> {
        self.fake.clone().authenticate(request.into_inner()).await
    }

    type ConnectStream = UnboundedReceiverStream<Result<wire::ConnectResponse, Status>>;

    async fn connect(
        &self,
        _: Request<Streaming<wire::ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        Err(Status::unimplemented("stub"))
    }

    async fn stat_blobs(
        &self,
        request: Request<wire::StatBlobsRequest>,
    ) -> Result<Response<wire::StatBlobsResponse>, Status> {
        self.check_bearer(&request).await?;
        let missing = match self.mode {
            Mode::MalformedStat => vec!["not-a-sha256".to_owned()],
            Mode::MalformedPut | Mode::MismatchedPut => request.into_inner().sha256,
        };
        Ok(Response::new(wire::StatBlobsResponse { missing }))
    }

    async fn put_blob(
        &self,
        request: Request<Streaming<wire::PutBlobRequest>>,
    ) -> Result<Response<wire::PutBlobResponse>, Status> {
        self.check_bearer(&request).await?;
        *self.puts.lock().unwrap() += 1;
        let mut parts = request.into_inner();
        let mut size = 0;
        while let Some(part) = parts.message().await? {
            if let Some(wire::put_blob_request::Part::Chunk(chunk)) = part.part {
                size += chunk.len() as u64;
            }
        }
        let sha256 = match self.mode {
            Mode::MismatchedPut => UNKNOWN_SHA256.to_owned(),
            Mode::MalformedStat | Mode::MalformedPut => "not-a-sha256".to_owned(),
        };
        Ok(Response::new(wire::PutBlobResponse { sha256, size }))
    }

    type GetBlobStream = UnboundedReceiverStream<Result<wire::GetBlobResponse, Status>>;

    async fn get_blob(
        &self,
        _: Request<wire::GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        Err(Status::unimplemented("stub"))
    }
}

/// A fake, a runner joined to it, and a session with its own store whose address is a stub in
/// `mode` in front of the fake. It puts one record and waits for the refusal; it returns the
/// counts and how many `PutBlob` calls the stub answered.
async fn refused_answer(mode: Mode) -> (BlobCounts, u64) {
    let plane = checking().start().await.unwrap();
    let (tmp, dir, _runner_id) = joined(&plane).await;
    let store = store(tmp.path());
    let fake = RunnerServiceClient::new(
        Endpoint::from_shared(plane.url().to_owned())
            .unwrap()
            .connect_lazy(),
    );
    let puts = Arc::new(Mutex::new(0));
    let stub = Stub {
        fake,
        mode,
        puts: Arc::clone(&puts),
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        Server::builder()
            .add_service(RunnerServiceServer::new(stub))
            .serve_with_incoming(TcpIncoming::from(listener)),
    );
    let session = Session::spawn(config(&url, &dir, &store), Log::default());
    let link = session.link();

    put(&link, format!("a record answered {mode:?}").as_bytes()).await;
    let counts = wait_counts(&link, "the answer is refused", |counts| counts.refused == 1).await;
    let puts = *puts.lock().unwrap();
    (counts, puts)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_stat_answer_is_refused() {
    let (counts, puts) = refused_answer(Mode::MalformedStat).await;
    assert_eq!(counts.uploaded, 0, "{counts:?}");
    assert_eq!(puts, 0, "no PutBlob follows a refused stat");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_put_answer_is_refused() {
    let (counts, puts) = refused_answer(Mode::MalformedPut).await;
    assert_eq!(counts.uploaded, 0, "{counts:?}");
    assert_eq!(puts, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mismatched_put_answer_is_refused() {
    let (counts, puts) = refused_answer(Mode::MismatchedPut).await;
    assert_eq!(counts.uploaded, 0, "{counts:?}");
    assert_eq!(puts, 1);
}
