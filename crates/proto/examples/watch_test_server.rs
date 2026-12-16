//! A canned `WatchService` to test watch clients against, such as the Connect-ES client of the
//! console MCP, before they meet the real service.
//!
//! It binds an ephemeral port on `127.0.0.1` only and serves gRPC over h2c (HTTP/2 without
//! TLS), with an HTTP/2 keepalive of 20 seconds for both the interval and the timeout.
//!
//! Its stdout holds exactly one line: the decimal port, flushed as soon as the listener is
//! bound. Anything else it writes goes to stderr. It serves until it is killed.
//!
//! `Subscribe` ignores its request, sends three `github.webhook` events and a `CAUGHT_UP` mark
//! carrying the third event's cursor, and then holds the stream open without sending anything
//! more. `GetServerInfo`, `ListWatchEvents` and `GetWatchEvent` answer `UNIMPLEMENTED`.
//!
//! Run it with `cargo run -p mintswarm-proto --example watch_test_server`.

use std::io::Write;
use std::net::Ipv4Addr;
use std::time::Duration;

use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::watch::v1::watch_service_server::{WatchService, WatchServiceServer};
use mintswarm_proto::watch::v1::{
    GetServerInfoRequest, GetServerInfoResponse, GetWatchEventRequest, GetWatchEventResponse,
    GitHubWebhook, ListWatchEventsRequest, ListWatchEventsResponse, Mark, MarkKind,
    SubscribeRequest, SubscribeResponse, WatchEvent, subscribe_response, watch_event,
};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tonic::codegen::tokio_stream::StreamExt;
use tonic::codegen::tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status};

/// The HTTP/2 keepalive interval and timeout; mirrors `GRPC_KEEPALIVE` of the real service in
/// `mintswarm-core`.
const KEEPALIVE: Duration = Duration::from_secs(20);

/// The kind of every canned event.
const KIND: &str = "github.webhook";

/// The store epoch of the canned cursors.
const STORE_EPOCH: &str = "0193a5b0-0000-7000-8000-000000000000";

/// The ids of the three canned events, UUIDv7-shaped, in commit order.
const IDS: [&str; 3] = [
    "0193a5b0-1000-7000-8000-000000000001",
    "0193a5b0-2000-7000-8000-000000000002",
    "0193a5b0-3000-7000-8000-000000000003",
];

/// The GitHub delivery ids of the three canned events.
const DELIVERIES: [&str; 3] = [
    "11111111-1111-1111-1111-111111111111",
    "22222222-2222-2222-2222-222222222222",
    "33333333-3333-3333-3333-333333333333",
];

/// The `at` of the first canned event, in seconds since the Unix epoch; each next one is a
/// second later.
const FIRST_AT: i64 = 1_764_000_000;

/// The cursor of the canned event `index`: `<store_epoch>.<id>`.
fn cursor(index: usize) -> String {
    format!("{STORE_EPOCH}.{}", IDS[index])
}

/// The three canned events, each with a `GitHubWebhook` body to match its kind.
fn events() -> [WatchEvent; 3] {
    std::array::from_fn(|index| WatchEvent {
        cursor: cursor(index),
        id: IDS[index].to_owned(),
        at: Some(Timestamp {
            seconds: FIRST_AT + i64::try_from(index).unwrap_or_default(),
            nanos: 0,
        }),
        kind: KIND.to_owned(),
        summary: format!("{KIND} issue_comment created (canned event {})", index + 1),
        body: Some(watch_event::Body::GithubWebhook(GitHubWebhook {
            delivery: DELIVERIES[index].to_owned(),
            event: "issue_comment".to_owned(),
            action: "created".to_owned(),
            ..Default::default()
        })),
        ..Default::default()
    })
}

/// The canned service.
struct TestWatch;

#[tonic::async_trait]
impl WatchService for TestWatch {
    async fn get_server_info(
        &self,
        _request: Request<GetServerInfoRequest>,
    ) -> Result<Response<GetServerInfoResponse>, Status> {
        Err(Status::unimplemented(
            "the watch test server serves Subscribe only",
        ))
    }

    type SubscribeStream = tonic::codegen::BoxStream<SubscribeResponse>;

    async fn subscribe(
        &self,
        _request: Request<SubscribeRequest>,
    ) -> Result<Response<Self::SubscribeStream>, Status> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let messages = events()
            .into_iter()
            .map(subscribe_response::Message::Event)
            .chain([subscribe_response::Message::Mark(Mark {
                kind: MarkKind::CaughtUp.into(),
                cursor: cursor(IDS.len() - 1),
                ..Default::default()
            })]);
        for message in messages {
            // The receiver is still held here, so the send cannot fail.
            let _ = sender.send(SubscribeResponse {
                message: Some(message),
            });
        }
        // Keeping the sender alive keeps the stream open: it never ends on its own.
        tokio::spawn(async move {
            let _sender = sender;
            std::future::pending::<()>().await;
        });
        Ok(Response::new(Box::pin(
            UnboundedReceiverStream::new(receiver).map(Ok),
        )))
    }

    async fn list_watch_events(
        &self,
        _request: Request<ListWatchEventsRequest>,
    ) -> Result<Response<ListWatchEventsResponse>, Status> {
        Err(Status::unimplemented(
            "the watch test server serves Subscribe only",
        ))
    }

    async fn get_watch_event(
        &self,
        _request: Request<GetWatchEventRequest>,
    ) -> Result<Response<GetWatchEventResponse>, Status> {
        Err(Status::unimplemented(
            "the watch test server serves Subscribe only",
        ))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{port}")?;
    stdout.flush()?;
    drop(stdout);
    eprintln!("watch test server: serving on 127.0.0.1:{port} over h2c");
    Server::builder()
        .http2_keepalive_interval(Some(KEEPALIVE))
        .http2_keepalive_timeout(Some(KEEPALIVE))
        .add_service(WatchServiceServer::new(TestWatch))
        .serve_with_incoming(TcpIncoming::from(listener))
        .await?;
    Ok(())
}
