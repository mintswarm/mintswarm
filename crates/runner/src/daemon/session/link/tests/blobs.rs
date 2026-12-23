//! The uploader's close path, its own connection, its re-asks and its `PutBlob` bound, against
//! local stub planes that count the calls of every `RunnerService` method: a held upload ends at
//! `close`, no upload starts after it, the blob calls reach only the blob channel's server, a
//! `NeedBlobs` that met a failing upload starts one more, and an unanswered `PutBlob`, or one
//! the plane stops reading, fails.
//!
//! `put_record`'s own short-lived tasks hold an `Arc<Shared>` outside the uploader's `JoinSet`
//! for a moment, so every reference count is waited on within [`BOUND`] before it is asserted.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use mintswarm_proto::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::server::TcpIncoming;
use tonic::transport::{Endpoint, Server};
use tonic::{Response, Status};

use super::*;
use crate::exec::store::{BlobId, OutboxMode, SystemClock};

/// The longest a wait for something that must happen lasts.
const BOUND: Duration = Duration::from_secs(10);

/// How long a test waits for something that must not happen.
const QUIET_PERIOD: Duration = Duration::from_millis(200);

/// The calls a stub plane received, by method.
#[derive(Default)]
struct Calls {
    register: AtomicU64,
    authenticate: AtomicU64,
    connect: AtomicU64,
    stat_blobs: AtomicU64,
    put_blob: AtomicU64,
    get_blob: AtomicU64,
    /// When set, the first `PutBlob` reads its upload, waits for this and fails `UNAVAILABLE`.
    fail_first_put: Mutex<Option<oneshot::Receiver<()>>>,
    /// When set, every `PutBlob` reads its upload and never answers.
    never_answer: AtomicBool,
    /// When set, every `PutBlob` reads its header, then stops reading and never answers.
    stall_after_header: AtomicBool,
}

impl Calls {
    fn stat_blobs(&self) -> u64 {
        self.stat_blobs.load(Ordering::SeqCst)
    }

    fn put_blob(&self) -> u64 {
        self.put_blob.load(Ordering::SeqCst)
    }

    fn total(&self) -> u64 {
        [
            &self.register,
            &self.authenticate,
            &self.connect,
            &self.stat_blobs,
            &self.put_blob,
            &self.get_blob,
        ]
        .iter()
        .map(|count| count.load(Ordering::SeqCst))
        .sum()
    }
}

/// A stub plane: `StatBlobs` lists every asked blob as missing, and `PutBlob` reads the upload to
/// its end and answers its header's sha256 and the bytes' size. Every other call is
/// `UNIMPLEMENTED`.
#[derive(Clone, Default)]
struct Stub(Arc<Calls>);

#[tonic::async_trait]
impl RunnerService for Stub {
    async fn register(
        &self,
        _: Request<wire::RegisterRequest>,
    ) -> Result<Response<wire::RegisterResponse>, Status> {
        self.0.register.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("stub"))
    }

    async fn authenticate(
        &self,
        _: Request<wire::AuthenticateRequest>,
    ) -> Result<Response<wire::AuthenticateResponse>, Status> {
        self.0.authenticate.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("stub"))
    }

    type ConnectStream = UnboundedReceiverStream<Result<wire::ConnectResponse, Status>>;

    async fn connect(
        &self,
        _: Request<Streaming<wire::ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        self.0.connect.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("stub"))
    }

    async fn stat_blobs(
        &self,
        request: Request<wire::StatBlobsRequest>,
    ) -> Result<Response<wire::StatBlobsResponse>, Status> {
        self.0.stat_blobs.fetch_add(1, Ordering::SeqCst);
        Ok(Response::new(wire::StatBlobsResponse {
            missing: request.into_inner().sha256,
        }))
    }

    async fn put_blob(
        &self,
        request: Request<Streaming<wire::PutBlobRequest>>,
    ) -> Result<Response<wire::PutBlobResponse>, Status> {
        use wire::put_blob_request::Part;

        self.0.put_blob.fetch_add(1, Ordering::SeqCst);
        let mut parts = request.into_inner();
        if self.0.stall_after_header.load(Ordering::SeqCst) {
            let _header = parts.message().await?;
            std::future::pending::<()>().await;
        }
        let mut sha256 = String::new();
        let mut size = 0;
        while let Some(part) = parts.message().await? {
            match part.part {
                Some(Part::Header(header)) => sha256 = header.sha256,
                Some(Part::Chunk(chunk)) => size += chunk.len() as u64,
                None => {}
            }
        }
        let fail = self.0.fail_first_put.lock().unwrap().take();
        if let Some(fail) = fail {
            let _ = fail.await;
            return Err(Status::unavailable("stub"));
        }
        if self.0.never_answer.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        Ok(Response::new(wire::PutBlobResponse { sha256, size }))
    }

    type GetBlobStream = UnboundedReceiverStream<Result<wire::GetBlobResponse, Status>>;

    async fn get_blob(
        &self,
        _: Request<wire::GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        self.0.get_blob.fetch_add(1, Ordering::SeqCst);
        Err(Status::unimplemented("stub"))
    }
}

/// Starts a stub plane on a loopback port; its calls and a lazy channel to it.
async fn stub() -> (Arc<Calls>, Channel) {
    let stub = Stub::default();
    let calls = Arc::clone(&stub.0);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        Server::builder()
            .add_service(RunnerServiceServer::new(stub))
            .serve_with_incoming(TcpIncoming::from(listener)),
    );
    let channel = Endpoint::from_shared(url).unwrap().connect_lazy();
    (calls, channel)
}

/// A link with a store under `tmp`, the stream channel `channel` and the blob channel `blobs`,
/// and the store.
fn link_with(
    tmp: &TempDir,
    channel: Option<Channel>,
    blobs: Option<Channel>,
) -> (Link, Arc<Mutex<Store>>) {
    link_timed(tmp, channel, blobs, Duration::from_secs(5))
}

/// [`link_with`], with the call timeout `call_timeout`.
fn link_timed(
    tmp: &TempDir,
    channel: Option<Channel>,
    blobs: Option<Channel>,
    call_timeout: Duration,
) -> (Link, Arc<Mutex<Store>>) {
    let store = Store::open(
        &tmp.path().join("runner"),
        SystemClock,
        OutboxMode::Suppressed,
    )
    .expect("the store opens");
    let store = Arc::new(Mutex::new(store));
    let link = Link::new(
        LinkSettings {
            plane_address: "http://127.0.0.1:9".to_owned(),
            call_timeout,
            push_guard: Duration::from_secs(40),
            store: Some(Arc::clone(&store)),
            tokens: None,
            blobs,
        },
        channel,
        SharedLog::new(std::io::sink()),
    );
    (link, store)
}

/// A runner-level `RecordPut` of `bytes`.
fn record(bytes: &[u8]) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        body: Some(wire::runner_event::Body::Record(wire::RecordPut {
            kind: "floor".to_owned(),
            version: 1,
            sha256: BlobId::of(bytes).as_str().to_owned(),
            size: bytes.len() as u64,
        })),
        ..wire::RunnerEvent::default()
    }
}

/// Puts a record of `bytes` and waits for its append.
async fn put(link: &Link, bytes: &[u8]) {
    tokio::time::timeout(BOUND, link.put_record(record(bytes), bytes.to_vec()))
        .await
        .expect("the append within the bound")
        .expect("the record is appended");
}

/// Waits, at most [`BOUND`], until `done` holds.
async fn wait_for(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} within the bound"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_ends_a_held_upload() {
    let tmp = TempDir::new().unwrap();
    let (calls, blobs) = stub().await;
    let (link, store) = link_with(&tmp, None, Some(blobs));
    let pause = UploadPause::new();
    link.pause_next_upload(&pause);

    put(&link, b"held record").await;
    tokio::time::timeout(BOUND, pause.paused())
        .await
        .expect("the upload is held within the bound");
    assert_eq!(calls.stat_blobs(), 1);

    link.close();
    wait_for("the link's tasks end", || {
        Arc::strong_count(&link.shared) == 1
    })
    .await;
    drop(link);
    wait_for("the store is released", || Arc::strong_count(&store) == 1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_upload_starts_after_close() {
    let tmp = TempDir::new().unwrap();
    let (calls, blobs) = stub().await;
    let (link, _store) = link_with(&tmp, None, Some(blobs));

    link.close();
    put(&link, b"a record after close").await;
    wait_for("put_record's tasks end", || {
        Arc::strong_count(&link.shared) == 1
    })
    .await;
    tokio::time::sleep(QUIET_PERIOD).await;

    assert_eq!(calls.stat_blobs(), 0, "no StatBlobs after close");
    assert_eq!(calls.put_blob(), 0, "no PutBlob after close");
    assert_eq!(Arc::strong_count(&link.shared), 1);
    assert_eq!(link.blob_counts(), BlobCounts::default());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blob_calls_use_the_blob_channel() {
    let tmp = TempDir::new().unwrap();
    let (stream_calls, channel) = stub().await;
    let (blob_calls, blobs) = stub().await;
    let (link, _store) = link_with(&tmp, Some(channel), Some(blobs));

    put(&link, b"a record on its own connection").await;
    wait_for("the blob is uploaded", || link.blob_counts().uploaded == 1).await;

    assert_eq!(blob_calls.stat_blobs(), 1);
    assert_eq!(blob_calls.put_blob(), 1);
    assert_eq!(
        blob_calls.total(),
        2,
        "only the blob calls reach the blob server"
    );
    assert_eq!(stream_calls.stat_blobs(), 0);
    assert_eq!(stream_calls.put_blob(), 0);
    assert_eq!(stream_calls.total(), 0);
    let counts = link.blob_counts();
    assert_eq!((counts.failed, counts.refused), (0, 0), "{counts:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_need_blobs_met_by_a_failing_upload_uploads_again() {
    let tmp = TempDir::new().unwrap();
    let (calls, blobs) = stub().await;
    let (fail, failing) = oneshot::channel();
    *calls.fail_first_put.lock().unwrap() = Some(failing);
    let (link, _store) = link_with(&tmp, None, Some(blobs));
    let bytes = b"a record whose first upload fails";

    put(&link, bytes).await;
    wait_for("the first PutBlob arrives", || calls.put_blob() == 1).await;
    // The plane asks for the blob while its first upload is in flight.
    let sha256 = BlobId::of(bytes).as_str().to_owned();
    let need = connect_response::Body::NeedBlobs(wire::NeedBlobs {
        seq: 1,
        sha256: vec![sha256.clone()],
    });
    assert_eq!(dispatch(&link, 1, need), None);
    wait_for("the NeedBlobs is kept as a re-ask", || {
        link.shared.uploads.tally().reasked.contains_key(&sha256)
    })
    .await;

    fail.send(()).unwrap();
    wait_for("the re-ask uploads the blob", || {
        link.blob_counts().uploaded == 1
    })
    .await;
    tokio::time::sleep(QUIET_PERIOD).await;
    let counts = link.blob_counts();
    assert_eq!((counts.failed, counts.uploaded), (1, 1), "{counts:?}");
    assert_eq!(calls.stat_blobs(), 2, "one stat per upload");
    assert_eq!(calls.put_blob(), 2, "one re-run for the one re-ask");
    assert!(link.shared.uploads.tally().reasked.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_upload_without_a_re_ask_is_not_run_again() {
    let tmp = TempDir::new().unwrap();
    let (calls, blobs) = stub().await;
    let (fail, failing) = oneshot::channel();
    *calls.fail_first_put.lock().unwrap() = Some(failing);
    let (link, _store) = link_with(&tmp, None, Some(blobs));

    put(&link, b"a record whose upload fails once").await;
    wait_for("the PutBlob arrives", || calls.put_blob() == 1).await;
    fail.send(()).unwrap();
    wait_for("the upload fails", || link.blob_counts().failed == 1).await;
    tokio::time::sleep(QUIET_PERIOD).await;
    assert_eq!(
        calls.put_blob(),
        1,
        "a failure is retried only on the next trigger"
    );
    assert_eq!(link.blob_counts().uploaded, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unanswered_put_blob_times_out() {
    let tmp = TempDir::new().unwrap();
    let (calls, blobs) = stub().await;
    calls.never_answer.store(true, Ordering::SeqCst);
    let (link, _store) = link_timed(&tmp, None, Some(blobs), Duration::from_millis(300));

    put(&link, b"a record the plane never answers").await;
    let started = std::time::Instant::now();
    wait_for("the upload fails", || link.blob_counts().failed == 1).await;
    assert!(started.elapsed() < BOUND);
    let counts = link.blob_counts();
    assert_eq!((counts.uploaded, counts.in_flight), (0, 0), "{counts:?}");
    assert_eq!(calls.put_blob(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_upload_is_not_bounded_by_the_call_timeout() {
    let tmp = TempDir::new().unwrap();
    let (_calls, blobs) = stub().await;
    let (link, _store) = link_timed(&tmp, None, Some(blobs), Duration::from_millis(100));
    let pause = UploadPause::new();
    link.pause_next_upload(&pause);

    put(&link, b"a record held past the call timeout").await;
    tokio::time::timeout(BOUND, pause.paused())
        .await
        .expect("the upload is held within the bound");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let counts = link.blob_counts();
    assert_eq!((counts.failed, counts.in_flight), (0, 1), "{counts:?}");

    pause.release();
    wait_for("the held blob is uploaded", || {
        link.blob_counts().uploaded == 1
    })
    .await;
    assert_eq!(link.blob_counts().failed, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_put_blob_the_plane_stops_reading_times_out() {
    let tmp = TempDir::new().unwrap();
    let (calls, blobs) = stub().await;
    calls.stall_after_header.store(true, Ordering::SeqCst);
    let (link, _store) = link_timed(&tmp, None, Some(blobs), Duration::from_millis(300));
    // A few MiB, far past what the HTTP/2 window and the part channel can hold unread.
    let bytes: Vec<u8> = (0..4 * 1024 * 1024).map(|n| (n % 251) as u8).collect();

    put(&link, &bytes).await;
    wait_for("the upload fails", || link.blob_counts().failed == 1).await;
    let counts = link.blob_counts();
    assert_eq!((counts.uploaded, counts.in_flight), (0, 0), "{counts:?}");
    assert_eq!(calls.put_blob(), 1);
}
