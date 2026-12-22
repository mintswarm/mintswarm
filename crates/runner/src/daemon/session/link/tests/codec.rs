//! The `Connect` codec's event frames and the two-lane request stream.

use std::pin::pin;
use std::task::{Context, Poll, Waker};

use prost::Message;
use tokio_stream::Stream as _;

use super::*;
use crate::daemon::session::link::codec::{EventFrame, Lanes, Outgoing};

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

/// `event` encoded with `seq` unset, as the store keeps it.
fn stored(event: &wire::RunnerEvent) -> Vec<u8> {
    wire::RunnerEvent {
        seq: 0,
        ..event.clone()
    }
    .encode_to_vec()
}

#[test]
fn a_frame_is_prosts_encoding_of_the_events_with_their_seqs() {
    let events = [warning("one"), warning("two"), warning("three")];
    let seqs = [7_u64, 8, 300];
    let payloads: Vec<_> = events.iter().map(stored).collect();
    let frame = EventFrame::new(
        seqs.iter()
            .zip(&payloads)
            .map(|(seq, payload)| (*seq, payload.as_slice())),
    );
    let expected = wire::ConnectRequest {
        body: Some(connect_request::Body::Events(wire::EventBatch {
            events: events
                .iter()
                .zip(seqs)
                .map(|(event, seq)| wire::RunnerEvent {
                    seq,
                    ..event.clone()
                })
                .collect(),
        })),
    };
    assert_eq!(frame.bytes(), expected.encode_to_vec());
    assert_eq!(
        wire::ConnectRequest::decode(frame.bytes()).unwrap(),
        expected
    );
    assert_eq!(frame.seqs(), seqs);
}

#[test]
fn each_event_is_the_seq_tag_its_varint_then_the_stored_payload() {
    let payload = stored(&warning("one"));
    let frame = EventFrame::new([(300, payload.as_slice())]);
    let event: Vec<u8> = [0x08, 0xac, 0x02]
        .into_iter()
        .chain(payload.iter().copied())
        .collect();
    let size = u8::try_from(event.len()).unwrap();
    let mut expected = vec![0x2a, size + 2, 0x0a, size];
    expected.extend_from_slice(&event);
    assert_eq!(frame.bytes(), expected);
    assert_eq!(frame.events(), [(300, u64::from(size))]);
}

#[test]
fn the_control_lane_goes_ahead_of_a_full_event_lane() {
    let (control, control_lane) = mpsc::unbounded_channel();
    let (events, event_lane) = mpsc::channel(1);
    let payload = stored(&warning("one"));
    events
        .try_send(EventFrame::new([(1, payload.as_slice())]))
        .unwrap();
    assert!(
        events
            .try_send(EventFrame::new([(2, payload.as_slice())]))
            .is_err()
    );
    let hb = wire::ConnectRequest {
        body: Some(connect_request::Body::Heartbeat(heartbeat())),
    };
    control.send(hb.clone()).unwrap();

    let mut lanes = pin!(Lanes::new(control_lane, event_lane));
    let mut cx = Context::from_waker(Waker::noop());
    let Poll::Ready(Some(Outgoing::Message(first))) = lanes.as_mut().poll_next(&mut cx) else {
        panic!("the heartbeat comes first");
    };
    assert_eq!(*first, hb);
    let Poll::Ready(Some(Outgoing::Events(second))) = lanes.as_mut().poll_next(&mut cx) else {
        panic!("then the frame");
    };
    assert_eq!(second.seqs(), [1]);
    assert!(lanes.as_mut().poll_next(&mut cx).is_pending());
    drop(control);
    assert!(matches!(
        lanes.as_mut().poll_next(&mut cx),
        Poll::Ready(None)
    ));
}
