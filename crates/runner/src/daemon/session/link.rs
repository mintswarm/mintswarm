//! The runner's link with the plane: the one `Connect` stream of the daemon's session, a reader
//! task per stream, and the calls made on it.
//!
//! A [`Link`] owns the current stream and its generation number, the requests waiting for the
//! plane's answer by `request_id` (credentials, head reports and claims), the directive queue
//! and its dedup set, the push guard's clock and the directive notify handle. Its calls take
//! `&self`, return `Send` futures and fail with one error type, [`LinkError`]. Each call does its
//! work at once and the returned future only waits for the answer.
//!
//! # Generations
//!
//! Every stream the link opens is a numbered generation, published on a `watch` channel
//! ([`Link::generation`]) as a [`Generation`] whose [`Phase`] is `Opening`, `Open` or `Ended`.
//! Phases only move forward: a value for an older generation is dropped, and so is one that
//! would move the current generation backwards or replace its `Ended`. A generation therefore
//! goes from `Opening` to `Open` to `Ended`, or from `Opening` to `Ended`, and its first `Ended`
//! stands. The generation's reader publishes `Open` or `Ended(Rejected)` itself when it reads
//! the `HelloAck`, before it reads further, and later its end, so that an `Open` cannot hide a
//! `Lost` and a `Lost` cannot hide a rejection. A `HelloRejected{upgrade_required}` is also kept
//! by the link for good ([`Link::upgrade_required`]): a newer generation cannot hide it, and the
//! link opens no stream after it.
//!
//! [`Link::hello`] runs its open in a task of its own under the link's opening lock and waits
//! for that task, so dropping the returned future does not cancel the open: its generation still
//! ends `Open` or `Ended`, never stuck in `Opening`. The open:
//!
//! 1. reserves the next generation by publishing it `Opening`;
//! 2. half-closes the current stream, failing its waiting requests as disconnected, and waits,
//!    for at most the call timeout, for its reader to read it to its end, so the plane never sees
//!    two streams of the runner at once; the replaced stream's end publishes nothing;
//! 3. takes the current access token from the link's [`TokenSource`] when it has one, takes
//!    `outbox_epoch`, `first_unacked_seq` and `last_seq` from the runner store's outbox position
//!    in place of the `Hello`'s own, and opens `Connect` with it, with the token's sensitive
//!    `Bearer` as its `authorization`; a link without a token source sends no `Authenticate` and
//!    no `authorization`, as a development plane allows, and a failed token ends the generation
//!    as failed with [`LinkError::Unauthenticated`];
//! 4. waits, for at most the call timeout, for the reader's `HelloAck`, and publishes
//!    `Ended(Failed)` when a call fails or runs out, or the ack does not come.
//!
//! It gives the `HelloAccepted` only when its generation is `Open` at that moment, and
//! [`LinkError::Disconnected`] when it has already ended. The `HelloAccepted` it gives has
//! `pending_directives` emptied: they are queued like pushed directives, and only
//! [`Link::heartbeat`] hands directives over, so none reaches a caller twice in a process.
//!
//! # The reader
//!
//! Every message the plane sends goes through its receive check before it is used. A credential
//! answer or claim result that fails it fails its waiting request as [`LinkError::Malformed`]; a
//! `HelloAck` that fails it ends the generation as failed; any other is logged and dropped. A
//! `HeartbeatAck` restarts the push guard's clock, which `HelloAccepted` starts. A `Directive` is
//! queued and fires the notify handle, unless its `directive_id` was already handed over or is
//! already queued. A `GoAway` and the stream's end fail every waiting request as disconnected.
//!
//! # The access token
//!
//! [`Link::access_token`] gives the token source's current token for the link's other calls, and
//! `None` on a link without one. Each generation the plane accepts, on a link with a token
//! source, gets a refresher, which every heartbeat period of its `HelloAccepted` asks the source
//! for the token and, when it differs from the one the stream last presented, sends it in a
//! `Reauthenticate` on that stream; the source decides when a token is refreshed. The refresher
//! keeps no handle on the stream and stops once its generation's stream is gone or not open. A
//! `Reauthenticated` is logged with the new expiry and keeps the stream open.
//!
//! # The outbox
//!
//! [`Link::report`] appends an event to the runner store's link outbox under the next seq, and
//! [`Link::put_record`] stores a record's bytes in the blob store under their sha256 and appends
//! its `RecordPut`, in one blocking call; each append is spawned when the call is made, so
//! dropping the returned future does not stop it. [`Link::acked`] reads the highest seq the
//! store has acknowledged. Every store call runs in `spawn_blocking`, holding the store's mutex
//! only inside, so no guard lives across an `.await`. A link without a store has no outbox: these
//! calls fail with [`OutboxError::NoStore`].
//!
//! Each generation the plane accepts gets a sender, on a link with a store, which stops when the
//! generation's stream is dropped. It acknowledges the store forward to the `HelloAccepted`'s
//! `acked_seq`, sends every row from the first unacknowledged seq as stored bytes with its
//! original seq, keeps at most `max_in_flight_events` events and `max_in_flight_bytes` bytes
//! unacknowledged, acknowledges the store on `Ack` and sends again from a `Resend`'s seq. The
//! request stream takes an event batch only when no other message waits, and holds at most one
//! batch ahead of the wire, so a heartbeat never waits behind the event window. A sender that
//! cannot read the store ends its generation as lost, so the session reconnects.
//!
//! # Blob uploads
//!
//! The bytes the outbox's events name travel through the blob calls, not the stream: the
//! uploader in the `blobs` module puts them beside the sender, on three triggers:
//! [`Link::put_record`], and [`Link::report`] for an event that names blobs, once the append is
//! done; each accepted generation, whose scan pages through the unacknowledged rows, 256 a page,
//! each page in its own blocking call, and uploads the blobs of each page that names any; and a
//! `NeedBlobs`, answered by uploading the named blobs with the fence of the event at its seq. A
//! `Hello` always offers `need_blobs` in its `features`. The link never resends after a
//! `NeedBlobs`: the plane releases the held event once its blob is put.
//!
//! Each batch is stat-ed with `StatBlobs`, then each blob the plane lacks is uploaded with
//! `PutBlob`, at most two at once, both calls carrying the access token when the link has a
//! token source. `StatBlobs` is bounded by the call timeout; so is each part `PutBlob` sends, so
//! a plane that stops reading fails the upload, and so is the wait for the `PutBlob` answer once
//! its last chunk is sent; the time an upload is held by a pause is not. A
//! sha256 already in flight is left out of a batch and kept as a re-ask with that batch's fence,
//! and an empty batch makes no call. A failure is logged and retried only on the next trigger:
//! a re-ask made while the upload was in flight starts one fresh upload when it fails or is
//! refused, and is dropped when it succeeds, so a failure never loops. A blob larger than the
//! `max_blob_bytes` of the last `HelloAccepted` is not uploaded; before the first, no local limit
//! applies and the plane's refusal fails the upload.
//!
//! The blob calls go over a connection of their own, the session's second channel, so their
//! chunks never share a flow-control window with `Connect`, and blobs are read through a
//! [`BlobReader`](crate::exec::store::BlobReader) outside the store's mutex, so a long read never
//! holds back the receipts. Every `StatBlobsResponse` and `PutBlobResponse` goes through its
//! receive check, and one that fails it, names a blob not asked for or a sha256 or size other
//! than the one put, is refused and not acted on.
//!
//! Every outcome clears its sha256's in-flight mark before its count in [`BlobCounts`] moves,
//! both under one mutex, so a reader that sees a count also sees the mark cleared. Every upload,
//! scan and `NeedBlobs` task goes into one `JoinSet` behind the same mutex as a `closed` flag:
//! each spawn checks the flag under it, and `Link::close` sets the flag and aborts every task
//! under it, so no upload outlives the link's session or starts after it.
//! [`Link::pause_next_upload`] and [`Link::blob_counts`] are test and diagnostic seams.
//!
//! # Receipts
//!
//! [`Link::heartbeat`] writes a `DirectiveReceipt{DELIVERED}` for each directive it hands over, in
//! order, before its future returns them. A future dropped before it returns gives them back:
//! they go to the head of the queue, out of the handed set, and the notify fires; the next
//! heartbeat hands them over again with a second receipt, which the plane settles idempotently. A
//! directive has a receipt and no caller holding it only when the caller drops it after the
//! future returned it. A failed receipt write queues the directives again without firing the
//! notify. The handed set lives only in the process: after a restart, a directive the plane
//! still lists is handed over again with a second receipt, which the plane settles idempotently.
//!
//! # The push guard
//!
//! A push credential request fenced by an attempt is refused locally, as
//! [`LinkError::LeaseUnconfirmed`], when more than the push guard's limit has passed on the
//! runner's monotonic clock since the last `HeartbeatAck`, or since `HelloAccepted` before the
//! first: the lease may be lost. Unfenced requests are never guarded.
//!
//! The log names only states, the plane's URL, counts, request ids and error classes: never a
//! token or another secret value. Every `Resend` is logged with its seq before the sender acts on
//! it.
//!
//! # Test seams
//!
//! Two seams are compiled only for tests, never into a release binary: each stream counts the
//! `HeartbeatAck`s its reader read while it was current, and [`Link::skip_seq_once`] makes the
//! sender leave one seq out of its next frame, as a runner that skips a seq would, until the
//! plane's `Resend` asks for it.

mod blobs;
mod codec;
mod outbox;
mod refresh;
mod sender;

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use mintswarm_domain::ids::Seq;
use mintswarm_proto::check::Receive;
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::link::{self as plane_link, FromWireError, PlaneLink};
use mintswarm_proto::runner::v1 as wire;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::transport::Channel;
use tonic::{Request, Streaming};
use uuid::Uuid;
use wire::{connect_request, connect_response, credential_request, credential_response, hello_ack};

pub use blobs::{BlobCounts, UploadPause};
use codec::{ConnectCodec, EventFrame, Lanes};
pub use outbox::{HeartbeatFuture, OutboxError};
use sender::Signal;

use super::ReportError;
use crate::daemon::SharedLog;
use crate::exec::store::{LinkPosition, Store, StoreError};
use crate::plane_auth::{AccessToken, AuthError, TokenSource};

/// The path of the `Connect` call.
const CONNECT_PATH: &str = "/mintswarm.runner.v1.RunnerService/Connect";

/// The feature under which the plane asks for missing blobs with `NeedBlobs`.
const NEED_BLOBS: &str = "need_blobs";

/// Why a link call failed.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// No stream was open, or it ended before the answer came.
    #[error("the link with the plane is not connected")]
    Disconnected,
    /// The plane rejected the `Hello`.
    #[error("the plane rejected the Hello: {}", rejection_name(.0))]
    Rejected(wire::HelloRejected),
    /// The plane refused the credential request.
    #[error("the plane refused the credential: {reason}: {detail}")]
    Denied {
        /// The refusal's reason, as the proto names it.
        reason: String,
        /// The plane's explanation.
        detail: String,
    },
    /// A push fenced by an attempt was refused locally: no `HeartbeatAck` confirmed the lease
    /// within the push guard's limit.
    #[error("the lease is unconfirmed: no heartbeat was acknowledged within the push guard")]
    LeaseUnconfirmed,
    /// The plane's answer fails its receive check; the error names the field and the rule, never
    /// a value.
    #[error("the plane's answer is malformed: {0}")]
    Malformed(FromWireError),
    /// A call failed with this code.
    #[error("the call failed: {0:?}")]
    Failed(tonic::Code),
    /// A call ran past the call timeout.
    #[error("the call timed out")]
    TimedOut,
    /// The token source gave no access token for `Connect`.
    #[error("the plane gave no access token: {0}")]
    Unauthenticated(#[source] AuthError),
    /// The runner store's outbox position cannot be read.
    #[error("cannot read the outbox position: {0}")]
    Position(#[source] StoreError),
    /// The link outbox cannot be written or read: the link has no store, the store failed, or
    /// `put_record` was given an event that does not name its bytes.
    #[error("the link outbox failed: {0}")]
    Outbox(#[source] OutboxError),
}

/// The proto name of a rejection's status.
fn rejection_name(rejected: &wire::HelloRejected) -> &'static str {
    wire::HelloRejectionStatus::try_from(rejected.status)
        .unwrap_or(wire::HelloRejectionStatus::Unspecified)
        .as_str_name()
}

/// One stream generation and where it stands.
#[derive(Debug, Clone, PartialEq)]
pub struct Generation {
    /// The generation's number: 0 before the first open, then one more for each open.
    pub number: u64,
    /// Where it stands.
    pub phase: Phase,
}

/// Where a stream generation stands; it only moves forward.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// The stream is being opened.
    Opening,
    /// The plane accepted the stream's `Hello`; its `HelloAccepted`, with `pending_directives`
    /// emptied.
    Open(Arc<wire::HelloAccepted>),
    /// The stream ended, or was never opened.
    Ended(StreamEnd),
}

impl Phase {
    /// The phase's place in the only order phases move in.
    fn rank(&self) -> u8 {
        match self {
            Phase::Opening => 0,
            Phase::Open(_) => 1,
            Phase::Ended(_) => 2,
        }
    }
}

/// Why a stream generation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    /// A newer generation replaced it.
    Replaced,
    /// It closed or broke.
    Lost,
    /// The plane sent `GoAway`, with its `reconnect_after` when it names one.
    GoAway(Option<Duration>),
    /// The plane rejected the `Hello` with this status.
    Rejected(wire::HelloRejectionStatus),
    /// It could not be opened: a call failed or ran out, or the `HelloAck` did not come or
    /// failed its receive check.
    Failed,
}

/// What the session tells its link.
#[derive(Debug, Clone)]
pub(super) struct LinkSettings {
    /// The plane's URL, for the log.
    pub(super) plane_address: String,
    /// How long opening `Connect`, the `HelloAck` or reading a replaced stream to its end may
    /// take.
    pub(super) call_timeout: Duration,
    /// How long after the last `HeartbeatAck` a fenced push credential request is still sent.
    pub(super) push_guard: Duration,
    /// The runner store, whose outbox position `Hello` carries and whose link outbox the link
    /// sends; without one, `Hello` carries a per-process epoch and an empty outbox, and the link
    /// has no outbox.
    pub(super) store: Option<Arc<Mutex<Store>>>,
    /// The access-token client of a joined runner, whose token every `Connect` carries and
    /// whose refreshed token goes to the open stream; `None` connects without a token.
    pub(super) tokens: Option<Arc<TokenSource>>,
    /// The channel of the blob calls, a connection of their own; `None` puts them on the
    /// stream's channel.
    pub(super) blobs: Option<Channel>,
}

/// The answer a reader gives the open waiting for its `HelloAck`.
type HelloReply = oneshot::Sender<Result<wire::HelloAccepted, wire::HelloRejected>>;

/// The reply of a waiting credential request.
type CredentialReply = oneshot::Sender<Result<wire::Credential, LinkError>>;

/// The reply of a waiting head report.
type ReportReply = oneshot::Sender<Result<(), ReportError>>;

/// The reply of a waiting claim.
type ClaimReply = oneshot::Sender<Result<Vec<wire::Assignment>, LinkError>>;

/// The requests waiting for the plane's answer on one stream, by `request_id`.
#[derive(Default)]
struct Pending {
    credentials: HashMap<String, CredentialReply>,
    reports: HashMap<String, ReportReply>,
    claims: HashMap<String, ClaimReply>,
}

/// The current stream.
struct Stream {
    /// Its generation's number.
    number: u64,
    /// Its control lane; dropping it half-closes the stream.
    outbound: mpsc::UnboundedSender<wire::ConnectRequest>,
    /// Its event lane, until its sender takes it.
    events: Option<mpsc::Sender<EventFrame>>,
    /// Its sender's signals, once the plane accepted it; dropping them stops the sender.
    signals: Option<mpsc::UnboundedSender<Signal>>,
    /// Whether the plane accepted its `Hello`; calls are sent only then.
    open: bool,
    /// The access token its `Connect` carried, which its refresher starts from.
    presented: Option<Secret>,
    /// The requests waiting on it.
    pending: Pending,
    /// Its reader task.
    reader: Option<JoinHandle<()>>,
    /// The `HeartbeatAck`s its reader read while it was current: a test seam.
    #[cfg(test)]
    heartbeat_acks: u64,
}

/// The link's state behind its mutex, never held across an `.await`.
#[derive(Default)]
struct State {
    stream: Option<Stream>,
    /// The directives not handed over yet, in arrival order.
    directives: VecDeque<wire::Directive>,
    /// The ids of the queued directives.
    queued: HashSet<String>,
    /// The ids of the directives handed over in this process.
    handed: HashSet<String>,
    /// When the lease was last confirmed: the last `HeartbeatAck`, or `HelloAccepted` before it.
    confirmed: Option<Instant>,
    /// When the last `HeartbeatAck` arrived.
    last_heartbeat_ack: Option<Instant>,
    /// The plane's `upgrade_required` rejection, kept for good once read.
    upgrade_required: Option<wire::HelloRejected>,
    /// Whether the session closed the link.
    closed: bool,
}

impl State {
    /// The current stream when the plane accepted it.
    fn open_stream(&mut self) -> Option<&mut Stream> {
        self.stream.as_mut().filter(|stream| stream.open)
    }

    /// The current stream when it is generation `number`.
    fn stream_of(&mut self, number: u64) -> Option<&mut Stream> {
        self.stream
            .as_mut()
            .filter(|stream| stream.number == number)
    }

    /// Queues `directive` unless its id was handed over or is queued; `true` when queued.
    fn queue(&mut self, directive: wire::Directive) -> bool {
        let id = &directive.directive_id;
        if self.handed.contains(id) || self.queued.contains(id) {
            return false;
        }
        self.queued.insert(id.clone());
        self.directives.push_back(directive);
        true
    }
}

/// What the link's tasks share.
struct Shared {
    settings: LinkSettings,
    /// The channel to the plane; `None` when its address is not a URL.
    channel: Option<Channel>,
    log: SharedLog,
    state: Mutex<State>,
    generation: watch::Sender<Generation>,
    /// Held by each open from before it reserves its generation until it ends.
    opening: Arc<tokio::sync::Mutex<()>>,
    notify: Arc<Notify>,
    /// The outbox epoch of a link without a store.
    fallback_epoch: String,
    /// The last seq appended to the link outbox; it only rises.
    appended: watch::Sender<u64>,
    /// The uploader of the blobs the outbox's events name.
    uploads: blobs::Uploads,
    /// The seq the sender leaves out of its next frame once: a test seam.
    #[cfg(test)]
    skip: Mutex<Option<u64>>,
}

/// The runner's link with the plane; see the module docs.
pub struct Link {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Link {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Link")
            .field("plane_address", &self.shared.settings.plane_address)
            .field("generation", &*self.shared.generation.borrow())
            .finish_non_exhaustive()
    }
}

impl Link {
    /// A link over `channel` that has opened no stream; `None` when the plane's address is not
    /// a URL, which leaves every open disconnected. The last appended seq starts at 0, and each
    /// sender raises it from the position it reads, so the constructor never touches the store.
    pub(super) fn new(settings: LinkSettings, channel: Option<Channel>, log: SharedLog) -> Link {
        let (generation, _) = watch::channel(Generation {
            number: 0,
            phase: Phase::Ended(StreamEnd::Lost),
        });
        let (appended, _) = watch::channel(0);
        Link {
            shared: Arc::new(Shared {
                settings,
                channel,
                log,
                state: Mutex::new(State::default()),
                generation,
                opening: Arc::new(tokio::sync::Mutex::new(())),
                notify: Arc::new(Notify::new()),
                fallback_epoch: Uuid::now_v7().to_string(),
                appended,
                uploads: blobs::Uploads::default(),
                #[cfg(test)]
                skip: Mutex::new(None),
            }),
        }
    }

    /// A receiver of the stream generations, which sees the latest one.
    pub fn generation(&self) -> watch::Receiver<Generation> {
        self.shared.generation.subscribe()
    }

    /// Whether the plane rejected a `Hello` with `upgrade_required`, after which the link opens
    /// no stream.
    pub fn upgrade_required(&self) -> bool {
        self.shared.lock().upgrade_required.is_some()
    }

    /// The current access token for the link's calls, refreshed first when it is due; `None`
    /// on a link without a token source, which connects without one.
    ///
    /// # Errors
    ///
    /// The [`AuthError`] of a token source that has no valid token.
    pub fn access_token(
        &self,
    ) -> impl Future<Output = Result<Option<AccessToken>, AuthError>> + Send + 'static {
        let tokens = self.shared.settings.tokens.clone();
        async move {
            match tokens {
                Some(tokens) => tokens.token().await.map(Some),
                None => Ok(None),
            }
        }
    }

    /// Opens a stream with `hello`, replacing the current one; its `outbox_epoch`,
    /// `first_unacked_seq` and `last_seq` are taken from the runner store's outbox position.
    /// Dropping the returned future does not cancel the open.
    ///
    /// # Errors
    ///
    /// [`LinkError::Rejected`] with the plane's rejection. [`LinkError::Disconnected`] when the
    /// link is closed or the stream ended before it was accepted, [`LinkError::Unauthenticated`]
    /// when the token source gives no access token, [`LinkError::Failed`] or
    /// [`LinkError::TimedOut`] when `Connect` or the `HelloAck` failed or ran out, and
    /// [`LinkError::Position`] when the store cannot be read.
    pub fn hello(
        &self,
        hello: wire::Hello,
    ) -> impl Future<Output = Result<wire::HelloAccepted, LinkError>> + Send + 'static {
        let open = tokio::spawn(open(Arc::clone(&self.shared), hello, None));
        async move {
            match open.await {
                Ok(Some(result)) => result,
                Ok(None) | Err(_) => Err(LinkError::Disconnected),
            }
        }
    }

    /// Opens a stream with `hello` only when the current generation is still `seen`, in the
    /// form [`hello`](Self::hello) does; otherwise opens nothing.
    pub(crate) fn reopen(&self, hello: wire::Hello, seen: u64) -> impl Future<Output = ()> + Send {
        let open = tokio::spawn(open(Arc::clone(&self.shared), hello, Some(seen)));
        async move {
            // The open publishes its outcome on the generation channel.
            let _ = open.await;
        }
    }

    /// Asks for up to `slots` of the runner's assigned jobs.
    ///
    /// # Errors
    ///
    /// [`LinkError::Disconnected`] at once when no stream is open, or when the stream ends
    /// before the answer. [`LinkError::Malformed`] when the claim result fails its receive check.
    pub fn claim(
        &self,
        slots: u32,
    ) -> impl Future<Output = Result<Vec<wire::Assignment>, LinkError>> + Send + 'static {
        let request_id = Uuid::now_v7().to_string();
        let (reply, answer) = oneshot::channel();
        let sent = {
            let mut state = self.shared.lock();
            match state.open_stream() {
                Some(stream) => {
                    let sent = stream.outbound.send(wire::ConnectRequest {
                        body: Some(connect_request::Body::Claim(wire::Claim {
                            request_id: request_id.clone(),
                            slots,
                        })),
                    });
                    if sent.is_ok() {
                        stream.pending.claims.insert(request_id.clone(), reply);
                    }
                    sent.is_ok()
                }
                None => false,
            }
        };
        if sent {
            self.shared
                .log(format_args!("claim {request_id} sent: {slots} slots"));
        }
        async move {
            if !sent {
                return Err(LinkError::Disconnected);
            }
            answer.await.unwrap_or(Err(LinkError::Disconnected))
        }
    }

    /// Sends `hb`, which renews the lease of every attempt `hb.held` lists, and returns the
    /// directives queued since the last call, each handed over once in this process.
    ///
    /// With a store, a `DirectiveReceipt{DELIVERED}` for each directive, in hand-over order, is
    /// in the outbox before the future returns them. Dropped before it returns, the future gives
    /// them back: they are queued again at the head and the notify fires.
    ///
    /// # Errors
    ///
    /// [`LinkError::Disconnected`] when no stream is open; the directives stay queued.
    /// [`LinkError::Outbox`] when the receipts cannot be appended; the directives are queued
    /// again at the head, without firing the notify, for the next call.
    pub fn heartbeat(&self, hb: wire::Heartbeat) -> HeartbeatFuture {
        let taken = {
            let mut state = self.shared.lock();
            let sent = state.open_stream().is_some_and(|stream| {
                stream
                    .outbound
                    .send(wire::ConnectRequest {
                        body: Some(connect_request::Body::Heartbeat(hb)),
                    })
                    .is_ok()
            });
            if sent {
                let directives: Vec<_> = state.directives.drain(..).collect();
                state.queued.clear();
                state.handed.extend(
                    directives
                        .iter()
                        .map(|directive| directive.directive_id.clone()),
                );
                Ok(directives)
            } else {
                Err(LinkError::Disconnected)
            }
        };
        match taken {
            Ok(directives) if !directives.is_empty() => {
                let (reply, answer) = oneshot::channel();
                tokio::spawn(outbox::hand_over(
                    Arc::clone(&self.shared),
                    directives,
                    reply,
                ));
                HeartbeatFuture::waiting(answer, Arc::clone(&self.shared))
            }
            taken => HeartbeatFuture::ready(taken),
        }
    }

    /// Appends `ev` to the runner store's link outbox, at once, under the next seq, for the
    /// stream's sender; the returned future waits for the append. Dropping it does not stop the
    /// append.
    ///
    /// # Errors
    ///
    /// [`LinkError::Outbox`] when the link has no store or the append fails.
    pub fn report(
        &self,
        ev: wire::RunnerEvent,
    ) -> impl Future<Output = Result<(), LinkError>> + Send + 'static {
        let wanted = blobs::named_blobs(&ev);
        let append = self.shared.append(move |tx| tx.append_link_event(&ev));
        self.shared.upload_after(append, wanted)
    }

    /// Stores `bytes` in the runner store's blob store under their sha256 and appends `ev`, the
    /// `RecordPut` naming them, to the link outbox, in one blocking call started at once.
    ///
    /// # Errors
    ///
    /// [`LinkError::Outbox`] when `ev` is not a `RecordPut` naming the sha256 of `bytes`, which
    /// writes nothing, when the link has no store, or when the store fails.
    pub fn put_record(
        &self,
        ev: wire::RunnerEvent,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), LinkError>> + Send + 'static {
        let checked = outbox::names_record(&ev, &bytes)
            .then(|| {
                let wanted = blobs::named_blobs(&ev);
                let append = self.shared.append(move |tx| {
                    tx.put_blob(&bytes)?;
                    tx.append_link_event(&ev)
                });
                self.shared.upload_after(append, wanted)
            })
            .ok_or(LinkError::Outbox(OutboxError::RecordMismatch));
        async move { checked?.await }
    }

    /// The highest seq the plane has acknowledged, cumulatively, as the store records it.
    ///
    /// # Errors
    ///
    /// [`LinkError::Outbox`] when the link has no store or the store cannot be read.
    pub fn acked(&self) -> impl Future<Output = Result<Seq, LinkError>> + Send + 'static {
        let store = self.shared.store();
        async move {
            let store = store.map_err(LinkError::Outbox)?;
            let position = outbox::blocking(store, |store| store.link_position())
                .await
                .map_err(LinkError::Outbox)?;
            Ok(Seq(position.first_unacked_seq.saturating_sub(1)))
        }
    }

    /// Asks the plane for a credential for `request`, under a fresh `request_id` in place of its
    /// own, at once; the returned future waits for the answer with that id.
    ///
    /// # Errors
    ///
    /// [`LinkError::Disconnected`] at once when no stream is open, or when the stream ends
    /// before the answer. [`LinkError::LeaseUnconfirmed`] at once for a push fenced by an attempt
    /// when the push guard's limit has passed since the last `HeartbeatAck`.
    /// [`LinkError::Denied`] with the plane's refusal. [`LinkError::Malformed`] for an answer
    /// that fails its receive check.
    pub fn credential(
        &self,
        request: wire::CredentialRequest,
    ) -> impl Future<Output = Result<wire::Credential, LinkError>> + Send + 'static {
        let request = wire::CredentialRequest {
            request_id: Uuid::now_v7().to_string(),
            ..request
        };
        let request_id = request.request_id.clone();
        let (reply, answer) = oneshot::channel();
        let sent = self.shared.send_credential(request, reply);
        match &sent {
            Ok(()) => self
                .shared
                .log(format_args!("credential request {request_id} sent")),
            Err(LinkError::LeaseUnconfirmed) => self.shared.log(format_args!(
                "credential request {request_id} refused locally: the lease is unconfirmed"
            )),
            Err(_) => {}
        }
        async move {
            sent?;
            answer.await.unwrap_or(Err(LinkError::Disconnected))
        }
    }

    /// Sends `report` and waits for the `HeadRecorded` with its `request_id`.
    ///
    /// # Errors
    ///
    /// [`ReportError::Disconnected`] at once when no stream is open, or when the stream ends
    /// before the answer. [`ReportError::NotRecorded`] with the plane's detail when it answers
    /// `recorded: false`.
    pub fn report_head(
        &self,
        report: wire::HeadPushed,
    ) -> impl Future<Output = Result<(), ReportError>> + Send + 'static {
        let request_id = report.request_id.clone();
        let (reply, answer) = oneshot::channel();
        let sent = {
            let mut state = self.shared.lock();
            match state.open_stream() {
                Some(stream) => {
                    let sent = stream.outbound.send(wire::ConnectRequest {
                        body: Some(connect_request::Body::HeadPushed(report)),
                    });
                    if sent.is_ok() {
                        stream.pending.reports.insert(request_id.clone(), reply);
                    }
                    sent.is_ok()
                }
                None => false,
            }
        };
        if sent {
            self.shared
                .log(format_args!("head report {request_id} sent"));
        }
        async move {
            if !sent {
                return Err(ReportError::Disconnected);
            }
            answer.await.unwrap_or(Err(ReportError::Disconnected))
        }
    }

    /// The handle the link notifies for every directive it queues.
    pub fn directive_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.shared.notify)
    }

    /// When the last `HeartbeatAck` arrived, on the runner's monotonic clock; `None` before the
    /// first.
    pub fn last_heartbeat_ack(&self) -> Option<Instant> {
        self.shared.lock().last_heartbeat_ack
    }

    /// Sends the session's timer heartbeat on the open stream, leaving the directive queue
    /// alone; nothing when no stream is open.
    pub(super) fn send_timer_heartbeat(&self, hb: wire::Heartbeat) {
        self.shared.send(connect_request::Body::Heartbeat(hb));
    }

    /// Sends `update` on the open stream; nothing when no stream is open.
    pub(super) fn send_capabilities(&self, update: wire::CapabilitiesUpdate) {
        self.shared
            .send(connect_request::Body::Capabilities(update));
    }

    /// Makes the sender leave `seq` out of its next frame, once, as a runner that skips a seq
    /// would: a test seam, compiled only for tests.
    #[cfg(test)]
    pub(super) fn skip_seq_once(&self, seq: u64) {
        *self
            .shared
            .skip
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(seq);
    }

    /// Closes the link: the current generation ends as lost, its stream is dropped, its waiting
    /// requests fail as disconnected, no stream is opened again, and every upload task is
    /// aborted, none starting after it.
    pub(super) fn close(&self) {
        self.shared.uploads.close();
        let stream = {
            let mut state = self.shared.lock();
            state.closed = true;
            let number = self.shared.generation.borrow().number;
            self.shared.publish(number, Phase::Ended(StreamEnd::Lost));
            state.stream.take()
        };
        if let Some(stream) = stream {
            if let Some(reader) = &stream.reader {
                reader.abort();
            }
            stream.pending.fail(&self.shared);
        }
    }
}

impl Pending {
    /// Fails every waiting request as disconnected, counting them in the log.
    fn fail(self, shared: &Shared) {
        if !self.credentials.is_empty() {
            shared.log(format_args!(
                "{} credential requests failed: disconnected",
                self.credentials.len()
            ));
        }
        for (_, reply) in self.credentials {
            // The waiting caller may be gone, which leaves nothing to tell.
            let _ = reply.send(Err(LinkError::Disconnected));
        }
        if !self.reports.is_empty() {
            shared.log(format_args!(
                "{} head reports failed: disconnected",
                self.reports.len()
            ));
        }
        for (_, reply) in self.reports {
            // The waiting caller may be gone, which leaves nothing to tell.
            let _ = reply.send(Err(ReportError::Disconnected));
        }
        if !self.claims.is_empty() {
            shared.log(format_args!(
                "{} claims failed: disconnected",
                self.claims.len()
            ));
        }
        for (_, reply) in self.claims {
            // The waiting caller may be gone, which leaves nothing to tell.
            let _ = reply.send(Err(LinkError::Disconnected));
        }
    }
}

/// Whether `request` is a push fenced by an attempt, which the push guard covers.
fn guarded(request: &wire::CredentialRequest) -> bool {
    request.fence.is_some() && matches!(request.binding, Some(credential_request::Binding::Push(_)))
}

/// What an open gives for generation `number` once its reader has the `HelloAccepted`:
/// `accepted` when `current` is that generation and `Open`, and
/// [`LinkError::Disconnected`] otherwise.
fn opened(
    current: &Generation,
    number: u64,
    accepted: wire::HelloAccepted,
) -> Result<wire::HelloAccepted, LinkError> {
    if current.number == number && matches!(current.phase, Phase::Open(_)) {
        Ok(accepted)
    } else {
        Err(LinkError::Disconnected)
    }
}

/// A failed call's error class, for the log.
fn failure_text(error: &LinkError) -> String {
    match error {
        LinkError::Failed(code) => format!("failed: {code:?}"),
        LinkError::TimedOut => "timed out".to_owned(),
        other => other.to_string(),
    }
}

/// Opens a stream with `hello`; with `seen`, only when the current generation is still `seen`,
/// and `None` otherwise. See the module docs.
async fn open(
    shared: Arc<Shared>,
    hello: wire::Hello,
    seen: Option<u64>,
) -> Option<Result<wire::HelloAccepted, LinkError>> {
    let _opening = Arc::clone(&shared.opening).lock_owned().await;
    let (number, old) = {
        let mut state = shared.lock();
        if state.closed {
            return Some(Err(LinkError::Disconnected));
        }
        if let Some(rejected) = &state.upgrade_required {
            return Some(Err(LinkError::Rejected(rejected.clone())));
        }
        let current = shared.generation.borrow().number;
        if seen.is_some_and(|seen| seen != current) {
            return None;
        }
        let number = current + 1;
        shared.publish(number, Phase::Opening);
        (number, state.stream.take())
    };
    if let Some(old) = old {
        shared.replace(old).await;
    }
    Some(shared.connect(number, hello).await)
}

/// Reads generation `number`'s responses until the stream ends, then ends the generation.
async fn read(
    shared: Arc<Shared>,
    number: u64,
    mut inbound: Streaming<wire::ConnectResponse>,
    ack: HelloReply,
) {
    let mut ack = Some(ack);
    let end = loop {
        match inbound.message().await {
            Ok(Some(response)) => {
                if let Some(end) = shared.dispatch(number, response, &mut ack) {
                    break end;
                }
            }
            Ok(None) => {
                shared.log(format_args!("the stream closed"));
                break StreamEnd::Lost;
            }
            Err(status) => {
                shared.log(format_args!("the stream ended: {:?}", status.code()));
                break StreamEnd::Lost;
            }
        }
    };
    shared.end(number, end);
}

/// A waiting request an answer names.
enum Answering {
    Credential(String),
    Claim(String),
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes one log line.
    fn log(&self, line: std::fmt::Arguments<'_>) {
        let mut log = self.log.clone();
        // A log that cannot be written leaves the link running.
        let _ = writeln!(log, "mintswarm-runner: {line}");
        let _ = log.flush();
    }

    /// Publishes generation `number` at `phase`, unless that would move the generations
    /// backwards: a value for an older generation, a phase before the current one's, or a
    /// second `Ended` is dropped. `true` when published.
    fn publish(&self, number: u64, phase: Phase) -> bool {
        self.generation.send_if_modified(|current| {
            if number < current.number
                || (number == current.number && phase.rank() <= current.phase.rank())
            {
                return false;
            }
            *current = Generation { number, phase };
            true
        })
    }

    /// The outbox position `Hello` carries on a link without a store.
    fn fallback_position(&self) -> LinkPosition {
        LinkPosition {
            outbox_epoch: self.fallback_epoch.clone(),
            first_unacked_seq: 1,
            last_seq: 0,
        }
    }

    /// Sends `signal` to generation `number`'s sender when it is current and has one.
    fn signal(&self, number: u64, signal: Signal) {
        if let Some(signals) = self
            .lock()
            .stream_of(number)
            .and_then(|stream| stream.signals.as_ref())
        {
            // A sender that stopped shows on its stream's end.
            let _ = signals.send(signal);
        }
    }

    /// Sends `body` on the open stream; nothing when none is open.
    fn send(&self, body: connect_request::Body) {
        if let Some(stream) = self.lock().open_stream() {
            // A closed stream shows on its reader's side.
            let _ = stream
                .outbound
                .send(wire::ConnectRequest { body: Some(body) });
        }
    }

    /// Sends `request` on the open stream and keeps `reply` for its answer, unless the push
    /// guard refuses it.
    fn send_credential(
        &self,
        request: wire::CredentialRequest,
        reply: CredentialReply,
    ) -> Result<(), LinkError> {
        let mut state = self.lock();
        if state.open_stream().is_none() {
            return Err(LinkError::Disconnected);
        }
        if guarded(&request)
            && state
                .confirmed
                .is_none_or(|at| at.elapsed() > self.settings.push_guard)
        {
            return Err(LinkError::LeaseUnconfirmed);
        }
        let request_id = request.request_id.clone();
        let Some(stream) = state.open_stream() else {
            return Err(LinkError::Disconnected);
        };
        stream
            .outbound
            .send(wire::ConnectRequest {
                body: Some(connect_request::Body::CredentialRequest(request)),
            })
            .map_err(|_| LinkError::Disconnected)?;
        stream.pending.credentials.insert(request_id, reply);
        Ok(())
    }

    /// Half-closes `old`, fails its waiting requests and waits, for at most the call timeout,
    /// for its reader to read it to its end.
    async fn replace(&self, old: Stream) {
        let Stream {
            outbound,
            pending,
            reader,
            ..
        } = old;
        pending.fail(self);
        drop(outbound);
        if let Some(reader) = reader {
            let abort = reader.abort_handle();
            if tokio::time::timeout(self.settings.call_timeout, reader)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }

    /// Ends generation `number` as failed with `error`, which it returns.
    fn failed(&self, number: u64, error: LinkError) -> Result<wire::HelloAccepted, LinkError> {
        self.log(format_args!(
            "cannot open a session: {}",
            failure_text(&error)
        ));
        self.abandon(number, StreamEnd::Failed);
        Err(error)
    }

    /// Drops generation `number`'s stream when it is current, and ends it as `end` unless it
    /// has ended already.
    fn abandon(&self, number: u64, end: StreamEnd) {
        let stream = {
            let mut state = self.lock();
            let stream = state.stream.take_if(|stream| stream.number == number);
            self.publish(number, Phase::Ended(end));
            stream
        };
        if let Some(stream) = stream {
            if let Some(reader) = &stream.reader {
                reader.abort();
            }
            stream.pending.fail(self);
        }
    }

    /// Takes the access token, opens `Connect` with `hello` as generation `number` and waits for
    /// its `HelloAck`.
    async fn connect(
        self: &Arc<Self>,
        number: u64,
        mut hello: wire::Hello,
    ) -> Result<wire::HelloAccepted, LinkError> {
        let Some(channel) = self.channel.clone() else {
            return self.failed(number, LinkError::Disconnected);
        };
        let call_timeout = self.settings.call_timeout;
        let token = match &self.settings.tokens {
            Some(tokens) => match tokens.token().await {
                Ok(token) => Some(token),
                Err(error) => return self.failed(number, LinkError::Unauthenticated(error)),
            },
            None => None,
        };
        let position = match self.outbox_position().await {
            Ok(position) => position,
            Err(OutboxError::Store(error)) => {
                return self.failed(number, LinkError::Position(error));
            }
            Err(error) => return self.failed(number, LinkError::Outbox(error)),
        };
        if !hello.features.iter().any(|feature| feature == NEED_BLOBS) {
            hello.features.push(NEED_BLOBS.to_owned());
        }
        hello.outbox_epoch = position.outbox_epoch;
        hello.first_unacked_seq = position.first_unacked_seq;
        hello.last_seq = position.last_seq;
        let (outbound, control) = mpsc::unbounded_channel();
        let (events, event_lane) = mpsc::channel(1);
        // The receiver is alive: it is moved into the request below.
        let _ = outbound.send(wire::ConnectRequest {
            body: Some(connect_request::Body::Hello(hello)),
        });
        let mut request = Request::new(Lanes::new(control, event_lane));
        if let Some(token) = &token {
            request
                .metadata_mut()
                .insert("authorization", token.bearer().clone());
        }
        let mut grpc = tonic::client::Grpc::new(channel);
        let connected = tokio::time::timeout(call_timeout, async {
            grpc.ready()
                .await
                .map_err(|_| tonic::Status::unavailable("the channel is not ready"))?;
            grpc.streaming(
                request,
                PathAndQuery::from_static(CONNECT_PATH),
                ConnectCodec,
            )
            .await
        })
        .await;
        let inbound = match connected {
            Ok(Ok(response)) => response.into_inner(),
            Ok(Err(status)) => return self.failed(number, LinkError::Failed(status.code())),
            Err(_) => return self.failed(number, LinkError::TimedOut),
        };
        let (ack, acked) = oneshot::channel();
        {
            let mut state = self.lock();
            if state.closed {
                drop(state);
                self.publish(number, Phase::Ended(StreamEnd::Failed));
                return Err(LinkError::Disconnected);
            }
            let reader = tokio::spawn(read(Arc::clone(self), number, inbound, ack));
            state.stream = Some(Stream {
                number,
                outbound,
                events: Some(events),
                signals: None,
                open: false,
                presented: token.map(|token| token.secret().clone()),
                pending: Pending::default(),
                reader: Some(reader),
                #[cfg(test)]
                heartbeat_acks: 0,
            });
        }
        match tokio::time::timeout(call_timeout, acked).await {
            Ok(Ok(Ok(accepted))) => opened(&self.generation.borrow(), number, accepted),
            Ok(Ok(Err(rejected))) => Err(LinkError::Rejected(rejected)),
            Ok(Err(_)) => {
                self.abandon(number, StreamEnd::Failed);
                Err(LinkError::Disconnected)
            }
            Err(_) => self.failed(number, LinkError::TimedOut),
        }
    }

    /// Ends generation `number` as `end`: when it is current, its stream is dropped, its waiting
    /// requests fail as disconnected and `end` is published; a replaced one publishes nothing.
    fn end(&self, number: u64, end: StreamEnd) {
        let stream = {
            let mut state = self.lock();
            let stream = state.stream.take_if(|stream| stream.number == number);
            let end = if stream.is_some() {
                end
            } else {
                StreamEnd::Replaced
            };
            self.publish(number, Phase::Ended(end));
            stream
        };
        if let Some(stream) = stream {
            stream.pending.fail(self);
        }
    }

    /// Handles one message from generation `number`'s stream; `Some` when the stream ends with
    /// it. `ack` takes the `HelloAck`'s outcome.
    fn dispatch(
        self: &Arc<Self>,
        number: u64,
        response: wire::ConnectResponse,
        ack: &mut Option<HelloReply>,
    ) -> Option<StreamEnd> {
        use connect_response::Body;
        let answering = match &response.body {
            Some(Body::CredentialResponse(answer)) => {
                Some(Answering::Credential(answer.request_id.clone()))
            }
            Some(Body::ClaimResult(result)) => Some(Answering::Claim(result.request_id.clone())),
            _ => None,
        };
        let is_ack = matches!(response.body, Some(Body::HelloAck(_)));
        let response = match response.receive() {
            Ok(response) => response,
            Err(error) => {
                let malformed = FromWireError {
                    field: error.field.clone(),
                    rule: error.rule.clone(),
                };
                if let Some(answering) = answering
                    && self.fail_malformed(number, &answering, malformed)
                {
                    let (what, request_id) = match &answering {
                        Answering::Credential(id) => ("credential request", id),
                        Answering::Claim(id) => ("claim", id),
                    };
                    self.log(format_args!(
                        "{what} {request_id} answered: malformed ({error})"
                    ));
                    return None;
                }
                if is_ack {
                    self.log(format_args!(
                        "the plane's Hello answer fails its receive check ({error})"
                    ));
                    return Some(StreamEnd::Failed);
                }
                self.log(format_args!("ignored a message from the plane: {error}"));
                return None;
            }
        };
        match response.body? {
            Body::HelloAck(hello_ack) => match hello_ack.result? {
                hello_ack::Result::Accepted(accepted) => {
                    self.accepted(number, accepted, ack);
                    None
                }
                hello_ack::Result::Rejected(rejected) => Some(self.rejected(number, rejected, ack)),
            },
            Body::ClaimResult(result) => {
                let reply = self
                    .lock()
                    .stream_of(number)
                    .and_then(|stream| stream.pending.claims.remove(&result.request_id));
                let Some(reply) = reply else {
                    self.log(format_args!(
                        "a claim result for an unknown request {}",
                        result.request_id
                    ));
                    return None;
                };
                self.log(format_args!(
                    "claim {} answered: {} assignments",
                    result.request_id,
                    result.assignments.len()
                ));
                // `no_work` and a refusal carry no assignments.
                // The waiting caller may be gone, which leaves nothing to tell.
                let _ = reply.send(Ok(result.assignments));
                None
            }
            Body::HeartbeatAck(_) => {
                let mut state = self.lock();
                if let Some(_stream) = state.stream_of(number) {
                    #[cfg(test)]
                    {
                        _stream.heartbeat_acks += 1;
                    }
                    let now = Instant::now();
                    state.confirmed = Some(now);
                    state.last_heartbeat_ack = Some(now);
                }
                None
            }
            Body::Directive(directive) => {
                let queued = self.lock().queue(directive);
                if queued {
                    self.notify.notify_one();
                }
                None
            }
            Body::CredentialResponse(answer) => {
                self.credential_answered(number, answer);
                None
            }
            Body::HeadRecorded(answer) => {
                let reply = self
                    .lock()
                    .stream_of(number)
                    .and_then(|stream| stream.pending.reports.remove(&answer.request_id));
                let Some(reply) = reply else {
                    self.log(format_args!(
                        "a head report answer for an unknown request {}",
                        answer.request_id
                    ));
                    return None;
                };
                self.log(format_args!(
                    "head report {} answered: {}",
                    answer.request_id,
                    if answer.recorded {
                        "recorded"
                    } else {
                        "not recorded"
                    }
                ));
                let result = if answer.recorded {
                    Ok(())
                } else {
                    Err(ReportError::NotRecorded(answer.detail))
                };
                // The waiting caller may be gone, which leaves nothing to tell.
                let _ = reply.send(result);
                None
            }
            Body::Ack(ack) => {
                self.signal(number, Signal::Ack(ack.seq));
                None
            }
            Body::Resend(resend) => {
                self.log(format_args!(
                    "the plane asks to resend from seq {}",
                    resend.from
                ));
                self.signal(number, Signal::Resend(resend.from));
                None
            }
            Body::NeedBlobs(need) => {
                self.log(format_args!(
                    "the plane needs {} blobs for seq {}",
                    need.sha256.len(),
                    need.seq
                ));
                self.start_need_blobs(need.seq, need.sha256);
                None
            }
            Body::Reauthenticated(answer) => {
                let expires_at = answer.expires_at.map_or(0, |at| at.seconds);
                self.log(format_args!(
                    "generation {number}: reauthenticated; the token expires at {expires_at} \
                     (Unix seconds)"
                ));
                None
            }
            Body::GoAway(go_away) => {
                let reason = wire::GoAwayReason::try_from(go_away.reason)
                    .unwrap_or(wire::GoAwayReason::Unspecified);
                self.log(format_args!(
                    "the plane said GoAway: {}",
                    reason.as_str_name()
                ));
                Some(StreamEnd::GoAway(
                    go_away
                        .reconnect_after
                        .and_then(|after| Duration::try_from(after).ok()),
                ))
            }
            _ => None,
        }
    }

    /// Fails the request `answering` names on generation `number` as malformed; `true` when it
    /// was waiting.
    fn fail_malformed(&self, number: u64, answering: &Answering, error: FromWireError) -> bool {
        let mut state = self.lock();
        let Some(stream) = state.stream_of(number) else {
            return false;
        };
        // The waiting caller may be gone, which leaves nothing to tell.
        match answering {
            Answering::Credential(request_id) => stream
                .pending
                .credentials
                .remove(request_id)
                .is_some_and(|reply| {
                    let _ = reply.send(Err(LinkError::Malformed(error)));
                    true
                }),
            Answering::Claim(request_id) => {
                stream
                    .pending
                    .claims
                    .remove(request_id)
                    .is_some_and(|reply| {
                        let _ = reply.send(Err(LinkError::Malformed(error)));
                        true
                    })
            }
        }
    }

    /// Opens generation `number` with its `HelloAccepted`: queues its pending directives,
    /// starts the push guard's clock, publishes `Open`, starts the generation's sender on a
    /// link with a store and its refresher on a link with a token source, and answers the open.
    fn accepted(
        self: &Arc<Self>,
        number: u64,
        mut accepted: wire::HelloAccepted,
        ack: &mut Option<HelloReply>,
    ) {
        let pending = std::mem::take(&mut accepted.pending_directives);
        let (current, queued) = {
            let mut state = self.lock();
            let current = match state.stream_of(number) {
                Some(stream) => {
                    stream.open = true;
                    true
                }
                None => false,
            };
            let queued = pending
                .into_iter()
                .filter(|directive| state.queue(directive.clone()))
                .count();
            if current {
                self.log(format_args!("connected to {}", self.settings.plane_address));
                state.confirmed = Some(Instant::now());
                let published = Arc::new(accepted.clone());
                self.publish(number, Phase::Open(Arc::clone(&published)));
                self.start_refresher(&mut state, number, &published);
                self.start_sender(&mut state, number, published);
            }
            (current, queued)
        };
        for _ in 0..queued {
            self.notify.notify_one();
        }
        if current {
            self.uploads
                .limit(accepted.limits.map_or(0, |limits| limits.max_blob_bytes));
            self.start_scan(number);
        }
        // A stream no longer current, abandoned by its open or dropped by `close`, is never
        // opened: its open sees the reply dropped and answers disconnected.
        if current && let Some(ack) = ack.take() {
            // The open may have stopped waiting, which leaves nothing to tell.
            let _ = ack.send(Ok(accepted));
        }
    }

    /// Starts generation `number`'s refresher, at the heartbeat period `accepted` names, when
    /// the link has a token source and the generation is current.
    fn start_refresher(
        self: &Arc<Self>,
        state: &mut State,
        number: u64,
        accepted: &wire::HelloAccepted,
    ) {
        let Some(tokens) = self.settings.tokens.clone() else {
            return;
        };
        let Some(stream) = state.stream_of(number) else {
            return;
        };
        let seconds = accepted
            .timings
            .as_ref()
            .map_or(0, |timings| timings.heartbeat_seconds);
        let fetch = move || {
            let tokens = Arc::clone(&tokens);
            async move { tokens.token().await.map(|token| token.secret().clone()) }
        };
        tokio::spawn(refresh::run(
            Arc::clone(self),
            number,
            stream.presented.clone(),
            super::heartbeat_period(seconds),
            fetch,
        ));
    }

    /// Starts generation `number`'s sender with its event lane, when the link has a store and
    /// the generation is current.
    fn start_sender(
        self: &Arc<Self>,
        state: &mut State,
        number: u64,
        accepted: Arc<wire::HelloAccepted>,
    ) {
        let Some(store) = self.settings.store.clone() else {
            return;
        };
        let Some(stream) = state.stream_of(number) else {
            return;
        };
        let Some(lane) = stream.events.take() else {
            return;
        };
        let (signals, signalled) = mpsc::unbounded_channel();
        stream.signals = Some(signals);
        tokio::spawn(sender::run(
            Arc::clone(self),
            store,
            number,
            accepted,
            lane,
            signalled,
        ));
    }

    /// Ends generation `number` with the plane's rejection, keeping an `upgrade_required` one
    /// for good, and answers the open.
    fn rejected(
        &self,
        number: u64,
        rejected: wire::HelloRejected,
        ack: &mut Option<HelloReply>,
    ) -> StreamEnd {
        let status = wire::HelloRejectionStatus::try_from(rejected.status)
            .unwrap_or(wire::HelloRejectionStatus::Unspecified);
        self.log(format_args!(
            "the plane rejected the Hello: {}",
            status.as_str_name()
        ));
        {
            let mut state = self.lock();
            if status == wire::HelloRejectionStatus::UpgradeRequired {
                state.upgrade_required = Some(rejected.clone());
            }
            self.publish(number, Phase::Ended(StreamEnd::Rejected(status)));
        }
        if let Some(ack) = ack.take() {
            // The open may have stopped waiting, which leaves nothing to tell.
            let _ = ack.send(Err(rejected));
        }
        StreamEnd::Rejected(status)
    }

    /// Hands a credential answer that passed its receive check to its request.
    fn credential_answered(&self, number: u64, answer: wire::CredentialResponse) {
        let reply = self
            .lock()
            .stream_of(number)
            .and_then(|stream| stream.pending.credentials.remove(&answer.request_id));
        let Some(reply) = reply else {
            self.log(format_args!(
                "a credential answer for an unknown request {}",
                answer.request_id
            ));
            return;
        };
        let result = match answer.result {
            Some(credential_response::Result::Credential(granted)) => {
                plane_link::granted(granted).map_err(LinkError::Malformed)
            }
            Some(credential_response::Result::Denied(denied)) => Err(LinkError::Denied {
                reason: wire::CredentialDenialReason::try_from(denied.reason)
                    .unwrap_or(wire::CredentialDenialReason::Unspecified)
                    .as_str_name()
                    .to_owned(),
                detail: denied.detail,
            }),
            // The receive check refuses an answer without a result.
            None => Err(LinkError::Disconnected),
        };
        self.log(format_args!(
            "credential request {} answered: {}",
            answer.request_id,
            if result.is_ok() { "granted" } else { "refused" }
        ));
        // The waiting caller may be gone, which leaves nothing to tell.
        let _ = reply.send(result);
    }
}

impl PlaneLink for Link {
    type Error = LinkError;

    fn hello(
        &self,
        hello: wire::Hello,
    ) -> impl Future<Output = Result<wire::HelloAccepted, LinkError>> + Send {
        Link::hello(self, hello)
    }

    fn claim(
        &self,
        slots: u32,
    ) -> impl Future<Output = Result<Vec<wire::Assignment>, LinkError>> + Send {
        Link::claim(self, slots)
    }

    fn heartbeat(
        &self,
        hb: wire::Heartbeat,
    ) -> impl Future<Output = Result<Vec<wire::Directive>, LinkError>> + Send {
        Link::heartbeat(self, hb)
    }

    fn report(&self, ev: wire::RunnerEvent) -> impl Future<Output = Result<(), LinkError>> + Send {
        Link::report(self, ev)
    }

    fn put_record(
        &self,
        ev: wire::RunnerEvent,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), LinkError>> + Send {
        Link::put_record(self, ev, bytes)
    }

    fn credential(
        &self,
        req: wire::CredentialRequest,
    ) -> impl Future<Output = Result<wire::Credential, LinkError>> + Send {
        Link::credential(self, req)
    }

    fn acked(&self) -> impl Future<Output = Result<Seq, LinkError>> + Send {
        Link::acked(self)
    }

    fn directive_notify(&self) -> Arc<Notify> {
        Link::directive_notify(self)
    }
}

#[cfg(test)]
mod tests;
