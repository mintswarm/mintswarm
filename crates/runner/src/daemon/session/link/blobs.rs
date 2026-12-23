//! The link's uploader: it puts the blobs the outbox's events name to the plane with
//! `StatBlobs` and `PutBlob`, outside the stream's reader, its sender and the heartbeats.
//!
//! A batch of wanted blobs, each a sha256 with the fence of the event that names it and its
//! [`wire::BlobPurpose`], comes from `put_record` and `report`, from the scan of each accepted
//! generation's unacknowledged rows, and from a `NeedBlobs`. The uploader:
//!
//! 1. drops the sha256s already in flight, and makes no call for a batch left empty;
//! 2. calls `StatBlobs` with the link's access token, bounded by the call timeout, and refuses
//!    an answer that fails its receive check or names a sha256 it did not ask for;
//! 3. uploads each blob the answer lists as missing with `PutBlob`, at most [`MAX_UPLOADS`] at
//!    once, reading it through a [`BlobReader`] in `spawn_blocking`, so no read holds the
//!    store's mutex, and refuses a `PutBlobResponse` that fails its receive check or names
//!    another sha256 or size.
//!
//! Each part `PutBlob` sends must be taken within the call timeout, so a plane that stops reading
//! fails the upload, and the answer must come within the call timeout once the last chunk is
//! sent; the time an [`UploadPause`] holds an upload is not bounded. A failure is logged and retried only on the
//! next trigger. A sha256 that a batch asks for while it is in flight is kept as a re-ask, with
//! that batch's fence: when its upload then fails or is refused, the re-ask starts one fresh
//! upload, and when it succeeds or the plane already holds it, the re-ask is dropped. A re-run
//! that fails again is retried only on a re-ask made during it, so a failure never loops.
//!
//! Every outcome clears its sha256's in-flight mark and its re-ask and then moves its count, all
//! under the one counts mutex, so a reader of [`BlobCounts`] that sees a count also sees the mark
//! cleared.
//!
//! Every task the uploader starts goes through `Shared::spawn_upload_task` into one `JoinSet`,
//! behind the same mutex as the `closed` flag: a spawn after the link closed starts nothing, and
//! `Link::close` sets the flag and aborts every task under that mutex, so no upload outlives the
//! session.
//!
//! The log names sha256s, counts and error classes, never a token.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use mintswarm_proto::check::Receive;
use mintswarm_proto::runner::v1 as wire;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use prost::Message;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::task::JoinSet;
use tokio_stream::wrappers::ReceiverStream;
use tonic::Request;
use tonic::transport::Channel;
use wire::{put_blob_request, runner_event};

use super::outbox::blocking;
use super::{Link, Shared};
use crate::exec::store::{BlobId, BlobReader, LinkEvent, StoreError};
use crate::plane_auth::AccessToken;

/// The most uploads that run at once.
pub(super) const MAX_UPLOADS: usize = 2;

/// The most bytes one `PutBlob` chunk holds: 1 MiB.
const CHUNK_BYTES: usize = 1024 * 1024;

/// The most rows one page of the scan reads.
const SCAN_PAGE: u32 = 256;

/// A test and diagnostic seam: armed with [`Link::pause_next_upload`], it holds the next
/// upload after its first chunk until it is released. Clones share the pause.
#[derive(Clone, Debug)]
pub struct UploadPause {
    state: Arc<watch::Sender<PauseState>>,
}

/// Where a pause stands.
#[derive(Clone, Copy, Debug, Default)]
struct PauseState {
    /// An upload is held by it.
    paused: bool,
    /// It was released.
    released: bool,
}

impl Default for UploadPause {
    fn default() -> UploadPause {
        UploadPause::new()
    }
}

impl UploadPause {
    /// A pause that holds nothing yet.
    pub fn new() -> UploadPause {
        let (state, _) = watch::channel(PauseState::default());
        UploadPause {
            state: Arc::new(state),
        }
    }

    /// Waits until an upload is held by this pause.
    pub async fn paused(&self) {
        let mut state = self.state.subscribe();
        // The sender lives in `self`, so the channel stays open.
        let _ = state.wait_for(|state| state.paused).await;
    }

    /// Lets the held upload, or the next one this pause would hold, go on.
    pub fn release(&self) {
        self.state.send_modify(|state| state.released = true);
    }

    /// Holds the calling upload until the pause is released.
    async fn hold(&self) {
        let mut state = self.state.subscribe();
        self.state.send_modify(|state| state.paused = true);
        // The sender lives in `self`, so the channel stays open.
        let _ = state.wait_for(|state| state.released).await;
    }
}

/// What the uploader has done since the link was made: a test and diagnostic seam.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobCounts {
    /// `StatBlobs` calls that returned.
    pub stats: u64,
    /// Blobs a `StatBlobs` answer found the plane already holds.
    pub already_held: u64,
    /// Blobs uploaded with a `PutBlobResponse` that matches them.
    pub uploaded: u64,
    /// Blobs whose stat or upload failed, or that could not be read or exceed the plane's limit.
    pub failed: u64,
    /// `StatBlobsResponse`s and `PutBlobResponse`s refused by their receive check or because they
    /// do not match what was asked or put.
    pub refused: u64,
    /// Blobs in flight when the counts were read: being stat-ed or uploaded.
    pub in_flight: u64,
}

/// A blob an event names, with the event's fence and what the blob is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Wanted {
    sha256: String,
    attempt_id: String,
    lease_epoch: u64,
    purpose: wire::BlobPurpose,
}

/// Every blob `event` names, with the event's fence, empty for a runner-level event: a
/// `RecordPut` and an `ArtefactPut` name outbox blobs, and an `AttemptSuspended` names a
/// checkpoint blob for each of its checkpoint's files.
pub(super) fn named_blobs(event: &wire::RunnerEvent) -> Vec<Wanted> {
    let wanted = |sha256: &str, purpose| Wanted {
        sha256: sha256.to_owned(),
        attempt_id: event.attempt_id.clone(),
        lease_epoch: event.lease_epoch,
        purpose,
    };
    match &event.body {
        Some(runner_event::Body::Record(record)) => {
            vec![wanted(&record.sha256, wire::BlobPurpose::Outbox)]
        }
        Some(runner_event::Body::Artefact(artefact)) => {
            vec![wanted(&artefact.sha256, wire::BlobPurpose::Outbox)]
        }
        Some(runner_event::Body::Suspended(suspended)) => suspended
            .checkpoint
            .iter()
            .flat_map(|checkpoint| checkpoint.files.iter())
            .map(|file| wanted(&file.sha256, wire::BlobPurpose::Checkpoint))
            .collect(),
        _ => Vec::new(),
    }
}

/// The uploader's tasks and whether the link closed, behind one mutex.
#[derive(Default)]
struct Tasks {
    closed: bool,
    set: JoinSet<()>,
}

/// The sha256s in flight, the re-asks and the counts, behind one mutex.
#[derive(Default)]
pub(super) struct Tally {
    in_flight: HashSet<String>,
    /// The sha256s a batch asked for while they were in flight, with that batch's fence.
    pub(super) reasked: HashMap<String, Wanted>,
    counts: BlobCounts,
}

/// How an outcome settles its re-asks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Settled {
    /// The plane holds the blob, or the uploader closed: a re-ask is dropped.
    Done,
    /// The stat or upload failed or was refused: a re-ask starts a fresh upload.
    Failed,
}

/// The uploader's state, a field of the link's `Shared`. No guard of it lives across an
/// `.await`, and the counts mutex is never taken while the tasks mutex is held.
pub(super) struct Uploads {
    permits: Semaphore,
    tasks: Mutex<Tasks>,
    tally: Mutex<Tally>,
    pause: Mutex<Option<UploadPause>>,
    /// The `max_blob_bytes` of the last `HelloAccepted`; 0 before the first, or when it named
    /// none.
    max_blob_bytes: AtomicU64,
}

impl Default for Uploads {
    fn default() -> Uploads {
        Uploads {
            permits: Semaphore::new(MAX_UPLOADS),
            tasks: Mutex::default(),
            tally: Mutex::default(),
            pause: Mutex::default(),
            max_blob_bytes: AtomicU64::new(0),
        }
    }
}

impl Uploads {
    fn tasks(&self) -> MutexGuard<'_, Tasks> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn tally(&self) -> MutexGuard<'_, Tally> {
        self.tally.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets `closed` and aborts every task, under the tasks mutex.
    pub(super) fn close(&self) {
        let mut tasks = self.tasks();
        tasks.closed = true;
        tasks.set.abort_all();
    }

    /// Records the `max_blob_bytes` of an accepted generation; 0 leaves the last one standing.
    pub(super) fn limit(&self, max_blob_bytes: u64) {
        if max_blob_bytes != 0 {
            self.max_blob_bytes.store(max_blob_bytes, Ordering::Relaxed);
        }
    }

    /// Clears the in-flight marks and the re-asks of `sha256s`, then moves the counts with
    /// `count`; gives the re-asks to upload again when `settled` is [`Settled::Failed`].
    #[must_use]
    fn settle<'a>(
        &self,
        sha256s: impl IntoIterator<Item = &'a str>,
        settled: Settled,
        count: impl FnOnce(&mut BlobCounts),
    ) -> Vec<Wanted> {
        let mut tally = self.tally();
        let mut again = Vec::new();
        for sha256 in sha256s {
            tally.in_flight.remove(sha256);
            if let Some(wanted) = tally.reasked.remove(sha256)
                && settled == Settled::Failed
            {
                again.push(wanted);
            }
        }
        count(&mut tally.counts);
        again
    }
}

impl Link {
    /// Arms `pause`, which holds the next upload after its first chunk until it is released: a
    /// test and diagnostic seam. An unarmed link uploads without pausing.
    pub fn pause_next_upload(&self, pause: &UploadPause) {
        *self
            .shared
            .uploads
            .pause
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(pause.clone());
    }

    /// What the uploader has done since the link was made: a test and diagnostic seam.
    pub fn blob_counts(&self) -> BlobCounts {
        let tally = self.shared.uploads.tally();
        BlobCounts {
            in_flight: tally.in_flight.len() as u64,
            ..tally.counts
        }
    }
}

/// The outcome of one stat or upload, before it is settled.
enum Outcome {
    Uploaded,
    Failed,
    Refused,
}

impl Shared {
    /// The channel of the blob calls: the blob connection, or the stream's on a link without
    /// one; `None` when the plane's address is not a URL.
    fn blob_channel(&self) -> Option<Channel> {
        self.settings.blobs.clone().or_else(|| self.channel.clone())
    }

    /// Spawns `task` into the uploader's `JoinSet`, unless the link is closed; `true` when it
    /// was spawned. The tasks mutex is held across the check and the spawn.
    pub(super) fn spawn_upload_task(
        &self,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> bool {
        let mut tasks = self.uploads.tasks();
        if tasks.closed {
            return false;
        }
        while tasks.set.try_join_next().is_some() {}
        tasks.set.spawn(task);
        true
    }

    /// Uploads the blobs of `wanted` that are not in flight; see the module docs. A link
    /// without a channel makes no call.
    pub(super) fn upload(self: &Arc<Self>, wanted: Vec<Wanted>) {
        if wanted.is_empty() || self.blob_channel().is_none() {
            return;
        }
        let fresh: Vec<Wanted> = {
            let mut tally = self.uploads.tally();
            let mut fresh = Vec::new();
            for wanted in wanted {
                if tally.in_flight.insert(wanted.sha256.clone()) {
                    fresh.push(wanted);
                } else if !fresh.iter().any(|other| other.sha256 == wanted.sha256) {
                    tally.reasked.insert(wanted.sha256.clone(), wanted);
                }
            }
            fresh
        };
        if fresh.is_empty() {
            return;
        }
        let sha256s: Vec<String> = fresh.iter().map(|wanted| wanted.sha256.clone()).collect();
        if !self.spawn_upload_task(stat(Arc::clone(self), fresh)) {
            let _ = self
                .uploads
                .settle(sha256s.iter().map(String::as_str), Settled::Done, |_| {});
        }
    }

    /// Settles `sha256s` with `settled` and `count`, then starts one fresh upload of the re-asks
    /// a failure leaves.
    fn settle(
        self: &Arc<Self>,
        sha256s: &[&str],
        settled: Settled,
        count: impl FnOnce(&mut BlobCounts),
    ) {
        let again = self.uploads.settle(sha256s.iter().copied(), settled, count);
        if !again.is_empty() {
            self.log(format_args!(
                "{} blobs asked for again while they failed: uploading them again",
                again.len()
            ));
            self.upload(again);
        }
    }

    /// The token for a blob call, or the error class to log.
    async fn blob_token(&self) -> Result<Option<AccessToken>, String> {
        match &self.settings.tokens {
            Some(tokens) => tokens
                .token()
                .await
                .map(Some)
                .map_err(|error| error.to_string()),
            None => Ok(None),
        }
    }

    /// Starts the scan of generation `number`'s unacknowledged rows, on a link with a store.
    pub(super) fn start_scan(self: &Arc<Self>, number: u64) {
        if self.settings.store.is_none() {
            return;
        }
        self.spawn_upload_task(scan(Arc::clone(self), number));
    }

    /// Answers a `NeedBlobs` for `seq` by uploading `sha256s` with the fence of the event at
    /// `seq`.
    pub(super) fn start_need_blobs(self: &Arc<Self>, seq: u64, sha256s: Vec<String>) {
        if self.settings.store.is_none() {
            return;
        }
        self.spawn_upload_task(need_blobs(Arc::clone(self), seq, sha256s));
    }
}

/// `request` with the bearer of `token`, when there is one.
fn with_bearer<T>(message: T, token: Option<&AccessToken>) -> Request<T> {
    let mut request = Request::new(message);
    if let Some(token) = token {
        request
            .metadata_mut()
            .insert("authorization", token.bearer().clone());
    }
    request
}

/// Stats `batch`, then spawns an upload for each blob the plane lacks.
async fn stat(shared: Arc<Shared>, batch: Vec<Wanted>) {
    let sha256s: Vec<String> = batch.iter().map(|wanted| wanted.sha256.clone()).collect();
    let all = || sha256s.iter().map(String::as_str);
    let all: Vec<&str> = all().collect();
    let Some(channel) = shared.blob_channel() else {
        return shared.settle(&all, Settled::Done, |_| {});
    };
    let token = match shared.blob_token().await {
        Ok(token) => token,
        Err(error) => {
            let count = batch.len() as u64;
            shared.settle(&all, Settled::Failed, |counts| counts.failed += count);
            shared.log(format_args!(
                "cannot stat {count} blobs: no access token: {error}"
            ));
            return;
        }
    };
    let mut client = RunnerServiceClient::new(channel);
    let request = with_bearer(
        wire::StatBlobsRequest {
            sha256: sha256s.clone(),
        },
        token.as_ref(),
    );
    let answer =
        tokio::time::timeout(shared.settings.call_timeout, client.stat_blobs(request)).await;
    let count = batch.len() as u64;
    let answer = match answer {
        Ok(Ok(answer)) => answer.into_inner(),
        Ok(Err(status)) => {
            shared.settle(&all, Settled::Failed, |counts| {
                counts.stats += 1;
                counts.failed += count;
            });
            shared.log(format_args!(
                "cannot stat {count} blobs: failed: {:?}",
                status.code()
            ));
            return;
        }
        Err(_) => {
            shared.settle(&all, Settled::Failed, |counts| counts.failed += count);
            shared.log(format_args!("cannot stat {count} blobs: timed out"));
            return;
        }
    };
    let missing = match answer.receive() {
        Ok(answer) if answer.missing.iter().all(|sha256| sha256s.contains(sha256)) => {
            answer.missing
        }
        Ok(_) => {
            shared.settle(&all, Settled::Failed, |counts| {
                counts.stats += 1;
                counts.refused += 1;
            });
            shared.log(format_args!(
                "a StatBlobs answer for {count} blobs is refused: it names a blob not asked for"
            ));
            return;
        }
        Err(error) => {
            shared.settle(&all, Settled::Failed, |counts| {
                counts.stats += 1;
                counts.refused += 1;
            });
            shared.log(format_args!(
                "a StatBlobs answer for {count} blobs is refused: {error}"
            ));
            return;
        }
    };
    shared.settle(&[], Settled::Done, |counts| counts.stats += 1);
    for wanted in batch {
        if !missing.contains(&wanted.sha256) {
            shared.settle(&[wanted.sha256.as_str()], Settled::Done, |counts| {
                counts.already_held += 1;
            });
            shared.log(format_args!(
                "blob {}: the plane already holds it",
                wanted.sha256
            ));
            continue;
        }
        let sha256 = wanted.sha256.clone();
        if !shared.spawn_upload_task(put(Arc::clone(&shared), wanted)) {
            shared.settle(&[sha256.as_str()], Settled::Done, |_| {});
        }
    }
}

/// Uploads one blob under a permit and settles its outcome.
async fn put(shared: Arc<Shared>, wanted: Wanted) {
    let sha256 = wanted.sha256.clone();
    let (outcome, detail) = match put_blob(&shared, wanted).await {
        Ok(()) => (Outcome::Uploaded, "uploaded".to_owned()),
        Err((outcome, detail)) => (outcome, detail),
    };
    let settled = match outcome {
        Outcome::Uploaded => Settled::Done,
        Outcome::Failed | Outcome::Refused => Settled::Failed,
    };
    shared.settle(&[sha256.as_str()], settled, |counts| match outcome {
        Outcome::Uploaded => counts.uploaded += 1,
        Outcome::Failed => counts.failed += 1,
        Outcome::Refused => counts.refused += 1,
    });
    shared.log(format_args!("blob {sha256}: {detail}"));
}

/// Reads and uploads `wanted` under a permit; the error is the outcome and its class.
async fn put_blob(shared: &Arc<Shared>, wanted: Wanted) -> Result<(), (Outcome, String)> {
    let failed = |detail: String| (Outcome::Failed, detail);
    let _permit = shared
        .uploads
        .permits
        .acquire()
        .await
        .map_err(|_| failed("the uploader is closed".to_owned()))?;
    let id: BlobId = wanted
        .sha256
        .parse()
        .map_err(|_| failed("upload failed: not a sha256".to_owned()))?;
    let store = shared
        .store()
        .map_err(|error| failed(format!("upload failed: {error}")))?;
    let reader: BlobReader = blocking(store, |store| Ok(store.blob_reader()))
        .await
        .map_err(|error| failed(format!("upload failed: {error}")))?;
    let read = tokio::task::spawn_blocking(move || reader.get(&id)).await;
    let content = match read {
        Ok(Ok(content)) => content,
        Ok(Err(error @ (StoreError::BlobMissing(_) | StoreError::BlobCorrupt(_)))) => {
            return Err(failed(format!("cannot read it: {error}")));
        }
        Ok(Err(error)) => return Err(failed(format!("cannot read it: {error}"))),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(_) => return Err(failed("the read was cancelled".to_owned())),
    };
    let size = content.len() as u64;
    let limit = shared.uploads.max_blob_bytes.load(Ordering::Relaxed);
    if limit != 0 && size > limit {
        return Err(failed(format!(
            "not uploaded: its {size} bytes exceed the plane's limit of {limit}"
        )));
    }
    let channel = shared
        .blob_channel()
        .ok_or_else(|| failed("upload failed: no channel".to_owned()))?;
    let token = shared
        .blob_token()
        .await
        .map_err(|error| failed(format!("upload failed: no access token: {error}")))?;
    let pause = shared
        .uploads
        .pause
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let header = wire::PutBlobHeader {
        sha256: wanted.sha256.clone(),
        size,
        media_type: String::new(),
        attempt_id: wanted.attempt_id,
        lease_epoch: wanted.lease_epoch,
        purpose: wanted.purpose.into(),
    };
    let (parts, body) = mpsc::channel(1);
    let mut client = RunnerServiceClient::new(channel);
    let call = pin!(client.put_blob(with_bearer(ReceiverStream::new(body), token.as_ref())));
    let produce = pin!(produce(
        parts,
        header,
        content,
        pause,
        shared.settings.call_timeout,
    ));
    let answer = match drive(call, produce, shared.settings.call_timeout).await {
        Some(Ok(answer)) => answer.into_inner(),
        Some(Err(status)) => return Err(failed(format!("upload failed: {:?}", status.code()))),
        None => return Err(failed("upload failed: timed out".to_owned())),
    };
    match answer.receive() {
        Ok(answer) if answer.sha256 == wanted.sha256 && answer.size == size => Ok(()),
        Ok(_) => Err((
            Outcome::Refused,
            "the PutBlob answer is refused: it names another blob or size".to_owned(),
        )),
        Err(error) => Err((
            Outcome::Refused,
            format!("the PutBlob answer is refused: {error}"),
        )),
    }
}

/// Polls `call`, and `produce` beside it until it has sent the last chunk, then waits for
/// `call`'s answer for at most `timeout`; `None` when that runs out, or when `produce` timed out
/// on a part. Each part `produce` sends is bounded by `timeout`; the time a pause holds it is not.
async fn drive<T>(
    mut call: std::pin::Pin<&mut impl Future<Output = T>>,
    mut produce: std::pin::Pin<&mut impl Future<Output = Produced>>,
    timeout: std::time::Duration,
) -> Option<T> {
    tokio::select! {
        answer = &mut call => return Some(answer),
        produced = &mut produce => if produced == Produced::TimedOut {
            return None;
        },
    }
    tokio::time::timeout(timeout, call).await.ok()
}

/// How [`produce`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Produced {
    /// It sent every part, or the call stopped taking them because it has ended.
    Sent,
    /// A part waited longer than the call timeout to be taken: the plane stopped reading.
    TimedOut,
}

/// Sends `header`, then `content` in chunks of [`CHUNK_BYTES`], each send bounded by `timeout`,
/// holding after the first chunk while `pause` is armed, without a bound; stops when the call
/// has stopped reading.
async fn produce(
    parts: mpsc::Sender<wire::PutBlobRequest>,
    header: wire::PutBlobHeader,
    content: Vec<u8>,
    pause: Option<UploadPause>,
    timeout: std::time::Duration,
) -> Produced {
    let send = |part| {
        let parts = &parts;
        async move {
            match tokio::time::timeout(
                timeout,
                parts.send(wire::PutBlobRequest { part: Some(part) }),
            )
            .await
            {
                Ok(Ok(())) => None,
                // The call ended and dropped the body: its answer tells how.
                Ok(Err(_)) => Some(Produced::Sent),
                Err(_) => Some(Produced::TimedOut),
            }
        }
    };
    if let Some(ended) = send(put_blob_request::Part::Header(header)).await {
        return ended;
    }
    let mut pause = pause;
    for chunk in content.chunks(CHUNK_BYTES) {
        if let Some(ended) = send(put_blob_request::Part::Chunk(chunk.to_vec())).await {
            return ended;
        }
        if let Some(pause) = pause.take() {
            pause.hold().await;
        }
    }
    Produced::Sent
}

/// The wanted blobs of the decoded `rows`; a row that does not decode is logged and skipped.
fn wanted_of(shared: &Shared, rows: &[LinkEvent]) -> Vec<Wanted> {
    rows.iter()
        .flat_map(
            |row| match wire::RunnerEvent::decode(row.payload.as_slice()) {
                Ok(event) => named_blobs(&event),
                Err(_) => {
                    shared.log(format_args!(
                        "seq {}: the stored event does not decode",
                        row.seq
                    ));
                    Vec::new()
                }
            },
        )
        .collect()
}

/// Pages through the unacknowledged rows from the first one, and uploads the blobs of each page
/// that names any.
async fn scan(shared: Arc<Shared>, number: u64) {
    let Ok(store) = shared.store() else { return };
    let position = match blocking(Arc::clone(&store), |store| store.link_position()).await {
        Ok(position) => position,
        Err(error) => {
            shared.log(format_args!(
                "generation {number}: cannot scan the outbox for blobs: {error}"
            ));
            return;
        }
    };
    let mut from = position.first_unacked_seq;
    let mut named = 0;
    loop {
        let page = blocking(Arc::clone(&store), move |store| {
            store.unacked_link_events(from, SCAN_PAGE)
        })
        .await;
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                shared.log(format_args!(
                    "generation {number}: cannot scan the outbox for blobs: {error}"
                ));
                return;
            }
        };
        let Some(last) = page.last().map(|row| row.seq) else {
            break;
        };
        let wanted = wanted_of(&shared, &page);
        named += wanted.len();
        shared.upload(wanted);
        if page.len() < SCAN_PAGE as usize {
            break;
        }
        from = last + 1;
    }
    shared.log(format_args!(
        "generation {number}: the outbox scan found {named} blobs named"
    ));
}

/// Uploads the blobs of `sha256s` that the event at `seq` names, with its fence.
async fn need_blobs(shared: Arc<Shared>, seq: u64, sha256s: Vec<String>) {
    let Ok(store) = shared.store() else { return };
    let rows = blocking(store, move |store| store.unacked_link_events(seq, 1)).await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            shared.log(format_args!(
                "NeedBlobs for seq {seq}: cannot read the event: {error}"
            ));
            return;
        }
    };
    let rows: Vec<LinkEvent> = rows.into_iter().filter(|row| row.seq == seq).collect();
    let wanted: Vec<Wanted> = wanted_of(&shared, &rows)
        .into_iter()
        .filter(|wanted| sha256s.contains(&wanted.sha256))
        .collect();
    if wanted.is_empty() {
        shared.log(format_args!(
            "NeedBlobs for seq {seq}: no unacknowledged event there names those blobs"
        ));
        return;
    }
    let count = wanted.len();
    shared.upload(wanted);
    shared.log(format_args!(
        "NeedBlobs for seq {seq}: uploading {count} blobs"
    ));
}
