//! The session listener against the real watch service: `serve::host` over a `MemoryWatchLog`
//! on a loopback socket, and `node` running a copy of the bundled
//! `build/mcp/session-plugin/listener.mjs` from a temporary directory, so the bundle reads no
//! `.proto` file and no `node_modules`. The test reads the listener's JSON lines from its
//! stdout. Where a case restarts the host or needs silence, the listener talks through a
//! loopback proxy that records each connection's client bytes, can switch its upstream, and can
//! stall the connections open at the time while it forwards new ones.
//!
//! A missing `node` or bundle fails the test; build the bundle with `pnpm --dir mcp build`.
//! Compiled only with the `listener-interop` feature, which the `rust-test-listener-interop`
//! gate turns on after it builds the bundle.
#![cfg(feature = "listener-interop")]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::watch::{
    MemoryWatchLog, ProjectSenders, Retention, Senders, WEBHOOK_KIND, WatchLog,
};
use mintswarm_proto::watch::v1::WatchEvent;
use mintswarm_server::serve::{ApiListener, ServeError, host};
use mintswarm_server::webhooks::{Limits, Receiver, Secret, bind};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// How long a live event may take to reach the listener: the host's head poll is 1 second.
const EVENT_WAIT: Duration = Duration::from_secs(3);

/// How long the listener may take to connect and write its first lines.
const START_WAIT: Duration = Duration::from_secs(10);

fn loopback() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 0))
}

/// The bundled listener, which the gate builds before it runs this test.
fn bundle() -> PathBuf {
    // gate-inputs: none
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root");
    let bundle = root.join("build/mcp/session-plugin/listener.mjs");
    assert!(
        bundle.is_file(),
        "the listener bundle {} is missing: build it with `pnpm --dir mcp build`",
        bundle.display()
    );
    bundle
}

/// Fails unless `node` runs.
fn require_node() {
    let ran = std::process::Command::new("node")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    assert!(ran, "node is needed to run the session listener");
}

/// `serve::host` over `store` on its own loopback socket.
struct Host {
    addr: SocketAddr,
    receiver: Receiver,
    task: JoinHandle<Result<(), ServeError>>,
}

async fn start_host(store: &Arc<MemoryWatchLog>) -> Host {
    let secret = Secret::new(b"a test secret".to_vec()).expect("the secret is not empty");
    let (receiver, deliveries) = Receiver::channel(secret, Limits::default());
    let listener = bind(loopback()).await.expect("a port");
    let addr = listener.local_addr().expect("bound");
    let retention = Retention::new(Duration::from_secs(86_400), 100).expect("valid retention");
    let task = tokio::spawn(host(
        Arc::clone(store),
        ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
        deliveries,
        ApiListener::watch_only(listener),
        retention,
        None,
        |_| {},
    ));
    Host {
        addr,
        receiver,
        task,
    }
}

/// Appends an event whose summary is `name`, and gives its cursor.
async fn append(store: &MemoryWatchLog, name: &str) -> String {
    let event = WatchEvent {
        kind: WEBHOOK_KIND.to_owned(),
        summary: name.to_owned(),
        ..WatchEvent::default()
    };
    store
        .append(event, Vec::new(), None, SystemTime::now())
        .await
        .expect("the store appends");
    store
        .head()
        .await
        .expect("the store reads")
        .expect("an event is stored")
        .to_string()
}

/// One proxied connection: the client's bytes, and the switch that stalls it.
struct Connection {
    client_bytes: Arc<Mutex<Vec<u8>>>,
    stall: watch::Sender<bool>,
}

#[derive(Default)]
struct ProxyState {
    upstream: Option<SocketAddr>,
    connections: Vec<Connection>,
}

/// A loopback TCP proxy at a fixed address in front of a switchable upstream.
struct Proxy {
    addr: SocketAddr,
    state: Arc<Mutex<ProxyState>>,
}

impl Proxy {
    async fn start(upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind(loopback()).await.expect("a port");
        let addr = listener.local_addr().expect("bound");
        let state = Arc::new(Mutex::new(ProxyState {
            upstream: Some(upstream),
            connections: Vec::new(),
        }));
        tokio::spawn(accept(listener, Arc::clone(&state)));
        Self { addr, state }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, ProxyState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn switch(&self, upstream: SocketAddr) {
        self.state().upstream = Some(upstream);
    }

    /// Stalls every connection open now; later ones are forwarded.
    fn stall(&self) {
        for connection in &self.state().connections {
            connection.stall.send_replace(true);
        }
    }

    fn connections(&self) -> usize {
        self.state().connections.len()
    }

    /// The client bytes of the connections from the `from`th on.
    fn client_bytes_from(&self, from: usize) -> Vec<Vec<u8>> {
        self.state()
            .connections
            .iter()
            .skip(from)
            .map(|connection| {
                connection
                    .client_bytes
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone()
            })
            .collect()
    }
}

async fn accept(listener: TcpListener, state: Arc<Mutex<ProxyState>>) {
    loop {
        let Ok((client, _)) = listener.accept().await else {
            return;
        };
        let upstream = state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upstream;
        let Some(upstream) = upstream else {
            continue;
        };
        let Ok(server) = TcpStream::connect(upstream).await else {
            // The client sees its connection close, as a refused connection would end.
            continue;
        };
        let client_bytes = Arc::new(Mutex::new(Vec::new()));
        let (stall, stalled) = watch::channel(false);
        state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .push(Connection {
                client_bytes: Arc::clone(&client_bytes),
                stall,
            });
        let (client_read, client_write) = client.into_split();
        let (server_read, server_write) = server.into_split();
        tokio::spawn(pipe(
            client_read,
            server_write,
            Some(client_bytes),
            stalled.clone(),
        ));
        tokio::spawn(pipe(server_read, client_write, None, stalled));
    }
}

/// Copies `from` to `to`, recording into `record`, until either ends; once stalled it holds
/// both open and forwards nothing.
async fn pipe(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    record: Option<Arc<Mutex<Vec<u8>>>>,
    mut stalled: watch::Receiver<bool>,
) {
    let mut buffer = vec![0_u8; 16 * 1024];
    loop {
        let read = tokio::select! {
            read = from.read(&mut buffer) => Some(read),
            // `None` once stalled; a dropped switch reads as the end of the input.
            stall = stalled.wait_for(|stalled| *stalled) => stall.is_err().then_some(Ok(0)),
        };
        let Some(read) = read else {
            std::future::pending::<()>().await;
            return;
        };
        let count = match read {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        if *stalled.borrow() {
            std::future::pending::<()>().await;
        }
        if let Some(record) = &record {
            record
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(&buffer[..count]);
        }
        if to.write_all(&buffer[..count]).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
}

/// One line the listener wrote, with when it arrived.
struct Line {
    at: Instant,
    value: Value,
}

impl Line {
    fn status(&self) -> Option<&str> {
        self.value.get("status").and_then(Value::as_str)
    }

    fn mark(&self) -> Option<&str> {
        self.value.pointer("/mark/kind").and_then(Value::as_str)
    }

    fn mark_cursor(&self) -> Option<&str> {
        self.value.pointer("/mark/cursor").and_then(Value::as_str)
    }

    /// The summary of an event line.
    fn event(&self) -> Option<&str> {
        self.value.pointer("/event/summary").and_then(Value::as_str)
    }

    fn event_cursor(&self) -> Option<&str> {
        self.value.pointer("/event/cursor").and_then(Value::as_str)
    }

    fn is_server(&self) -> bool {
        self.value.get("server").is_some()
    }
}

/// The listener running as a child process.
struct Listener {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::UnboundedReceiver<Line>,
    _dir: TempDir,
}

impl Listener {
    /// Runs `node` on a copy of the bundle with `args`, its stdin piped and held open.
    fn spawn(args: &[&str]) -> Self {
        require_node();
        let dir = tempfile::tempdir().expect("a temporary directory");
        let copy = dir.path().join("listener.mjs");
        std::fs::copy(bundle(), &copy).expect("the bundle copies");
        let mut child = Command::new("node")
            .arg(&copy)
            .args(args)
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Piped, not inherited, so a child outliving its test holds no handle of the runner's.
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("node starts");
        let stdin = child.stdin.take();
        let stderr = child.stderr.take().expect("a piped stderr");
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(text)) = reader.next_line().await {
                eprintln!("listener: {text}");
            }
        });
        let stdout = child.stdout.take().expect("a piped stdout");
        let (tx, lines) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(text)) = reader.next_line().await {
                let value = serde_json::from_str(&text)
                    .unwrap_or_else(|error| panic!("a JSON line, not {text:?}: {error}"));
                if tx
                    .send(Line {
                        at: Instant::now(),
                        value,
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            _dir: dir,
        }
    }

    /// The next line, within `within`.
    async fn next(&mut self, within: Duration) -> Line {
        timeout(within, self.lines.recv())
            .await
            .unwrap_or_else(|_| panic!("a line within {within:?}"))
            .expect("the listener's stdout is open")
    }

    /// The lines up to and including the first that `until` holds for, within `within`.
    async fn read_until(&mut self, within: Duration, until: impl Fn(&Line) -> bool) -> Vec<Line> {
        let deadline = Instant::now() + within;
        let mut lines = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self.next(left).await;
            let done = until(&line);
            lines.push(line);
            if done {
                return lines;
            }
        }
    }

    /// The exit code, within `within`.
    async fn exit_code(&mut self, within: Duration) -> Option<i32> {
        timeout(within, self.child.wait())
            .await
            .unwrap_or_else(|_| panic!("an exit within {within:?}"))
            .expect("the child is waited on")
            .code()
    }
}

fn events(lines: &[Line]) -> Vec<&str> {
    lines.iter().filter_map(Line::event).collect()
}

/// The last non-empty cursor among `lines`' events, `CAUGHT_UP` and `HEARTBEAT` marks.
fn last_cursor(lines: &[Line]) -> String {
    lines
        .iter()
        .filter_map(|line| line.event_cursor().or_else(|| line.mark_cursor()))
        .rfind(|cursor| !cursor.is_empty())
        .expect("a written cursor")
        .to_owned()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[tokio::test(flavor = "multi_thread")]
async fn streams_the_server_events_caught_up_and_a_heartbeat_after_five_seconds() {
    let store = Arc::new(MemoryWatchLog::new());
    let first = append(&store, "first").await;
    append(&store, "second").await;
    let host = start_host(&store).await;
    let url = format!("http://{}", host.addr);
    let mut listener = Listener::spawn(&[
        "--plane",
        &url,
        "--after",
        &first,
        "--heartbeat-seconds",
        "5",
    ]);

    let lines = listener
        .read_until(START_WAIT, |line| {
            line.mark() == Some("MARK_KIND_CAUGHT_UP")
        })
        .await;
    assert!(lines[0].is_server(), "the server line comes first");
    assert_eq!(lines[1].status(), Some("connected"));
    assert_eq!(events(&lines), ["second"], "only the events after --after");

    append(&store, "third").await;
    let live = listener.next(EVENT_WAIT).await;
    assert_eq!(live.event(), Some("third"));

    let heartbeat = listener.next(Duration::from_secs(10)).await;
    assert_eq!(heartbeat.mark(), Some("MARK_KIND_HEARTBEAT"));
    let quiet = heartbeat.at.duration_since(live.at);
    assert!(
        (Duration::from_millis(4_500)..=Duration::from_secs(8)).contains(&quiet),
        "a heartbeat 5 seconds after the last message, not {quiet:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_after_the_stream_starts_now() {
    let store = Arc::new(MemoryWatchLog::new());
    append(&store, "before").await;
    let host = start_host(&store).await;
    let url = format!("http://{}", host.addr);
    let mut listener = Listener::spawn(&["--plane", &url]);

    let mut lines = listener
        .read_until(START_WAIT, |line| {
            line.mark() == Some("MARK_KIND_CAUGHT_UP")
        })
        .await;
    append(&store, "after").await;
    lines.extend(
        listener
            .read_until(EVENT_WAIT, |line| line.event().is_some())
            .await,
    );
    assert_eq!(events(&lines), ["after"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_heartbeat_below_five_seconds_is_refused() {
    let mut listener =
        Listener::spawn(&["--plane", "http://127.0.0.1:1", "--heartbeat-seconds", "4"]);
    let code = listener.exit_code(START_WAIT).await;
    assert_ne!(code, Some(0), "the listener exits non-zero");
    assert!(listener.lines.recv().await.is_none(), "no line is written");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_unavailable_it_resumes_after_its_last_cursor_without_repeat_or_skip() {
    let store = Arc::new(MemoryWatchLog::new());
    append(&store, "old").await;
    let first_host = start_host(&store).await;
    let proxy = Proxy::start(first_host.addr).await;
    let url = proxy.url();
    let mut listener = Listener::spawn(&["--plane", &url]);

    let mut lines = listener
        .read_until(START_WAIT, |line| {
            line.mark() == Some("MARK_KIND_CAUGHT_UP")
        })
        .await;
    append(&store, "one").await;
    lines.extend(
        listener
            .read_until(EVENT_WAIT, |line| line.event().is_some())
            .await,
    );
    let cursor = last_cursor(&lines);

    first_host.receiver.close_queue();
    let ended = listener
        .read_until(Duration::from_secs(10), |line| line.status().is_some())
        .await;
    let reconnecting = ended.last().expect("a line");
    assert_eq!(reconnecting.status(), Some("reconnecting"));
    assert_eq!(
        reconnecting.value.get("code").and_then(Value::as_str),
        Some("UNAVAILABLE")
    );
    lines.extend(ended);
    let _ = first_host.task.await;

    let before = proxy.connections();
    append(&store, "two").await;
    let second_host = start_host(&store).await;
    proxy.switch(second_host.addr);

    let resumed = listener
        .read_until(Duration::from_secs(20), |line| line.event().is_some())
        .await;
    assert!(
        resumed.iter().any(Line::is_server),
        "a new server line before the resumed stream"
    );
    lines.extend(resumed);
    lines.extend(
        listener
            .read_until(EVENT_WAIT, |line| {
                line.mark() == Some("MARK_KIND_CAUGHT_UP")
            })
            .await,
    );
    assert_eq!(
        events(&lines),
        ["one", "two"],
        "each event once, none skipped"
    );
    let reconnected = proxy.client_bytes_from(before);
    assert!(
        reconnected
            .iter()
            .any(|bytes| contains(bytes, cursor.as_bytes())),
        "the reconnect resumes after {cursor}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn after_fifteen_seconds_of_silence_it_reconnects_and_resumes_after_its_last_cursor() {
    let store = Arc::new(MemoryWatchLog::new());
    append(&store, "stored").await;
    let host = start_host(&store).await;
    let proxy = Proxy::start(host.addr).await;
    let url = proxy.url();
    let mut listener = Listener::spawn(&["--plane", &url, "--heartbeat-seconds", "5"]);

    let lines = listener
        .read_until(START_WAIT, |line| {
            line.mark() == Some("MARK_KIND_CAUGHT_UP")
        })
        .await;
    proxy.stall();
    let stalled_at = lines.last().expect("a line").at;
    let cursor = last_cursor(&lines);
    let before = proxy.connections();

    let silent = listener
        .read_until(Duration::from_secs(30), |line| line.status().is_some())
        .await;
    let reconnecting = silent.last().expect("a line");
    assert_eq!(reconnecting.status(), Some("reconnecting"));
    let quiet = reconnecting.at.duration_since(stalled_at);
    assert!(
        (Duration::from_millis(14_500)..=Duration::from_secs(22)).contains(&quiet),
        "a reconnect 15 seconds after the last message, not {quiet:?}"
    );

    let resumed = listener
        .read_until(START_WAIT, |line| {
            line.mark() == Some("MARK_KIND_CAUGHT_UP")
        })
        .await;
    assert!(resumed.iter().any(Line::is_server), "a new server line");
    assert_eq!(events(&resumed), Vec::<&str>::new(), "no event is repeated");
    let reconnected = proxy.client_bytes_from(before);
    assert!(
        reconnected
            .iter()
            .any(|bytes| contains(bytes, cursor.as_bytes())),
        "the reconnect resumes after {cursor}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_after_stops_with_invalid_argument() {
    let store = Arc::new(MemoryWatchLog::new());
    let host = start_host(&store).await;
    let url = format!("http://{}", host.addr);
    let mut listener = Listener::spawn(&["--plane", &url, "--after", "not-a-cursor"]);

    let lines = listener
        .read_until(START_WAIT, |line| line.status().is_some())
        .await;
    let stopped = lines.last().expect("a line");
    assert_eq!(stopped.status(), Some("stopped"));
    assert_eq!(
        stopped.value.get("code").and_then(Value::as_str),
        Some("INVALID_ARGUMENT")
    );
    assert_eq!(listener.exit_code(START_WAIT).await, Some(1));
}

#[tokio::test(flavor = "multi_thread")]
async fn it_exits_when_its_stdin_closes() {
    let store = Arc::new(MemoryWatchLog::new());
    let host = start_host(&store).await;
    let url = format!("http://{}", host.addr);
    let mut listener = Listener::spawn(&["--plane", &url]);

    let first = listener.next(START_WAIT).await;
    assert!(first.is_server());
    drop(listener.stdin.take());
    assert_eq!(
        listener.exit_code(Duration::from_secs(3)).await,
        Some(0),
        "the listener exits once its stdin closes"
    );
}
