//! The `Subscribe` stream (design 5.1, 5.6, 5.7, 5.8): its limits, the task that reads the log
//! for one stream, and [`Outbound`], the response body that carries the task's messages and its
//! terminal status.
//!
//! The task reads batches after the stream's position and sends them into a bounded channel, so
//! a slow client stops it reading and never slows ingest. Once caught up, it waits on the head
//! watch that ingest advances after each committed append.
//!
//! A stream opened with a session ([`StreamSession`]) checks it again with
//! [`SessionCheck::keep_alive`] at the interval [`recheck_after`] gives, with what it presented
//! when it opened, a proxy session's header value included, which writes its `last_seen`, and
//! ends with the check's status when the check refuses it or fails.
//!
//! A stream opened without a session by a service that holds a check, while no login provider
//! was served, holds the served watch instead ([`StreamAuth::Sessionless`]) and ends with
//! UNAUTHENTICATED as soon as one is served: at the head of each pass over the log, so a stream
//! catching up with room on its channel ends within one batch, in the wait once caught up, and
//! while a send waits on a client that is not reading.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use mintswarm_proto::watch::v1::{Mark, MarkKind, SubscribeResponse, subscribe_response};
use tokio::sync::{OwnedSemaphorePermit, mpsc, oneshot, watch};
use tokio::time::{Instant, Sleep};
use tonic::Status;
use tonic::codegen::tokio_stream::Stream;

use crate::auth_service::{Presented, SessionCheck};

use super::service::{event_cursor, gap_mark, later, unavailable};
use super::{Cursor, Filter, WatchLog};

/// The most `Subscribe` streams open at once; the next one fails with RESOURCE_EXHAUSTED
/// (watch.proto, `rpc Subscribe`).
pub const SUBSCRIBE_STREAMS_MAX: usize = 64;

/// How long a stream waits on a client that reads nothing before it ends with UNAVAILABLE
/// (watch.proto, `rpc Subscribe`).
pub const SUBSCRIBE_UNREAD_TIMEOUT: Duration = Duration::from_secs(600);

/// The heartbeat period of a request whose `heartbeat_seconds` is zero (watch.proto,
/// `SubscribeRequest.heartbeat_seconds`).
pub const HEARTBEAT_DEFAULT_SECONDS: u32 = 30;

/// The shortest heartbeat period; a lower `heartbeat_seconds` is raised to it (watch.proto,
/// `SubscribeRequest.heartbeat_seconds`).
pub const HEARTBEAT_MIN_SECONDS: u32 = 5;

/// The longest a stream opened with a session goes before it checks the session again, whether
/// its client is reading or not: a revoked or no longer admitted session's stream ends within it.
pub const SESSION_RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// The shortest interval between two checks of a stream's session.
const SESSION_RECHECK_FLOOR: Duration = Duration::from_millis(100);

/// The most events one read of the log returns.
const SUBSCRIBE_BATCH_SIZE: usize = 100;

/// How many messages wait between a stream's task and its response body.
pub(super) const SUBSCRIBE_CHANNEL_CAPACITY: usize = 16;

/// The idle period `seconds` asks for: the default for zero, and at least the minimum.
pub(super) fn heartbeat_period(seconds: u32) -> Duration {
    let seconds = if seconds == 0 {
        HEARTBEAT_DEFAULT_SECONDS
    } else {
        seconds.max(HEARTBEAT_MIN_SECONDS)
    };
    Duration::from_secs(u64::from(seconds))
}

/// How long a stream waits before it checks its session again: the earliest of `recheck_max`,
/// half the session's `idle_limit` (at least [`SESSION_RECHECK_FLOOR`]) and `until_expiry`, the
/// time left to the session's absolute expiry.
///
/// Every idle limit the settings accept is a whole number of seconds above zero, so the result
/// stays strictly below it, and the check's `last_seen` write keeps the session from idling out.
pub(super) fn recheck_after(
    recheck_max: Duration,
    idle_limit: Duration,
    until_expiry: Duration,
) -> Duration {
    recheck_max
        .min((idle_limit / 2).max(SESSION_RECHECK_FLOOR))
        .min(until_expiry)
}

/// The session a stream was opened with, which it checks again while it is open.
pub(super) struct StreamSession {
    /// The check the stream calls.
    pub(super) check: SessionCheck,
    /// What the opening request presented: the hash of the session's token, never the token,
    /// and any proxy header value, which every check compares again.
    pub(super) presented: Presented,
    /// The session's absolute expiry, as the opening check found it.
    pub(super) absolute_expiry: SystemTime,
    /// The session's idle limit, as the opening check found it.
    pub(super) idle_limit: Duration,
    /// The longest interval between two checks.
    pub(super) recheck_max: Duration,
}

impl StreamSession {
    /// The time to wait before the next check, measured from the check's clock.
    fn next_check(&self) -> Duration {
        let until_expiry = self
            .absolute_expiry
            .duration_since(self.check.now())
            .unwrap_or(Duration::ZERO);
        recheck_after(self.recheck_max, self.idle_limit, until_expiry)
    }

    /// Checks the session again and restarts `sleep` for the next check.
    async fn recheck(&mut self, sleep: Pin<&mut Sleep>) -> Result<(), End> {
        let caller = self
            .check
            .keep_alive(&self.presented)
            .await
            .map_err(End::Failed)?;
        self.absolute_expiry = caller.session.absolute_expiry;
        self.idle_limit = caller.session.idle_limit;
        sleep.reset(Instant::now() + self.next_check());
        Ok(())
    }
}

/// How a stream opened by a service that holds a session check is guarded while it is open.
pub(super) enum StreamAuth {
    /// It was opened with a session, which it checks again at its interval.
    Session(StreamSession),
    /// It was opened without a session while no login provider was served; this receiver of
    /// the served watch ends it once one is.
    Sessionless(watch::Receiver<bool>),
}

/// The status a sessionless stream ends with once a login provider is served.
fn session_needed() -> Status {
    Status::unauthenticated("the plane serves a login provider now, so the stream needs a session")
}

/// Waits until `served` says a login provider is served; never when there is no receiver or
/// its sender is gone.
async fn until_served(served: Option<&mut watch::Receiver<bool>>) {
    if let Some(served) = served
        && served.wait_for(|serves| *serves).await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

/// Where a stream starts.
#[derive(Debug, Clone, Copy)]
pub(super) enum Start {
    /// After this cursor.
    After(Cursor),
    /// At the head, with a `CAUGHT_UP` mark at once.
    Now,
    /// At the oldest stored event.
    Oldest,
}

/// What one stream reads and how: everything its task needs besides the channel ends.
pub(super) struct Subscription<S> {
    pub(super) store: Arc<S>,
    pub(super) filter: Filter,
    pub(super) start: Start,
    pub(super) include_payload: bool,
    /// The idle period after which a `HEARTBEAT` mark is sent.
    pub(super) period: Duration,
    /// The head watch, advanced by ingest after each committed append.
    pub(super) head: watch::Receiver<Option<Cursor>>,
    /// The session the stream was opened with, which it checks again, or the served watch of a
    /// stream opened without one; `None` when the service checks no session.
    pub(super) auth: Option<StreamAuth>,
}

/// Why a stream's task ended.
enum End {
    /// The client closed the stream.
    Closed,
    /// The stream ends with this status.
    Failed(Status),
}

/// Runs the stream `subscription` into `tx` until the client closes it or it fails; a failure's
/// status goes into `status` before `tx` is dropped. Dropping `permit` on return frees the slot.
pub(super) async fn run<S: WatchLog>(
    subscription: Subscription<S>,
    tx: mpsc::Sender<SubscribeResponse>,
    status: oneshot::Sender<Status>,
    permit: OwnedSemaphorePermit,
) {
    let Err(end) = serve(subscription, &tx).await;
    if let End::Failed(failure) = end {
        // The receiver is gone only when the client closed the stream.
        let _ = status.send(failure);
    }
    drop(tx);
    drop(permit);
}

/// A `MARK_KIND_CAUGHT_UP` or `MARK_KIND_HEARTBEAT` mark at `position`.
fn position_mark(kind: MarkKind, position: Option<Cursor>) -> SubscribeResponse {
    message(subscribe_response::Message::Mark(Mark {
        kind: kind.into(),
        cursor: position
            .map(|cursor| cursor.to_string())
            .unwrap_or_default(),
        ..Mark::default()
    }))
}

fn message(message: subscribe_response::Message) -> SubscribeResponse {
    SubscribeResponse {
        message: Some(message),
    }
}

/// Sends `message`, then restarts the idle timer `sleep`. A send that stays pending for
/// [`SUBSCRIBE_UNREAD_TIMEOUT`] fails the stream with UNAVAILABLE.
///
/// While the send waits on a client that is not reading, the stream's `session`, if any, is
/// still checked again whenever `recheck` fires: a refusal ends the stream, and otherwise the
/// send keeps waiting within the same unread timeout. A sessionless stream's `served` watch ends
/// it with UNAUTHENTICATED once a login provider is served, but only while the send is pending:
/// a send that completes on its first poll never looks at it.
async fn send(
    tx: &mpsc::Sender<SubscribeResponse>,
    sleep: Pin<&mut Sleep>,
    mut recheck: Pin<&mut Sleep>,
    mut session: Option<&mut StreamSession>,
    mut served: Option<&mut watch::Receiver<bool>>,
    period: Duration,
    message: SubscribeResponse,
) -> Result<(), End> {
    let sending = tokio::time::timeout(SUBSCRIBE_UNREAD_TIMEOUT, tx.send(message));
    tokio::pin!(sending);
    loop {
        tokio::select! {
            biased;
            sent = &mut sending => {
                return match sent {
                    Ok(Ok(())) => {
                        sleep.reset(Instant::now() + period);
                        Ok(())
                    }
                    Ok(Err(_)) => Err(End::Closed),
                    Err(_) => Err(End::Failed(Status::unavailable(format!(
                        "the client has not read from the stream for {} s",
                        SUBSCRIBE_UNREAD_TIMEOUT.as_secs()
                    )))),
                };
            }
            () = until_served(served.as_deref_mut()), if served.is_some() => {
                return Err(End::Failed(session_needed()));
            }
            () = &mut recheck, if session.is_some() => {
                if let Some(session) = session.as_deref_mut() {
                    session.recheck(recheck.as_mut()).await?;
                }
            }
        }
    }
}

/// The stream's loop: catch-up, marks, gaps, heartbeats and live events, until it ends.
async fn serve<S: WatchLog>(
    subscription: Subscription<S>,
    tx: &mpsc::Sender<SubscribeResponse>,
) -> Result<std::convert::Infallible, End> {
    let Subscription {
        store,
        filter,
        start,
        include_payload,
        period,
        mut head,
        auth,
    } = subscription;
    let (mut session, mut served) = match auth {
        Some(StreamAuth::Session(session)) => (Some(session), None),
        Some(StreamAuth::Sessionless(served)) => (None, Some(served)),
        None => (None, None),
    };
    let failed = |error| End::Failed(unavailable(error));

    let sleep = tokio::time::sleep(period);
    tokio::pin!(sleep);
    // Never polled without a session.
    let recheck = tokio::time::sleep(session.as_ref().map_or(period, StreamSession::next_check));
    tokio::pin!(recheck);
    let mut caught_up = false;
    // `None` with `Oldest`, after a gap on an empty store, and with `Now` on an empty store.
    // Such a stream has handed the client no cursor, so the next read starts at the oldest
    // stored event and reports no gap. Events pruned before that read are not reported, which
    // is intended: the client holds no cursor that they would follow.
    let mut position = match start {
        Start::After(cursor) => Some(cursor),
        Start::Oldest => None,
        Start::Now => {
            head.borrow_and_update();
            let now = store.head().await.map_err(failed)?;
            send(
                tx,
                sleep.as_mut(),
                recheck.as_mut(),
                session.as_mut(),
                served.as_mut(),
                period,
                position_mark(MarkKind::CaughtUp, now),
            )
            .await?;
            caught_up = true;
            now
        }
    };

    loop {
        // A stream busy catching up is checked here, between batches: its session when its
        // recheck is due, and a sessionless stream's served watch, whose last value counts even
        // once its sender is gone. A full batch comes back here, so a sessionless stream whose
        // sends find room on its channel ends within one batch of a login provider being served.
        if let Some(session) = session.as_mut()
            && recheck.is_elapsed()
        {
            session.recheck(recheck.as_mut()).await?;
        }
        if served.as_ref().is_some_and(|served| *served.borrow()) {
            return Err(End::Failed(session_needed()));
        }
        // Marked seen before the head and the batch are read, so an append that lands after
        // these reads wakes the wait below.
        head.borrow_and_update();
        let newest = store.head().await.map_err(failed)?;
        let page = store
            .read_after(position, &filter, SUBSCRIBE_BATCH_SIZE, include_payload)
            .await
            .map_err(failed)?;

        let gapped = page.gap.is_some();
        if let Some(gap) = page.gap {
            let mark = subscribe_response::Message::Mark(gap_mark(gap));
            send(
                tx,
                sleep.as_mut(),
                recheck.as_mut(),
                session.as_mut(),
                served.as_mut(),
                period,
                message(mark),
            )
            .await?;
        }
        let full = page.events.len() >= SUBSCRIBE_BATCH_SIZE;
        let last = page
            .events
            .last()
            .map(event_cursor)
            .transpose()
            .map_err(End::Failed)?;
        for event in page.events {
            let event = subscribe_response::Message::Event(event);
            send(
                tx,
                sleep.as_mut(),
                recheck.as_mut(),
                session.as_mut(),
                served.as_mut(),
                period,
                message(event),
            )
            .await?;
        }
        if full {
            position = last;
            continue;
        }
        // As `ListWatchEvents` does: past the head read before the batch, so filtered-out
        // events are not read again and their pruning reads as no gap.
        position = match later(last, newest) {
            Some(cursor) => Some(cursor),
            None if gapped => None,
            None => position,
        };
        if !caught_up {
            let mark = position_mark(MarkKind::CaughtUp, position);
            send(
                tx,
                sleep.as_mut(),
                recheck.as_mut(),
                session.as_mut(),
                served.as_mut(),
                period,
                mark,
            )
            .await?;
            caught_up = true;
        }

        loop {
            tokio::select! {
                biased;
                () = tx.closed() => return Err(End::Closed),
                () = until_served(served.as_mut()), if served.is_some() => {
                    return Err(End::Failed(session_needed()));
                }
                changed = head.changed() => match changed {
                    Ok(()) => break,
                    Err(_) => {
                        return Err(End::Failed(Status::unavailable(
                            "the server is shutting down",
                        )));
                    }
                },
                () = &mut sleep => {
                    let mark = position_mark(MarkKind::Heartbeat, position);
                    send(
                        tx,
                        sleep.as_mut(),
                        recheck.as_mut(),
                        session.as_mut(),
                        served.as_mut(),
                        period,
                        mark,
                    )
                    .await?;
                }
                () = &mut recheck, if session.is_some() => {
                    if let Some(session) = session.as_mut() {
                        session.recheck(recheck.as_mut()).await?;
                    }
                }
            }
        }
    }
}

/// A `Subscribe` response body: the task's messages, with its terminal status put first.
pub(super) struct Outbound {
    messages: mpsc::Receiver<SubscribeResponse>,
    /// `None` once the status was taken or its sender dropped.
    status: Option<oneshot::Receiver<Status>>,
    ended: bool,
}

impl Outbound {
    pub(super) fn new(
        messages: mpsc::Receiver<SubscribeResponse>,
        status: oneshot::Receiver<Status>,
    ) -> Self {
        Self {
            messages,
            status: Some(status),
            ended: false,
        }
    }

    /// The task's terminal status, once it has sent one.
    fn poll_status(&mut self, cx: &mut Context<'_>) -> Option<Status> {
        let status = self.status.as_mut()?;
        match Pin::new(status).poll(cx) {
            Poll::Ready(Ok(status)) => {
                self.status = None;
                Some(status)
            }
            Poll::Ready(Err(_)) => {
                self.status = None;
                None
            }
            Poll::Pending => None,
        }
    }
}

impl Stream for Outbound {
    type Item = Result<SubscribeResponse, Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.ended {
            return Poll::Ready(None);
        }
        if let Some(status) = this.poll_status(cx) {
            this.ended = true;
            return Poll::Ready(Some(Err(status)));
        }
        match this.messages.poll_recv(cx) {
            Poll::Ready(Some(message)) => Poll::Ready(Some(Ok(message))),
            // The task sends its status before it drops its sender, so a status sent after
            // the first check is there now.
            Poll::Ready(None) => {
                this.ended = true;
                Poll::Ready(this.poll_status(cx).map(Err))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod served_test;

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: Duration = Duration::from_secs(30);
    const FAR: Duration = Duration::from_secs(86_400);

    #[test]
    fn recheck_after_stays_strictly_below_the_idle_limit() {
        for seconds in [1, 2, 60] {
            let idle_limit = Duration::from_secs(seconds);
            assert!(recheck_after(MAX, idle_limit, FAR) < idle_limit);
        }
        assert_eq!(
            recheck_after(MAX, Duration::from_secs(1), FAR),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn recheck_after_is_capped_by_the_maximum_and_the_expiry() {
        let idle_limit = Duration::from_secs(3600);
        assert_eq!(recheck_after(MAX, idle_limit, FAR), MAX);
        let soon = Duration::from_secs(3);
        assert_eq!(recheck_after(MAX, idle_limit, soon), soon);
        assert_eq!(
            recheck_after(MAX, idle_limit, Duration::ZERO),
            Duration::ZERO
        );
    }

    #[test]
    fn recheck_after_has_a_floor_for_half_the_idle_limit() {
        assert_eq!(
            recheck_after(MAX, Duration::from_millis(50), FAR),
            SESSION_RECHECK_FLOOR
        );
    }
}
