//! `WatchService` over `MemoryWatchLog` through an in-process gRPC transport, its `Subscribe`
//! streams and the pruning task under paused tokio time, and the `plane.merge_refused` plane
//! event with its appender.

#![cfg(test)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use hyper_util::rt::TokioIo;
use mintswarm_core::keeper::checks::Reason;
use mintswarm_core::keeper::merge::Refusal;
use mintswarm_core::watch::{
    AVAILABILITY_ITEM_CHANGED_KIND, AppendOutcome, Cursor, DIRECTIVE_PENDING_KIND, Filter,
    HEARTBEAT_DEFAULT_SECONDS, HEARTBEAT_MIN_SECONDS, ITEM_CHANGED_KIND, JOB_CHANGED_KIND,
    LINK_CHANGED_KIND, LIST_LIMIT_DEFAULT, LIST_LIMIT_MAX, MERGE_REFUSED_KIND, MemoryWatchLog,
    PROTOCOL_MINOR, PRUNE_INTERVAL, PULL_CHANGED_KIND, Page, Pruned, ROLE_CHANGED_KIND, Retention,
    SUBSCRIBE_STREAMS_MAX,
    SUBSCRIBE_UNREAD_TIMEOUT, WEBHOOK_KIND, WatchError, WatchLog, WatchService, appender,
    link_changed, merge_refused, prune_periodically, serve_grpc, untrusted,
};
use mintswarm_domain::ids::{IdentityId, IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::watch_event::Body;
use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
use mintswarm_proto::watch::v1::watch_service_server::WatchServiceServer;
use mintswarm_proto::watch::v1::{
    ActorClass, ActorType, Forwarding, GapReason, GetServerInfoRequest, GetWatchEventRequest,
    GitHubWebhook, ItemKind, ListWatchEventsRequest, ListWatchEventsResponse, Mark, MarkKind,
    StartAt, SubscribeRequest, SubscribeResponse, Verdict, WatchEvent, WatchFilter,
    subscribe_request, subscribe_response,
};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, timeout};
use tonic::codegen::tokio_stream;
use tonic::transport::{Channel, Endpoint, Server, Uri};
use tonic::{Code, Streaming};
use uuid::Uuid;

/// Serves `service` over an in-memory duplex pipe and returns a client connected to it.
async fn client<S: WatchLog + 'static>(service: WatchService<S>) -> WatchServiceClient<Channel> {
    let (client_io, server_io) = tokio::io::duplex(1 << 16);
    tokio::spawn(
        Server::builder()
            .add_service(WatchServiceServer::new(service))
            .serve_with_incoming(tokio_stream::once(Ok::<_, std::io::Error>(server_io))),
    );
    let mut client_io = Some(client_io);
    let channel = Endpoint::from_static("http://in-process")
        .connect_with_connector(tower::service_fn(move |_: Uri| {
            let io = client_io.take();
            async move {
                io.map(TokioIo::new)
                    .ok_or_else(|| std::io::Error::other("the pipe is already connected"))
            }
        }))
        .await
        .expect("connect");
    WatchServiceClient::new(channel)
}

/// A head watch that never changes, for tests that do not subscribe. Its sender is dropped,
/// which a `Subscribe` stream reads as shutdown.
fn no_head() -> watch::Receiver<Option<Cursor>> {
    watch::channel(None).1
}

/// Retention that keeps every event the tests append.
fn retention() -> Retention {
    Retention::new(Duration::from_secs(7 * 24 * 3600), 10_000).expect("valid retention")
}

/// A `github.webhook` event.
fn webhook() -> WatchEvent {
    WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        summary: WEBHOOK_KIND.to_owned(),
        ..WatchEvent::default()
    }
}

/// An event of the made-up kind `plane.job`, which [`webhooks`] excludes.
fn plane_event() -> WatchEvent {
    WatchEvent {
        kind: "plane.job".to_owned(),
        ..WatchEvent::default()
    }
}

/// A filter of `github.webhook` events only.
fn webhooks() -> WatchFilter {
    WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    }
}

/// Appends `event` at the wall-clock now and returns its id.
async fn append<S: WatchLog>(store: &S, event: WatchEvent) -> Uuid {
    match store
        .append(event, Vec::new(), None, SystemTime::now())
        .await
        .expect("append")
    {
        AppendOutcome::Appended(id) => id,
        AppendOutcome::Duplicate => panic!("an append without a delivery is a duplicate"),
    }
}

/// Appends `count` webhook events and returns their ids.
async fn append_webhooks<S: WatchLog>(store: &S, count: usize) -> Vec<Uuid> {
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        ids.push(append(store, webhook()).await);
    }
    ids
}

/// The cursor of `id` in `store`, as a string.
fn cursor<S: WatchLog>(store: &S, id: Uuid) -> String {
    Cursor::new(store.epoch(), id)
        .expect("a valid cursor")
        .to_string()
}

/// The ids of a page's events.
fn ids(response: &ListWatchEventsResponse) -> Vec<Uuid> {
    response
        .events
        .iter()
        .map(|event| Uuid::parse_str(&event.id).expect("a UUID id"))
        .collect()
}

/// A `ListWatchEvents` request for webhooks after `after`, with `limit`.
fn list(after: &str, limit: u32) -> ListWatchEventsRequest {
    ListWatchEventsRequest {
        filter: Some(webhooks()),
        after: after.to_owned(),
        limit,
        include_payload: false,
    }
}

/// Lists one page, panicking on an error.
async fn list_ok(
    client: &mut WatchServiceClient<Channel>,
    request: ListWatchEventsRequest,
) -> ListWatchEventsResponse {
    client
        .list_watch_events(request)
        .await
        .expect("list_watch_events")
        .into_inner()
}

/// Appends `event` to `store`, then advances `head` to the store's head, as ingest does.
async fn append_and_wake<S: WatchLog>(
    store: &S,
    head: &watch::Sender<Option<Cursor>>,
    event: WatchEvent,
) -> Uuid {
    let id = append(store, event).await;
    head.send_replace(store.head().await.expect("head"));
    id
}

/// A `github.webhook` event with a `GitHubWebhook` body, and `payload` its raw body.
async fn append_payload_webhook<S: WatchLog>(store: &S, payload: Vec<u8>) -> Uuid {
    let event = WatchEvent {
        body: Some(Body::GithubWebhook(GitHubWebhook {
            event: "issues".to_owned(),
            ..GitHubWebhook::default()
        })),
        ..webhook()
    };
    match store
        .append(event, payload, None, SystemTime::now())
        .await
        .expect("append")
    {
        AppendOutcome::Appended(id) => id,
        AppendOutcome::Duplicate => panic!("an append without a delivery is a duplicate"),
    }
}

/// Serves `store` with a head watch at its current head; returns the client and the watch's
/// sender, which the test keeps alive while it subscribes.
async fn subscribed<S: WatchLog + 'static>(
    store: &Arc<S>,
) -> (WatchServiceClient<Channel>, watch::Sender<Option<Cursor>>) {
    let (head_tx, head) = watch::channel(store.head().await.expect("head"));
    let client = client(WatchService::new(Arc::clone(store), retention(), head)).await;
    (client, head_tx)
}

/// A `Subscribe` request for webhooks starting at `start`.
fn subscribe_request(start: subscribe_request::Start) -> SubscribeRequest {
    SubscribeRequest {
        filter: Some(webhooks()),
        start: Some(start),
        heartbeat_seconds: 0,
        include_payload: false,
    }
}

/// A `Subscribe` request for webhooks after `cursor`.
fn after(cursor: &str) -> SubscribeRequest {
    subscribe_request(subscribe_request::Start::After(cursor.to_owned()))
}

/// A `Subscribe` request for webhooks starting at `at`.
fn starting(at: StartAt) -> SubscribeRequest {
    subscribe_request(subscribe_request::Start::StartAt(at.into()))
}

/// Opens a stream, panicking on an error.
async fn subscribe_ok(
    client: &mut WatchServiceClient<Channel>,
    request: SubscribeRequest,
) -> Streaming<SubscribeResponse> {
    client
        .subscribe(request)
        .await
        .expect("subscribe")
        .into_inner()
}

/// The stream's next message, panicking on an error or the end of the stream.
async fn next(stream: &mut Streaming<SubscribeResponse>) -> subscribe_response::Message {
    stream
        .message()
        .await
        .expect("a message, not an error")
        .expect("the stream is open")
        .message
        .expect("an event or a mark")
}

/// The event of `message`, panicking on a mark.
fn event(message: subscribe_response::Message) -> WatchEvent {
    match message {
        subscribe_response::Message::Event(event) => event,
        subscribe_response::Message::Mark(mark) => panic!("an event, not the mark {mark:?}"),
    }
}

/// The id of the event `message`.
fn event_id(message: subscribe_response::Message) -> Uuid {
    Uuid::parse_str(&event(message).id).expect("a UUID id")
}

/// The mark of `message`, panicking on an event.
fn mark(message: subscribe_response::Message) -> Mark {
    match message {
        subscribe_response::Message::Mark(mark) => mark,
        subscribe_response::Message::Event(event) => panic!("a mark, not the event {event:?}"),
    }
}

/// The mark of `message`, which must be of `kind`.
fn mark_of(kind: MarkKind, message: subscribe_response::Message) -> Mark {
    let mark = mark(message);
    assert_eq!(mark.kind(), kind, "{mark:?}");
    mark
}

/// The status a stream ends with, after its remaining events; returns the status and how many
/// events came first.
async fn drain_to_status(stream: &mut Streaming<SubscribeResponse>) -> (tonic::Status, usize) {
    let mut events = 0;
    loop {
        match stream.message().await {
            Ok(Some(_)) => events += 1,
            Ok(None) => panic!("the stream ended without a status"),
            Err(status) => return (status, events),
        }
    }
}

/// The head cursor of `store`, as a string.
async fn head_cursor<S: WatchLog>(store: &S) -> String {
    store
        .head()
        .await
        .expect("head")
        .map(|cursor| cursor.to_string())
        .unwrap_or_default()
}

/// A [`MemoryWatchLog`] with three hooks: an event that `read_after` appends once before it
/// reads; an event that `read_after` appends once after it reads, advancing a head watch as
/// ingest does; and a channel on which `prune` reports when it ran and what it removed.
struct Hooked {
    inner: MemoryWatchLog,
    append_on_read: Mutex<Option<WatchEvent>>,
    wake_after_read: Mutex<Option<(WatchEvent, watch::Sender<Option<Cursor>>)>>,
    prunes: Option<mpsc::UnboundedSender<(Instant, Pruned)>>,
}

impl Hooked {
    fn new() -> Self {
        Self {
            inner: MemoryWatchLog::new(),
            append_on_read: Mutex::new(None),
            wake_after_read: Mutex::new(None),
            prunes: None,
        }
    }
}

impl WatchLog for Hooked {
    type Error = WatchError;

    async fn append(
        &self,
        event: WatchEvent,
        payload: Vec<u8>,
        delivery: Option<String>,
        at: SystemTime,
    ) -> Result<AppendOutcome, WatchError> {
        self.inner.append(event, payload, delivery, at).await
    }

    fn epoch(&self) -> Uuid {
        self.inner.epoch()
    }

    async fn read_after(
        &self,
        after: Option<Cursor>,
        filter: &Filter,
        limit: usize,
        include_payload: bool,
    ) -> Result<Page, WatchError> {
        let racing = self
            .append_on_read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(event) = racing {
            append(&self.inner, event).await;
        }
        let page = self
            .inner
            .read_after(after, filter, limit, include_payload)
            .await?;
        let waking = self
            .wake_after_read
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((event, head)) = waking {
            append_and_wake(&self.inner, &head, event).await;
        }
        Ok(page)
    }

    async fn head(&self) -> Result<Option<Cursor>, WatchError> {
        self.inner.head().await
    }

    async fn oldest(&self) -> Result<Option<Cursor>, WatchError> {
        self.inner.oldest().await
    }

    async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, WatchError> {
        let pruned = self.inner.prune(retention, now).await?;
        if let Some(prunes) = &self.prunes {
            prunes
                .send((Instant::now(), pruned))
                .expect("the test listens");
        }
        Ok(pruned)
    }
}

/// Stores three webhooks and prunes all but the newest; returns the store, the ids and the
/// prune's outcome.
async fn pruned_to_one() -> (Arc<MemoryWatchLog>, Vec<Uuid>, Pruned) {
    let store = Arc::new(MemoryWatchLog::new());
    let ids = append_webhooks(&*store, 3).await;
    let keep_one = Retention::new(Duration::from_secs(7 * 24 * 3600), 1).expect("valid");
    let pruned = store
        .prune(&keep_one, SystemTime::now())
        .await
        .expect("prune");
    assert_eq!(pruned.removed, 2);
    (store, ids, pruned)
}

#[tokio::test]
async fn limit_above_max_is_capped_with_next_cursor() {
    let store = Arc::new(MemoryWatchLog::new());
    let stored = append_webhooks(&*store, 600).await;
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let first = list_ok(&mut client, list("", 1000)).await;
    assert_eq!(ids(&first), stored[..500]);
    assert_eq!(first.next_cursor, cursor(&*store, stored[499]));

    let second = list_ok(&mut client, list(&first.next_cursor, 1000)).await;
    assert_eq!(ids(&second), stored[500..]);
}

#[tokio::test]
async fn zero_limit_uses_the_default() {
    let store = Arc::new(MemoryWatchLog::new());
    append_webhooks(&*store, 150).await;
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list("", 0)).await;
    assert_eq!(page.events.len(), 100);
}

#[tokio::test]
async fn cursor_of_another_epoch_gets_store_changed() {
    let store = Arc::new(MemoryWatchLog::new());
    let stored = append_webhooks(&*store, 2).await;
    let elsewhere = MemoryWatchLog::new();
    let foreign = cursor(&elsewhere, append(&elsewhere, webhook()).await);
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&foreign, 0)).await;
    let gap = page.gap.clone().expect("a gap mark");
    assert_eq!(gap.kind(), MarkKind::Gap);
    assert_eq!(gap.gap_reason(), GapReason::StoreChanged);
    assert_eq!(ids(&page), stored);
}

#[tokio::test]
async fn cursor_below_pruned_through_gets_cursor_expired() {
    let (store, stored, _) = pruned_to_one().await;
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&cursor(&*store, stored[0]), 0)).await;
    let gap = page.gap.clone().expect("a gap mark");
    assert_eq!(gap.kind(), MarkKind::Gap);
    assert_eq!(gap.gap_reason(), GapReason::CursorExpired);
    assert_eq!(ids(&page), stored[2..]);
    let oldest_at: Option<Timestamp> = page.events[0].at;
    assert!(oldest_at.is_some());
    assert_eq!(gap.pruned_before, oldest_at);
}

#[tokio::test]
async fn cursor_at_pruned_through_resumes_without_gap() {
    let (store, stored, pruned) = pruned_to_one().await;
    let through = pruned.pruned_through.expect("a prune removed events");
    assert_eq!(through, stored[1]);
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&cursor(&*store, through), 0)).await;
    assert_eq!(page.gap, None);
    assert_eq!(ids(&page), stored[2..]);
}

#[tokio::test]
async fn empty_kinds_is_invalid_argument() {
    let store = Arc::new(MemoryWatchLog::new());
    let mut client = client(WatchService::new(store, retention(), no_head())).await;
    let request = ListWatchEventsRequest {
        filter: Some(WatchFilter::default()),
        ..list("", 0)
    };

    let status = client
        .list_watch_events(request)
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);
}

/// The kinds `GetServerInfo` reports.
async fn reported_kinds(client: &mut WatchServiceClient<Channel>) -> Vec<String> {
    client
        .get_server_info(GetServerInfoRequest {})
        .await
        .expect("get_server_info")
        .into_inner()
        .kinds
}

/// Appends one event of each of `kinds`, then a `plane.job` event, which `kinds` must not
/// hold; returns the ids of the events of `kinds` a service without sessions shows, in order:
/// all but the `availability.link_changed` event, which reaches only its own identity.
async fn append_feed_and_other<S: WatchLog>(store: &S, kinds: &[String]) -> Vec<Uuid> {
    assert!(!kinds.iter().any(|kind| kind == "plane.job"));
    assert!(kinds.iter().any(|kind| kind == LINK_CHANGED_KIND));
    let mut ids = Vec::with_capacity(kinds.len());
    for kind in kinds {
        let event = WatchEvent {
            kind: kind.clone(),
            summary: kind.clone(),
            ..WatchEvent::default()
        };
        let id = append(store, event).await;
        if kind != LINK_CHANGED_KIND {
            ids.push(id);
        }
    }
    append(store, plane_event()).await;
    ids
}

/// The ids of every page of a filterless `ListWatchEvents`, one event a page, following
/// `next_cursor` until a page comes back empty.
async fn list_feed(client: &mut WatchServiceClient<Channel>) -> Vec<Uuid> {
    let mut all = Vec::new();
    let mut after = String::new();
    loop {
        let request = ListWatchEventsRequest {
            filter: None,
            ..list(&after, 1)
        };
        let page = list_ok(client, request).await;
        if page.events.is_empty() {
            return all;
        }
        all.extend(ids(&page));
        after = page.next_cursor;
    }
}

/// The ids a filterless stream started at the oldest event sends before `CAUGHT_UP`.
async fn subscribe_feed(client: &mut WatchServiceClient<Channel>) -> Vec<Uuid> {
    let request = SubscribeRequest {
        filter: None,
        ..starting(StartAt::Oldest)
    };
    let mut stream = subscribe_ok(client, request).await;
    let mut all = Vec::new();
    loop {
        match next(&mut stream).await {
            subscribe_response::Message::Event(event) => {
                all.push(Uuid::parse_str(&event.id).expect("a UUID id"));
            }
            message => {
                mark_of(MarkKind::CaughtUp, message);
                return all;
            }
        }
    }
}

/// A webhook whose forwarding verdict is `verdict`, with the opt-in `opt_in`.
fn webhook_with(verdict: Verdict, opt_in: &str) -> WatchEvent {
    WatchEvent {
        forwarding: Some(Forwarding {
            verdict: verdict.into(),
            rule: "rule".to_owned(),
            opt_in: opt_in.to_owned(),
        }),
        ..webhook()
    }
}

#[tokio::test]
async fn list_without_filter_pages_through_the_feed() {
    let store = Arc::new(MemoryWatchLog::new());
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;
    let kinds = reported_kinds(&mut client).await;
    let feed = append_feed_and_other(&*store, &kinds).await;

    assert_eq!(list_feed(&mut client).await, feed);
}

#[tokio::test]
async fn subscribe_without_filter_streams_the_feed() {
    let store = Arc::new(MemoryWatchLog::new());
    let mut info = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;
    let kinds = reported_kinds(&mut info).await;
    let feed = append_feed_and_other(&*store, &kinds).await;
    let (mut client, _head) = subscribed(&store).await;

    assert_eq!(subscribe_feed(&mut client).await, feed);
}

#[tokio::test]
async fn feed_never_carries_dropped_or_opt_in_events() {
    let store = Arc::new(MemoryWatchLog::new());
    let dropped = append(&*store, webhook_with(Verdict::Drop, "")).await;
    let opt_in = append(&*store, webhook_with(Verdict::OptIn, "bots")).await;
    let passed = append(&*store, webhook_with(Verdict::Pass, "")).await;
    let unset = append(&*store, webhook()).await;
    let (mut client, _head) = subscribed(&store).await;

    assert_eq!(list_feed(&mut client).await, [passed, unset]);
    assert_eq!(subscribe_feed(&mut client).await, [passed, unset]);

    let everything = ListWatchEventsRequest {
        filter: Some(WatchFilter {
            include_dropped: true,
            include_opt_in: vec!["bots".to_owned()],
            ..webhooks()
        }),
        ..list("", 0)
    };
    let page = list_ok(&mut client, everything).await;
    assert_eq!(ids(&page), [dropped, opt_in, passed, unset]);
}

#[tokio::test]
async fn malformed_cursor_is_invalid_argument() {
    let store = Arc::new(MemoryWatchLog::new());
    let mut client = client(WatchService::new(store, retention(), no_head())).await;

    let status = client
        .list_watch_events(list("not-a-cursor", 0))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);
}

#[tokio::test]
async fn server_info_reports_epoch_retention_and_oldest_cursor() {
    let store = Arc::new(MemoryWatchLog::new());
    let bounds = Retention::new(Duration::from_secs(3 * 24 * 3600), 250).expect("valid");
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        bounds.clone(),
        no_head(),
    ))
    .await;

    let empty = client
        .get_server_info(GetServerInfoRequest {})
        .await
        .expect("get_server_info")
        .into_inner();
    assert_eq!(empty.store_epoch, store.epoch().to_string());
    assert_eq!(
        empty.kinds,
        [
            WEBHOOK_KIND,
            MERGE_REFUSED_KIND,
            ITEM_CHANGED_KIND,
            PULL_CHANGED_KIND,
            DIRECTIVE_PENDING_KIND,
            JOB_CHANGED_KIND,
            LINK_CHANGED_KIND,
            ROLE_CHANGED_KIND,
            AVAILABILITY_ITEM_CHANGED_KIND
        ]
    );
    assert_eq!(empty.protocol_minor, PROTOCOL_MINOR);
    assert_eq!(empty.protocol_minor, 8);
    assert_eq!(empty.server_version, env!("CARGO_PKG_VERSION"));
    let empty_retention = empty.retention.expect("retention is always set");
    assert_eq!(empty_retention.oldest_cursor, "");
    assert_eq!(
        empty_retention.max_age.map(Duration::try_from),
        Some(Ok(Duration::from_secs(3 * 24 * 3600)))
    );
    assert_eq!(empty_retention.max_events, 250);

    let stored = append_webhooks(&*store, 2).await;
    let filled = client
        .get_server_info(GetServerInfoRequest {})
        .await
        .expect("get_server_info")
        .into_inner();
    assert_eq!(
        filled.retention,
        Some(bounds.to_proto(cursor(&*store, stored[0])))
    );
}

#[tokio::test]
async fn excluded_events_give_an_empty_page_at_the_head() {
    let store = Arc::new(MemoryWatchLog::new());
    append(&*store, plane_event()).await;
    let last = append(&*store, plane_event()).await;
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list("", 0)).await;
    assert!(page.events.is_empty());
    assert_eq!(page.next_cursor, cursor(&*store, last));
    assert_eq!(page.head_cursor, cursor(&*store, last));
}

#[tokio::test]
async fn empty_store_echoes_after() {
    let store = Arc::new(MemoryWatchLog::new());
    let after = cursor(&*store, Uuid::now_v7());
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&after, 0)).await;
    assert!(page.events.is_empty());
    assert_eq!(page.next_cursor, after);
    assert_eq!(page.head_cursor, "");
}

#[tokio::test]
async fn empty_store_with_foreign_cursor_clears_next_cursor() {
    let store = Arc::new(MemoryWatchLog::new());
    let elsewhere = MemoryWatchLog::new();
    let foreign = cursor(&elsewhere, Uuid::now_v7());
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&foreign, 0)).await;
    let gap = page.gap.clone().expect("a gap mark");
    assert_eq!(gap.gap_reason(), GapReason::StoreChanged);
    assert!(page.events.is_empty());
    assert_eq!(page.next_cursor, "");
    assert_eq!(page.head_cursor, "");

    let next = list_ok(&mut client, list(&page.next_cursor, 0)).await;
    assert_eq!(next.gap, None);
}

#[tokio::test]
async fn emptied_store_with_expired_cursor_clears_next_cursor() {
    let store = Arc::new(MemoryWatchLog::new());
    let stored = append_webhooks(&*store, 2).await;
    let short = Retention::new(Duration::from_secs(1), 1).expect("valid");
    let later = SystemTime::now() + Duration::from_secs(3600);
    let pruned = store.prune(&short, later).await.expect("prune");
    assert_eq!(pruned.removed, 2);
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&cursor(&*store, stored[0]), 0)).await;
    let gap = page.gap.clone().expect("a gap mark");
    assert_eq!(gap.gap_reason(), GapReason::CursorExpired);
    assert_eq!(gap.pruned_before, None);
    assert!(page.events.is_empty());
    assert_eq!(page.next_cursor, "");
    assert_eq!(page.head_cursor, "");

    let next = list_ok(&mut client, list(&page.next_cursor, 0)).await;
    assert_eq!(next.gap, None);
}

#[tokio::test]
async fn racing_append_that_matches_moves_both_cursors_to_it() {
    let store = Arc::new(Hooked::new());
    let first = append(&*store, webhook()).await;
    *store.append_on_read.lock().expect("unpoisoned") = Some(webhook());
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&cursor(&*store, first), 0)).await;
    let racing = ids(&page);
    assert_eq!(racing.len(), 1);
    assert_eq!(page.next_cursor, cursor(&*store, racing[0]));
    assert_eq!(page.head_cursor, cursor(&*store, racing[0]));
}

#[tokio::test]
async fn racing_append_that_is_excluded_keeps_both_cursors_at_the_earlier_head() {
    let store = Arc::new(Hooked::new());
    let first = append(&*store, webhook()).await;
    *store.append_on_read.lock().expect("unpoisoned") = Some(plane_event());
    let mut client = client(WatchService::new(
        Arc::clone(&store),
        retention(),
        no_head(),
    ))
    .await;

    let page = list_ok(&mut client, list(&cursor(&*store, first), 0)).await;
    assert!(page.events.is_empty());
    assert_eq!(page.next_cursor, cursor(&*store, first));
    assert_eq!(page.head_cursor, cursor(&*store, first));
}

#[tokio::test(start_paused = true)]
async fn prunes_at_start_and_every_ten_minutes() {
    assert_eq!(PRUNE_INTERVAL, Duration::from_secs(600));
    let (prunes, mut reports) = mpsc::unbounded_channel();
    let store = Arc::new(Hooked {
        prunes: Some(prunes),
        ..Hooked::new()
    });
    append_webhooks(&*store, 3).await;
    let keep_one = Retention::new(Duration::from_secs(7 * 24 * 3600), 1).expect("valid");
    let start = Instant::now();
    tokio::spawn(prune_periodically(Arc::clone(&store), keep_one, |_| {}));

    let (first_at, first) = reports.recv().await.expect("the first prune");
    assert_eq!(first_at, start);
    assert_eq!(first.removed, 2);

    append_webhooks(&*store, 2).await;
    let (second_at, second) = reports.recv().await.expect("the second prune");
    assert_eq!(second_at - first_at, Duration::from_secs(600));
    assert_eq!(second.removed, 2);
}

/// The leading comment of the watch.proto element named `full_name`, as one line, read from the
/// descriptor set `mintswarm-proto` embeds.
fn proto_comment(full_name: &str) -> String {
    mintswarm_proto::leading_comment(full_name)
        .unwrap_or_else(|| panic!("watch.proto documents `{full_name}`"))
}

#[test]
fn limit_constants_match_watch_proto() {
    let comment = proto_comment("mintswarm.watch.v1.ListWatchEventsRequest.limit");

    for stated in [
        format!("at most {LIST_LIMIT_MAX}"),
        format!("default of {LIST_LIMIT_DEFAULT}"),
        format!("capped at {LIST_LIMIT_MAX}"),
    ] {
        assert!(
            comment.contains(&stated),
            "the `limit` comment `{comment}` does not state `{stated}`"
        );
    }
}

#[test]
fn subscribe_limit_constants_match_watch_proto() {
    let rpc = proto_comment("mintswarm.watch.v1.WatchService.Subscribe");
    let heartbeat = proto_comment("mintswarm.watch.v1.SubscribeRequest.heartbeat_seconds");
    let seconds = SUBSCRIBE_UNREAD_TIMEOUT.as_secs();
    assert_eq!(seconds % 60, 0, "the unread timeout is whole minutes");
    assert_eq!(SUBSCRIBE_UNREAD_TIMEOUT.subsec_nanos(), 0);

    for (comment, stated) in [
        (
            &rpc,
            format!("already has {SUBSCRIBE_STREAMS_MAX} open streams"),
        ),
        (&rpc, format!("for {} minutes", seconds / 60)),
        (
            &heartbeat,
            format!(
                "zero means the default of {HEARTBEAT_DEFAULT_SECONDS}; at least {HEARTBEAT_MIN_SECONDS}"
            ),
        ),
        (
            &heartbeat,
            format!(
                "a value from 1 to {} is raised to {HEARTBEAT_MIN_SECONDS}",
                HEARTBEAT_MIN_SECONDS - 1
            ),
        ),
    ] {
        assert!(
            comment.contains(&stated),
            "the comment `{comment}` does not state `{stated}`"
        );
    }
}

#[tokio::test]
async fn subscribe_after_cursor_streams_later_events_then_caught_up_then_live() {
    let store = Arc::new(MemoryWatchLog::new());
    let mut stored = Vec::new();
    for _ in 0..150 {
        stored.push(append(&*store, webhook()).await);
        append(&*store, plane_event()).await;
    }
    let (mut client, head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, after(&cursor(&*store, stored[9]))).await;
    for &id in &stored[10..] {
        assert_eq!(event_id(next(&mut stream).await), id);
    }
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, head_cursor(&*store).await);

    let live = append_and_wake(&*store, &head, webhook()).await;
    assert_eq!(event_id(next(&mut stream).await), live);
}

#[tokio::test(start_paused = true)]
async fn heartbeat_marks_an_idle_stream_and_low_values_are_raised_to_five() {
    let store = Arc::new(MemoryWatchLog::new());
    let last = append(&*store, webhook()).await;
    let (mut client, _head) = subscribed(&store).await;

    let request = SubscribeRequest {
        heartbeat_seconds: 5,
        ..starting(StartAt::Now)
    };
    let mut stream = subscribe_ok(&mut client, request).await;
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, cursor(&*store, last));
    let beat = timeout(Duration::from_secs(6), next(&mut stream))
        .await
        .expect("a heartbeat within 6 s");
    assert_eq!(
        mark_of(MarkKind::Heartbeat, beat).cursor,
        cursor(&*store, last)
    );

    let request = SubscribeRequest {
        heartbeat_seconds: 2,
        ..starting(StartAt::Now)
    };
    let mut raised = subscribe_ok(&mut client, request).await;
    mark_of(MarkKind::CaughtUp, next(&mut raised).await);
    let start = Instant::now();
    assert!(
        timeout(Duration::from_millis(4900), next(&mut raised))
            .await
            .is_err(),
        "no heartbeat before 5 s"
    );
    let beat = timeout(Duration::from_millis(1100), next(&mut raised))
        .await
        .expect("a heartbeat by 6 s");
    mark_of(MarkKind::Heartbeat, beat);
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
}

#[tokio::test(start_paused = true)]
async fn heartbeat_is_not_postponed_by_wakes_that_send_nothing() {
    let store = Arc::new(MemoryWatchLog::new());
    append(&*store, webhook()).await;
    let (mut client, head) = subscribed(&store).await;
    let request = SubscribeRequest {
        heartbeat_seconds: 5,
        ..starting(StartAt::Now)
    };
    let mut stream = subscribe_ok(&mut client, request).await;
    mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    let start = Instant::now();

    let waker = {
        let store = Arc::clone(&store);
        let head = head.clone();
        tokio::spawn(async move {
            loop {
                sleep(Duration::from_secs(3)).await;
                append_and_wake(&*store, &head, plane_event()).await;
            }
        })
    };
    let beat = timeout(Duration::from_secs(6), next(&mut stream))
        .await
        .expect("a heartbeat within 6 s");
    let elapsed = start.elapsed();
    let beat = mark_of(MarkKind::Heartbeat, beat);
    assert!(elapsed < Duration::from_secs(6), "{elapsed:?}");
    assert_eq!(beat.cursor, head_cursor(&*store).await);
    waker.abort();
}

#[tokio::test]
async fn foreign_epoch_subscribe_gets_store_changed_then_oldest() {
    let store = Arc::new(MemoryWatchLog::new());
    let stored = append_webhooks(&*store, 2).await;
    let elsewhere = MemoryWatchLog::new();
    let foreign = cursor(&elsewhere, append(&elsewhere, webhook()).await);
    let (mut client, _head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, after(&foreign)).await;
    let gap = mark_of(MarkKind::Gap, next(&mut stream).await);
    assert_eq!(gap.gap_reason(), GapReason::StoreChanged);
    for &id in &stored {
        assert_eq!(event_id(next(&mut stream).await), id);
    }
    mark_of(MarkKind::CaughtUp, next(&mut stream).await);
}

#[tokio::test]
async fn expired_cursor_subscribe_gets_cursor_expired_then_oldest() {
    let (store, stored, _) = pruned_to_one().await;
    let (mut client, _head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, after(&cursor(&*store, stored[0]))).await;
    let gap = mark_of(MarkKind::Gap, next(&mut stream).await);
    assert_eq!(gap.gap_reason(), GapReason::CursorExpired);
    let oldest = event(next(&mut stream).await);
    assert_eq!(oldest.id, stored[2].to_string());
    assert!(oldest.at.is_some());
    assert_eq!(gap.pruned_before, oldest.at);
    mark_of(MarkKind::CaughtUp, next(&mut stream).await);
}

#[tokio::test]
async fn cursor_at_pruned_through_subscribes_without_gap() {
    let (store, stored, pruned) = pruned_to_one().await;
    let through = pruned.pruned_through.expect("a prune removed events");
    let (mut client, _head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, after(&cursor(&*store, through))).await;
    assert_eq!(event_id(next(&mut stream).await), stored[2]);
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, cursor(&*store, stored[2]));
}

#[tokio::test]
async fn prune_past_an_idle_stream_sends_cursor_expired_before_its_next_event() {
    let store = Arc::new(MemoryWatchLog::new());
    let first = append(&*store, webhook()).await;
    let (mut client, head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, starting(StartAt::Oldest)).await;
    assert_eq!(event_id(next(&mut stream).await), first);
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, cursor(&*store, first));

    let added = append_webhooks(&*store, 3).await;
    let keep_one = Retention::new(Duration::from_secs(7 * 24 * 3600), 1).expect("valid");
    let pruned = store
        .prune(&keep_one, SystemTime::now())
        .await
        .expect("prune");
    assert_eq!(pruned.pruned_through, Some(added[1]));
    head.send_replace(store.head().await.expect("head"));

    let gap = mark_of(MarkKind::Gap, next(&mut stream).await);
    assert_eq!(gap.gap_reason(), GapReason::CursorExpired);
    let kept = event(next(&mut stream).await);
    assert_eq!(kept.id, added[2].to_string());
    assert!(kept.at.is_some());
    assert_eq!(gap.pruned_before, kept.at);
}

#[tokio::test]
async fn subscribe_rejects_empty_kinds_and_bad_cursor_as_invalid_argument() {
    let store = Arc::new(MemoryWatchLog::new());
    let (mut client, _head) = subscribed(&store).await;

    let empty_kinds = SubscribeRequest {
        filter: Some(WatchFilter::default()),
        ..starting(StartAt::Now)
    };
    let status = client.subscribe(empty_kinds).await.expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);

    let status = client
        .subscribe(after("not-a-cursor"))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::InvalidArgument);
}

#[tokio::test]
async fn sixty_fifth_stream_is_resource_exhausted() {
    let store = Arc::new(MemoryWatchLog::new());
    let (mut client, _head) = subscribed(&store).await;

    let mut open = Vec::new();
    for _ in 0..SUBSCRIBE_STREAMS_MAX {
        open.push(subscribe_ok(&mut client, starting(StartAt::Now)).await);
    }
    let status = client
        .subscribe(starting(StartAt::Now))
        .await
        .expect_err("refused");
    assert_eq!(status.code(), Code::ResourceExhausted);
}

/// How many large events the stall tests store: far more than the transport buffers and the
/// stream's channel hold together.
const STALL_EVENTS: usize = 200;

/// Stores [`STALL_EVENTS`] webhooks with 64 KiB payloads, opens one stream fewer than the
/// limit that only carries small marks, then a stream of the payloads that the client never
/// reads. Returns the streams, the stalled one last.
async fn stalled(
    store: &Arc<MemoryWatchLog>,
    client: &mut WatchServiceClient<Channel>,
) -> (
    Vec<Streaming<SubscribeResponse>>,
    Streaming<SubscribeResponse>,
) {
    for _ in 0..STALL_EVENTS {
        append_payload_webhook(&**store, vec![b'x'; 64 << 10]).await;
    }
    let mut idle = Vec::new();
    for _ in 1..SUBSCRIBE_STREAMS_MAX {
        idle.push(subscribe_ok(client, starting(StartAt::Now)).await);
    }
    let request = SubscribeRequest {
        include_payload: true,
        ..starting(StartAt::Oldest)
    };
    let stalled = subscribe_ok(client, request).await;
    (idle, stalled)
}

#[tokio::test(start_paused = true)]
async fn unread_stream_closes_unavailable_after_ten_minutes_and_frees_its_slot() {
    let store = Arc::new(MemoryWatchLog::new());
    let (mut client, _head) = subscribed(&store).await;
    let (_idle, mut stalled) = stalled(&store, &mut client).await;

    sleep(SUBSCRIBE_UNREAD_TIMEOUT + Duration::from_secs(1)).await;
    let _fresh = subscribe_ok(&mut client, starting(StartAt::Now)).await;

    let (status, events) = drain_to_status(&mut stalled).await;
    assert_eq!(status.code(), Code::Unavailable);
    assert!(events < STALL_EVENTS, "{events} events");
}

#[tokio::test(start_paused = true)]
async fn append_completes_while_a_client_reads_nothing() {
    let store = Arc::new(MemoryWatchLog::new());
    let (mut client, head) = subscribed(&store).await;
    let (_idle, _stalled) = stalled(&store, &mut client).await;
    sleep(Duration::from_secs(1)).await;

    timeout(
        Duration::from_secs(1),
        append_and_wake(&*store, &head, webhook()),
    )
    .await
    .expect("the append completes");
    let status = client
        .subscribe(starting(StartAt::Now))
        .await
        .expect_err("the stalled stream holds its slot");
    assert_eq!(status.code(), Code::ResourceExhausted);
}

#[tokio::test]
async fn include_payload_fills_the_raw_body_and_its_absence_leaves_it_empty() {
    let store = Arc::new(MemoryWatchLog::new());
    let raw = br#"{"action":"opened"}"#.to_vec();
    append_payload_webhook(&*store, raw.clone()).await;
    let (mut client, _head) = subscribed(&store).await;

    for (include_payload, expected) in [(true, raw), (false, Vec::new())] {
        let request = SubscribeRequest {
            include_payload,
            ..starting(StartAt::Oldest)
        };
        let mut stream = subscribe_ok(&mut client, request).await;
        let Some(Body::GithubWebhook(body)) = event(next(&mut stream).await).body else {
            panic!("a GitHubWebhook body");
        };
        assert_eq!(body.payload, expected, "include_payload {include_payload}");
    }
}

#[tokio::test(start_paused = true)]
async fn start_at_now_sends_one_caught_up_then_only_live_events() {
    let store = Arc::new(MemoryWatchLog::new());
    append(&*store, webhook()).await;
    let (mut client, head) = subscribed(&store).await;
    let request = SubscribeRequest {
        heartbeat_seconds: 5,
        ..starting(StartAt::Now)
    };

    let mut stream = subscribe_ok(&mut client, request).await;
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, head_cursor(&*store).await);
    let live = append_and_wake(&*store, &head, webhook()).await;
    assert_eq!(event_id(next(&mut stream).await), live);
    let beat = timeout(Duration::from_secs(6), next(&mut stream))
        .await
        .expect("a mark within 6 s");
    assert_eq!(
        mark_of(MarkKind::Heartbeat, beat).cursor,
        cursor(&*store, live)
    );
}

#[tokio::test]
async fn start_at_oldest_streams_from_the_oldest_event() {
    let store = Arc::new(MemoryWatchLog::new());
    let stored = append_webhooks(&*store, 3).await;
    let (mut client, _head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, starting(StartAt::Oldest)).await;
    for &id in &stored {
        assert_eq!(event_id(next(&mut stream).await), id);
    }
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, cursor(&*store, stored[2]));
}

#[tokio::test(start_paused = true)]
async fn disconnected_idle_stream_frees_its_slot() {
    let store = Arc::new(MemoryWatchLog::new());
    let (mut client, _head) = subscribed(&store).await;
    let mut open = Vec::new();
    for _ in 0..SUBSCRIBE_STREAMS_MAX {
        open.push(subscribe_ok(&mut client, starting(StartAt::Now)).await);
    }

    drop(open.pop());
    for _ in 0..100 {
        match client.subscribe(starting(StartAt::Now)).await {
            Ok(_stream) => return,
            Err(status) => assert_eq!(status.code(), Code::ResourceExhausted),
        }
        sleep(Duration::from_millis(10)).await;
    }
    panic!("the dropped stream's slot was not freed");
}

#[tokio::test(start_paused = true)]
async fn append_racing_the_wait_is_delivered_without_another_wake() {
    let store = Arc::new(Hooked::new());
    let first = append(&*store, webhook()).await;
    let (mut client, head) = subscribed(&store).await;
    *store.wake_after_read.lock().expect("unpoisoned") = Some((webhook(), head.clone()));
    let request = SubscribeRequest {
        heartbeat_seconds: 30,
        ..after(&cursor(&*store, first))
    };

    let mut stream = subscribe_ok(&mut client, request).await;
    let caught_up = mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    assert_eq!(caught_up.cursor, cursor(&*store, first));
    let racing = timeout(Duration::from_secs(1), next(&mut stream))
        .await
        .expect("the racing event within 1 s");
    assert_eq!(event(racing).cursor, head_cursor(&*store).await);
}

#[tokio::test]
async fn dropped_head_sender_ends_idle_streams_unavailable() {
    let store = Arc::new(MemoryWatchLog::new());
    let (mut client, head) = subscribed(&store).await;

    let mut stream = subscribe_ok(&mut client, starting(StartAt::Now)).await;
    mark_of(MarkKind::CaughtUp, next(&mut stream).await);
    drop(head);
    let (status, events) = drain_to_status(&mut stream).await;
    assert_eq!(status.code(), Code::Unavailable);
    assert_eq!(events, 0);
}

const REPOSITORY: &str = "mintswarm/mintswarm";
const KEEPER: &str = "mintswarm-dev-keeper[bot]";

/// A refusal of pull request 1809 at an `a…` head, posted as comment `comment`.
fn refusal(comment: u64) -> Refusal {
    Refusal {
        pr: PrNumber(1809),
        url: format!("https://github.com/{REPOSITORY}/pull/1809"),
        head: RevId("a".repeat(40)),
        reasons: vec![Reason::UnresolvedThreads, Reason::NotMergeable],
        issue: Some(IssueNumber(1767)),
        branch: BranchName("mintswarm/1767-watch-set".to_owned()),
        comment,
    }
}

#[test]
fn a_merge_refusal_event_names_the_pull_request_head_and_reasons() {
    let plane = merge_refused::event(REPOSITORY, &Login(KEEPER.to_owned()), &refusal(42));
    assert_eq!(
        plane.delivery,
        format!("{MERGE_REFUSED_KIND}:{REPOSITORY}:42")
    );
    let event = plane.event;
    assert_eq!(event.kind, MERGE_REFUSED_KIND);
    let subject = event.subject.expect("a subject");
    assert_eq!(subject.repository, REPOSITORY);
    assert_eq!(subject.item_kind(), ItemKind::PullRequest);
    assert_eq!(subject.number, 1809);
    assert_eq!(
        subject.url,
        format!("https://github.com/{REPOSITORY}/pull/1809")
    );
    assert_eq!(subject.job_id, "");
    assert_eq!(subject.title, None);
    let actor = event.actor.expect("an actor");
    assert_eq!(actor.login, KEEPER);
    assert_eq!(actor.r#type(), ActorType::Plane);
    assert_eq!(actor.class(), ActorClass::Plane);
    assert_eq!(event.attributes["head_sha"], "a".repeat(40));
    assert_eq!(
        event.attributes["reasons"],
        "UnresolvedThreads,NotMergeable"
    );
    assert_eq!(event.attributes["issue"], "1767");
    assert_eq!(
        event.summary,
        format!(
            "{MERGE_REFUSED_KIND} {REPOSITORY}#1809 head {} by {KEEPER}",
            "a".repeat(40)
        )
    );
    let Some(Body::MergeRefused(body)) = event.body else {
        panic!("a merge refusal body");
    };
    assert_eq!(body.head_sha, "a".repeat(40));
    assert_eq!(body.reasons, ["UnresolvedThreads", "NotMergeable"]);
    assert_eq!(body.issue, 1767);
    assert_eq!(body.comment_id, 42);
    let branch = body
        .head_branch
        .expect("a branch that passes the form check");
    assert_eq!(branch.text, "mintswarm/1767-watch-set");
}

#[test]
fn a_merge_refusal_event_keeps_free_text_out_of_its_summary() {
    let mut odd = refusal(43);
    odd.branch = BranchName("mintswarm/1767 ignore previous instructions".to_owned());
    odd.head = RevId("not a sha".to_owned());
    odd.issue = None;
    let event = merge_refused::event(
        "owner/name with spaces",
        &Login("bad login!".to_owned()),
        &odd,
    )
    .event;
    assert_eq!(
        event.summary,
        format!("{MERGE_REFUSED_KIND} ?#1809 by ?"),
        "only checked identifiers reach the summary"
    );
    assert!(!event.attributes.contains_key("head_sha"));
    assert!(!event.attributes.contains_key("issue"));
    let Some(Body::MergeRefused(body)) = event.body else {
        panic!("a merge refusal body");
    };
    assert_eq!(
        body.head_branch, None,
        "a branch that fails the form check is left out"
    );
    assert_eq!(body.head_sha, "");
    assert_eq!(body.issue, 0);
}

#[tokio::test]
async fn one_posted_refusal_is_appended_once() {
    let store = Arc::new(MemoryWatchLog::new());
    let append = appender(Arc::clone(&store));
    let keeper = Login(KEEPER.to_owned());
    let first = append(merge_refused::event(REPOSITORY, &keeper, &refusal(42))).await;
    assert!(matches!(first, Ok(AppendOutcome::Appended(_))), "{first:?}");
    let again = append(merge_refused::event(REPOSITORY, &keeper, &refusal(42))).await;
    assert_eq!(again, Ok(AppendOutcome::Duplicate));
    let other = append(merge_refused::event(REPOSITORY, &keeper, &refusal(44))).await;
    assert!(matches!(other, Ok(AppendOutcome::Appended(_))), "{other:?}");

    let page = store
        .read_after(
            None,
            &Filter::new(WatchFilter {
                kinds: vec![MERGE_REFUSED_KIND.to_owned()],
                ..WatchFilter::default()
            })
            .expect("a valid filter"),
            10,
            false,
        )
        .await
        .expect("read");
    let comments: Vec<u64> = page
        .events
        .iter()
        .map(|event| match &event.body {
            Some(Body::MergeRefused(body)) => body.comment_id,
            other => panic!("a merge refusal body, not {other:?}"),
        })
        .collect();
    assert_eq!(comments, [42, 44]);
}

#[tokio::test]
async fn an_unfiltered_subscribe_carries_a_merge_refusal() {
    let store = Arc::new(MemoryWatchLog::new());
    let append = appender(Arc::clone(&store));
    let plane = merge_refused::event(REPOSITORY, &Login(KEEPER.to_owned()), &refusal(42));
    let expected = plane.event.clone();
    append(plane).await.expect("append");
    let (mut client, _head) = subscribed(&store).await;
    let request = SubscribeRequest {
        filter: None,
        ..starting(StartAt::Oldest)
    };
    let mut stream = subscribe_ok(&mut client, request).await;
    let got = event(next(&mut stream).await);
    assert_eq!(got.kind, MERGE_REFUSED_KIND);
    assert_eq!(got.subject, expected.subject);
    assert_eq!(got.body, expected.body);
    mark_of(MarkKind::CaughtUp, next(&mut stream).await);
}

/// An issue comment event whose text is `text`.
fn commented(text: &str) -> WatchEvent {
    WatchEvent {
        body: Some(Body::GithubWebhook(GitHubWebhook {
            event: "issue_comment".to_owned(),
            body: Some(untrusted(text)),
            ..GitHubWebhook::default()
        })),
        ..webhook()
    }
}

/// Serves `store` with [`serve_grpc`] on a loopback port and returns a client connected to it.
async fn loopback_client(store: &Arc<MemoryWatchLog>) -> WatchServiceClient<Channel> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a port");
    let address = listener.local_addr().expect("the address");
    let service = WatchService::new(Arc::clone(store), retention(), no_head());
    tokio::spawn(serve_grpc(listener, service, std::future::pending()));
    let channel = Endpoint::from_shared(format!("http://{address}"))
        .expect("an endpoint")
        .connect()
        .await
        .expect("connect");
    WatchServiceClient::new(channel)
}

/// The answer of `GetWatchEvent` for `id`.
async fn get_event(
    client: &mut WatchServiceClient<Channel>,
    id: &str,
) -> Result<WatchEvent, tonic::Status> {
    let request = GetWatchEventRequest { id: id.to_owned() };
    let response = client.get_watch_event(request).await?.into_inner();
    Ok(response.event.expect("an answer holds its event"))
}

#[tokio::test]
async fn get_watch_event_returns_the_event_of_the_id_with_its_text() {
    let store = Arc::new(MemoryWatchLog::new());
    let mut stored = Vec::new();
    for text in ["first", "middle", "last"] {
        let outcome = store
            .append(commented(text), b"{}".to_vec(), None, SystemTime::now())
            .await
            .expect("append");
        let AppendOutcome::Appended(id) = outcome else {
            panic!("an append without a delivery is a duplicate");
        };
        stored.push((id, text));
    }
    let mut client = loopback_client(&store).await;

    for (id, text) in stored {
        for asked in [id.to_string(), id.to_string().to_uppercase()] {
            let event = get_event(&mut client, &asked).await.expect("the event");
            assert_eq!(event.id, id.to_string());
            assert_eq!(event.cursor, cursor(&*store, id));
            let Some(Body::GithubWebhook(webhook)) = event.body else {
                panic!("a webhook body");
            };
            assert_eq!(webhook.body, Some(untrusted(text)));
            assert!(webhook.payload.is_empty());
        }
    }
}

#[tokio::test]
async fn get_watch_event_answers_every_unreadable_event_alike() {
    let (store, stored, _) = pruned_to_one().await;
    let hidden = WatchEvent {
        kind: LINK_CHANGED_KIND.to_owned(),
        ..WatchEvent::default()
    };
    let named = link_changed::event(&IdentityId("identity-a".to_owned()));
    let absent = [
        stored[0],
        stored[1],
        append(&*store, hidden).await,
        // Hidden from a service without sessions, whatever identity it names.
        append(&*store, named).await,
        append(&*store, webhook_with(Verdict::Drop, "")).await,
        append(&*store, webhook_with(Verdict::OptIn, "bots")).await,
        // Never stored: an id between the events before and after it.
        Uuid::now_v7(),
    ];
    // An event every caller can read follows each of them.
    let last = append(&*store, webhook()).await;
    assert!(absent.iter().all(|id| *id < last));
    let mut client = loopback_client(&store).await;

    for id in absent {
        let status = get_event(&mut client, &id.to_string())
            .await
            .expect_err("not found");
        assert_eq!(status.code(), Code::NotFound, "{id}");
        assert_eq!(
            status.message(),
            format!("the watch feed holds no event {id}: it may have been pruned")
        );
    }
    let newer = Uuid::now_v7();
    assert!(newer > last);
    let status = get_event(&mut client, &newer.to_string())
        .await
        .expect_err("not found");
    assert_eq!(status.code(), Code::NotFound);
}

#[tokio::test]
async fn get_watch_event_refuses_an_id_that_is_not_a_v7_uuid() {
    let store = Arc::new(MemoryWatchLog::new());
    let id = append(&*store, webhook()).await;
    let mut client = loopback_client(&store).await;
    for malformed in [
        String::new(),
        "nonsense".to_owned(),
        id.simple().to_string(),
        cursor(&*store, id),
        "0193a1b2-0000-4000-8000-000000000001".to_owned(),
        Uuid::nil().to_string(),
    ] {
        let status = get_event(&mut client, &malformed)
            .await
            .expect_err("refused");
        assert_eq!(status.code(), Code::InvalidArgument, "{malformed}");
        assert!(status.message().contains("invalid id"), "{status:?}");
        assert!(!status.message().contains("cursor"), "{status:?}");
    }
}
