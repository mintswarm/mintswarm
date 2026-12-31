//! Where a sessionless `Subscribe` stream ends once a login provider is served: at the head of
//! the stream's loop when its sends find room on its channel, and in the send when its channel
//! is full. Both drive [`serve`] over a memory log of more than two batches, whose first read
//! flips the served watch, so the value changes while the task is between reading a batch and
//! sending it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use mintswarm_proto::watch::v1::{MarkKind, SubscribeResponse, WatchEvent, subscribe_response};
use tokio::sync::{mpsc, watch};
use tonic::Code;
use uuid::Uuid;

use super::{End, SUBSCRIBE_BATCH_SIZE, Start, StreamAuth, Subscription, serve};
use crate::watch::{
    AppendOutcome, Cursor, Filter, MemoryWatchLog, Page, Pruned, ROLE_CHANGED_KIND, Retention,
    StoreFailure, WatchLog, role_changed,
};

/// How many events the log holds: two full batches and a part.
const EVENTS: usize = 250;

/// How long a stream may take to end on the swap; far below the unread timeout.
const ENDS_WITHIN: Duration = Duration::from_secs(5);

/// A memory log whose first `read_after` sends `true` on the served watch once the inner read
/// has returned.
struct FlippingLog {
    log: MemoryWatchLog,
    served: watch::Sender<bool>,
    flipped: AtomicBool,
}

impl WatchLog for FlippingLog {
    type Error = <MemoryWatchLog as WatchLog>::Error;

    fn failure(error: &Self::Error) -> StoreFailure {
        MemoryWatchLog::failure(error)
    }

    async fn append(
        &self,
        event: WatchEvent,
        payload: Vec<u8>,
        delivery: Option<String>,
        at: SystemTime,
    ) -> Result<AppendOutcome, Self::Error> {
        self.log.append(event, payload, delivery, at).await
    }

    fn epoch(&self) -> Uuid {
        self.log.epoch()
    }

    async fn read_after(
        &self,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, Self::Error> {
        let page = self
            .log
            .read_after(after, filter, limit, include_payload)
            .await?;
        if !self.flipped.swap(true, Ordering::SeqCst) {
            self.served.send_replace(true);
        }
        Ok(page)
    }

    async fn head(&self) -> Result<Option<Cursor>, Self::Error> {
        self.log.head().await
    }

    async fn oldest(&self) -> Result<Option<Cursor>, Self::Error> {
        self.log.oldest().await
    }

    async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, Self::Error> {
        self.log.prune(retention, now).await
    }
}

/// Runs a sessionless stream from the oldest event over a log of [`EVENTS`] role changes into
/// a channel of `capacity`, under the cooperative budget's opt-out so a send with room
/// completes on its first poll, and gives how it ended and the channel's receiver.
async fn run_sessionless(capacity: usize) -> (End, mpsc::Receiver<SubscribeResponse>) {
    let log = MemoryWatchLog::new();
    let now = SystemTime::now();
    log.append_all_now(
        (0..EVENTS)
            .map(|_| (role_changed::event("acme/widgets"), now))
            .collect(),
    )
    .expect("the events are stored");
    let (served, receiver) = watch::channel(false);
    let store = Arc::new(FlippingLog {
        log,
        served,
        flipped: AtomicBool::new(false),
    });
    let (_head_sender, head) = watch::channel(None);
    let subscription = Subscription {
        store: Arc::clone(&store),
        filter: Filter::feed(&[ROLE_CHANGED_KIND]),
        start: Start::Oldest,
        include_payload: false,
        period: Duration::from_secs(3600),
        head,
        auth: Some(StreamAuth::Sessionless(receiver)),
    };
    let (tx, rx) = mpsc::channel(capacity);
    let ended = tokio::time::timeout(
        ENDS_WITHIN,
        tokio::task::unconstrained(serve(subscription, &tx)),
    )
    .await
    .expect("the stream ends within the timeout");
    let Err(end) = ended;
    assert!(store.flipped.load(Ordering::SeqCst), "the log was read");
    (end, rx)
}

/// Asserts that `end` is the UNAUTHENTICATED a sessionless stream ends with.
fn assert_unauthenticated(end: &End) {
    match end {
        End::Failed(status) => assert_eq!(status.code(), Code::Unauthenticated, "{status:?}"),
        End::Closed => panic!("the stream ended as closed"),
    }
}

/// The events and `CAUGHT_UP` marks queued on `rx`.
fn queued(rx: &mut mpsc::Receiver<SubscribeResponse>) -> (usize, usize) {
    let (mut events, mut caught_up) = (0, 0);
    while let Ok(response) = rx.try_recv() {
        match response.message {
            Some(subscribe_response::Message::Event(_)) => events += 1,
            Some(subscribe_response::Message::Mark(mark))
                if mark.kind == i32::from(MarkKind::CaughtUp) =>
            {
                caught_up += 1;
            }
            _ => {}
        }
    }
    (events, caught_up)
}

#[tokio::test]
async fn a_sessionless_stream_with_room_ends_at_the_loop_head_after_one_batch() {
    // Larger than the log: every send completes on its first poll, so the arm after the send is
    // never polled, and only the loop head's test can end the stream before it catches up.
    let (end, mut rx) = run_sessionless(1_000).await;
    assert_unauthenticated(&end);
    assert_eq!(queued(&mut rx), (SUBSCRIBE_BATCH_SIZE, 0));
}

#[tokio::test]
async fn a_sessionless_stream_with_a_full_channel_ends_in_send() {
    // Never read: the first event fills it and the second send stays pending, so only the arm
    // after the send can end the stream before the unread timeout.
    let (end, mut rx) = run_sessionless(1).await;
    assert_unauthenticated(&end);
    assert_eq!(queued(&mut rx), (1, 0));
}
