//! Drives `mintswarm.watch.v1`'s `Subscribe` over HTTP JSON on the API listener: `serve::host`
//! over a `MemoryWatchLog`, with `ApiListener::watch_only` on a loopback socket, answers one
//! subscription over gRPC, as newline-delimited JSON and as server-sent events at
//! `GET /v1/watch/events:subscribe`. The HTTP subscribers get the same events, in the same
//! order and with the same cursors, as the gRPC one; a resume from `after` gets only the events
//! after it; and a dropped HTTP stream frees its subscription slot.
//!
//! Events are appended straight to the shared store; the host's head follower picks them up.

use std::collections::VecDeque;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::watch::{
    AppendOutcome, MemoryWatchLog, ProjectSenders, Retention, Senders, WEBHOOK_KIND, WatchLog,
};
use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
use mintswarm_proto::watch::v1::{
    MarkKind, StartAt, SubscribeRequest, SubscribeResponse, WatchEvent, subscribe_request,
    subscribe_response,
};
use mintswarm_server::serve::{ApiListener, ServeError, host};
use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind};
use prost_reflect::DynamicMessage;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Streaming};

/// The route `Subscribe` binds over HTTP JSON.
const ROUTE: &str = "/v1/watch/events:subscribe";

/// The type URL of the terminal error frame of an NDJSON stream.
const STATUS_TYPE: &str = "type.googleapis.com/google.rpc.Status";

/// How long one read of a stream may take.
const READ: Duration = Duration::from_secs(5);

/// The server's open-stream limit, as `watch.proto` states it.
const STREAMS_MAX: usize = 64;

/// `serve::host` over a shared [`MemoryWatchLog`], its API listener on a loopback socket.
struct Plane {
    api: SocketAddr,
    store: Arc<MemoryWatchLog>,
    receiver: Receiver,
    host: JoinHandle<Result<(), ServeError>>,
}

impl Plane {
    async fn start() -> Self {
        let limits = Limits {
            read_timeout: Duration::from_secs(1),
            ..Limits::default()
        };
        let secret = Secret::new(b"watch over HTTP".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, limits);
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("a port");
        let api = listener.local_addr().expect("bound");
        let store = Arc::new(MemoryWatchLog::new());
        let retention =
            Retention::new(Duration::from_secs(86_400), 1_000).expect("valid retention");
        let host = tokio::spawn(host(
            Arc::clone(&store),
            ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
            deliveries,
            ApiListener::watch_only(listener),
            retention,
            None,
            |_| {},
        ));
        Self {
            api,
            store,
            receiver,
            host,
        }
    }

    /// Appends a `github.webhook` event and gives its id.
    async fn append(&self) -> String {
        let event = WatchEvent {
            kind: WEBHOOK_KIND.to_owned(),
            summary: WEBHOOK_KIND.to_owned(),
            ..WatchEvent::default()
        };
        match self
            .store
            .append(event, Vec::new(), None, SystemTime::now())
            .await
            .expect("the store appends")
        {
            AppendOutcome::Appended(id) => id.to_string(),
            AppendOutcome::Duplicate => panic!("an append without a delivery is never a duplicate"),
        }
    }

    async fn grpc(&self) -> WatchServiceClient<Channel> {
        let channel = Endpoint::from_shared(format!("http://{}", self.api))
            .expect("a URI")
            .connect()
            .await
            .expect("the API listener accepts gRPC");
        WatchServiceClient::new(channel)
    }

    /// A gRPC `Subscribe` with `request`.
    async fn subscribe_grpc(&self, request: SubscribeRequest) -> Subscriber {
        let stream = self
            .grpc()
            .await
            .subscribe(request)
            .await
            .expect("subscribed over gRPC")
            .into_inner();
        Subscriber::Grpc(stream)
    }

    /// `GET` of the route with `query`, as server-sent events when `sse`.
    async fn get(&self, query: &str, sse: bool) -> reqwest::Response {
        let mut request = reqwest::Client::new().get(format!("http://{}{ROUTE}{query}", self.api));
        if sse {
            request = request.header("accept", "text/event-stream");
        }
        within("the HTTP answer", request.send())
            .await
            .expect("the API listener answers HTTP")
    }

    /// An HTTP subscription with `query`, as server-sent events when `sse`.
    async fn subscribe_http(&self, query: &str, sse: bool) -> Subscriber {
        let response = self.get(query, sse).await;
        assert_eq!(response.status().as_u16(), 200, "GET {ROUTE}{query}");
        Subscriber::Http(HttpStream {
            response,
            sse,
            buffer: Vec::new(),
            lines: VecDeque::new(),
        })
    }

    /// Closes the receiver's queue and waits for the host to stop cleanly.
    async fn stop(self) {
        self.receiver.close_queue();
        timeout(Duration::from_secs(10), self.host)
            .await
            .expect("the host stops within 10 seconds")
            .expect("the host task completes")
            .expect("the host stops cleanly");
    }
}

/// `future`, which must complete within [`READ`].
async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    timeout(READ, future)
        .await
        .unwrap_or_else(|_| panic!("{what} within {READ:?}"))
}

/// One subscription, over gRPC or HTTP.
enum Subscriber {
    Grpc(Streaming<SubscribeResponse>),
    Http(HttpStream),
}

impl Subscriber {
    /// The next message, within [`READ`]; a failed or ended stream fails the test.
    async fn next(&mut self) -> SubscribeResponse {
        match self {
            Self::Grpc(stream) => within("a gRPC message", stream.message())
                .await
                .expect("the gRPC stream is healthy")
                .expect("the gRPC stream is open"),
            Self::Http(stream) => within("an HTTP message", stream.next())
                .await
                .unwrap_or_else(|error| panic!("the HTTP stream failed: {error}")),
        }
    }

    /// Reads up to and including the first `CAUGHT_UP` mark, and gives the events before it.
    async fn caught_up(&mut self) -> Vec<WatchEvent> {
        let mut events = Vec::new();
        loop {
            match self.next().await.message {
                Some(subscribe_response::Message::Event(event)) => events.push(event),
                Some(subscribe_response::Message::Mark(mark))
                    if mark.kind == i32::from(MarkKind::CaughtUp) =>
                {
                    return events;
                }
                Some(subscribe_response::Message::Mark(_)) => {}
                None => panic!("a message with neither an event nor a mark"),
            }
        }
    }

    /// The next `count` events, past any mark.
    async fn events(&mut self, count: usize) -> Vec<WatchEvent> {
        let mut events = Vec::new();
        while events.len() < count {
            if let Some(subscribe_response::Message::Event(event)) = self.next().await.message {
                events.push(event);
            }
        }
        events
    }
}

/// An HTTP `Subscribe` response, read as NDJSON or as server-sent events.
struct HttpStream {
    response: reqwest::Response,
    sse: bool,
    /// The bytes after the last complete line.
    buffer: Vec<u8>,
    /// The complete lines not yet read.
    lines: VecDeque<String>,
}

impl HttpStream {
    /// The next line of the body.
    async fn line(&mut self) -> Result<String, String> {
        loop {
            if let Some(line) = self.lines.pop_front() {
                return Ok(line);
            }
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|error| format!("the body does not read: {error}"))?
                .ok_or("the stream ended")?;
            self.buffer.extend_from_slice(&chunk);
            while let Some(end) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=end).collect();
                let line = String::from_utf8(line).map_err(|_| "a line is not UTF-8")?;
                self.lines
                    .push_back(line.trim_end_matches(['\n', '\r']).to_owned());
            }
        }
    }

    /// The next message: an NDJSON line, or the data of an SSE event.
    async fn next(&mut self) -> Result<SubscribeResponse, String> {
        if !self.sse {
            loop {
                let line = self.line().await?;
                if !line.is_empty() {
                    return decode(&line, false);
                }
            }
        }
        let mut event = String::new();
        let mut data: Vec<String> = Vec::new();
        loop {
            let line = self.line().await?;
            if line.is_empty() {
                if data.is_empty() {
                    event.clear();
                    continue;
                }
                return decode(&data.join("\n"), event == "stream-error");
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = line.split_once(':').unwrap_or((&line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => value.clone_into(&mut event),
                "data" => data.push(value.to_owned()),
                _ => {}
            }
        }
    }
}

/// `text` decoded as a `SubscribeResponse` in ProtoJSON, or the error a terminal frame
/// carries: a `stream-error` SSE event when `failed`, or an NDJSON line typed as
/// `google.rpc.Status`.
fn decode(text: &str, failed: bool) -> Result<SubscribeResponse, String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|error| format!("not JSON ({error}): {text}"))?;
    if failed || value.get("@type").and_then(serde_json::Value::as_str) == Some(STATUS_TYPE) {
        return Err(format!(
            "error frame {} {}: {}",
            value["error"], value["code"], value["message"]
        ));
    }
    let descriptor = mintswarm_proto::descriptor_pool()
        .expect("the descriptors decode")
        .get_message_by_name("mintswarm.watch.v1.SubscribeResponse")
        .expect("the pool holds SubscribeResponse");
    DynamicMessage::deserialize(descriptor, value)
        .map_err(|error| format!("not a SubscribeResponse ({error}): {text}"))?
        .transcode_to()
        .map_err(|error| format!("does not transcode ({error}): {text}"))
}

/// The ids and cursors of `events`, in order.
fn positions(events: &[WatchEvent]) -> Vec<(String, String)> {
    events
        .iter()
        .map(|event| (event.id.clone(), event.cursor.clone()))
        .collect()
}

fn ids(events: &[WatchEvent]) -> Vec<String> {
    events.iter().map(|event| event.id.clone()).collect()
}

#[tokio::test]
async fn an_http_subscriber_gets_the_events_appended_after_it_subscribed_in_log_order_as_a_grpc_subscriber_does()
 {
    let plane = Plane::start().await;
    let before = [plane.append().await, plane.append().await];

    let mut subscribers = [
        plane.subscribe_grpc(SubscribeRequest::default()).await,
        plane.subscribe_http("", false).await,
        plane.subscribe_http("", true).await,
    ];
    for subscriber in &mut subscribers {
        assert!(
            subscriber.caught_up().await.is_empty(),
            "a stream started now sends no stored event"
        );
    }

    let mut appended = Vec::new();
    for _ in 0..3 {
        appended.push(plane.append().await);
    }
    let mut seen = Vec::new();
    for subscriber in &mut subscribers {
        let events = subscriber.events(3).await;
        assert_eq!(ids(&events), appended, "the appended events, in log order");
        assert!(
            events.iter().all(|event| !before.contains(&event.id)),
            "no event appended before the subscription"
        );
        seen.push(positions(&events));
    }
    assert_eq!(seen[1], seen[0], "NDJSON matches gRPC in ids and cursors");
    assert_eq!(seen[2], seen[0], "SSE matches gRPC in ids and cursors");

    drop(subscribers);
    plane.stop().await;
}

#[tokio::test]
async fn a_resumed_http_subscription_gets_the_events_after_its_cursor_and_none_before() {
    let plane = Plane::start().await;
    let mut appended = Vec::new();
    for _ in 0..5 {
        appended.push(plane.append().await);
    }
    let mut oldest = plane
        .subscribe_grpc(SubscribeRequest {
            start: Some(subscribe_request::Start::StartAt(StartAt::Oldest.into())),
            ..SubscribeRequest::default()
        })
        .await;
    let stored = oldest.caught_up().await;
    assert_eq!(
        ids(&stored),
        appended,
        "every stored event, from the oldest"
    );
    let after = stored[1].cursor.clone();

    let mut grpc = plane
        .subscribe_grpc(SubscribeRequest {
            start: Some(subscribe_request::Start::After(after.clone())),
            ..SubscribeRequest::default()
        })
        .await;
    let mut ndjson = plane
        .subscribe_http(&format!("?after={after}"), false)
        .await;
    let over_grpc = grpc.caught_up().await;
    let over_http = ndjson.caught_up().await;
    assert_eq!(
        ids(&over_http),
        appended[2..],
        "events three to five, then CAUGHT_UP"
    );
    assert_eq!(
        positions(&over_http),
        positions(&over_grpc),
        "the same as a gRPC resume from the cursor"
    );

    drop((oldest, grpc, ndjson));
    plane.stop().await;
}

#[tokio::test]
async fn a_dropped_http_stream_frees_its_slot() {
    let plane = Plane::start().await;
    let mut held = Vec::new();
    for _ in 0..STREAMS_MAX {
        let mut subscriber = plane.subscribe_http("?heartbeat_seconds=5", false).await;
        subscriber.next().await;
        held.push(subscriber);
    }

    let refused = plane.get("?heartbeat_seconds=5", false).await;
    assert_eq!(refused.status().as_u16(), 429, "every slot is taken");
    drop(refused);
    let mut client = plane.grpc().await;
    let refused = within(
        "the gRPC answer",
        client.subscribe(SubscribeRequest::default()),
    )
    .await
    .expect_err("every slot is taken");
    assert_eq!(refused.code(), Code::ResourceExhausted);

    drop(held.pop());
    let deadline = Instant::now() + Duration::from_secs(20);
    let accepted = loop {
        match within(
            "the gRPC answer",
            client.subscribe(SubscribeRequest::default()),
        )
        .await
        {
            Ok(stream) => break stream.into_inner(),
            Err(status) if status.code() == Code::ResourceExhausted => {
                assert!(
                    Instant::now() < deadline,
                    "the dropped HTTP stream's slot is still held after 20 seconds"
                );
                sleep(Duration::from_millis(250)).await;
            }
            Err(status) => panic!("an unexpected refusal: {:?}", status.code()),
        }
    };

    drop(held);
    drop(accepted);
    plane.stop().await;
}
