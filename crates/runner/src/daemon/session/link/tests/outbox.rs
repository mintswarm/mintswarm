//! The link outbox without a plane: the window, `Ack`, `Resend` and replay of each generation's
//! sender, the receipts `heartbeat` writes and the directives it gives back, `report`,
//! `put_record` and `acked`, over a store in a temporary directory and streams installed by
//! hand.
//!
//! Every wait for something that must happen is bounded by [`BOUND`], which only stops a hung
//! test; no test awaits while it holds a std mutex guard, or holds a oneshot sender while it
//! awaits its receiver.

use std::pin::pin;
use std::task::{Context, Poll, Waker};

use prost::Message;
use tempfile::TempDir;
use tokio_stream::Stream as _;

use super::*;
use crate::daemon::session::link::codec::{Lanes, Outgoing};
use crate::daemon::session::link::sender::{
    BATCH_BYTES, DEFAULT_IN_FLIGHT_BYTES, DEFAULT_IN_FLIGHT_EVENTS, Limits,
};
use crate::exec::store::{BlobId, OutboxMode, SystemClock};

/// The longest a wait for something that must happen lasts.
const BOUND: Duration = Duration::from_secs(10);

/// A link with a store in a fresh directory under `tmp`, and the store.
fn stored_link(tmp: &TempDir) -> (Link, Arc<Mutex<Store>>) {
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
            call_timeout: Duration::from_secs(1),
            push_guard: Duration::from_secs(40),
            store: Some(Arc::clone(&store)),
            tokens: None,
            blobs: None,
        },
        None,
        SharedLog::new(std::io::sink()),
    );
    (link, store)
}

/// A `HelloAccepted` with `limits` and `acked_seq`.
fn accepted_with(limits: wire::SessionLimits, acked_seq: u64) -> connect_response::Body {
    connect_response::Body::HelloAck(wire::HelloAck {
        result: Some(hello_ack::Result::Accepted(wire::HelloAccepted {
            session_id: "session-1".to_owned(),
            acked_seq,
            limits: Some(limits),
            timings: Some(wire::SessionTimings::default()),
            repositories: vec![wire::ProjectRepository {
                repo_key: "app".to_owned(),
                remote: "git@github.com:o/app.git".to_owned(),
                work_branch: "main".to_owned(),
            }],
            ..wire::HelloAccepted::default()
        })),
    })
}

/// Limits of `events` events and `bytes` bytes in flight.
fn limits(events: u32, bytes: u64) -> wire::SessionLimits {
    wire::SessionLimits {
        max_message_bytes: 4 * 1024 * 1024,
        max_in_flight_events: events,
        max_in_flight_bytes: bytes,
        ..wire::SessionLimits::default()
    }
}

/// Installs generation `number` and accepts it with `limits` and `acked_seq`, which starts its
/// sender; returns what is sent on it.
fn accept(link: &Link, number: u64, limits: wire::SessionLimits, acked_seq: u64) -> Sent {
    let sent = opening(link, number);
    assert_eq!(
        dispatch(link, number, accepted_with(limits, acked_seq)),
        None
    );
    sent
}

/// A runner-level warning saying `message`.
fn warning(message: &str) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp {
            seconds: 1_700_000_000,
            nanos: 0,
        }),
        body: Some(wire::runner_event::Body::Warning(wire::Warning {
            message: message.to_owned(),
        })),
        ..wire::RunnerEvent::default()
    }
}

/// Reports a warning for each of `messages`, in order, and waits for every append.
async fn report_all(link: &Link, messages: impl IntoIterator<Item = String>) {
    for message in messages {
        link.report(warning(&message))
            .await
            .expect("the event is appended");
    }
}

/// The next frame on the event lane, within [`BOUND`].
async fn next_frame(sent: &mut Sent) -> EventFrame {
    tokio::time::timeout(BOUND, sent.events.recv())
        .await
        .expect("a frame within the bound")
        .expect("the lane is open")
}

/// Frames until they carry `count` seqs; their seqs, in order.
async fn seqs_of(sent: &mut Sent, count: usize) -> Vec<u64> {
    let mut seqs = Vec::new();
    while seqs.len() < count {
        seqs.extend(next_frame(sent).await.seqs());
    }
    seqs
}

/// Whether no frame comes within [`QUIET`].
async fn no_frame(sent: &mut Sent) -> bool {
    tokio::time::timeout(QUIET, sent.events.recv())
        .await
        .is_err()
}

/// The store's unacknowledged rows, as events with their seqs.
fn unacked(store: &Arc<Mutex<Store>>) -> Vec<wire::RunnerEvent> {
    let rows = store
        .lock()
        .unwrap()
        .unacked_link_events(1, 10_000)
        .unwrap();
    rows.into_iter()
        .map(|row| wire::RunnerEvent {
            seq: row.seq,
            ..wire::RunnerEvent::decode(row.payload.as_slice()).unwrap()
        })
        .collect()
}

/// The directive ids and dispositions of the store's unacknowledged receipts, in seq order.
fn receipts(store: &Arc<Mutex<Store>>) -> Vec<(String, wire::DirectiveDisposition)> {
    unacked(store)
        .into_iter()
        .filter_map(|event| match event.body {
            Some(wire::runner_event::Body::Receipt(receipt)) => {
                Some((receipt.directive_id.clone(), receipt.disposition()))
            }
            _ => None,
        })
        .collect()
}

/// The frame of the stored rows with seqs `from..=to`.
fn stored_frame(store: &Arc<Mutex<Store>>, from: u64, to: u64) -> EventFrame {
    let rows = store
        .lock()
        .unwrap()
        .unacked_link_events(from, u32::try_from(to - from + 1).unwrap())
        .unwrap();
    EventFrame::new(rows.iter().map(|row| (row.seq, row.payload.as_slice())))
}

/// Waits, at most [`BOUND`], until `done` holds for the link.
async fn wait_until(link: &Link, done: impl Fn(&Link) -> bool) {
    tokio::time::timeout(BOUND, async {
        while !done(link) {
            tokio::time::sleep(MS).await;
        }
    })
    .await
    .expect("the condition holds within the bound");
}

/// The encoded size of each stored test warning: they all say a 3-digit number.
fn warning_size(seq: u64) -> u64 {
    super::super::codec::event_size(seq, warning("000").encode_to_vec().len())
}

fn numbered(range: std::ops::RangeInclusive<u32>) -> impl Iterator<Item = String> {
    range.map(|n| format!("{n:03}"))
}

#[tokio::test]
async fn the_event_limit_bounds_the_window() {
    let tmp = TempDir::new().unwrap();
    let (link, _store) = stored_link(&tmp);
    report_all(&link, numbered(1..=5)).await;
    let mut sent = accept(&link, 1, limits(3, 1024 * 1024), 0);

    assert_eq!(seqs_of(&mut sent, 3).await, [1, 2, 3]);
    assert!(no_frame(&mut sent).await, "3 events are in flight");
    dispatch(&link, 1, connect_response::Body::Ack(wire::Ack { seq: 2 }));
    assert_eq!(seqs_of(&mut sent, 2).await, [4, 5]);
}

#[tokio::test]
async fn the_byte_limit_bounds_the_window() {
    let tmp = TempDir::new().unwrap();
    let (link, _store) = stored_link(&tmp);
    report_all(&link, numbered(1..=4)).await;
    let two = warning_size(1) + warning_size(2);
    let mut sent = accept(&link, 1, limits(100, two + 1), 0);

    assert_eq!(seqs_of(&mut sent, 2).await, [1, 2]);
    assert!(
        no_frame(&mut sent).await,
        "a third event would pass the bytes"
    );
    dispatch(&link, 1, connect_response::Body::Ack(wire::Ack { seq: 1 }));
    assert_eq!(seqs_of(&mut sent, 1).await, [3]);
    assert!(no_frame(&mut sent).await);
}

#[test]
fn zero_limits_mean_the_protocol_defaults() {
    let accepted = wire::HelloAccepted {
        limits: Some(wire::SessionLimits::default()),
        ..wire::HelloAccepted::default()
    };
    assert_eq!(
        Limits::of(&accepted),
        Limits {
            events: DEFAULT_IN_FLIGHT_EVENTS,
            bytes: DEFAULT_IN_FLIGHT_BYTES,
            batch_bytes: BATCH_BYTES,
        }
    );
    assert_eq!(DEFAULT_IN_FLIGHT_EVENTS, 1024);
    assert_eq!(DEFAULT_IN_FLIGHT_BYTES, 4 * 1024 * 1024);
    assert_eq!(
        Limits::of(&wire::HelloAccepted::default()),
        Limits::of(&accepted)
    );
}

#[tokio::test]
async fn an_oversized_event_goes_alone() {
    let tmp = TempDir::new().unwrap();
    let (link, _store) = stored_link(&tmp);
    report_all(&link, numbered(1..=2)).await;
    let mut sent = accept(&link, 1, limits(100, 4), 0);

    assert_eq!(next_frame(&mut sent).await.seqs(), [1]);
    assert!(no_frame(&mut sent).await, "one event fills the window");
    dispatch(&link, 1, connect_response::Body::Ack(wire::Ack { seq: 1 }));
    assert_eq!(next_frame(&mut sent).await.seqs(), [2]);
}

#[tokio::test]
async fn an_ack_advances_the_store_and_acked() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    assert_eq!(link.acked().await.unwrap(), Seq(0));
    report_all(&link, numbered(1..=3)).await;
    let mut sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    assert_eq!(seqs_of(&mut sent, 3).await, [1, 2, 3]);

    dispatch(&link, 1, connect_response::Body::Ack(wire::Ack { seq: 3 }));
    tokio::time::timeout(BOUND, async {
        while link.acked().await.unwrap() != Seq(3) {
            tokio::time::sleep(MS).await;
        }
    })
    .await
    .expect("acked reaches 3 within the bound");
    let position = store.lock().unwrap().link_position().unwrap();
    assert_eq!(position.first_unacked_seq, 4);
}

#[tokio::test]
async fn a_resend_sends_from_its_seq_with_the_stored_bytes() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    report_all(&link, numbered(1..=5)).await;
    let mut sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    assert_eq!(seqs_of(&mut sent, 5).await, [1, 2, 3, 4, 5]);

    dispatch(&link, 1, connect_response::Body::Ack(wire::Ack { seq: 2 }));
    dispatch(
        &link,
        1,
        connect_response::Body::Resend(wire::Resend { from: 3 }),
    );
    let frame = next_frame(&mut sent).await;
    assert_eq!(frame, stored_frame(&store, 3, 5));

    // a resend from below the acknowledged seq starts after it
    dispatch(
        &link,
        1,
        connect_response::Body::Resend(wire::Resend { from: 1 }),
    );
    assert_eq!(next_frame(&mut sent).await, stored_frame(&store, 3, 5));
}

#[tokio::test]
async fn replay_sends_the_stored_bytes_with_the_original_seqs() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let mut first = accept(&link, 1, limits(100, 1024 * 1024), 0);
    let reported: Vec<_> = numbered(1..=5).map(|message| warning(&message)).collect();
    for event in &reported {
        link.report(event.clone()).await.unwrap();
    }
    assert_eq!(seqs_of(&mut first, 5).await, [1, 2, 3, 4, 5]);

    // generation 2 replaces the stream, and the plane has acknowledged nothing
    let mut second = accept(&link, 2, limits(100, 1024 * 1024), 0);
    let frame = next_frame(&mut second).await;
    assert_eq!(frame.seqs(), [1, 2, 3, 4, 5]);
    assert_eq!(frame, stored_frame(&store, 1, 5));
    let Some(connect_request::Body::Events(batch)) =
        wire::ConnectRequest::decode(frame.bytes()).unwrap().body
    else {
        panic!("an event batch");
    };
    let expected: Vec<_> = reported
        .iter()
        .zip(1..)
        .map(|(event, seq)| wire::RunnerEvent {
            seq,
            ..event.clone()
        })
        .collect();
    assert_eq!(batch.events, expected);
    assert!(
        first.events.recv().await.is_none(),
        "the replaced sender stopped"
    );
}

#[tokio::test]
async fn rows_in_the_store_before_the_link_are_sent_on_accept() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    drop(link);
    for n in 1..=3 {
        store
            .lock()
            .unwrap()
            .append_link_event(&warning(&format!("{n:03}")))
            .unwrap();
    }
    let link = Link::new(
        LinkSettings {
            plane_address: "http://127.0.0.1:9".to_owned(),
            call_timeout: Duration::from_secs(1),
            push_guard: Duration::from_secs(40),
            store: Some(Arc::clone(&store)),
            tokens: None,
            blobs: None,
        },
        None,
        SharedLog::new(std::io::sink()),
    );
    // the constructor reads nothing; the sender raises the last seq from the store's position
    assert_eq!(*link.shared.appended.borrow(), 0);
    let mut sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    assert_eq!(seqs_of(&mut sent, 3).await, [1, 2, 3]);
    assert_eq!(*link.shared.appended.borrow(), 3);
}

#[tokio::test]
async fn a_late_lower_publish_never_moves_the_last_seq_back() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let mut sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    assert!(no_frame(&mut sent).await);
    for n in 1..=2 {
        store
            .lock()
            .unwrap()
            .append_link_event(&warning(&format!("{n:03}")))
            .unwrap();
    }
    link.shared.appended(2);
    link.shared.appended(1);
    assert_eq!(*link.shared.appended.borrow(), 2);
    assert_eq!(seqs_of(&mut sent, 2).await, [1, 2]);
}

#[tokio::test]
async fn a_heartbeat_receipts_its_directives_as_delivered_in_order() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let _sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-1")));
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-2")));

    let handed = link.heartbeat(heartbeat()).await.unwrap();
    assert_eq!(handed, [cancel("d-1"), cancel("d-2")]);
    let delivered = wire::DirectiveDisposition::Delivered;
    assert_eq!(
        receipts(&store),
        [("d-1".to_owned(), delivered), ("d-2".to_owned(), delivered)]
    );
    let every = unacked(&store);
    assert!(
        every
            .iter()
            .all(|event| event.job_id.is_empty() && event.at.is_some())
    );
}

#[tokio::test]
async fn a_heartbeat_dropped_before_the_send_gives_its_directives_back() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let _sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-1")));
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-2")));
    assert!(notified(&link).await);

    {
        // The hand-over task cannot append while the store is held, so the future is dropped
        // before its send. Nothing is awaited while the guard lives.
        let guard = store.lock().unwrap();
        let mut beat = Box::pin(link.heartbeat(heartbeat()));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(beat.as_mut().poll(&mut cx).is_pending());
        drop(beat);
        drop(guard);
    }
    wait_until(&link, |link| link.shared.lock().directives.len() == 2).await;
    {
        let state = link.shared.lock();
        assert!(state.handed.is_empty());
        assert_eq!(state.queued.len(), 2);
    }
    assert!(notified(&link).await, "the hand-back fires the notify");

    let handed = link.heartbeat(heartbeat()).await.unwrap();
    assert_eq!(handed, [cancel("d-1"), cancel("d-2")]);
    let delivered = wire::DirectiveDisposition::Delivered;
    let ids: Vec<_> = receipts(&store)
        .into_iter()
        .map(|(id, disposition)| {
            assert_eq!(disposition, delivered);
            id
        })
        .collect();
    assert_eq!(ids, ["d-1", "d-2", "d-1", "d-2"]);
}

#[tokio::test]
async fn a_heartbeat_dropped_after_the_send_gives_its_directives_back() {
    let link = link();
    let _sent = open(&link, 1);
    link.shared
        .lock()
        .handed
        .extend(["d-1".to_owned(), "d-2".to_owned()]);
    let (reply, answer) = oneshot::channel();
    let beat = HeartbeatFuture::waiting(answer, Arc::clone(&link.shared));
    // The send consumes the sender: none is held while anything is awaited.
    reply.send(Ok(vec![cancel("d-1"), cancel("d-2")])).unwrap();
    drop(beat);

    {
        let state = link.shared.lock();
        assert!(state.handed.is_empty());
        assert_eq!(state.queued.len(), 2);
    }
    assert!(notified(&link).await, "the hand-back fires the notify");
    assert_eq!(
        link.heartbeat(heartbeat()).await.unwrap(),
        [cancel("d-1"), cancel("d-2")]
    );
}

#[tokio::test]
async fn a_send_after_the_drop_fails_and_returns_the_directives() {
    let link = link();
    let (reply, answer) = oneshot::channel();
    drop(HeartbeatFuture::waiting(answer, Arc::clone(&link.shared)));
    let refused = reply.send(Ok(vec![cancel("d-1")]));
    assert!(matches!(refused, Err(Ok(directives)) if directives == [cancel("d-1")]));
}

#[tokio::test]
async fn a_failed_receipt_queues_the_directives_again_without_the_notify() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let _sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-1")));
    assert!(notified(&link).await);
    store
        .lock()
        .unwrap()
        .transaction(|tx| {
            tx.connection()
                .execute_batch("PRAGMA query_only = ON")
                .map_err(|source| StoreError::Sqlite {
                    context: "read-only".to_owned(),
                    source,
                })
        })
        .unwrap();

    let failed = link.heartbeat(heartbeat()).await;
    assert!(
        matches!(failed, Err(LinkError::Outbox(OutboxError::Store(_)))),
        "{failed:?}"
    );
    {
        let state = link.shared.lock();
        assert_eq!(state.directives, [cancel("d-1")]);
        assert!(state.handed.is_empty());
    }
    assert!(
        !notified(&link).await,
        "a lasting store error does not loop heartbeat"
    );
}

#[tokio::test]
async fn a_fresh_process_hands_a_receipted_pending_directive_over_again() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    // a receipt the last process wrote, not yet acknowledged
    store
        .lock()
        .unwrap()
        .append_link_event(&outbox_delivered("d-1"))
        .unwrap();

    let position = link.shared.outbox_position().await.unwrap();
    assert_eq!(position.last_seq, 1);
    let _sent = opening(&link, 1);
    dispatch(&link, 1, hello_accepted(vec![cancel("d-1"), cancel("d-2")]));
    assert_eq!(
        link.heartbeat(heartbeat()).await.unwrap(),
        [cancel("d-1"), cancel("d-2")]
    );
    let ids: Vec<_> = receipts(&store).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["d-1", "d-1", "d-2"], "a second receipt for d-1");
}

/// The `DELIVERED` receipt of directive `id`.
fn outbox_delivered(id: &str) -> wire::RunnerEvent {
    super::super::outbox::delivered(&cancel(id))
}

#[tokio::test]
async fn put_record_stores_the_blob_and_appends_the_record() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let bytes = br#"{"kind":"floor"}"#.to_vec();
    let record = |sha256: String| wire::RunnerEvent {
        at: Some(prost_types::Timestamp::default()),
        body: Some(wire::runner_event::Body::Record(wire::RecordPut {
            kind: "floor".to_owned(),
            version: 1,
            sha256,
            size: bytes.len() as u64,
        })),
        ..wire::RunnerEvent::default()
    };
    let id = BlobId::of(&bytes);

    link.put_record(record(id.as_str().to_owned()), bytes.clone())
        .await
        .unwrap();
    assert_eq!(store.lock().unwrap().get_blob(&id).unwrap(), bytes);
    let rows = unacked(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].body, record(id.as_str().to_owned()).body);
    assert_eq!(*link.shared.appended.borrow(), 1);
}

#[tokio::test]
async fn put_record_refuses_a_mismatched_event() {
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    let bytes = b"record".to_vec();
    let mismatched = wire::RunnerEvent {
        body: Some(wire::runner_event::Body::Record(wire::RecordPut {
            sha256: BlobId::of(b"other").as_str().to_owned(),
            ..wire::RecordPut::default()
        })),
        ..wire::RunnerEvent::default()
    };
    for ev in [mismatched, warning("not a record")] {
        let refused = link.put_record(ev, bytes.clone()).await;
        assert!(
            matches!(refused, Err(LinkError::Outbox(OutboxError::RecordMismatch))),
            "{refused:?}"
        );
    }
    assert!(unacked(&store).is_empty());
    assert!(store.lock().unwrap().get_blob(&BlobId::of(&bytes)).is_err());
}

#[tokio::test]
async fn a_storeless_link_has_no_outbox() {
    let link = link();
    let refused = link.report(warning("w")).await;
    assert!(
        matches!(refused, Err(LinkError::Outbox(OutboxError::NoStore))),
        "{refused:?}"
    );
    let refused = link.acked().await;
    assert!(
        matches!(refused, Err(LinkError::Outbox(OutboxError::NoStore))),
        "{refused:?}"
    );

    // its heartbeat still hands directives over, without receipts
    let _sent = open(&link, 1);
    dispatch(&link, 1, connect_response::Body::Directive(cancel("d-1")));
    assert_eq!(link.heartbeat(heartbeat()).await.unwrap(), [cancel("d-1")]);
}

#[tokio::test]
async fn a_heartbeat_goes_ahead_of_a_full_window() {
    let tmp = TempDir::new().unwrap();
    let (link, _store) = stored_link(&tmp);
    report_all(&link, (1..=600).map(|n| format!("{n:03}"))).await;
    let sent = accept(&link, 1, limits(1024, 4 * 1024 * 1024), 0);
    // The sender fills the one-frame lane and waits with its next batch.
    tokio::time::timeout(BOUND, async {
        while sent.events.is_empty() {
            tokio::time::sleep(MS).await;
        }
    })
    .await
    .expect("the sender fills the lane within the bound");
    tokio::time::sleep(QUIET).await;
    assert_eq!(sent.events.len(), 1, "the lane holds one frame");

    let _beat = link.heartbeat(heartbeat());
    let mut lanes = pin!(Lanes::new(sent.control, sent.events));
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(Some(Outgoing::Message(first))) = lanes.as_mut().poll_next(&mut cx) else {
        panic!("the heartbeat comes first");
    };
    assert!(matches!(
        first.body,
        Some(connect_request::Body::Heartbeat(_))
    ));
    let Poll::Ready(Some(Outgoing::Events(frame))) = lanes.as_mut().poll_next(&mut cx) else {
        panic!("then the frame");
    };
    assert_eq!(frame.seqs().first(), Some(&1));
}

/// Drops each of `tables` from `store` in one transaction.
fn drop_tables(store: &Arc<Mutex<Store>>, tables: &[&str]) {
    let statements: String = tables
        .iter()
        .map(|table| format!("DROP TABLE {table};"))
        .collect();
    store
        .lock()
        .unwrap()
        .transaction(|tx| {
            tx.connection()
                .execute_batch(&statements)
                .map_err(|source| StoreError::Sqlite {
                    context: "drop".to_owned(),
                    source,
                })
        })
        .unwrap();
}

#[tokio::test]
async fn a_sender_that_cannot_read_the_store_ends_its_generation() {
    let ended_lost = |link: &Link| {
        current(link)
            == Generation {
                number: 1,
                phase: Phase::Ended(StreamEnd::Lost),
            }
            && link.shared.lock().stream.is_none()
    };

    // the read of the next frame fails
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    report_all(&link, numbered(1..=2)).await;
    drop_tables(&store, &["link_outbox"]);
    let _sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    wait_until(&link, ended_lost).await;

    // the read when it starts fails
    let tmp = TempDir::new().unwrap();
    let (link, store) = stored_link(&tmp);
    drop_tables(&store, &["link_outbox", "link_outbox_position"]);
    let _sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    wait_until(&link, ended_lost).await;
}

#[tokio::test]
async fn a_skipped_seq_is_left_out_and_a_resend_sends_it() {
    let tmp = TempDir::new().unwrap();
    let store = Store::open(
        &tmp.path().join("runner"),
        SystemClock,
        OutboxMode::Suppressed,
    )
    .unwrap();
    let store = Arc::new(Mutex::new(store));
    let log = super::harness::Log::default();
    let link = Link::new(
        LinkSettings {
            plane_address: "http://127.0.0.1:9".to_owned(),
            call_timeout: Duration::from_secs(1),
            push_guard: Duration::from_secs(40),
            store: Some(Arc::clone(&store)),
            tokens: None,
            blobs: None,
        },
        None,
        log.shared(),
    );
    report_all(&link, numbered(1..=3)).await;
    let mut sent = accept(&link, 1, limits(100, 1024 * 1024), 0);
    assert_eq!(seqs_of(&mut sent, 3).await, [1, 2, 3]);

    link.skip_seq_once(4);
    report_all(&link, numbered(4..=5)).await;
    assert_eq!(seqs_of(&mut sent, 1).await, [5], "seq 4 is left out");
    assert!(no_frame(&mut sent).await);

    dispatch(
        &link,
        1,
        connect_response::Body::Resend(wire::Resend { from: 4 }),
    );
    assert_eq!(next_frame(&mut sent).await, stored_frame(&store, 4, 5));
    assert!(
        log.text().contains("the plane asks to resend from seq 4"),
        "{}",
        log.text()
    );
}
