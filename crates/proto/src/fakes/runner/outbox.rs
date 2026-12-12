//! The fake runner's in-memory outbox: the events it owes the plane, under
//! one outbox epoch, each with a `seq` counted from 1, kept until the plane
//! acknowledges it.
//!
//! The outbox also holds the stream's send position: the highest `seq` sent
//! on the current stream. A reconnect or a `Resend` moves it back, and
//! [`Outbox::next_batch`] cuts the next `EventBatch` from there, within the
//! session limits.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use prost::Message as _;

use crate::runner::v1::{RunnerEvent, SessionLimits};

/// The most events one `EventBatch` carries.
pub const MAX_BATCH_EVENTS: usize = 256;

/// Room left in a batch for the envelope around its events, in bytes.
const ENVELOPE_BYTES: u64 = 64;

/// A runner's outbox under one outbox epoch.
#[derive(Debug)]
pub struct Outbox {
    epoch: String,
    /// The unacknowledged events, in `seq` order.
    items: VecDeque<RunnerEvent>,
    /// The `seq` of the last event appended; 0 for an empty outbox.
    last_seq: u64,
    /// The highest `seq` the plane acknowledged.
    acked: u64,
    /// The highest `seq` sent on the current stream.
    sent: u64,
    /// Whether the next batch goes out without its first event.
    skip_next: bool,
}

impl Default for Outbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Outbox {
    /// An empty outbox under a fresh, unique outbox epoch.
    pub fn new() -> Self {
        Self {
            epoch: fresh_epoch(),
            items: VecDeque::new(),
            last_seq: 0,
            acked: 0,
            sent: 0,
            skip_next: false,
        }
    }

    /// The outbox epoch.
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// The `seq` of the last event appended; 0 when none was.
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }

    /// The highest `seq` the plane acknowledged.
    pub fn acked_seq(&self) -> u64 {
        self.acked
    }

    /// The `seq` of the first unacknowledged event; 0 when every event is
    /// acknowledged, as `Hello.first_unacked_seq` reads it.
    pub fn first_unacked_seq(&self) -> u64 {
        self.items.front().map_or(0, |event| event.seq)
    }

    /// The unacknowledged events from `from` on.
    pub fn unacked_from(&self, from: u64) -> Vec<RunnerEvent> {
        self.items
            .iter()
            .filter(|event| event.seq >= from)
            .cloned()
            .collect()
    }

    /// Appends `event` under the next `seq`, which it returns.
    pub fn append(&mut self, mut event: RunnerEvent) -> u64 {
        self.last_seq = self.last_seq.saturating_add(1);
        event.seq = self.last_seq;
        self.items.push_back(event);
        self.last_seq
    }

    /// Takes every event up to `seq` as acknowledged.
    pub fn ack(&mut self, seq: u64) {
        let seq = seq.min(self.last_seq);
        if seq <= self.acked {
            return;
        }
        self.acked = seq;
        while self.items.front().is_some_and(|event| event.seq <= seq) {
            self.items.pop_front();
        }
        self.sent = self.sent.max(seq);
    }

    /// Moves the send position back, so the next batch starts at `from`.
    pub fn replay_from(&mut self, from: u64) {
        self.sent = from.saturating_sub(1).max(self.acked);
    }

    /// Makes the next batch go out without its first event.
    pub fn skip_next(&mut self) {
        self.skip_next = true;
    }

    /// The next batch to send within `limits`, or `None` when nothing is
    /// left to send or the in-flight limits are reached. A zero limit is no
    /// limit.
    pub fn next_batch(&mut self, limits: &SessionLimits) -> Option<Vec<RunnerEvent>> {
        let max_events = limit(u64::from(limits.max_in_flight_events));
        let max_bytes = limit(limits.max_in_flight_bytes);
        let max_message = limit(limits.max_message_bytes).saturating_sub(ENVELOPE_BYTES);

        let in_flight: Vec<&RunnerEvent> = self
            .items
            .iter()
            .take_while(|event| event.seq <= self.sent)
            .collect();
        let mut bytes: u64 = in_flight.iter().map(|event| size(event)).sum();
        let mut message: u64 = 0;
        let mut batch = Vec::new();
        let pending = self.items.iter().filter(|event| event.seq > self.sent);
        for (count, event) in (in_flight.len() as u64..).zip(pending) {
            let len = size(event);
            if batch.len() >= MAX_BATCH_EVENTS
                || count.saturating_add(1) > max_events
                || bytes.saturating_add(len) > max_bytes
                || message.saturating_add(len) > max_message
            {
                break;
            }
            bytes += len;
            message += len;
            batch.push(event.clone());
        }
        let last = batch.last()?.seq;
        self.sent = last;
        if std::mem::take(&mut self.skip_next) {
            batch.remove(0);
            if batch.is_empty() {
                return self.next_batch(limits);
            }
        }
        Some(batch)
    }
}

/// `value`, or no limit when it is 0.
fn limit(value: u64) -> u64 {
    if value == 0 { u64::MAX } else { value }
}

/// The encoded size of `event` with its field tag and length.
fn size(event: &RunnerEvent) -> u64 {
    event.encoded_len() as u64 + 4
}

/// A fresh outbox epoch: 128 bits from the wall clock and a process-wide
/// counter, as 32 lowercase hex characters, unique within the process.
fn fresh_epoch() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    format!("{:016x}{count:016x}", nanos as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::v1::{Warning, runner_event};

    fn warning() -> RunnerEvent {
        RunnerEvent {
            body: Some(runner_event::Body::Warning(Warning {
                message: "w".to_owned(),
            })),
            ..RunnerEvent::default()
        }
    }

    fn seqs(batch: &[RunnerEvent]) -> Vec<u64> {
        batch.iter().map(|event| event.seq).collect()
    }

    fn limits(events: u32) -> SessionLimits {
        SessionLimits {
            max_in_flight_events: events,
            ..SessionLimits::default()
        }
    }

    #[test]
    fn seq_counts_from_one_and_epochs_are_unique() {
        let mut outbox = Outbox::new();
        assert_eq!(outbox.append(warning()), 1);
        assert_eq!(outbox.append(warning()), 2);
        assert_eq!(outbox.first_unacked_seq(), 1);
        assert_ne!(Outbox::new().epoch(), outbox.epoch());
    }

    #[test]
    fn batches_are_cut_at_256_and_at_the_in_flight_limit() {
        let mut outbox = Outbox::new();
        for _ in 0..300 {
            outbox.append(warning());
        }
        let first = outbox.next_batch(&limits(0)).unwrap();
        assert_eq!(first.len(), MAX_BATCH_EVENTS);
        assert_eq!(
            seqs(&outbox.next_batch(&limits(0)).unwrap()),
            (257..=300).collect::<Vec<_>>()
        );
        assert!(outbox.next_batch(&limits(0)).is_none());

        let mut capped = Outbox::new();
        for _ in 0..5 {
            capped.append(warning());
        }
        assert_eq!(seqs(&capped.next_batch(&limits(3)).unwrap()), vec![1, 2, 3]);
        assert!(capped.next_batch(&limits(3)).is_none());
        capped.ack(2);
        assert_eq!(seqs(&capped.next_batch(&limits(3)).unwrap()), vec![4, 5]);
    }

    #[test]
    fn replay_starts_after_the_ack_and_skip_drops_one_event() {
        let mut outbox = Outbox::new();
        for _ in 0..5 {
            outbox.append(warning());
        }
        outbox.next_batch(&limits(0));
        outbox.ack(3);
        assert_eq!(outbox.first_unacked_seq(), 4);
        outbox.replay_from(outbox.acked_seq() + 1);
        assert_eq!(seqs(&outbox.next_batch(&limits(0)).unwrap()), vec![4, 5]);

        outbox.append(warning());
        outbox.append(warning());
        outbox.skip_next();
        assert_eq!(seqs(&outbox.next_batch(&limits(0)).unwrap()), vec![7]);
        outbox.replay_from(6);
        assert_eq!(seqs(&outbox.next_batch(&limits(0)).unwrap()), vec![6, 7]);
    }
}
