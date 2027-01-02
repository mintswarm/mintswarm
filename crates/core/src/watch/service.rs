//! [`WatchService`], the RPCs of `mintswarm.watch.v1.WatchService` over a [`WatchLog`], the
//! limits they apply, [`serve_grpc`], which serves it on a listener, [`follow_head`], which keeps
//! the head watch up with appends other instances make, and [`prune_periodically`], the task
//! that keeps the log within its [`Retention`] (design 5.6, 5.7, B20, A23).

use std::convert::Infallible;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::watch_service_server::WatchServiceServer;
use mintswarm_proto::watch::v1::{
    self, GapReason, GetServerInfoRequest, GetServerInfoResponse, GetWatchEventRequest,
    GetWatchEventResponse, ListWatchEventsRequest, ListWatchEventsResponse, Mark, MarkKind,
    StartAt, SubscribeRequest, SubscribeResponse, WatchEvent, WatchFilter, subscribe_request,
};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;
use tonic::metadata::MetadataMap;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status};
use uuid::Uuid;

use super::subscribe::{
    self, Outbound, SUBSCRIBE_CHANNEL_CAPACITY, SUBSCRIBE_STREAMS_MAX, Start, StreamAuth,
    StreamSession, Subscription, heartbeat_period,
};
use super::{
    AVAILABILITY_ITEM_CHANGED_KIND, Cursor, DIRECTIVE_PENDING_KIND, Filter, Gap, ITEM_CHANGED_KIND,
    JOB_CHANGED_KIND, LINK_CHANGED_KIND, MERGE_REFUSED_KIND, PULL_CHANGED_KIND, ROLE_CHANGED_KIND,
    Retention, StoreFailure, WEBHOOK_KIND, WatchLog, is_v7, parse_hyphenated,
};
use crate::auth_service::{Caller, SessionCheck};

/// The most events one `ListWatchEvents` page returns; a larger `limit` is capped to it
/// (watch.proto, `ListWatchEventsRequest.limit`).
pub const LIST_LIMIT_MAX: u32 = 500;

/// The page size of a `ListWatchEvents` request whose `limit` is zero (watch.proto,
/// `ListWatchEventsRequest.limit`).
pub const LIST_LIMIT_DEFAULT: u32 = 100;

/// How often [`prune_periodically`] prunes, after its first prune at start (design A23).
pub const PRUNE_INTERVAL: Duration = Duration::from_secs(600);

/// The HTTP/2 keepalive of [`serve_grpc`]: a ping after this long idle, and a connection whose
/// ping is not answered within it again is closed.
pub const GRPC_KEEPALIVE: Duration = Duration::from_secs(20);

/// The protocol's minor version within `v1`, raised by each minor change: an RPC, kind,
/// field, enum value, attribute, party role or mark kind added, or a new meaning given to an
/// absent message or value (watch.proto, the minor-version rule).
pub const PROTOCOL_MINOR: u32 = 8;

/// The kinds the plane produces: `GetServerInfo` reports them, and the watch feed carries them.
/// An `availability.link_changed` event reaches only its own identity's sessions;
/// `availability.role_changed` and `availability.item_changed` reach every session, as the
/// `github.webhook` events of the same repositories and items do.
const PRODUCED_KINDS: &[&str] = &[
    WEBHOOK_KIND,
    MERGE_REFUSED_KIND,
    ITEM_CHANGED_KIND,
    PULL_CHANGED_KIND,
    DIRECTIVE_PENDING_KIND,
    JOB_CHANGED_KIND,
    LINK_CHANGED_KIND,
    ROLE_CHANGED_KIND,
    AVAILABILITY_ITEM_CHANGED_KIND,
];

/// The watch service's RPCs, `Subscribe`, `ListWatchEvents`, `GetWatchEvent` and
/// `GetServerInfo`, over the store `S` with the retention bounds it reports. At most
/// [`SUBSCRIBE_STREAMS_MAX`] `Subscribe` streams are open at once.
///
/// With [`WatchService::with_sessions`], every RPC calls the session check first while at least
/// one login provider is served at the time of the call, and each `Subscribe` stream opened with
/// a session checks it again while it is open. A `Subscribe` stream opened without one, while no
/// provider was served, ends with UNAUTHENTICATED once one is first served. `Subscribe`,
/// `ListWatchEvents` and `GetWatchEvent` read with the session's identity as the filter's viewer
/// ([`Filter::with_viewer`]), so an `availability.link_changed` event reaches only its own
/// identity, and without sessions none does.
#[derive(Debug)]
pub struct WatchService<S> {
    store: Arc<S>,
    retention: Retention,
    head: watch::Receiver<Option<Cursor>>,
    streams: Arc<Semaphore>,
    /// The session check and the longest interval between two checks of an open stream.
    sessions: Option<(SessionCheck, Duration)>,
}

impl<S> WatchService<S> {
    /// The service over `store`, reporting `retention`, with `head` the cursor of the newest
    /// stored event.
    ///
    /// - Ingest advances `head` after each committed append; a caught-up `Subscribe` stream
    ///   reads the log again on each change.
    /// - Dropping `head`'s sender ends every idle stream at once with UNAVAILABLE.
    /// - A stream stalled on a client that reads nothing ends within
    ///   [`SUBSCRIBE_UNREAD_TIMEOUT`](super::SUBSCRIBE_UNREAD_TIMEOUT), also with UNAVAILABLE.
    pub fn new(store: Arc<S>, retention: Retention, head: watch::Receiver<Option<Cursor>>) -> Self {
        Self {
            store,
            retention,
            head,
            streams: Arc::new(Semaphore::new(SUBSCRIBE_STREAMS_MAX)),
            sessions: None,
        }
    }

    /// The service requiring a session through `check` on every RPC called while at least one
    /// login provider is served ([`SessionCheck::serves_providers`]) at the time of the call. A
    /// refused session is `UNAUTHENTICATED`, before the request is read. A `Subscribe` stream
    /// opened with a session checks it again at most every `recheck_max`, sooner as
    /// [`SESSION_RECHECK_INTERVAL`](super::SESSION_RECHECK_INTERVAL) describes, and ends with
    /// the check's status when the check refuses it or fails. A stream opened without one ends
    /// with `UNAUTHENTICATED` once a login provider is first served.
    #[must_use]
    pub fn with_sessions(mut self, check: SessionCheck, recheck_max: Duration) -> Self {
        self.sessions = Some((check, recheck_max));
        self
    }

    /// Checks the session of a request with `metadata`, when the service requires one now: its
    /// caller, `None` when the service holds no check or no login provider is served.
    async fn authenticate(&self, metadata: &MetadataMap) -> Result<Option<Caller>, Status> {
        match &self.sessions {
            Some((check, _)) if check.serves_providers() => {
                Ok(Some(check.authenticate(metadata).await?))
            }
            _ => Ok(None),
        }
    }

    /// How a `Subscribe` stream with `metadata` is guarded while it is open, and its caller:
    /// its session, checked now, while a login provider is served, and otherwise the served
    /// watch with no caller; neither when the service holds no check.
    async fn stream_auth(
        &self,
        metadata: &MetadataMap,
    ) -> Result<(Option<StreamAuth>, Option<Caller>), Status> {
        let Some((check, recheck_max)) = &self.sessions else {
            return Ok((None, None));
        };
        // Taken before the test, so a swap between the two still ends the stream.
        let served = check.served_changes();
        if !check.serves_providers() {
            return Ok((Some(StreamAuth::Sessionless(served)), None));
        }
        let presented = check.presented(metadata)?;
        let caller = check.keep_alive(&presented).await?;
        let session = StreamSession {
            check: check.clone(),
            presented,
            absolute_expiry: caller.session.absolute_expiry,
            idle_limit: caller.session.idle_limit,
            recheck_max: *recheck_max,
        };
        Ok((Some(StreamAuth::Session(session)), Some(caller)))
    }
}

/// A store failure as the client sees it: the database is unreachable, so it retries.
pub(super) fn unavailable(error: impl std::error::Error) -> Status {
    Status::unavailable(format!("the watch store failed: {error}"))
}

/// The cursor of an event the store returned.
pub(super) fn event_cursor(event: &WatchEvent) -> Result<Cursor, Status> {
    Cursor::parse(&event.cursor)
        .map_err(|error| Status::internal(format!("the store returned a bad cursor: {error}")))
}

/// The later of `a` and `b` by id; either may be absent.
pub(super) fn later(a: Option<Cursor>, b: Option<Cursor>) -> Option<Cursor> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if b.id() > a.id() { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// Moves `head` to `cursor` when that is later, so the head only ever moves forward.
pub(super) fn advance(head: &watch::Sender<Option<Cursor>>, cursor: Option<Cursor>) {
    head.send_if_modified(|current| {
        let next = later(*current, cursor);
        let moved = next != *current;
        *current = next;
        moved
    });
}

/// The page's `GAP` mark for `gap`.
pub(super) fn gap_mark(gap: Gap) -> Mark {
    let (reason, pruned_before) = match gap {
        Gap::StoreChanged => (GapReason::StoreChanged, None),
        Gap::Expired { pruned_before } => {
            (GapReason::CursorExpired, pruned_before.map(Timestamp::from))
        }
    };
    Mark {
        kind: MarkKind::Gap.into(),
        cursor: String::new(),
        gap_reason: reason.into(),
        pruned_before,
    }
}

/// The filter a request reads with: the watch feed for an absent `filter`, and a present one
/// validated as the client sent it, seen by `caller`'s identity when there is a caller.
fn requested_filter(
    filter: Option<WatchFilter>,
    caller: Option<&Caller>,
) -> Result<Filter, Status> {
    let filter = match filter {
        None => Filter::feed(PRODUCED_KINDS),
        Some(filter) => Filter::new(filter)?,
    };
    Ok(viewed(filter, caller))
}

/// `filter` seen by `caller`'s identity, or unchanged, with no viewer, without a caller.
fn viewed(filter: Filter, caller: Option<&Caller>) -> Filter {
    match caller {
        Some(caller) => filter.with_viewer(&caller.identity.id),
        None => filter,
    }
}

/// The event id a `GetWatchEvent` request names: a hyphenated UUIDv7 in either case.
fn requested_id(id: &str) -> Result<Uuid, Status> {
    parse_hyphenated(id)
        .ok()
        .filter(is_v7)
        .ok_or_else(|| Status::invalid_argument("invalid id: an event's id is a hyphenated UUIDv7"))
}

/// The page size `limit` asks for: the default for zero, and at most [`LIST_LIMIT_MAX`].
fn page_size(limit: u32) -> usize {
    let limit = if limit == 0 {
        LIST_LIMIT_DEFAULT
    } else {
        limit.min(LIST_LIMIT_MAX)
    };
    usize::try_from(limit).unwrap_or(usize::MAX)
}

#[tonic::async_trait]
impl<S: WatchLog + 'static> v1::watch_service_server::WatchService for WatchService<S> {
    async fn get_server_info(
        &self,
        request: Request<GetServerInfoRequest>,
    ) -> Result<Response<GetServerInfoResponse>, Status> {
        self.authenticate(request.metadata()).await?;
        let oldest = self.store.oldest().await.map_err(unavailable)?;
        let oldest = oldest.map(|cursor| cursor.to_string()).unwrap_or_default();
        Ok(Response::new(GetServerInfoResponse {
            store_epoch: self.store.epoch().to_string(),
            kinds: PRODUCED_KINDS.iter().map(|k| (*k).to_owned()).collect(),
            retention: Some(self.retention.to_proto(oldest)),
            protocol_minor: PROTOCOL_MINOR,
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
        }))
    }

    type SubscribeStream = tonic::codegen::BoxStream<SubscribeResponse>;

    async fn subscribe(
        &self,
        request: Request<SubscribeRequest>,
    ) -> Result<Response<Self::SubscribeStream>, Status> {
        // Before the filter is read or a slot taken, so callers without a session use none.
        let (auth, caller) = self.stream_auth(request.metadata()).await?;
        let request = request.into_inner();
        let filter = requested_filter(request.filter, caller.as_ref())?;
        // An empty `after` and an unknown `start_at` read as unset, which is `START_AT_NOW`.
        let start = match request.start {
            Some(subscribe_request::Start::After(after)) if !after.is_empty() => {
                Start::After(Cursor::parse(&after)?)
            }
            Some(subscribe_request::Start::StartAt(value))
                if StartAt::try_from(value) == Ok(StartAt::Oldest) =>
            {
                Start::Oldest
            }
            _ => Start::Now,
        };
        let period = heartbeat_period(request.heartbeat_seconds);
        let permit = Arc::clone(&self.streams).try_acquire_owned().map_err(|_| {
            Status::resource_exhausted(format!(
                "the server already has {SUBSCRIBE_STREAMS_MAX} open streams"
            ))
        })?;

        let (tx, messages) = mpsc::channel(SUBSCRIBE_CHANNEL_CAPACITY);
        let (status_tx, status) = oneshot::channel();
        let subscription = Subscription {
            store: Arc::clone(&self.store),
            filter,
            start,
            include_payload: request.include_payload,
            period,
            head: self.head.clone(),
            auth,
        };
        tokio::spawn(subscribe::run(subscription, tx, status_tx, permit));
        Ok(Response::new(Box::pin(Outbound::new(messages, status))))
    }

    async fn list_watch_events(
        &self,
        request: Request<ListWatchEventsRequest>,
    ) -> Result<Response<ListWatchEventsResponse>, Status> {
        let caller = self.authenticate(request.metadata()).await?;
        let request = request.into_inner();
        let filter = requested_filter(request.filter, caller.as_ref())?;
        let after = if request.after.is_empty() {
            None
        } else {
            Some(Cursor::parse(&request.after)?)
        };
        let limit = page_size(request.limit);

        // The head is read before the page, so an event appended between the two reads is
        // either on the page or after `next_cursor`, never skipped.
        let head = self.store.head().await.map_err(unavailable)?;
        let page = self
            .store
            .read_after(after, &filter, limit, request.include_payload)
            .await
            .map_err(unavailable)?;

        let last = page.events.last().map(event_cursor).transpose()?;
        let next = if page.events.len() >= limit {
            last
        } else {
            later(last, head)
        };
        // With no event and no head, the next page starts where this one did: after the same
        // cursor, or, past a gap, from the oldest event, so the gap is not reported again.
        let next_cursor = match next {
            Some(cursor) => cursor.to_string(),
            None if page.gap.is_some() => String::new(),
            None => request.after,
        };
        let head_cursor = later(head, last)
            .map(|cursor| cursor.to_string())
            .unwrap_or_default();

        Ok(Response::new(ListWatchEventsResponse {
            events: page.events,
            next_cursor,
            head_cursor,
            gap: page.gap.map(gap_mark),
        }))
    }

    async fn get_watch_event(
        &self,
        request: Request<GetWatchEventRequest>,
    ) -> Result<Response<GetWatchEventResponse>, Status> {
        let caller = self.authenticate(request.metadata()).await?;
        let id = requested_id(&request.into_inner().id)?;
        let page = self
            .store
            .read_after(
                Some(Cursor::before(self.store.epoch(), id)),
                &viewed(Filter::feed(PRODUCED_KINDS), caller.as_ref()),
                1,
                false,
            )
            .await
            .map_err(unavailable)?;
        // The read gives the first event of the feed from `id` on, which is another one when
        // `id` is pruned, was never stored, is not in the feed or is hidden from the caller.
        let event = page
            .events
            .into_iter()
            .find(|event| Uuid::try_parse(&event.id).is_ok_and(|stored| stored == id))
            .ok_or_else(|| {
                Status::not_found(format!(
                    "the watch feed holds no event {id}: it may have been pruned"
                ))
            })?;
        Ok(Response::new(GetWatchEventResponse { event: Some(event) }))
    }
}

/// Serves `service` as gRPC over h2c on `listener`, with an HTTP/2 keepalive of
/// [`GRPC_KEEPALIVE`], until `shutdown` resolves, and then until the open calls have ended.
pub async fn serve_grpc<S: WatchLog + 'static>(
    listener: TcpListener,
    service: WatchService<S>,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<(), tonic::transport::Error> {
    Server::builder()
        .http2_keepalive_interval(Some(GRPC_KEEPALIVE))
        .http2_keepalive_timeout(Some(GRPC_KEEPALIVE))
        .add_service(WatchServiceServer::new(service))
        .serve_with_incoming_shutdown(TcpIncoming::from(listener), shutdown)
        .await
}

/// Reads `store`'s head every `interval`, at once first, and moves `head` forward to it, so
/// appends made by other instances wake this instance's streams.
///
/// It calls `report(Some(error))` when reads start failing and `report(None)` when they recover,
/// not on every tick. It returns only with an error classed [`StoreFailure::Recreated`].
pub async fn follow_head<S: WatchLog>(
    store: Arc<S>,
    head: Arc<watch::Sender<Option<Cursor>>>,
    interval: Duration,
    mut report: impl FnMut(Option<&S::Error>),
) -> Result<Infallible, S::Error> {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut failing = false;
    loop {
        ticks.tick().await;
        match store.head().await {
            Ok(cursor) => {
                if failing {
                    failing = false;
                    report(None);
                }
                advance(&head, cursor);
            }
            Err(error) if S::failure(&error) == StoreFailure::Recreated => return Err(error),
            Err(error) => {
                if !failing {
                    failing = true;
                    report(Some(&error));
                }
            }
        }
    }
}

/// Prunes `store` to `retention` at once and then every [`PRUNE_INTERVAL`]; never returns.
///
/// The caller spawns it. A failed prune is passed to `report` and retried at the next tick.
pub async fn prune_periodically<S: WatchLog>(
    store: Arc<S>,
    retention: Retention,
    mut report: impl FnMut(&S::Error),
) {
    let mut interval = tokio::time::interval(PRUNE_INTERVAL);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match store.prune(&retention, SystemTime::now()).await {
            Ok(pruned) => tracing::debug!(removed = pruned.removed, "pruned the watch log"),
            Err(error) => report(&error),
        }
    }
}
