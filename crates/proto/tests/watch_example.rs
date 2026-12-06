//! The `watch_test_server` example, end to end: the test spawns the built example, reads the
//! port from its one stdout line, and a tonic client receives three `github.webhook` events and
//! then a `CAUGHT_UP` mark from it over h2c, with the stream held open after them. The example
//! accepts no connection on any address but `127.0.0.1`.
//!
//! The example is found in the `examples/` directory of the profile this test was built in.
//! A whole-package test run, which is what the gates run, builds the package's examples and
//! so always rebuilds it. A run filtered to this target (`--test watch_example`) does not:
//! it fails when the example was never built, and can test a stale one otherwise.

#![cfg(test)]

use std::io::{BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use mintswarm_proto::watch::v1::watch_service_client::WatchServiceClient;
use mintswarm_proto::watch::v1::{
    GetServerInfoRequest, MarkKind, SubscribeRequest, SubscribeResponse, subscribe_response,
    watch_event,
};
use tokio::time::timeout;
use tonic::Streaming;
use tonic::transport::{Channel, Endpoint};

/// The example's name, as cargo names its binary.
const EXAMPLE: &str = "watch_test_server";

/// The example's canned cursors, in order.
const CURSORS: [&str; 3] = [
    "0193a5b0-0000-7000-8000-000000000000.0193a5b0-1000-7000-8000-000000000001",
    "0193a5b0-0000-7000-8000-000000000000.0193a5b0-2000-7000-8000-000000000002",
    "0193a5b0-0000-7000-8000-000000000000.0193a5b0-3000-7000-8000-000000000003",
];

/// How long the example may take to print its port.
const PORT_WAIT: Duration = Duration::from_secs(30);

/// How long each expected stream message may take.
const MESSAGE_WAIT: Duration = Duration::from_secs(10);

/// How long the stream must stay open with nothing more on it.
const HOLD_OPEN: Duration = Duration::from_millis(500);

/// A spawned example, killed and reaped when dropped, on every exit path that unwinds.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The built example: the first ancestor of this test's executable that holds
/// `examples/watch_test_server`, which covers both the `<profile>/deps/` layout and the
/// build-dir layout.
fn example_path() -> PathBuf {
    let exe = std::env::current_exe().expect("the test's own executable path");
    let name = format!("{EXAMPLE}{}", std::env::consts::EXE_SUFFIX);
    exe.ancestors()
        .map(|dir| dir.join("examples").join(&name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "no built {EXAMPLE} above {}; run `cargo build -p mintswarm-proto --example {EXAMPLE}`",
                exe.display()
            )
        })
}

/// A running example and the port it printed. The guard must outlive every use of the port.
struct Running {
    _guard: ChildGuard,
    port: u16,
    /// Receives each further stdout line; the example prints none.
    extra_lines: mpsc::Receiver<String>,
}

/// Spawns the example and reads its port line.
fn spawn_example() -> Running {
    let mut child = Command::new(example_path())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn the example");
    let stdout = child.stdout.take().expect("the example's piped stdout");
    let guard = ChildGuard(child);
    let (lines_tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let line = lines
        .recv_timeout(PORT_WAIT)
        .expect("the example prints its port line");
    let port = line
        .parse::<u16>()
        .unwrap_or_else(|_| panic!("the port line is a decimal port, got {line:?}"));
    Running {
        _guard: guard,
        port,
        extra_lines: lines,
    }
}

/// A client of the example on `port`, over h2c.
async fn client(port: u16) -> WatchServiceClient<Channel> {
    let channel = Endpoint::from_shared(format!("http://127.0.0.1:{port}"))
        .expect("a valid endpoint")
        .connect()
        .await
        .expect("connect to the example over h2c");
    WatchServiceClient::new(channel)
}

/// The next stream message, within [`MESSAGE_WAIT`].
async fn next(stream: &mut Streaming<SubscribeResponse>) -> subscribe_response::Message {
    timeout(MESSAGE_WAIT, stream.message())
        .await
        .expect("a message within the wait")
        .expect("a message, not an error")
        .expect("a message, not the end of the stream")
        .message
        .expect("a message with its case set")
}

/// The host's outbound IPv4 address, when it has one: a UDP `connect` picks the route's
/// source address and sends nothing.
fn outbound_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

#[tokio::test]
async fn the_example_streams_three_events_then_caught_up_and_holds_open() {
    let running = spawn_example();
    assert!(
        running.extra_lines.try_recv().is_err(),
        "the example prints only its port line"
    );

    let mut stream = client(running.port)
        .await
        .subscribe(SubscribeRequest::default())
        .await
        .expect("Subscribe is served")
        .into_inner();

    for expected in CURSORS {
        let subscribe_response::Message::Event(event) = next(&mut stream).await else {
            panic!("an event before the mark");
        };
        assert_eq!(event.cursor, expected);
        assert_eq!(event.kind, "github.webhook");
        assert!(
            matches!(event.body, Some(watch_event::Body::GithubWebhook(_))),
            "a github.webhook event carries a GitHubWebhook body"
        );
    }

    let subscribe_response::Message::Mark(mark) = next(&mut stream).await else {
        panic!("a mark after the three events");
    };
    assert_eq!(mark.kind(), MarkKind::CaughtUp);
    assert_eq!(mark.cursor, CURSORS[2]);

    assert!(
        timeout(HOLD_OPEN, stream.message()).await.is_err(),
        "the stream stays open with nothing more on it"
    );
    assert!(
        running.extra_lines.try_recv().is_err(),
        "the example prints only its port line"
    );

    match outbound_ipv4() {
        Some(ip) if !ip.is_loopback() => {
            let outside = SocketAddr::from((ip, running.port));
            assert!(
                TcpStream::connect_timeout(&outside, Duration::from_secs(2)).is_err(),
                "the example accepts no connection on {outside}"
            );
        }
        _ => eprintln!("no outbound IPv4 address; skipping the loopback-only check"),
    }
}

#[tokio::test]
async fn the_example_leaves_server_info_unimplemented() {
    let running = spawn_example();
    let status = client(running.port)
        .await
        .get_server_info(GetServerInfoRequest {})
        .await
        .expect_err("GetServerInfo is not served");
    assert_eq!(status.code(), tonic::Code::Unimplemented);
}
