//! The link outbox: the events and record notices the runner owes the control plane, numbered
//! with one seq per runner under its outbox epoch, and kept until the plane acknowledges them.
//!
//! The epoch, the last seq given out and the last seq acknowledged live in the one row of
//! `link_outbox_position`, so a purge that empties `link_outbox` never lets a seq repeat. Each
//! event's payload is the protobuf encoding of its `RunnerEvent` with `seq` unset, kept in the
//! row. The store's [`OutboxMode`](super::OutboxMode) does not apply here.

use std::time::Duration;

use mintswarm_domain::ids::JobId;
use mintswarm_proto::runner::v1::RunnerEvent;
use prost::Message;
use rusqlite::{Connection, Row, params};

use super::{StoreError, sql};

/// How long an acknowledged link event is kept before a purge removes it: 7 days.
pub const LINK_EVENT_RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where the link outbox stands, as `Hello` states it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPosition {
    /// The runner's outbox epoch, a hyphenated UUIDv7.
    pub outbox_epoch: String,
    /// The lowest seq not acknowledged: the last acknowledged seq plus one, so 1 on a fresh
    /// store and never 0.
    pub first_unacked_seq: u64,
    /// The last seq given out; 0 before the first event.
    pub last_seq: u64,
}

/// One stored link event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkEvent {
    /// The event's seq under the outbox epoch.
    pub seq: u64,
    /// The job the event belongs to; `None` for a runner-level event.
    pub job_id: Option<JobId>,
    /// The protobuf encoding of the `RunnerEvent` with `seq` unset.
    pub payload: Vec<u8>,
    /// When the event was appended, in unix milliseconds.
    pub appended_at: i64,
}

/// Store `epoch` as the outbox epoch, unless the store has one already.
pub(super) fn ensure_epoch(conn: &Connection, epoch: &str) -> Result<(), StoreError> {
    conn.execute(
        "INSERT OR IGNORE INTO link_outbox_position (id, outbox_epoch, last_seq, acked_seq) \
         VALUES (1, ?1, 0, 0)",
        [epoch],
    )
    .map_err(sql("cannot store the outbox epoch"))?;
    Ok(())
}

/// Append `event` with the next seq at `now_ms`, and return the seq. Call it inside a
/// transaction, so the seq and the row are written together.
pub(super) fn append(
    conn: &Connection,
    now_ms: i64,
    event: &RunnerEvent,
) -> Result<u64, StoreError> {
    let payload = RunnerEvent {
        seq: 0,
        ..event.clone()
    }
    .encode_to_vec();
    let seq: i64 = conn
        .query_row(
            "UPDATE link_outbox_position SET last_seq = last_seq + 1 WHERE id = 1 \
             RETURNING last_seq",
            [],
            |row| row.get(0),
        )
        .map_err(sql("cannot number a link event"))?;
    let job_id = (!event.job_id.is_empty()).then_some(event.job_id.as_str());
    conn.execute(
        "INSERT INTO link_outbox (seq, job_id, payload, appended_at) VALUES (?1, ?2, ?3, ?4)",
        params![seq, job_id, payload, now_ms],
    )
    .map_err(sql("cannot append a link event"))?;
    to_u64(seq, "link_outbox_position.last_seq")
}

/// The outbox epoch and position.
pub(super) fn position(conn: &Connection) -> Result<LinkPosition, StoreError> {
    let (outbox_epoch, last_seq, acked_seq) = read_position(conn)?;
    Ok(LinkPosition {
        outbox_epoch,
        first_unacked_seq: acked_seq + 1,
        last_seq,
    })
}

/// The events not acknowledged with a seq of at least `from_seq`, at most `limit`, in seq
/// order.
pub(super) fn unacked(
    conn: &Connection,
    from_seq: u64,
    limit: u32,
) -> Result<Vec<LinkEvent>, StoreError> {
    let context = "cannot read the unacknowledged link events";
    let mut statement = conn
        .prepare(
            "SELECT seq, job_id, payload, appended_at FROM link_outbox \
             WHERE acked_at IS NULL AND seq >= ?1 ORDER BY seq LIMIT ?2",
        )
        .map_err(sql(context))?;
    let rows = statement
        .query_map(params![to_i64(from_seq), limit], RawLinkEvent::from_row)
        .map_err(sql(context))?;
    let mut events = Vec::new();
    for raw in rows {
        events.push(raw.map_err(sql(context))?.into_event()?);
    }
    Ok(events)
}

/// Acknowledge every event up to and including `seq` at `now_ms`. A seq at or below the one
/// already acknowledged changes nothing, and one above the last seq given out is refused with
/// [`StoreError::LinkAckBeyondLast`]. Call it inside a transaction.
pub(super) fn ack(conn: &Connection, now_ms: i64, seq: u64) -> Result<(), StoreError> {
    let (_, last_seq, acked_seq) = read_position(conn)?;
    if seq <= acked_seq {
        return Ok(());
    }
    if seq > last_seq {
        return Err(StoreError::LinkAckBeyondLast { seq, last_seq });
    }
    conn.execute(
        "UPDATE link_outbox SET acked_at = ?1 WHERE seq > ?2 AND seq <= ?3",
        params![now_ms, to_i64(acked_seq), to_i64(seq)],
    )
    .map_err(sql("cannot acknowledge link events"))?;
    conn.execute(
        "UPDATE link_outbox_position SET acked_seq = ?1 WHERE id = 1",
        [to_i64(seq)],
    )
    .map_err(sql("cannot acknowledge link events"))?;
    Ok(())
}

/// Delete the acknowledged events whose acknowledgement is at least `retention` before
/// `now_ms`, and return how many were deleted.
pub(super) fn purge(
    conn: &Connection,
    now_ms: i64,
    retention: Duration,
) -> Result<usize, StoreError> {
    let retention_ms = i64::try_from(retention.as_millis()).unwrap_or(i64::MAX);
    conn.execute(
        "DELETE FROM link_outbox WHERE acked_at IS NOT NULL AND acked_at <= ?1",
        [now_ms.saturating_sub(retention_ms)],
    )
    .map_err(sql("cannot purge link events"))
}

/// The epoch, the last seq given out and the last seq acknowledged.
fn read_position(conn: &Connection) -> Result<(String, u64, u64), StoreError> {
    let (epoch, last_seq, acked_seq): (String, i64, i64) = conn
        .query_row(
            "SELECT outbox_epoch, last_seq, acked_seq FROM link_outbox_position WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(sql("cannot read the link outbox position"))?;
    Ok((
        epoch,
        to_u64(last_seq, "link_outbox_position.last_seq")?,
        to_u64(acked_seq, "link_outbox_position.acked_seq")?,
    ))
}

/// A stored integer as a seq; a negative one is refused as [`StoreError::Value`].
fn to_u64(value: i64, column: &'static str) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::Value {
        column,
        value: value.to_string(),
    })
}

/// A seq as SQLite stores it; one past `i64::MAX`, which no store reaches, saturates.
fn to_i64(seq: u64) -> i64 {
    i64::try_from(seq).unwrap_or(i64::MAX)
}

/// A `link_outbox` row as SQLite gives it.
struct RawLinkEvent {
    /// `seq`.
    seq: i64,
    /// `job_id`.
    job_id: Option<String>,
    /// `payload`.
    payload: Vec<u8>,
    /// `appended_at`.
    appended_at: i64,
}

impl RawLinkEvent {
    /// Read `seq, job_id, payload, appended_at` from `row`.
    fn from_row(row: &Row<'_>) -> rusqlite::Result<RawLinkEvent> {
        Ok(RawLinkEvent {
            seq: row.get(0)?,
            job_id: row.get(1)?,
            payload: row.get(2)?,
            appended_at: row.get(3)?,
        })
    }

    /// Convert the seq.
    fn into_event(self) -> Result<LinkEvent, StoreError> {
        Ok(LinkEvent {
            seq: to_u64(self.seq, "link_outbox.seq")?,
            job_id: self.job_id.map(JobId),
            payload: self.payload,
            appended_at: self.appended_at,
        })
    }
}
