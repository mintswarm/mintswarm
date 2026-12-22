//! The `Connect` stream's codec and its two-lane request stream.
//!
//! The link sends stored events as the bytes the store keeps, never re-encoded: an
//! [`EventFrame`] is a `ConnectRequest{events}` built from `(seq, payload)` rows, where each
//! event is the field-1 tag, the varint of its seq, then the stored payload. The payload was
//! encoded with `seq` unset, and `seq` is field 1, so this is byte for byte prost's own encoding
//! of the event with that seq.
//!
//! [`Lanes`] merges the control lane, every other message, with the event lane, which holds at
//! most one frame, polling the control lane first: a heartbeat never waits behind more than one
//! frame of events.

use std::pin::Pin;
use std::task::{Context, Poll};

use mintswarm_proto::runner::v1 as wire;
use prost::Message;
use prost::bytes::BufMut;
use prost::encoding::{WireType, encode_key, encode_varint, encoded_len_varint, key_len};
use tokio::sync::mpsc;
use tonic::Status;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};

/// The `ConnectRequest` field that holds an `EventBatch`.
const EVENTS_FIELD: u32 = 5;

/// The `EventBatch` field that holds each `RunnerEvent`.
const EVENT_FIELD: u32 = 1;

/// The `RunnerEvent` field that holds its `seq`.
const SEQ_FIELD: u32 = 1;

/// One message of the `Connect` request stream.
#[derive(Debug)]
pub(super) enum Outgoing {
    /// A message encoded as it is sent.
    Message(Box<wire::ConnectRequest>),
    /// A batch of stored events, encoded already.
    Events(EventFrame),
}

/// An encoded `ConnectRequest{events}` built from stored events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EventFrame {
    /// The encoded `ConnectRequest`.
    bytes: Vec<u8>,
    /// Each event's seq and its encoded size, in order.
    events: Vec<(u64, u64)>,
}

impl EventFrame {
    /// The frame of the `(seq, payload)` rows, in their order; each payload is a stored
    /// `RunnerEvent` encoded with `seq` unset.
    pub(super) fn new<'a>(rows: impl IntoIterator<Item = (u64, &'a [u8])>) -> EventFrame {
        let mut batch = Vec::new();
        let mut events = Vec::new();
        for (seq, payload) in rows {
            let size = event_size(seq, payload.len());
            encode_key(EVENT_FIELD, WireType::LengthDelimited, &mut batch);
            encode_varint(size, &mut batch);
            encode_key(SEQ_FIELD, WireType::Varint, &mut batch);
            encode_varint(seq, &mut batch);
            batch.put_slice(payload);
            events.push((seq, size));
        }
        let mut bytes = Vec::with_capacity(batch.len() + 16);
        encode_key(EVENTS_FIELD, WireType::LengthDelimited, &mut bytes);
        encode_varint(batch.len() as u64, &mut bytes);
        bytes.extend_from_slice(&batch);
        EventFrame { bytes, events }
    }

    /// The encoded `ConnectRequest`.
    #[cfg(test)]
    pub(super) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Each event's seq and its encoded size, in order.
    pub(super) fn events(&self) -> &[(u64, u64)] {
        &self.events
    }

    /// The seqs the frame carries, in order.
    #[cfg(test)]
    pub(super) fn seqs(&self) -> Vec<u64> {
        self.events.iter().map(|(seq, _)| *seq).collect()
    }
}

/// The encoded size of a `RunnerEvent` with `seq` whose payload, encoded with `seq` unset, is
/// `payload_len` bytes long.
pub(super) fn event_size(seq: u64, payload_len: usize) -> u64 {
    (key_len(SEQ_FIELD) + encoded_len_varint(seq) + payload_len) as u64
}

/// The `Connect` codec: [`Outgoing`] out, `ConnectResponse` in.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ConnectCodec;

impl Codec for ConnectCodec {
    type Encode = Outgoing;
    type Decode = wire::ConnectResponse;
    type Encoder = OutgoingEncoder;
    type Decoder = ResponseDecoder;

    fn encoder(&mut self) -> Self::Encoder {
        OutgoingEncoder
    }

    fn decoder(&mut self) -> Self::Decoder {
        ResponseDecoder
    }
}

/// Writes an [`Outgoing`]: a message through prost, a frame as its bytes.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct OutgoingEncoder;

impl Encoder for OutgoingEncoder {
    type Item = Outgoing;
    type Error = Status;

    fn encode(&mut self, item: Outgoing, dst: &mut EncodeBuf<'_>) -> Result<(), Status> {
        match item {
            Outgoing::Message(message) => message
                .encode(dst)
                .map_err(|_| Status::internal("cannot encode a ConnectRequest")),
            Outgoing::Events(frame) => {
                dst.put_slice(&frame.bytes);
                Ok(())
            }
        }
    }
}

/// Reads a `ConnectResponse` through prost.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ResponseDecoder;

impl Decoder for ResponseDecoder {
    type Item = wire::ConnectResponse;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<Self::Item>, Status> {
        wire::ConnectResponse::decode(src)
            .map(Some)
            .map_err(|_| Status::internal("cannot decode a ConnectResponse"))
    }
}

/// The `Connect` request stream: the control lane first, the event lane only while the control
/// lane has nothing; it ends when the control lane closes.
#[derive(Debug)]
pub(super) struct Lanes {
    control: mpsc::UnboundedReceiver<wire::ConnectRequest>,
    events: mpsc::Receiver<EventFrame>,
}

impl Lanes {
    /// The stream over the `control` and `events` lanes.
    pub(super) fn new(
        control: mpsc::UnboundedReceiver<wire::ConnectRequest>,
        events: mpsc::Receiver<EventFrame>,
    ) -> Lanes {
        Lanes { control, events }
    }
}

impl tokio_stream::Stream for Lanes {
    type Item = Outgoing;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Outgoing>> {
        match self.control.poll_recv(cx) {
            Poll::Ready(Some(message)) => {
                return Poll::Ready(Some(Outgoing::Message(Box::new(message))));
            }
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Pending => {}
        }
        match self.events.poll_recv(cx) {
            Poll::Ready(Some(frame)) => Poll::Ready(Some(Outgoing::Events(frame))),
            // A closed event lane leaves the control lane, whose waker is registered.
            Poll::Ready(None) | Poll::Pending => Poll::Pending,
        }
    }
}
