//! The link's calls on the runner store's link outbox: `report`, `put_record`, `acked`, the
//! `DELIVERED` receipts `heartbeat` writes at hand-over, and the [`HeartbeatFuture`] that gives
//! its directives back when it is dropped before it returns.
//!
//! Every store call runs in `spawn_blocking`, which takes the store's mutex and releases it
//! before it returns, so no guard lives across an `.await`. An append is spawned when the call
//! is made, so dropping the returned future does not stop it.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::SystemTime;

use mintswarm_proto::prost_types;
use mintswarm_proto::runner::v1 as wire;
use prost::Message;
use tokio::sync::oneshot;

use super::{LinkError, Shared};
use crate::exec::store::{BlobId, LinkPosition, Store, StoreError, StoreTx};

/// How many rows a read of the unacknowledged events takes at once.
const PAGE: u32 = 256;

/// Why a call on the link outbox failed.
#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    /// The link has no runner store, so it has no outbox.
    #[error("the link has no runner store")]
    NoStore,
    /// The runner store failed.
    #[error("the runner store failed: {0}")]
    Store(#[source] StoreError),
    /// `put_record` was given an event that is not a `RecordPut` naming the bytes' sha256.
    #[error("the event is not a RecordPut naming the record's sha256")]
    RecordMismatch,
    /// The store call was cancelled before it finished, as the runtime shut down.
    #[error("the store call was cancelled")]
    Cancelled,
}

/// The answer of a `heartbeat` whose directives are being receipted.
pub(super) type HandOver = Result<Vec<wire::Directive>, LinkError>;

/// Runs `f` on `store` in `spawn_blocking`, holding its mutex only inside the closure.
pub(super) async fn blocking<T: Send + 'static>(
    store: Arc<Mutex<Store>>,
    f: impl FnOnce(&mut Store) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, OutboxError> {
    let task = tokio::task::spawn_blocking(move || {
        let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut store)
    });
    match task.await {
        Ok(result) => result.map_err(OutboxError::Store),
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(_) => Err(OutboxError::Cancelled),
    }
}

impl Shared {
    /// The runner store, or [`OutboxError::NoStore`].
    pub(super) fn store(&self) -> Result<Arc<Mutex<Store>>, OutboxError> {
        self.settings.store.clone().ok_or(OutboxError::NoStore)
    }

    /// Raises the last appended seq to `seq`; a lower one changes nothing.
    pub(super) fn appended(&self, seq: u64) {
        self.appended.send_if_modified(|last| {
            if seq > *last {
                *last = seq;
                true
            } else {
                false
            }
        });
    }

    /// Spawns, at once, an append of what `f` writes in one store transaction, which gives the
    /// last seq it appended, and publishes that seq; the returned future waits for it.
    pub(super) fn append(
        self: &Arc<Self>,
        f: impl FnOnce(&StoreTx<'_>) -> Result<u64, StoreError> + Send + 'static,
    ) -> impl Future<Output = Result<(), LinkError>> + Send + 'static {
        let task = self.store().map(|store| {
            let shared = Arc::clone(self);
            tokio::spawn(async move {
                let last = blocking(store, move |store| store.transaction(f)).await?;
                shared.appended(last);
                Ok::<_, OutboxError>(())
            })
        });
        async move {
            match task {
                Ok(task) => match task.await {
                    Ok(result) => result.map_err(LinkError::Outbox),
                    Err(error) if error.is_panic() => {
                        std::panic::resume_unwind(error.into_panic())
                    }
                    Err(_) => Err(LinkError::Outbox(OutboxError::Cancelled)),
                },
                Err(error) => Err(LinkError::Outbox(error)),
            }
        }
    }

    /// Puts `directives`, handed over but received by no caller, back at the head of the queue,
    /// out of the handed set, and fires the notify.
    pub(super) fn hand_back(&self, directives: Vec<wire::Directive>) {
        let count = self.requeue(directives);
        self.log(format_args!(
            "{count} directives handed back: no caller received them"
        ));
        for _ in 0..count {
            self.notify.notify_one();
        }
    }

    /// Puts `directives` back at the head of the queue, in their order and out of the handed
    /// set, and gives how many it queued.
    pub(super) fn requeue(&self, directives: Vec<wire::Directive>) -> usize {
        let mut state = self.lock();
        let mut count = 0;
        for directive in directives.into_iter().rev() {
            state.handed.remove(&directive.directive_id);
            if state.queued.insert(directive.directive_id.clone()) {
                state.directives.push_front(directive);
                count += 1;
            }
        }
        count
    }

    /// The outbox position `Hello` carries. With a store, the unacknowledged rows are read in
    /// the same blocking call, and every directive whose receipt is among them counts as handed
    /// over, so that a `HelloAccepted` listing it does not queue it again.
    pub(super) async fn outbox_position(&self) -> Result<LinkPosition, OutboxError> {
        let Some(store) = self.settings.store.clone() else {
            return Ok(self.fallback_position());
        };
        let (position, receipted) = blocking(store, |store| {
            let position = store.link_position()?;
            let mut receipted = Vec::new();
            let mut from = position.first_unacked_seq;
            loop {
                let page = store.unacked_link_events(from, PAGE)?;
                let Some(last) = page.last() else { break };
                from = last.seq + 1;
                receipted.extend(page.iter().filter_map(|row| receipt_id(&row.payload)));
            }
            Ok((position, receipted))
        })
        .await?;
        if !receipted.is_empty() {
            self.lock().handed.extend(receipted);
        }
        Ok(position)
    }
}

/// The directive id of a stored payload that is a directive receipt.
fn receipt_id(payload: &[u8]) -> Option<String> {
    match wire::RunnerEvent::decode(payload).ok()?.body? {
        wire::runner_event::Body::Receipt(receipt) => Some(receipt.directive_id),
        _ => None,
    }
}

/// The runner-level receipt the link writes when it hands `directive` over.
pub(super) fn delivered(directive: &wire::Directive) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp::from(SystemTime::now())),
        body: Some(wire::runner_event::Body::Receipt(wire::DirectiveReceipt {
            directive_id: directive.directive_id.clone(),
            disposition: wire::DirectiveDisposition::Delivered.into(),
            detail: String::new(),
        })),
        ..wire::RunnerEvent::default()
    }
}

/// Whether `ev` is a `RecordPut` naming the sha256 of `bytes`.
pub(super) fn names_record(ev: &wire::RunnerEvent, bytes: &[u8]) -> bool {
    matches!(
        &ev.body,
        Some(wire::runner_event::Body::Record(record)) if record.sha256 == BlobId::of(bytes).as_str()
    )
}

/// Hands `directives` over: with a store, appends a `DELIVERED` receipt for each, in order, in
/// one transaction, then sends them on `reply`. A failed append puts them back without firing
/// the notify and answers [`OutboxError`]; a failed send hands them back.
pub(super) async fn hand_over(
    shared: Arc<Shared>,
    directives: Vec<wire::Directive>,
    reply: oneshot::Sender<HandOver>,
) {
    if let Some(store) = shared.settings.store.clone() {
        let receipts: Vec<_> = directives.iter().map(delivered).collect();
        let appended = blocking(store, move |store| {
            store.transaction(|tx| {
                let mut last = 0;
                for receipt in &receipts {
                    last = tx.append_link_event(receipt)?;
                }
                Ok(last)
            })
        })
        .await;
        match appended {
            Ok(last) => shared.appended(last),
            Err(error) => {
                shared.log(format_args!(
                    "cannot receipt {} directives: {error}; they stay queued",
                    directives.len()
                ));
                shared.requeue(directives);
                // The caller may be gone, which leaves nothing to tell.
                let _ = reply.send(Err(LinkError::Outbox(error)));
                return;
            }
        }
    }
    if let Err(Ok(directives)) = reply.send(Ok(directives)) {
        shared.hand_back(directives);
    }
}

/// The future [`Link::heartbeat`](super::Link::heartbeat) returns: the directives it handed
/// over, once their receipts are in the outbox.
///
/// Dropped before it returns, it gives its directives back: its `Drop` closes the answer's
/// channel, so that no later send succeeds, then takes an answer already sent and hands its
/// directives back. A send after the close fails in the hand-over task, which hands them back.
/// So each batch is handed back by exactly one side.
#[must_use = "a heartbeat future dropped before it returns gives its directives back"]
pub struct HeartbeatFuture {
    state: Answer,
}

/// Where a [`HeartbeatFuture`] stands.
enum Answer {
    /// Its answer is known: an error, or no directives.
    Ready(Option<HandOver>),
    /// Its directives are being receipted.
    Waiting {
        answer: oneshot::Receiver<HandOver>,
        shared: Arc<Shared>,
    },
    /// It returned.
    Done,
}

impl std::fmt::Debug for HeartbeatFuture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match self.state {
            Answer::Ready(_) => "ready",
            Answer::Waiting { .. } => "waiting",
            Answer::Done => "done",
        };
        f.debug_struct("HeartbeatFuture")
            .field("state", &state)
            .finish()
    }
}

impl HeartbeatFuture {
    /// A future that returns `answer`.
    pub(super) fn ready(answer: HandOver) -> HeartbeatFuture {
        HeartbeatFuture {
            state: Answer::Ready(Some(answer)),
        }
    }

    /// A future that waits for the hand-over task's answer on `answer`.
    pub(super) fn waiting(
        answer: oneshot::Receiver<HandOver>,
        shared: Arc<Shared>,
    ) -> HeartbeatFuture {
        HeartbeatFuture {
            state: Answer::Waiting { answer, shared },
        }
    }
}

impl Future for HeartbeatFuture {
    type Output = HandOver;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<HandOver> {
        let this = self.get_mut();
        let answer = match &mut this.state {
            Answer::Ready(answer) => answer.take().unwrap_or(Err(LinkError::Disconnected)),
            Answer::Waiting { answer, .. } => match Pin::new(answer).poll(cx) {
                Poll::Pending => return Poll::Pending,
                // A hand-over task that ended without an answer was cancelled.
                Poll::Ready(answer) => answer.unwrap_or(Err(LinkError::Disconnected)),
            },
            Answer::Done => Err(LinkError::Disconnected),
        };
        this.state = Answer::Done;
        Poll::Ready(answer)
    }
}

impl Drop for HeartbeatFuture {
    fn drop(&mut self) {
        if let Answer::Waiting { answer, shared } = &mut self.state {
            answer.close();
            if let Ok(Ok(directives)) = answer.try_recv() {
                shared.hand_back(directives);
            }
        }
    }
}
