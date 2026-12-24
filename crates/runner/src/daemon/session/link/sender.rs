//! The sender of one open stream generation: it sends the runner store's link outbox as stored
//! bytes on the generation's event lane, keeps the event window, and handles the plane's `Ack`
//! and `Resend`.
//!
//! It starts when the generation's `HelloAccepted` is read: it acknowledges the store forward
//! to the plane's `acked_seq` and sends every row from the store's first unacknowledged seq, each
//! with its original seq. It holds at most `max_in_flight_events` events and
//! `max_in_flight_bytes` bytes unacknowledged, a zero limit meaning the protocol default, and an
//! event bigger than the byte window goes out alone. A frame holds at most [`BATCH_EVENTS`]
//! events and [`BATCH_BYTES`] bytes, and never more than `max_message_bytes`.
//!
//! For tests only, a seq armed with `Link::skip_seq_once` is left out of the frame that would
//! carry it, once, and the cursor moves past it, so only the plane's `Resend` sends it.
//!
//! It stops when its generation's stream is dropped, which closes its signal channel, or when the
//! stream's request side is gone, which closes its event lane. A sender that cannot read the store,
//! when it starts or for its next frame, stops too, and ends its generation as lost, dropping its
//! stream, so that the session reconnects and a new sender reads the store again.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use mintswarm_proto::runner::v1 as wire;
use tokio::sync::mpsc;

use super::codec::{EventFrame, event_size};
use super::outbox::blocking;
use super::{Shared, StreamEnd};
use crate::exec::store::{Store, StoreError};

/// The most events one frame holds.
pub(super) const BATCH_EVENTS: usize = 256;

/// The most bytes of events one frame holds.
pub(super) const BATCH_BYTES: u64 = 64 * 1024;

/// The protocol's `max_in_flight_events` when the plane names none.
pub(super) const DEFAULT_IN_FLIGHT_EVENTS: usize = 1024;

/// The protocol's `max_in_flight_bytes` when the plane names none.
pub(super) const DEFAULT_IN_FLIGHT_BYTES: u64 = 4 * 1024 * 1024;

/// What the reader tells a generation's sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signal {
    /// The plane acknowledged every seq up to this one.
    Ack(u64),
    /// The plane asked for every seq from this one again.
    Resend(u64),
}

/// The sender's limits, from the `HelloAccepted`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Limits {
    /// The most events unacknowledged at once.
    pub(super) events: usize,
    /// The most bytes unacknowledged at once.
    pub(super) bytes: u64,
    /// The most bytes of events in one frame.
    pub(super) batch_bytes: u64,
}

impl Limits {
    /// The limits `accepted` names, a zero meaning the protocol default.
    pub(super) fn of(accepted: &wire::HelloAccepted) -> Limits {
        let limits = accepted.limits.unwrap_or_default();
        let events = match usize::try_from(limits.max_in_flight_events) {
            Ok(0) | Err(_) => DEFAULT_IN_FLIGHT_EVENTS,
            Ok(events) => events,
        };
        let bytes = match limits.max_in_flight_bytes {
            0 => DEFAULT_IN_FLIGHT_BYTES,
            bytes => bytes,
        };
        let batch_bytes = match limits.max_message_bytes {
            0 => BATCH_BYTES,
            // The frame's own tags and lengths take a few bytes of the message.
            message => BATCH_BYTES.min(message.saturating_sub(64).max(1)),
        };
        Limits {
            events,
            bytes,
            batch_bytes,
        }
    }
}

/// The events sent and not acknowledged, in seq order, with their encoded sizes.
#[derive(Debug, Default)]
struct Window {
    events: VecDeque<(u64, u64)>,
    bytes: u64,
}

impl Window {
    fn push(&mut self, seq: u64, size: u64) {
        self.events.push_back((seq, size));
        self.bytes += size;
    }

    /// Drops every event at or below `seq`.
    fn ack(&mut self, seq: u64) {
        while let Some(&(first, size)) = self.events.front() {
            if first > seq {
                break;
            }
            self.events.pop_front();
            self.bytes -= size;
        }
    }

    /// Drops every event at or above `from`.
    fn resend(&mut self, from: u64) {
        while let Some(&(last, size)) = self.events.back() {
            if last < from {
                break;
            }
            self.events.pop_back();
            self.bytes -= size;
        }
    }
}

/// One generation's sender; see the module docs.
struct Sender {
    shared: Arc<Shared>,
    store: Arc<Mutex<Store>>,
    limits: Limits,
    /// The last seq the store has acknowledged.
    acked: u64,
    /// The next seq to send.
    cursor: u64,
    window: Window,
    /// Whether the next event does not fit the window, so the sender waits for an `Ack`.
    full: bool,
    /// Whether the last read found nothing from the cursor, so the sender waits for an append.
    drained: bool,
}

/// Runs generation `number`'s sender until its signal channel or its event lane closes.
pub(super) async fn run(
    shared: Arc<Shared>,
    store: Arc<Mutex<Store>>,
    number: u64,
    accepted: Arc<wire::HelloAccepted>,
    lane: mpsc::Sender<EventFrame>,
    mut signals: mpsc::UnboundedReceiver<Signal>,
) {
    let plane_acked = accepted.acked_seq;
    let start = blocking(Arc::clone(&store), move |store| {
        let refused = match store.ack_link_events(plane_acked) {
            Ok(()) => None,
            Err(error @ StoreError::LinkAckBeyondLast { .. }) => Some(error),
            Err(error) => return Err(error),
        };
        Ok((refused, store.link_position()?))
    })
    .await;
    let position = match start {
        Ok((refused, position)) => {
            if let Some(refused) = refused {
                shared.log(format_args!(
                    "generation {number}: the plane's acked_seq is ignored: {refused}"
                ));
            }
            position
        }
        Err(error) => {
            shared.log(format_args!(
                "generation {number}: cannot start sending the outbox: {error}; ending it"
            ));
            shared.abandon(number, StreamEnd::Lost);
            return;
        }
    };
    shared.appended(position.last_seq);
    let mut sender = Sender {
        shared: Arc::clone(&shared),
        store,
        limits: Limits::of(&accepted),
        acked: position.first_unacked_seq.saturating_sub(1),
        cursor: position.first_unacked_seq,
        window: Window::default(),
        full: false,
        drained: false,
    };
    let mut appended = shared.appended.subscribe();
    loop {
        let ready =
            sender.has_room() && !sender.drained && sender.cursor <= *appended.borrow_and_update();
        tokio::select! {
            biased;
            signal = signals.recv() => match signal {
                Some(signal) => sender.signal(signal).await,
                None => return,
            },
            permit = lane.reserve(), if ready => {
                let Ok(permit) = permit else { return };
                match sender.next_frame().await {
                    Ok(Some(frame)) => permit.send(frame),
                    Ok(None) => {}
                    Err(error) => {
                        shared.log(format_args!(
                            "generation {number}: cannot read the outbox: {error}; ending it"
                        ));
                        shared.abandon(number, StreamEnd::Lost);
                        return;
                    }
                }
            }
            changed = appended.changed(), if !ready => {
                if changed.is_err() {
                    return;
                }
                sender.drained = false;
            }
        }
    }
}

impl Sender {
    /// Whether the window may take another event.
    fn has_room(&self) -> bool {
        !self.full
            && self.window.events.len() < self.limits.events
            && self.window.bytes < self.limits.bytes
    }

    /// Handles the plane's `Ack` or `Resend`.
    async fn signal(&mut self, signal: Signal) {
        self.full = false;
        self.drained = false;
        match signal {
            Signal::Ack(seq) => {
                self.window.ack(seq);
                if seq <= self.acked {
                    return;
                }
                match blocking(Arc::clone(&self.store), move |store| {
                    store.ack_link_events(seq)
                })
                .await
                {
                    Ok(()) => {
                        self.acked = seq;
                        self.cursor = self.cursor.max(seq + 1);
                    }
                    Err(error) => self
                        .shared
                        .log(format_args!("cannot acknowledge seq {seq}: {error}")),
                }
            }
            Signal::Resend(from) => {
                let from = if from <= self.acked {
                    self.shared.log(format_args!(
                        "the plane asked to resend from seq {from}, at or below the acknowledged {}; resending from {}",
                        self.acked,
                        self.acked + 1
                    ));
                    self.acked + 1
                } else {
                    from
                };
                self.window.resend(from);
                self.cursor = self.cursor.min(from);
            }
        }
    }

    /// Reads the next frame from the cursor: as many events as the window and the frame allow,
    /// and one event alone when nothing is in flight. `None` when no event fits or none is
    /// stored from the cursor.
    async fn next_frame(&mut self) -> Result<Option<EventFrame>, super::OutboxError> {
        let room = self.limits.events.saturating_sub(self.window.events.len());
        let limit = u32::try_from(room.clamp(1, BATCH_EVENTS)).unwrap_or(1);
        let from = self.cursor;
        let page = blocking(Arc::clone(&self.store), move |store| {
            store.unacked_link_events(from, limit)
        })
        .await?;
        let mut rows = Vec::new();
        let mut batch = 0;
        #[cfg(test)]
        let mut skipped = false;
        for event in &page {
            if event.seq != self.cursor {
                break;
            }
            #[cfg(test)]
            if self.shared.take_skip(event.seq) {
                self.cursor += 1;
                skipped = true;
                continue;
            }
            let size = event_size(event.seq, event.payload.len());
            let alone = self.window.events.is_empty() && rows.is_empty();
            if !alone {
                if self.window.events.len() + rows.len() >= self.limits.events
                    || self.window.bytes + batch + size > self.limits.bytes
                {
                    self.full = true;
                    break;
                }
                if rows.len() >= BATCH_EVENTS || batch + size > self.limits.batch_bytes {
                    break;
                }
            }
            rows.push((event.seq, event.payload.as_slice()));
            batch += size;
            self.cursor += 1;
        }
        if rows.is_empty() {
            self.drained = !self.full;
            // The rows after a skipped seq may be stored already: read again.
            #[cfg(test)]
            if skipped {
                self.drained = false;
            }
            return Ok(None);
        }
        let frame = EventFrame::new(rows);
        for &(seq, size) in frame.events() {
            self.window.push(seq, size);
        }
        Ok(Some(frame))
    }
}

#[cfg(test)]
impl Shared {
    /// Takes the armed skip when it is `seq`.
    fn take_skip(&self, seq: u64) -> bool {
        let mut skip = self
            .skip
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *skip == Some(seq) {
            *skip = None;
            true
        } else {
            false
        }
    }
}
