//! The fake runner: a scripted, in-memory `runner/v1` client against which
//! the plane's stream side is tested without runner code (design §13, D14).
//!
//! [`FakeRunner`] registers, authenticates with an EdDSA client assertion,
//! opens `Connect` and sends `Hello` with its outbox position and held
//! attempts. Once a `Hello` is accepted, a reader task of its own handles
//! every message as it arrives, so a directive is acted on at once, never at
//! the next heartbeat (#156, Q1): it applies `Ack`s, replays on `Resend`,
//! uploads blobs again on `NeedBlobs`, receipts each directive and aborts the
//! attempt a `Cancel` names, aborts as lost an attempt a `HeartbeatAck`
//! revokes, and takes the assignments of a `ClaimResult`.
//!
//! The runner has one worker unless [`FakeRunner::set_workers`] says
//! otherwise, and declares the step kinds it takes
//! ([`FakeRunner::set_step_kinds`]). It claims when [`FakeRunner::claim`] is
//! called or, with [`FakeRunner::set_auto_claim`] on, keeps one claim open
//! while a worker is free. It starts each assigned attempt once, refuses a
//! second attempt of a running job as a duplicate and a step kind it does
//! not take as unsupported, and stays silent on a `StageJob` it started.
//!
//! Its work is simulated: a commit, gates or push step, begun by a
//! `StepJob` or by [`FakeRunner::start_step`], runs until
//! [`FakeRunner::release_step`] or the attempt's end, so a cancel or a
//! revoked lease can land during one. A commit reaches a fake head, gates
//! report progress, and a push requests a push credential for what its
//! assignment names and keeps it valid; [`FakeRunner::reject_push`] injects an
//! authentication rejection.
//!
//! Its timers, the heartbeat, the token refresh at [`REFRESH_MARGIN`] left
//! and the push credential renewal below [`PUSH_RENEWAL_MARGIN`], run on a
//! [`ScenarioClock`] that moves only through [`FakeRunner::advance`], and the
//! client assertions stay on wall time, as the fake plane checks them.
//!
//! Every message the runner receives passes its receive check first
//! ([`Receive::receive`]). A refused unary response fails the call with
//! [`RunnerError::Receive`]; on the stream, a body-less envelope is ignored
//! and counted, and a refusal whose rule closes the stream
//! ([`Rule::closes_stream`]) closes it (design §5.3 rule 6).
//!
//! [`FakeRunner::stop`] crashes the runner, keeping its in-memory state or
//! discarding it; discarding starts a new outbox epoch and forgets the held
//! attempts with their steps, the uploaded blobs and the receipted
//! directives, but keeps the settings, the runner id, the key and the access
//! token. [`FakeRunner::resume`] lets it connect again.
//!
//! Two gates let a driver order the runner's work against the plane's:
//! [`FakeRunner::hold_replay`] holds the replay after an accepted `Hello`
//! until [`FakeRunner::release_replay`], and an [`UploadPause`] holds an
//! upload after its first chunk until it is released. Every message sent
//! and received, and each directive's arrival and receipt, is recorded in
//! the runner's log ([`LogEntry`]).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::{Channel, Endpoint};
use tonic::{Request, Status, Streaming};

use crate::check::{Receive, ReceiveError, Rule};
use crate::common::v1::Secret;
use crate::fakes::plane::CHUNK_BYTES;
use crate::fakes::scenarios::WorkStep;
use crate::runner::v1::runner_service_client::RunnerServiceClient;
use crate::runner::v1::{
    ASSERTION_TYPE, AttemptOutcome, AttemptOutcomeKind, AttemptStartFailedReason,
    AuthenticateRequest, BlobPurpose, ClaimResult, ConnectRequest, ConnectResponse, Directive,
    DirectiveDisposition, DirectiveReceipt, EventBatch, Heartbeat, HeartbeatAck, HeldAttempt,
    Hello, HelloAccepted, HelloRejected, HelloRejectionStatus, LoadSummary, PlaneHeldAttempt,
    Progress, PutBlobHeader, PutBlobRequest, Reauthenticate, RecordPut, RegisterRequest,
    RunnerEvent, RunnerMode, RunnerState, SessionLimits, StatBlobsRequest, Warning,
    connect_request, connect_response, directive, hello_ack, lease_state, progress,
    put_blob_request, runner_event,
};

mod outbox;
mod work;

pub use outbox::{MAX_BATCH_EVENTS, Outbox};
pub use work::PUSH_RENEWAL_MARGIN;

/// How long before its access token expires the runner refreshes it: 20
/// minutes (#156, Q4).
pub const REFRESH_MARGIN: Duration = Duration::from_secs(20 * 60);

/// The longest the runner waits for one answer from the plane.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// The protocol minor version the runner speaks unless set otherwise.
pub const PROTOCOL_MINOR: u32 = 0;

/// The version the runner reports.
pub const RUNNER_VERSION: &str = "0.1.0";

/// The capabilities digest every heartbeat carries: the sha256 of nothing.
const CAPABILITIES_DIGEST: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The PKCS#8 v1 prefix of an Ed25519 private key, before its 32-byte seed.
const PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04, 0x20,
];

/// How often a wait for an answer looks again.
const POLL: Duration = Duration::from_millis(1);

/// The runner side's clock: the time its timers and event stamps read,
/// moved only by [`advance`](Self::advance). Clones share one clock.
#[derive(Debug, Clone)]
pub struct ScenarioClock(Arc<Mutex<SystemTime>>);

impl ScenarioClock {
    /// A clock that reads `start` until it is advanced.
    pub fn new(start: SystemTime) -> Self {
        Self(Arc::new(Mutex::new(start)))
    }

    /// The current time.
    pub fn now(&self) -> SystemTime {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Moves the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *now += by;
    }
}

/// A runner's Ed25519 key pair: the 32-byte seed and its public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunnerKey {
    /// The secret key, as its 32-byte seed.
    pub seed: [u8; 32],
    /// The public key `Register` sends.
    pub public_key: [u8; 32],
}

impl RunnerKey {
    /// The RFC 8032 test 1 key pair (section 7.1), so a test knows the
    /// public key independently of any signing code.
    pub const RFC8032_TEST_1: Self = Self {
        seed: hex32("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"),
        public_key: hex32("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"),
    };

    /// The secret key as a PKCS#8 v1 document, as `jsonwebtoken` reads it.
    fn pkcs8_der(&self) -> Vec<u8> {
        PKCS8_PREFIX.iter().chain(&self.seed).copied().collect()
    }
}

/// 64 lowercase hex characters as 32 bytes, at compile time.
const fn hex32(text: &str) -> [u8; 32] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("not a lowercase hex digit"),
        }
    }
    let bytes = text.as_bytes();
    assert!(bytes.len() == 64, "not 64 hex characters");
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (nibble(bytes[2 * i]) << 4) | nibble(bytes[2 * i + 1]);
        i += 1;
    }
    out
}

/// The lowercase hex sha256 of `bytes`, the form of every sha256 in the
/// protocol.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// What [`FakeRunner::stop`] does with the runner's in-memory state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopMode {
    /// Keeps the outbox, the held attempts, the uploaded blobs and the
    /// receipted directives, as a restart with a durable outbox would.
    KeepState,
    /// Drops them and starts a new outbox epoch, keeping the runner id, the
    /// key and the access token.
    DiscardState,
}

/// How far an attempt the runner holds has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptStatus {
    /// The attempt runs.
    Running,
    /// The runner stopped its work and reported this outcome.
    Aborted(AttemptOutcomeKind),
    /// The runner finished its work and reported `succeeded`.
    Succeeded,
    /// The runner did not start the attempt, for this reason.
    Refused(AttemptStartFailedReason),
}

/// An attempt the runner holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunnerAttempt {
    /// The attempt's job.
    pub job_id: String,
    /// The lease epoch it holds the attempt under.
    pub lease_epoch: u64,
    /// How far it has got.
    pub status: AttemptStatus,
    /// The head its `StepJob` named or its simulated commits reached, a full
    /// commit id; `None` without either.
    pub head: Option<String>,
    /// The simulated step it is in, if any.
    pub step: Option<WorkStep>,
    /// Whether a `StepJob` assigned it.
    pub step_job: bool,
}

/// The runner's state at one instant, recorded when a directive arrives and
/// when its receipt is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moment {
    /// The directive.
    pub directive_id: String,
    /// The scenario clock's time.
    pub at: SystemTime,
    /// The highest `seq` the plane had acknowledged.
    pub acked_seq: u64,
    /// The `seq` of the last outbox event.
    pub last_seq: u64,
    /// How many heartbeats the runner had sent.
    pub heartbeats_sent: u64,
    /// How many uploads were paused.
    pub uploads_paused: usize,
}

/// One entry of the runner's log. Streams are numbered from 1 in the order
/// the runner opened them.
#[derive(Debug, Clone)]
pub enum LogEntry {
    /// `Register` returned this runner id.
    Registered(String),
    /// `Authenticate` minted an access token expiring then, by the plane
    /// clock.
    Authenticated(SystemTime),
    /// The runner opened stream `stream`.
    ConnectOpened(u64),
    /// [`FakeRunner::connect`] refused to connect, without a call, after an
    /// `upgrade_required`.
    ConnectRefused,
    /// The runner sent a message on a stream.
    Sent(u64, Box<connect_request::Body>),
    /// The runner received a message that passed its receive check.
    Received(u64, Box<connect_response::Body>),
    /// The runner refused a received message; one whose rule closes the
    /// stream closed it.
    Refused(u64, ReceiveError),
    /// The runner ignored a body-less envelope.
    Ignored(u64),
    /// A stream ended, with OK (`None`) or the status code.
    StreamEnded(u64, Option<tonic::Code>),
    /// The runner closed a stream itself.
    StreamClosed(u64),
    /// The runner stopped reading and sending on a stream it left open.
    Abandoned(u64),
    /// The runner stopped.
    Stopped(StopMode),
    /// `PutBlob` stored a blob.
    BlobUploaded(String),
    /// A blob upload failed with the status code.
    UploadFailed(String, tonic::Code),
    /// A directive arrived.
    DirectiveSeen(Moment),
    /// The receipt of a directive was appended and sent.
    ReceiptSent(Moment),
}

/// Why a fake runner call failed.
#[derive(Debug)]
pub enum RunnerError {
    /// The plane URL does not parse.
    Url(tonic::transport::Error),
    /// A call failed with this status.
    Status(Status),
    /// A received message failed its receive check.
    Receive(ReceiveError),
    /// The plane rejected the `Hello`.
    Rejected(HelloRejected),
    /// The plane required an upgrade to at least this protocol minor; the
    /// runner does not connect again.
    UpgradeRequired {
        /// The lowest minor the plane accepts.
        min_protocol_minor: u32,
    },
    /// The client assertion could not be signed.
    Sign(jsonwebtoken::errors::Error),
    /// The runner has not registered.
    NotRegistered,
    /// The runner is stopped.
    Stopped,
    /// The runner has no open stream.
    NotConnected,
    /// The stream ended before the awaited answer.
    StreamEnded,
    /// The runner holds no attempt with this id, or the call needs a running
    /// one.
    UnknownAttempt(String),
    /// The current step of the attempt with this id does not allow the call.
    WrongStep(String),
    /// The plane did not answer within [`ANSWER_TIMEOUT`].
    Timeout(&'static str),
    /// The plane answered something the protocol does not allow there.
    Protocol(String),
}

impl fmt::Display for RunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(error) => write!(f, "the plane URL does not parse: {error}"),
            Self::Status(status) => write!(f, "the call failed: {status}"),
            Self::Receive(error) => write!(f, "a received message is refused: {error}"),
            Self::Rejected(rejected) => write!(f, "the Hello was rejected: {rejected:?}"),
            Self::UpgradeRequired { min_protocol_minor } => write!(
                f,
                "the plane requires protocol minor {min_protocol_minor} or later"
            ),
            Self::Sign(error) => write!(f, "the client assertion is not signed: {error}"),
            Self::NotRegistered => f.write_str("the runner has not registered"),
            Self::Stopped => f.write_str("the runner is stopped"),
            Self::NotConnected => f.write_str("the runner has no open stream"),
            Self::StreamEnded => f.write_str("the stream ended before the answer"),
            Self::UnknownAttempt(id) => write!(f, "the runner holds no attempt {id}"),
            Self::WrongStep(id) => {
                write!(f, "the step of attempt {id} does not allow the call")
            }
            Self::Timeout(what) => write!(f, "no {what} within {ANSWER_TIMEOUT:?}"),
            Self::Protocol(detail) => write!(f, "protocol violation: {detail}"),
        }
    }
}

impl std::error::Error for RunnerError {}

impl From<Status> for RunnerError {
    fn from(status: Status) -> Self {
        Self::Status(status)
    }
}

/// Holds an upload after its first chunk until [`release`](Self::release).
/// Clones share one pause.
#[derive(Debug, Clone)]
pub struct UploadPause(Arc<watch::Sender<PauseState>>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PauseState {
    Armed,
    Paused,
    Released,
}

impl Default for UploadPause {
    fn default() -> Self {
        Self::new()
    }
}

impl UploadPause {
    /// A pause that holds the upload it is given.
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(PauseState::Armed)))
    }

    /// Returns once the upload holds after its first chunk, or the pause was
    /// released.
    pub async fn paused(&self) {
        let mut state = self.0.subscribe();
        // The sender lives in `self`, so the channel stays open.
        let _ = state.wait_for(|state| *state != PauseState::Armed).await;
    }

    /// Lets the upload go on.
    pub fn release(&self) {
        self.0.send_replace(PauseState::Released);
    }

    fn mark_paused(&self) {
        self.0.send_if_modified(|state| {
            let armed = *state == PauseState::Armed;
            if armed {
                *state = PauseState::Paused;
            }
            armed
        });
    }

    async fn released(&self) {
        let mut state = self.0.subscribe();
        let _ = state.wait_for(|state| *state == PauseState::Released).await;
    }
}

/// A stream the runner abandoned with [`FakeRunner::abandon`]: open, but no
/// longer read or written by the runner.
#[derive(Debug)]
pub struct AbandonedStream {
    // Kept so the plane's side of the stream stays open.
    _requests: mpsc::UnboundedSender<ConnectRequest>,
    responses: Streaming<ConnectResponse>,
    ignored: u64,
}

impl AbandonedStream {
    /// The next message the plane sent on the stream, receive-checked, or
    /// `None` once it ended with OK. Body-less envelopes are skipped and
    /// counted in [`ignored`](Self::ignored).
    ///
    /// # Errors
    ///
    /// Returns the status the stream ended with, a refused message, or a
    /// timeout after [`ANSWER_TIMEOUT`] for one message.
    pub async fn next_body(&mut self) -> Result<Option<connect_response::Body>, RunnerError> {
        loop {
            let message = tokio::time::timeout(ANSWER_TIMEOUT, self.responses.message())
                .await
                .map_err(|_| RunnerError::Timeout("message on the abandoned stream"))??;
            let Some(message) = message else {
                return Ok(None);
            };
            match checked(message) {
                // The receive check refuses an envelope without a body.
                Checked::Accepted(message) => return Ok(message.body),
                Checked::Ignored => self.ignored += 1,
                Checked::Refused(error) => return Err(RunnerError::Receive(error)),
            }
        }
    }

    /// How many body-less envelopes [`next_body`](Self::next_body) skipped.
    pub fn ignored(&self) -> u64 {
        self.ignored
    }
}

/// A scripted fake runner; clones share one runner.
#[derive(Debug, Clone)]
pub struct FakeRunner(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    client: RunnerServiceClient<Channel>,
    registration_token: String,
    key: RunnerKey,
    clock: ScenarioClock,
    acked: watch::Sender<u64>,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    protocol_minor: u32,
    runner_id: Option<String>,
    audience: String,
    /// The access token and its expiry, by the plane clock.
    token: Option<(String, SystemTime)>,
    outbox: Outbox,
    attempts: BTreeMap<String, RunnerAttempt>,
    blobs: HashMap<String, Blob>,
    receipted: HashSet<String>,
    live: Option<Live>,
    stream_count: u64,
    abandoned: Option<AbandonedStream>,
    hold_replay: bool,
    stopped: bool,
    upgrade_required: Option<u32>,
    next_heartbeat: Option<SystemTime>,
    heartbeats_sent: u64,
    heartbeat_acks: u64,
    last_heartbeat_ack: Option<HeartbeatAck>,
    reauthenticated: u64,
    uploads_paused: usize,
    ignored: u64,
    claims: u64,
    workers: u32,
    /// The step kinds the runner takes and declares.
    step_kinds: Vec<i32>,
    auto_claim: bool,
    /// The `request_id` of the open automatic claim.
    open_claim: Option<String>,
    /// How many credential requests were sent; it numbers the next one and
    /// is never reset, so no request id is used twice.
    credential_requests: u64,
    /// The push of each attempt whose step is one, by attempt id.
    pushes: BTreeMap<String, work::Push>,
    log: Vec<LogEntry>,
}

/// An uploaded blob, kept to upload it again.
#[derive(Debug, Clone)]
struct Blob {
    bytes: Vec<u8>,
    attempt_id: String,
    lease_epoch: u64,
}

/// The runner's open stream.
#[derive(Debug)]
struct Live {
    stream: u64,
    requests: mpsc::UnboundedSender<ConnectRequest>,
    session_id: String,
    limits: SessionLimits,
    heartbeat_every: Duration,
    replay_held: bool,
    reader: Option<Reader>,
}

/// The reader task of a stream, with the signal that makes it hand the
/// stream back.
#[derive(Debug)]
struct Reader {
    task: JoinHandle<Option<Streaming<ConnectResponse>>>,
    abandon: oneshot::Sender<()>,
}

impl Live {
    fn close(mut self) {
        if let Some(reader) = self.reader.take() {
            reader.task.abort();
        }
    }
}

/// A received message, by its receive check's verdict.
enum Checked<M> {
    Accepted(M),
    Ignored,
    Refused(ReceiveError),
}

/// Applies the receive check to `message` as design §5.3 rule 6 reads it:
/// a body-less envelope is ignored, any other refusal refuses it.
fn checked<M: Receive<Error = ReceiveError>>(message: M) -> Checked<M> {
    match message.receive() {
        Ok(message) => Checked::Accepted(message),
        Err(error) if error.rule == Rule::NoBody => Checked::Ignored,
        Err(error) => Checked::Refused(error),
    }
}

/// `message`, accepted by its receive check.
fn received<M: Receive<Error = ReceiveError>>(message: M) -> Result<M, RunnerError> {
    message.receive().map_err(RunnerError::Receive)
}

/// `message` with the bearer `token`.
fn bearer<T>(message: T, token: &str) -> Result<Request<T>, RunnerError> {
    let mut request = Request::new(message);
    let value = format!("Bearer {token}")
        .parse()
        .map_err(|_| RunnerError::Protocol("the access token is not ASCII".to_owned()))?;
    request.metadata_mut().insert("authorization", value);
    Ok(request)
}

/// A fresh `jti`, unique within the process.
fn jti() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("fake-runner-jti-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

impl Inner {
    fn moment(&self, directive_id: &str, at: SystemTime) -> Moment {
        Moment {
            directive_id: directive_id.to_owned(),
            at,
            acked_seq: self.outbox.acked_seq(),
            last_seq: self.outbox.last_seq(),
            heartbeats_sent: self.heartbeats_sent,
            uploads_paused: self.uploads_paused,
        }
    }

    /// Sends `body` on the open stream; without one, it is not sent.
    fn send(&mut self, body: connect_request::Body) -> Result<(), RunnerError> {
        let live = self.live.as_ref().ok_or(RunnerError::NotConnected)?;
        let stream = live.stream;
        live.requests
            .send(ConnectRequest {
                body: Some(body.clone()),
            })
            .map_err(|_| RunnerError::StreamEnded)?;
        self.log.push(LogEntry::Sent(stream, Box::new(body)));
        Ok(())
    }

    /// Sends every batch the outbox has ready, unless the replay is held.
    fn pump(&mut self) {
        let Some(live) = &self.live else {
            return;
        };
        if live.replay_held {
            return;
        }
        let limits = live.limits;
        while let Some(events) = self.outbox.next_batch(&limits) {
            if self
                .send(connect_request::Body::Events(EventBatch { events }))
                .is_err()
            {
                return;
            }
        }
    }

    fn append(&mut self, event: RunnerEvent) -> u64 {
        let seq = self.outbox.append(event);
        self.pump();
        seq
    }

    /// Closes the open stream from the runner's side.
    fn close_stream(&mut self) {
        if let Some(live) = self.live.take() {
            self.log.push(LogEntry::StreamClosed(live.stream));
            live.close();
        }
    }

    /// Ends the running attempt's work and appends its outcome, with the head
    /// it reached, then claims again if due.
    fn end(&mut self, attempt_id: &str, kind: AttemptOutcomeKind, at: SystemTime) {
        let Some(attempt) = self.attempts.get_mut(attempt_id) else {
            return;
        };
        if attempt.status != AttemptStatus::Running {
            return;
        }
        attempt.status = match kind {
            AttemptOutcomeKind::Succeeded => AttemptStatus::Succeeded,
            kind => AttemptStatus::Aborted(kind),
        };
        attempt.step = None;
        self.pushes.remove(attempt_id);
        let event = fenced_event(
            &attempt.job_id,
            attempt_id,
            attempt.lease_epoch,
            at,
            runner_event::Body::Outcome(AttemptOutcome {
                kind: kind.into(),
                reason: String::new(),
                head: attempt.head.clone(),
            }),
        );
        self.append(event);
        self.keep_claim();
    }

    /// Aborts as lost every running attempt the plane does not hold for the
    /// runner at the same lease epoch.
    fn reconcile(&mut self, held: &[PlaneHeldAttempt], at: SystemTime) {
        let stale: Vec<String> = self
            .attempts
            .iter()
            .filter(|(id, attempt)| {
                attempt.status == AttemptStatus::Running
                    && !held.iter().any(|plane| {
                        plane.attempt_id == **id && plane.lease_epoch == attempt.lease_epoch
                    })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.end(&id, AttemptOutcomeKind::Lost, at);
        }
    }

    /// Receipts `directive` at once and aborts the attempt a `Cancel` names.
    fn on_directive(&mut self, directive: &Directive, at: SystemTime) {
        let id = directive.directive_id.clone();
        self.log.push(LogEntry::DirectiveSeen(self.moment(&id, at)));
        if !self.receipted.insert(id.clone()) {
            return;
        }
        let cancelled = match &directive.kind {
            Some(directive::Kind::Cancel(cancel)) => self
                .attempts
                .get(&cancel.attempt_id)
                .filter(|attempt| {
                    attempt.status == AttemptStatus::Running
                        && attempt.lease_epoch == cancel.lease_epoch
                })
                .map(|_| cancel.attempt_id.clone()),
            _ => None,
        };
        let disposition = if cancelled.is_some() {
            DirectiveDisposition::AppliedInSession
        } else {
            DirectiveDisposition::NotApplicable
        };
        self.append(runner_level_event(
            at,
            runner_event::Body::Receipt(DirectiveReceipt {
                directive_id: id.clone(),
                disposition: disposition.into(),
                detail: String::new(),
            }),
        ));
        if let Some(attempt_id) = cancelled {
            self.end(&attempt_id, AttemptOutcomeKind::Cancelled, at);
        }
        self.log.push(LogEntry::ReceiptSent(self.moment(&id, at)));
    }

    fn held(&self) -> Vec<HeldAttempt> {
        self.attempts
            .iter()
            .filter(|(_, attempt)| attempt.status == AttemptStatus::Running)
            .map(|(id, attempt)| HeldAttempt {
                attempt_id: id.clone(),
                lease_epoch: attempt.lease_epoch,
                phase: String::new(),
            })
            .collect()
    }

    fn connected_stream(&self) -> Option<u64> {
        self.live.as_ref().map(|live| live.stream)
    }
}

fn runner_level_event(at: SystemTime, body: runner_event::Body) -> RunnerEvent {
    RunnerEvent {
        seq: 0,
        at: Some(at.into()),
        body: Some(body),
        ..RunnerEvent::default()
    }
}

fn fenced_event(
    job_id: &str,
    attempt_id: &str,
    lease_epoch: u64,
    at: SystemTime,
    body: runner_event::Body,
) -> RunnerEvent {
    RunnerEvent {
        seq: 0,
        at: Some(at.into()),
        job_id: job_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_epoch,
        body: Some(body),
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish_acked(&self, inner: &Inner) {
        self.acked.send_replace(inner.outbox.acked_seq());
    }

    /// Handles one message read on stream `stream`; returns whether the
    /// reader stops.
    fn on_response(self: &Arc<Self>, stream: u64, message: ConnectResponse) -> bool {
        use connect_response::Body;

        let mut inner = self.lock();
        if inner.connected_stream() != Some(stream) {
            return true;
        }
        let body = match checked(message) {
            Checked::Accepted(message) => match message.body {
                Some(body) => body,
                None => return false,
            },
            Checked::Ignored => {
                inner.ignored += 1;
                inner.log.push(LogEntry::Ignored(stream));
                return false;
            }
            Checked::Refused(error) => {
                let closes = error.rule.closes_stream();
                inner.log.push(LogEntry::Refused(stream, error));
                if closes {
                    inner.close_stream();
                }
                return closes;
            }
        };
        inner
            .log
            .push(LogEntry::Received(stream, Box::new(body.clone())));
        let now = self.clock.now();
        match body {
            Body::Ack(ack) => {
                inner.outbox.ack(ack.seq);
                self.publish_acked(&inner);
                inner.pump();
            }
            Body::Resend(resend) => {
                inner.outbox.replay_from(resend.from);
                inner.pump();
            }
            Body::NeedBlobs(need) => {
                let resend = inner.outbox.unacked_from(need.seq);
                let blobs: Vec<(String, Blob)> = need
                    .sha256
                    .iter()
                    .filter_map(|sha256| {
                        inner
                            .blobs
                            .get(sha256)
                            .map(|blob| (sha256.clone(), blob.clone()))
                    })
                    .collect();
                let shared = Arc::clone(self);
                tokio::spawn(async move { shared.reupload(stream, blobs, resend).await });
            }
            Body::Directive(directive) => inner.on_directive(&directive, now),
            Body::HeartbeatAck(ack) => {
                for lease in &ack.leases {
                    if matches!(lease.state, Some(lease_state::State::Revoked(_)))
                        && inner
                            .attempts
                            .get(&lease.attempt_id)
                            .is_some_and(|attempt| attempt.lease_epoch == lease.lease_epoch)
                    {
                        inner.end(&lease.attempt_id, AttemptOutcomeKind::Lost, now);
                    }
                }
                inner.heartbeat_acks += 1;
                inner.last_heartbeat_ack = Some(ack);
            }
            Body::Reauthenticated(_) => inner.reauthenticated += 1,
            Body::ClaimResult(result) => inner.on_claim_result(&result, now),
            Body::CredentialResponse(response) => inner.on_credential(&response),
            Body::HelloAck(_)
            | Body::HeadRecorded(_)
            | Body::PermissionAcknowledgement(_)
            | Body::PermissionAnswered(_)
            | Body::GoAway(_) => {}
        }
        false
    }

    /// Records that stream `stream` ended.
    fn ended(&self, stream: u64, code: Option<tonic::Code>) {
        let mut inner = self.lock();
        inner.log.push(LogEntry::StreamEnded(stream, code));
        if inner.connected_stream() == Some(stream) {
            inner.live = None;
        }
    }

    /// Uploads `blobs` again after a `NeedBlobs`, then resends `resend`, the
    /// events from the one the plane holds, on stream `stream`.
    async fn reupload(&self, stream: u64, blobs: Vec<(String, Blob)>, resend: Vec<RunnerEvent>) {
        for (sha256, blob) in blobs {
            if let Err(error) = self.upload(&sha256, &blob, None).await {
                let code = match error {
                    RunnerError::Status(status) => status.code(),
                    _ => tonic::Code::Unknown,
                };
                self.lock().log.push(LogEntry::UploadFailed(sha256, code));
            }
        }
        let mut inner = self.lock();
        if inner.connected_stream() == Some(stream) && !resend.is_empty() {
            // A stream that ended in between replays on the next connect.
            let _ = inner.send(connect_request::Body::Events(EventBatch { events: resend }));
        }
    }

    fn token(&self) -> Result<String, RunnerError> {
        self.lock()
            .token
            .as_ref()
            .map(|(token, _)| token.clone())
            .ok_or(RunnerError::NotRegistered)
    }

    /// `StatBlobs`, then `PutBlob` when the plane lacks the blob, paused
    /// after the first chunk when `pause` is given.
    async fn upload(
        &self,
        sha256: &str,
        blob: &Blob,
        pause: Option<UploadPause>,
    ) -> Result<(), RunnerError> {
        let token = self.token()?;
        let mut client = self.client.clone();
        let stat = client
            .stat_blobs(bearer(
                StatBlobsRequest {
                    sha256: vec![sha256.to_owned()],
                },
                &token,
            )?)
            .await?
            .into_inner();
        let stat = received(stat)?;
        if !stat.missing.iter().any(|missing| missing == sha256) {
            if let Some(pause) = pause {
                pause.release();
            }
            return Ok(());
        }

        let (parts, outgoing) = mpsc::unbounded_channel();
        let part = |part| PutBlobRequest { part: Some(part) };
        let header = put_blob_request::Part::Header(PutBlobHeader {
            sha256: sha256.to_owned(),
            size: blob.bytes.len() as u64,
            media_type: "application/octet-stream".to_owned(),
            attempt_id: blob.attempt_id.clone(),
            lease_epoch: blob.lease_epoch,
            purpose: BlobPurpose::Outbox.into(),
        });
        // The receiving end lives until the call below ends.
        let _ = parts.send(part(header));
        let mut chunks = blob.bytes.chunks(CHUNK_BYTES);
        if let Some(first) = chunks.next() {
            let _ = parts.send(part(put_blob_request::Part::Chunk(first.to_vec())));
        }
        let call = client.put_blob(bearer(UnboundedReceiverStream::new(outgoing), &token)?);
        let feed = async move {
            if let Some(pause) = pause {
                self.lock().uploads_paused += 1;
                pause.mark_paused();
                pause.released().await;
                self.lock().uploads_paused -= 1;
            }
            for chunk in chunks {
                let _ = parts.send(part(put_blob_request::Part::Chunk(chunk.to_vec())));
            }
        };
        let (response, ()) = tokio::join!(call, feed);
        let response = received(response?.into_inner())?;
        if response.sha256 != sha256 {
            return Err(RunnerError::Protocol(format!(
                "PutBlob stored {}, not {sha256}",
                response.sha256
            )));
        }
        self.lock()
            .log
            .push(LogEntry::BlobUploaded(sha256.to_owned()));
        Ok(())
    }
}

/// Reads stream `stream` until it ends, the runner closes it, or `abandon`
/// fires, in which case it hands the stream back.
async fn read(
    shared: Arc<Shared>,
    stream: u64,
    mut responses: Streaming<ConnectResponse>,
    mut abandon: oneshot::Receiver<()>,
) -> Option<Streaming<ConnectResponse>> {
    loop {
        tokio::select! {
            biased;
            signal = &mut abandon => {
                return signal.is_ok().then_some(responses);
            }
            message = responses.message() => {
                let stop = match message {
                    Ok(Some(message)) => shared.on_response(stream, message),
                    Ok(None) => {
                        shared.ended(stream, None);
                        true
                    }
                    Err(status) => {
                        shared.ended(stream, Some(status.code()));
                        true
                    }
                };
                if stop {
                    return None;
                }
            }
        }
    }
}

/// Polls `probe` until it gives a value, for at most [`ANSWER_TIMEOUT`].
async fn poll<T>(
    what: &'static str,
    mut probe: impl FnMut() -> Option<T>,
) -> Result<T, RunnerError> {
    let wait = async {
        loop {
            if let Some(value) = probe() {
                return value;
            }
            tokio::time::sleep(POLL).await;
        }
    };
    tokio::time::timeout(ANSWER_TIMEOUT, wait)
        .await
        .map_err(|_| RunnerError::Timeout(what))
}

impl FakeRunner {
    /// A runner for the plane at `url` that registers with
    /// `registration_token`, signs with `key`, speaks `protocol_minor` and
    /// keeps time on `clock`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::Url`] when `url` does not parse.
    pub fn new(
        url: impl Into<String>,
        registration_token: impl Into<String>,
        key: RunnerKey,
        protocol_minor: u32,
        clock: ScenarioClock,
    ) -> Result<Self, RunnerError> {
        let channel = Endpoint::from_shared(url.into())
            .map_err(RunnerError::Url)?
            .connect_lazy();
        Ok(Self(Arc::new(Shared {
            client: RunnerServiceClient::new(channel),
            registration_token: registration_token.into(),
            key,
            clock,
            acked: watch::Sender::new(0),
            inner: Mutex::new(Inner {
                protocol_minor,
                workers: 1,
                step_kinds: work::DEFAULT_STEP_KINDS.map(i32::from).to_vec(),
                ..Inner::default()
            }),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock()
    }

    /// The runner's clock.
    pub fn clock(&self) -> &ScenarioClock {
        &self.0.clock
    }

    /// Registers the runner's public key and returns its runner id.
    ///
    /// # Errors
    ///
    /// Returns the call's status or the response's receive-check refusal.
    pub async fn register(&self) -> Result<String, RunnerError> {
        let (protocol_minor, workers_total) = {
            let inner = self.lock();
            (inner.protocol_minor, inner.workers)
        };
        let request = RegisterRequest {
            registration_token: Some(Secret {
                value: self.0.registration_token.clone(),
            }),
            public_key: self.0.key.public_key.to_vec(),
            runner_version: RUNNER_VERSION.to_owned(),
            protocol_minor,
            workers_total,
            ..RegisterRequest::default()
        };
        let response = self.0.client.clone().register(request).await?.into_inner();
        let response = received(response)?;
        let mut inner = self.lock();
        inner.runner_id = Some(response.runner_id.clone());
        inner.audience = response.audience;
        inner
            .log
            .push(LogEntry::Registered(response.runner_id.clone()));
        Ok(response.runner_id)
    }

    /// Signs a client assertion on wall time and exchanges it for an access
    /// token.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::NotRegistered`] before [`register`](Self::register),
    /// a signing failure, the call's status or the response's refusal.
    pub async fn authenticate(&self) -> Result<(), RunnerError> {
        let (runner_id, audience) = {
            let inner = self.lock();
            let runner_id = inner.runner_id.clone().ok_or(RunnerError::NotRegistered)?;
            (runner_id, inner.audience.clone())
        };
        let now = unix_now();
        let claims = json!({
            "iss": runner_id,
            "sub": runner_id,
            "aud": audience,
            "iat": now,
            "exp": now + 300,
            "jti": jti(),
        });
        let assertion = jsonwebtoken::encode(
            &Header::new(Algorithm::EdDSA),
            &claims,
            &EncodingKey::from_ed_der(&self.0.key.pkcs8_der()),
        )
        .map_err(RunnerError::Sign)?;
        let response = self
            .0
            .client
            .clone()
            .authenticate(AuthenticateRequest {
                client_assertion_type: ASSERTION_TYPE.to_owned(),
                client_assertion: Some(Secret { value: assertion }),
            })
            .await?
            .into_inner();
        let response = received(response)?;
        let token = response.access_token.map(|secret| secret.value);
        let expires_at = response.expires_at.map(SystemTime::try_from);
        let (Some(token), Some(Ok(expires_at))) = (token, expires_at) else {
            return Err(RunnerError::Protocol(
                "the access token's expiry is not a valid time".to_owned(),
            ));
        };
        let mut inner = self.lock();
        inner.token = Some((token, expires_at));
        inner.log.push(LogEntry::Authenticated(expires_at));
        Ok(())
    }

    /// Whether the access token is missing or has [`REFRESH_MARGIN`] or less
    /// left by the runner's clock.
    fn token_due(&self) -> bool {
        let now = self.0.clock.now();
        self.lock().token.as_ref().is_none_or(|(_, expires_at)| {
            expires_at
                .duration_since(now)
                .is_ok_and(|left| left <= REFRESH_MARGIN)
                || *expires_at <= now
        })
    }

    /// Sets the protocol minor the next `Hello` carries.
    pub fn set_protocol_minor(&self, minor: u32) {
        self.lock().protocol_minor = minor;
    }

    /// Whether, after an accepted `Hello`, the runner holds its replay until
    /// [`release_replay`](Self::release_replay).
    pub fn hold_replay(&self, hold: bool) {
        self.lock().hold_replay = hold;
    }

    /// Lets the held replay go out.
    pub fn release_replay(&self) {
        let mut inner = self.lock();
        if let Some(live) = &mut inner.live {
            live.replay_held = false;
        }
        inner.pump();
    }

    /// Opens `Connect`, authenticating first when the token is missing or
    /// due, sends `Hello` and returns the accepted `HelloAccepted`.
    ///
    /// On acceptance the runner takes `acked_seq` as acknowledged, aborts as
    /// lost each attempt the plane does not hold at its epoch, receipts the
    /// pending directives, starts its reader task, and replays from
    /// `acked_seq + 1` unless the replay is held. It then requests again the
    /// push credentials that are due, and makes the automatic claim.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::UpgradeRequired`] for an `upgrade_required`
    /// rejection and on every later call, without calling the plane;
    /// [`RunnerError::Rejected`] for another rejection; or the failure of
    /// authenticating, opening the stream or reading the `HelloAck`.
    pub async fn connect(&self) -> Result<HelloAccepted, RunnerError> {
        {
            let mut inner = self.lock();
            if inner.stopped {
                return Err(RunnerError::Stopped);
            }
            if let Some(min_protocol_minor) = inner.upgrade_required {
                inner.log.push(LogEntry::ConnectRefused);
                return Err(RunnerError::UpgradeRequired { min_protocol_minor });
            }
            if inner.runner_id.is_none() {
                return Err(RunnerError::NotRegistered);
            }
        }
        if self.token_due() {
            self.authenticate().await?;
        }
        let token = self.0.token()?;
        let (requests, outgoing) = mpsc::unbounded_channel();
        let stream = {
            let mut inner = self.lock();
            inner.close_stream();
            inner.stream_count += 1;
            let stream = inner.stream_count;
            let hello = Hello {
                runner_version: RUNNER_VERSION.to_owned(),
                protocol_minor: inner.protocol_minor,
                features: crate::fakes::plane::DEFAULT_FEATURES
                    .iter()
                    .map(|&feature| feature.to_owned())
                    .collect(),
                outbox_epoch: inner.outbox.epoch().to_owned(),
                first_unacked_seq: inner.outbox.first_unacked_seq(),
                last_seq: inner.outbox.last_seq(),
                workers_total: inner.workers,
                step_kinds: inner.step_kinds.clone(),
                mode: RunnerMode::Worker.into(),
                held_attempts: inner.held(),
                ..Hello::default()
            };
            inner.log.push(LogEntry::ConnectOpened(stream));
            let body = connect_request::Body::Hello(hello);
            // The receiving end is alive: it is moved into the call below.
            let _ = requests.send(ConnectRequest {
                body: Some(body.clone()),
            });
            inner.log.push(LogEntry::Sent(stream, Box::new(body)));
            stream
        };
        let mut responses = self
            .0
            .client
            .clone()
            .connect(bearer(UnboundedReceiverStream::new(outgoing), &token)?)
            .await?
            .into_inner();
        let ack = loop {
            let message = tokio::time::timeout(ANSWER_TIMEOUT, responses.message())
                .await
                .map_err(|_| RunnerError::Timeout("HelloAck"))??
                .ok_or(RunnerError::StreamEnded)?;
            match checked(message) {
                Checked::Accepted(message) => match message.body {
                    Some(connect_response::Body::HelloAck(ack)) => break ack,
                    other => {
                        return Err(RunnerError::Protocol(format!(
                            "the first message is not a HelloAck: {other:?}"
                        )));
                    }
                },
                Checked::Ignored => {
                    let mut inner = self.lock();
                    inner.ignored += 1;
                    inner.log.push(LogEntry::Ignored(stream));
                }
                Checked::Refused(error) => {
                    let mut inner = self.lock();
                    inner.log.push(LogEntry::Refused(stream, error.clone()));
                    inner.log.push(LogEntry::StreamClosed(stream));
                    return Err(RunnerError::Receive(error));
                }
            }
        };
        let mut inner = self.lock();
        inner.log.push(LogEntry::Received(
            stream,
            Box::new(connect_response::Body::HelloAck(ack.clone())),
        ));
        let accepted = match ack.result {
            Some(hello_ack::Result::Accepted(accepted)) => accepted,
            Some(hello_ack::Result::Rejected(rejected)) => {
                if rejected.status() == HelloRejectionStatus::UpgradeRequired {
                    inner.upgrade_required = Some(rejected.min_protocol_minor);
                    return Err(RunnerError::UpgradeRequired {
                        min_protocol_minor: rejected.min_protocol_minor,
                    });
                }
                return Err(RunnerError::Rejected(rejected));
            }
            None => {
                return Err(RunnerError::Protocol(
                    "the HelloAck has no result".to_owned(),
                ));
            }
        };
        let now = self.0.clock.now();
        inner.outbox.ack(accepted.acked_seq);
        inner
            .outbox
            .replay_from(accepted.acked_seq.saturating_add(1));
        self.0.publish_acked(&inner);
        let heartbeat_every = Duration::from_secs(
            accepted
                .timings
                .map_or(0, |timings| timings.heartbeat_seconds)
                .into(),
        );
        let (abandon, abandoned) = oneshot::channel();
        let task = tokio::spawn(read(Arc::clone(&self.0), stream, responses, abandoned));
        inner.live = Some(Live {
            stream,
            requests,
            session_id: accepted.session_id.clone(),
            limits: accepted.limits.unwrap_or_default(),
            heartbeat_every,
            replay_held: inner.hold_replay,
            reader: Some(Reader { task, abandon }),
        });
        inner.next_heartbeat = Some(now + heartbeat_every);
        // The plane dropped the open claims and the held push requests with
        // the old stream.
        inner.open_claim = None;
        inner.forget_push_requests();
        inner.reconcile(&accepted.held_attempts, now);
        for directive in &accepted.pending_directives {
            inner.on_directive(directive, now);
        }
        inner.pump();
        inner.renew_pushes(now);
        inner.keep_claim();
        Ok(accepted)
    }

    /// Appends `count` attempt-less `Warning` events and sends them when
    /// connected; returns the `seq` of the last.
    pub fn emit_warnings(&self, count: u64) -> u64 {
        let now = self.0.clock.now();
        let mut inner = self.lock();
        for index in 0..count {
            inner.outbox.append(runner_level_event(
                now,
                runner_event::Body::Warning(Warning {
                    message: format!("warning {index}"),
                }),
            ));
        }
        inner.pump();
        inner.outbox.last_seq()
    }

    /// Holds `attempt_id` of `job_id` under `lease_epoch` and appends its
    /// `attempt_started`; returns that event's `seq`.
    pub fn hold_attempt(&self, job_id: &str, attempt_id: &str, lease_epoch: u64) -> u64 {
        let now = self.0.clock.now();
        let attempt = RunnerAttempt {
            job_id: job_id.to_owned(),
            lease_epoch,
            status: AttemptStatus::Running,
            head: None,
            step: None,
            step_job: false,
        };
        self.lock().start(attempt_id, attempt, now)
    }

    /// Appends a `Progress` event of the held `attempt_id`, fenced with
    /// `lease_epoch`; returns its `seq`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::UnknownAttempt`] for an attempt it never held.
    pub fn append_progress(&self, attempt_id: &str, lease_epoch: u64) -> Result<u64, RunnerError> {
        let now = self.0.clock.now();
        let mut inner = self.lock();
        let job_id = inner
            .attempts
            .get(attempt_id)
            .map(|attempt| attempt.job_id.clone())
            .ok_or_else(|| RunnerError::UnknownAttempt(attempt_id.to_owned()))?;
        Ok(inner.append(fenced_event(
            &job_id,
            attempt_id,
            lease_epoch,
            now,
            runner_event::Body::Progress(Progress {
                event: Some(progress::Event::Compaction(progress::Compaction {})),
            }),
        )))
    }

    /// Appends a `RecordPut` of the held `attempt_id`, fenced with its epoch
    /// and naming the uploaded blob `sha256`; returns its `seq`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::UnknownAttempt`] for an attempt it never held.
    pub fn append_record(&self, attempt_id: &str, sha256: &str) -> Result<u64, RunnerError> {
        let now = self.0.clock.now();
        let mut inner = self.lock();
        let attempt = inner
            .attempts
            .get(attempt_id)
            .cloned()
            .ok_or_else(|| RunnerError::UnknownAttempt(attempt_id.to_owned()))?;
        let size = inner
            .blobs
            .get(sha256)
            .map_or(0, |blob| blob.bytes.len() as u64);
        Ok(inner.append(fenced_event(
            &attempt.job_id,
            attempt_id,
            attempt.lease_epoch,
            now,
            runner_event::Body::Record(RecordPut {
                kind: "fake".to_owned(),
                version: 1,
                sha256: sha256.to_owned(),
                size,
            }),
        )))
    }

    /// Makes the next batch go out without its first event.
    pub fn skip_next_seq(&self) {
        self.lock().outbox.skip_next();
    }

    /// Sends a `Claim` for one slot and returns its `request_id`. Unlike an
    /// automatic claim it asks for no free worker, and the runner starts the
    /// assignment it brings even without one.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::NotConnected`] without an open stream.
    pub fn claim(&self) -> Result<String, RunnerError> {
        self.lock().send_claim()
    }

    /// Waits for the `ClaimResult` of `request_id`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::Timeout`] when none arrives in time.
    pub async fn claim_result(&self, request_id: &str) -> Result<ClaimResult, RunnerError> {
        poll("ClaimResult", || {
            self.with_log(|log| {
                log.iter().find_map(|entry| match entry {
                    LogEntry::Received(_, body) => match body.as_ref() {
                        connect_response::Body::ClaimResult(result)
                            if result.request_id == request_id =>
                        {
                            Some(result.clone())
                        }
                        _ => None,
                    },
                    _ => None,
                })
            })
        })
        .await
    }

    /// Sends a `Heartbeat` listing the running attempts and returns its
    /// `HeartbeatAck`.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::NotConnected`], or the stream's end or a
    /// timeout before the answer.
    pub async fn heartbeat(&self) -> Result<HeartbeatAck, RunnerError> {
        let (stream, before) = {
            let mut inner = self.lock();
            let before = inner.heartbeat_acks;
            let held = inner.held();
            let (workers_free, workers_total) = (inner.workers_free(), inner.workers);
            let last_seq = inner.outbox.last_seq();
            inner.send(connect_request::Body::Heartbeat(Heartbeat {
                state: RunnerState::Online.into(),
                workers_free,
                workers_total,
                load: Some(LoadSummary::default()),
                held,
                last_seq,
                capabilities_digest: CAPABILITIES_DIGEST.to_owned(),
                ..Heartbeat::default()
            }))?;
            inner.heartbeats_sent += 1;
            let now = self.0.clock.now();
            let every = inner
                .live
                .as_ref()
                .map_or(Duration::ZERO, |l| l.heartbeat_every);
            inner.next_heartbeat = Some(now + every);
            (inner.connected_stream(), before)
        };
        self.answer("HeartbeatAck", stream, |inner| {
            (inner.heartbeat_acks > before)
                .then(|| inner.last_heartbeat_ack.clone())
                .flatten()
        })
        .await
    }

    /// Waits until `probe` gives a value, failing when stream `stream` ends
    /// first.
    async fn answer<T>(
        &self,
        what: &'static str,
        stream: Option<u64>,
        mut probe: impl FnMut(&Inner) -> Option<T>,
    ) -> Result<T, RunnerError> {
        poll(what, || {
            let inner = self.lock();
            if let Some(value) = probe(&inner) {
                return Some(Ok(value));
            }
            (inner.connected_stream() != stream).then_some(Err(RunnerError::StreamEnded))
        })
        .await?
    }

    /// Moves the runner's clock forward by `by` and runs the timers that fall
    /// due, awaiting each answer: an in-stream token refresh when
    /// [`REFRESH_MARGIN`] or less is left, then a heartbeat. Then it sends the
    /// push credential requests that are due, without awaiting their answers,
    /// as a plane may hold them. Without an open stream no timer runs; the
    /// token is refreshed at the next connect.
    ///
    /// # Errors
    ///
    /// Returns the failure of a refresh or heartbeat.
    pub async fn advance(&self, by: Duration) -> Result<(), RunnerError> {
        self.0.clock.advance(by);
        if !self.is_connected() {
            return Ok(());
        }
        if self.token_due() {
            self.refresh().await?;
        }
        let due = {
            let inner = self.lock();
            inner
                .next_heartbeat
                .is_some_and(|due| self.0.clock.now() >= due)
        };
        if due {
            self.heartbeat().await?;
        }
        let now = self.0.clock.now();
        self.lock().renew_pushes(now);
        Ok(())
    }

    /// Authenticates again and hands the new token to the open stream with
    /// `Reauthenticate`, awaiting `Reauthenticated`.
    async fn refresh(&self) -> Result<(), RunnerError> {
        self.authenticate().await?;
        let token = self.0.token()?;
        let (stream, before) = {
            let mut inner = self.lock();
            let before = inner.reauthenticated;
            inner.send(connect_request::Body::Reauthenticate(Reauthenticate {
                access_token: Some(Secret { value: token }),
            }))?;
            (inner.connected_stream(), before)
        };
        self.answer("Reauthenticated", stream, |inner| {
            (inner.reauthenticated > before).then_some(())
        })
        .await
    }

    /// Closes the open stream from the runner's side, as a dropped
    /// connection would.
    pub fn drop_stream(&self) {
        self.lock().close_stream();
    }

    /// Stops reading and sending on the open stream but keeps it open, as a
    /// half-open connection would; [`take_abandoned`](Self::take_abandoned)
    /// hands it out.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::NotConnected`] without an open stream, or
    /// [`RunnerError::StreamEnded`] when it ended before it was abandoned.
    pub async fn abandon(&self) -> Result<(), RunnerError> {
        let reader = self
            .lock()
            .live
            .as_mut()
            .and_then(|live| live.reader.take())
            .ok_or(RunnerError::NotConnected)?;
        // The reader may have stopped already; the join below tells.
        let _ = reader.abandon.send(());
        let responses = reader.task.await.ok().flatten();
        let mut inner = self.lock();
        let live = inner.live.take();
        let (Some(live), Some(responses)) = (live, responses) else {
            return Err(RunnerError::StreamEnded);
        };
        inner.log.push(LogEntry::Abandoned(live.stream));
        inner.abandoned = Some(AbandonedStream {
            _requests: live.requests,
            responses,
            ignored: 0,
        });
        Ok(())
    }

    /// The stream [`abandon`](Self::abandon) left open, if any.
    pub fn take_abandoned(&self) -> Option<AbandonedStream> {
        self.lock().abandoned.take()
    }

    /// Crashes the runner: closes its stream and keeps or discards its
    /// in-memory state as `mode` says. It connects again only after
    /// [`resume`](Self::resume).
    pub fn stop(&self, mode: StopMode) {
        let mut inner = self.lock();
        inner.close_stream();
        inner.abandoned = None;
        inner.stopped = true;
        inner.next_heartbeat = None;
        if mode == StopMode::DiscardState {
            inner.outbox = Outbox::new();
            inner.attempts.clear();
            inner.blobs.clear();
            inner.receipted.clear();
            inner.pushes.clear();
        }
        inner.log.push(LogEntry::Stopped(mode));
        self.0.publish_acked(&inner);
    }

    /// Lets a stopped runner connect again.
    pub fn resume(&self) {
        self.lock().stopped = false;
    }

    /// Uploads `bytes` for the held `attempt_id` with `StatBlobs` and then,
    /// when the plane lacks them, `PutBlob` in [`CHUNK_BYTES`] chunks, and
    /// returns their sha256. With `pause`, the upload holds after its first
    /// chunk until the pause is released. Blob calls are not fenced, so an
    /// abort of the attempt does not end the upload.
    ///
    /// # Errors
    ///
    /// Returns [`RunnerError::UnknownAttempt`], or a call's status or
    /// refusal.
    pub async fn upload_blob(
        &self,
        attempt_id: &str,
        bytes: Vec<u8>,
        pause: Option<UploadPause>,
    ) -> Result<String, RunnerError> {
        let sha256 = sha256_hex(&bytes);
        let blob = {
            let mut inner = self.lock();
            let lease_epoch = inner
                .attempts
                .get(attempt_id)
                .map(|attempt| attempt.lease_epoch)
                .ok_or_else(|| RunnerError::UnknownAttempt(attempt_id.to_owned()))?;
            let blob = Blob {
                bytes,
                attempt_id: attempt_id.to_owned(),
                lease_epoch,
            };
            inner.blobs.insert(sha256.clone(), blob.clone());
            blob
        };
        self.0.upload(&sha256, &blob, pause).await?;
        Ok(sha256)
    }

    /// The runner id `Register` returned.
    pub fn runner_id(&self) -> Option<String> {
        self.lock().runner_id.clone()
    }

    /// The current outbox epoch.
    pub fn outbox_epoch(&self) -> String {
        self.lock().outbox.epoch().to_owned()
    }

    /// The highest `seq` the plane acknowledged.
    pub fn acked_seq(&self) -> u64 {
        self.lock().outbox.acked_seq()
    }

    /// A watch of [`acked_seq`](Self::acked_seq).
    pub fn acked_watch(&self) -> watch::Receiver<u64> {
        self.0.acked.subscribe()
    }

    /// The `seq` of the last outbox event.
    pub fn last_seq(&self) -> u64 {
        self.lock().outbox.last_seq()
    }

    /// Whether the runner has an open stream.
    pub fn is_connected(&self) -> bool {
        self.lock().live.is_some()
    }

    /// The `session_id` of the open stream.
    pub fn session_id(&self) -> Option<String> {
        self.lock()
            .live
            .as_ref()
            .map(|live| live.session_id.clone())
    }

    /// The access token's expiry, by the plane clock.
    pub fn access_token_expiry(&self) -> Option<SystemTime> {
        self.lock()
            .token
            .as_ref()
            .map(|(_, expires_at)| *expires_at)
    }

    /// The held attempt `attempt_id`.
    pub fn attempt(&self, attempt_id: &str) -> Option<RunnerAttempt> {
        self.lock().attempts.get(attempt_id).cloned()
    }

    /// How many body-less envelopes the runner ignored.
    pub fn ignored(&self) -> u64 {
        self.lock().ignored
    }

    /// How many heartbeats the runner sent.
    pub fn heartbeats_sent(&self) -> u64 {
        self.lock().heartbeats_sent
    }

    /// Calls `read` with the runner's log.
    pub fn with_log<T>(&self, read: impl FnOnce(&[LogEntry]) -> T) -> T {
        read(&self.lock().log)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_key_decodes_and_wraps_its_seed() {
        let key = RunnerKey::RFC8032_TEST_1;
        assert_eq!(key.seed[0], 0x9d);
        assert_eq!(key.public_key[31], 0x1a);
        let der = key.pkcs8_der();
        assert_eq!(der.len(), 48);
        assert_eq!(&der[16..], &key.seed);
    }

    #[test]
    fn the_clock_moves_only_when_advanced() {
        let start = SystemTime::UNIX_EPOCH;
        let clock = ScenarioClock::new(start);
        let shared = clock.clone();
        shared.advance(Duration::from_secs(5));
        assert_eq!(clock.now(), start + Duration::from_secs(5));
    }
}
