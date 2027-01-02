//! Drives the webhook receiver's router in-process.

use std::ffi::OsString;
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use hmac::{Hmac, KeyInit, Mac};
use mintswarm_config::SIGN_IN_EVENTS;
use mintswarm_domain::time::format_rfc3339_utc;
use mintswarm_server::webhooks::{
    APP_LEVEL, App, BODY_LIMIT, DEFAULT_READ_TIMEOUT, Deliveries, DeliveryLog, ENVOY_SUBSCRIBED,
    KEEPER_SUBSCRIBED, Limits, PATH, Receiver, Secret, SecretError, SecretSource, Secrets,
    ServeError, Stopped, Verdict, Writer, bind, delivery_line, load_secret, log_line,
    parse_signature, router, serve, unexpected_line, verify,
};
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt;

const SECRET: &[u8] = b"it's a secret to everybody";

fn signature(key: &[u8], body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    mac.update(body);
    let tag = mac.finalize().into_bytes();
    let hex: String = tag.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256={hex}")
}

fn secret() -> Secret {
    Secret::new(SECRET.to_vec()).expect("the test secret is not empty")
}

struct Fixture {
    dir: TempDir,
    path: PathBuf,
    receiver: Receiver,
    writer: Writer,
}

/// The log after the writer has drained the queue.
struct Done {
    _dir: TempDir,
    path: PathBuf,
}

impl Fixture {
    /// Drops the receiver and waits until the writer has drained the queue to the log.
    async fn finish(self) -> Done {
        drop(self.receiver);
        self.writer
            .finished()
            .await
            .expect("the writer drains the queue");
        Done {
            _dir: self.dir,
            path: self.path,
        }
    }
}

fn fixture() -> Fixture {
    fixture_with(None, Limits::default())
}

/// A fixture whose log starts with `existing`, if given, within `limits`.
fn fixture_with(existing: Option<&str>, limits: Limits) -> Fixture {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("deliveries.jsonl");
    if let Some(existing) = existing {
        std::fs::write(&path, existing).expect("the log is writable");
    }
    let log = DeliveryLog::open(&path).expect("the log opens");
    let (receiver, writer) = Receiver::start(secret(), log, limits);
    Fixture {
        dir,
        path,
        receiver,
        writer,
    }
}

fn request(event: &str, delivery: &str, body: Vec<u8>, signature: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(PATH)
        .header("content-type", "application/json")
        .header("x-github-event", event)
        .header("x-github-delivery", delivery);
    if let Some(signature) = signature {
        builder = builder.header("x-hub-signature-256", signature);
    }
    builder.body(Body::from(body)).expect("a valid request")
}

fn signed(event: &str, delivery: &str, body: &[u8]) -> Request<Body> {
    let signature = signature(SECRET, body);
    request(event, delivery, body.to_vec(), Some(&signature))
}

async fn send(receiver: &Receiver, request: Request<Body>) -> StatusCode {
    router(receiver.clone())
        .oneshot(request)
        .await
        .expect("the router is infallible")
        .status()
}

fn lines(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).expect("the log is readable");
    text.lines()
        .map(|line| serde_json::from_str(line).expect("each line is JSON"))
        .collect()
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("the log is readable")
}

#[tokio::test]
async fn valid_signature_is_accepted_and_logged() {
    let fx = fixture();
    let body = br#"{"action":"opened"}"#;
    assert_eq!(
        send(&fx.receiver, signed("issues", "d-1", body)).await,
        StatusCode::ACCEPTED
    );
    let lines = lines(&fx.finish().await.path);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["delivery"], "d-1");
}

#[tokio::test]
async fn bad_signatures_are_refused_and_not_logged() {
    let fx = fixture();
    let body = br#"{"action":"opened"}"#.to_vec();
    let wrong_key = signature(b"another secret", &body);
    let wrong_body = signature(SECRET, b"{}");
    let cases: [Option<&str>; 7] = [
        None,
        Some(&wrong_key),
        Some(&wrong_body),
        Some(wrong_key.trim_start_matches("sha256=")),
        Some("sha1=0123456789abcdef0123456789abcdef01234567"),
        Some("sha256=zz23456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
        Some("sha256=0123"),
    ];
    for header in cases {
        assert_eq!(
            send(&fx.receiver, request("issues", "d-1", body.clone(), header)).await,
            StatusCode::UNAUTHORIZED,
            "{header:?}"
        );
    }
    assert!(read(&fx.finish().await.path).is_empty());
}

#[test]
fn verify_gives_each_verdict() {
    let secret = secret();
    let body = b"payload";
    let good = signature(SECRET, body);
    assert_eq!(verify(&secret, body, Some(good.as_bytes())), Verdict::Valid);
    assert_eq!(
        verify(
            &secret,
            body,
            Some(good.to_uppercase().replace("SHA256=", "sha256=").as_bytes())
        ),
        Verdict::Valid
    );
    assert_eq!(verify(&secret, body, None), Verdict::Missing);
    assert_eq!(
        verify(&secret, b"other", Some(good.as_bytes())),
        Verdict::Bad
    );
    assert_eq!(verify(&secret, body, Some(b"sha256=")), Verdict::Bad);
}

#[test]
fn parse_signature_reads_only_sha256_hex() {
    let hex = "00ff".repeat(16);
    let parsed = parse_signature(format!("sha256={hex}").as_bytes()).expect("parses");
    assert_eq!(parsed[0], 0x00);
    assert_eq!(parsed[1], 0xff);
    assert_eq!(parse_signature(hex.as_bytes()), None);
    assert_eq!(parse_signature(format!("sha256={hex}0").as_bytes()), None);
    assert_eq!(
        parse_signature(format!("sha256= {}", &hex[1..]).as_bytes()),
        None
    );
}

#[tokio::test]
async fn oversize_body_is_refused_and_not_logged() {
    let fx = fixture();
    let body = vec![b'a'; BODY_LIMIT + 1];
    assert_eq!(
        send(&fx.receiver, signed("push", "d-big", &body)).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert!(read(&fx.finish().await.path).is_empty());
}

#[tokio::test]
async fn body_at_the_limit_is_accepted() {
    let fx = fixture();
    let body = vec![b'a'; BODY_LIMIT];
    assert_eq!(
        send(&fx.receiver, signed("push", "d-max", &body)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(lines(&fx.finish().await.path).len(), 1);
}

#[tokio::test]
async fn ping_and_unknown_events_are_logged() {
    let fx = fixture();
    for event in ["ping", "made_up_event"] {
        assert_eq!(
            send(
                &fx.receiver,
                signed(event, event, br#"{"zen":"Keep it simple."}"#)
            )
            .await,
            StatusCode::ACCEPTED
        );
    }
    let events: Vec<Value> = lines(&fx.finish().await.path)
        .into_iter()
        .map(|line| line["event"].clone())
        .collect();
    assert_eq!(events, [json!("ping"), json!("made_up_event")]);
}

#[tokio::test]
async fn delivery_is_appended_after_existing_lines() {
    let fx = fixture_with(Some("{\"earlier\":true}\n"), Limits::default());
    assert_eq!(
        send(&fx.receiver, signed("issues", "d-2", b"{}")).await,
        StatusCode::ACCEPTED
    );
    let lines = lines(&fx.finish().await.path);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], json!({"earlier": true}));
    assert_eq!(lines[1]["delivery"], "d-2");
}

#[tokio::test]
async fn a_fragment_left_by_an_earlier_process_is_ended_before_the_next_line() {
    let fx = fixture_with(Some("{\"partial\":"), Limits::default());
    assert_eq!(
        send(&fx.receiver, signed("issues", "d-after-crash", b"{}")).await,
        StatusCode::ACCEPTED
    );
    let text = std::fs::read_to_string(&fx.finish().await.path).expect("the log is readable");
    let mut lines = text.lines();
    assert!(
        lines
            .next()
            .is_some_and(|line| serde_json::from_str::<Value>(line).is_err()),
        "the fragment stays a line of its own"
    );
    let next: Value =
        serde_json::from_str(lines.next().expect("a second line")).expect("it is JSON");
    assert_eq!(next["delivery"], "d-after-crash");
    assert_eq!(lines.next(), None);
}

#[tokio::test]
async fn concurrent_deliveries_give_whole_lines() {
    let fx = fixture();
    let big = json!({"blob": "x".repeat(1 << 20)}).to_string();
    let (first, second) = tokio::join!(
        send(&fx.receiver, signed("push", "d-a", big.as_bytes())),
        send(&fx.receiver, signed("push", "d-b", big.as_bytes())),
    );
    assert_eq!(
        (first, second),
        (StatusCode::ACCEPTED, StatusCode::ACCEPTED)
    );
    let mut deliveries: Vec<Value> = lines(&fx.finish().await.path)
        .into_iter()
        .map(|line| line["delivery"].clone())
        .collect();
    deliveries.sort_by_key(|value| value.to_string());
    assert_eq!(deliveries, [json!("d-a"), json!("d-b")]);
}

/// A request whose body never arrives, so the receiver holds its permit until it is dropped.
fn stalled(delivery: &str) -> Request<Body> {
    let body = Body::from_stream(tokio_stream::pending::<io::Result<Bytes>>());
    Request::post(PATH)
        .header("x-github-event", "push")
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", signature(SECRET, b""))
        .body(body)
        .expect("a valid request")
}

#[tokio::test]
async fn requests_over_the_limit_are_refused_until_one_finishes() {
    let fx = fixture_with(
        None,
        Limits {
            in_flight: 2,
            ..Limits::default()
        },
    );
    let receiver = fx.receiver.clone();
    let held: Vec<_> = ["d-held-1", "d-held-2"]
        .into_iter()
        .map(|delivery| tokio::spawn(send_owned(receiver.clone(), stalled(delivery))))
        .collect();
    let mut refused = false;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        let status = send(&receiver, signed("push", "d-over", b"{}")).await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            refused = true;
            break;
        }
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "until both are held, it is accepted"
        );
    }
    assert!(refused, "a request over the limit gets 429");
    for task in &held {
        task.abort();
    }
    for task in held {
        let _ = task.await;
    }
    assert_eq!(
        send(&receiver, signed("push", "d-after", b"{}")).await,
        StatusCode::ACCEPTED,
        "the permits come back when the held requests end"
    );
    drop(receiver);
    let logged: Vec<Value> = lines(&fx.finish().await.path)
        .into_iter()
        .map(|line| line["delivery"].clone())
        .collect();
    assert_eq!(logged.last(), Some(&json!("d-after")));
    assert!(!logged.contains(&json!("d-held-1")) && !logged.contains(&json!("d-held-2")));
}

async fn send_owned(receiver: Receiver, request: Request<Body>) -> StatusCode {
    send(&receiver, request).await
}

#[tokio::test(start_paused = true)]
async fn a_stalled_body_gets_408_at_the_deadline_and_frees_its_permit() {
    let fx = fixture_with(
        None,
        Limits {
            in_flight: 1,
            ..Limits::default()
        },
    );
    let receiver = fx.receiver.clone();
    let held = tokio::spawn(send_owned(receiver.clone(), stalled("d-stalled")));
    tokio::task::yield_now().await;
    tokio::time::advance(DEFAULT_READ_TIMEOUT - Duration::from_secs(1)).await;
    assert_eq!(
        send(&receiver, signed("push", "d-early", b"{}")).await,
        StatusCode::TOO_MANY_REQUESTS,
        "before the deadline the stalled request still holds the only permit"
    );
    // The writer runs on a blocking thread, which keeps a paused clock from advancing by itself.
    tokio::time::advance(Duration::from_secs(1)).await;
    for _ in 0..100 {
        if held.is_finished() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(held.is_finished(), "the deadline ends the stalled request");
    assert_eq!(
        held.await.expect("the stalled request ends"),
        StatusCode::REQUEST_TIMEOUT,
        "the stalled request is refused at the deadline"
    );
    assert_eq!(
        send(&receiver, signed("push", "d-late", b"{}")).await,
        StatusCode::ACCEPTED,
        "its permit is free again"
    );
    drop(receiver);
    let logged: Vec<Value> = lines(&fx.finish().await.path)
        .into_iter()
        .map(|line| line["delivery"].clone())
        .collect();
    assert_eq!(logged, [json!("d-late")]);
}

/// A writer into a shared buffer whose first write tells `started` and then waits for `release`.
struct Gated {
    buffer: Arc<Mutex<Vec<u8>>>,
    started: Option<mpsc::Sender<()>>,
    release: mpsc::Receiver<()>,
}

impl Write for Gated {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Some(started) = self.started.take() {
            started.send(()).expect("the test waits for the start");
            self.release.recv().expect("the test releases the writer");
        }
        self.buffer
            .lock()
            .expect("the buffer lock")
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_full_queue_is_refused_and_a_bad_signature_never_reaches_it() {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let log = DeliveryLog::with_writer(
        PathBuf::from("deliveries.jsonl"),
        Gated {
            buffer: Arc::clone(&buffer),
            started: Some(started_tx),
            release: release_rx,
        },
    );
    let limits = Limits {
        queued: 1,
        ..Limits::default()
    };
    let (receiver, writer) = Receiver::start(secret(), log, limits);
    assert_eq!(
        send(&receiver, signed("push", "d-1", b"{}")).await,
        StatusCode::ACCEPTED,
        "the first delivery is answered before it is written"
    );
    tokio::task::spawn_blocking(move || started.recv())
        .await
        .expect("the wait ends")
        .expect("the writer starts on the first delivery");
    assert_eq!(
        send(&receiver, signed("push", "d-2", b"{}")).await,
        StatusCode::ACCEPTED,
        "the second delivery fills the queue"
    );
    assert_eq!(
        send(&receiver, signed("push", "d-3", b"{}")).await,
        StatusCode::TOO_MANY_REQUESTS,
        "a full queue refuses a verified delivery"
    );
    assert_eq!(
        send(&receiver, request("push", "d-4", b"{}".to_vec(), None)).await,
        StatusCode::UNAUTHORIZED,
        "a missing signature is refused before the queue is tried"
    );
    release.send(()).expect("the writer waits for the release");
    drop(receiver);
    writer
        .finished()
        .await
        .expect("the writer drains the queue");
    let text = String::from_utf8(buffer.lock().expect("the buffer lock").clone())
        .expect("the log is UTF-8");
    let deliveries: Vec<Value> = text
        .lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).expect("each line is JSON")["delivery"].clone()
        })
        .collect();
    assert_eq!(deliveries, [json!("d-1"), json!("d-2")]);
}

/// Posts a signed delivery over TCP and gives the response's status code.
async fn post_over_tcp(addr: SocketAddr, delivery: &str, body: &[u8]) -> u16 {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("the receiver accepts");
    let head = format!(
        "POST {PATH} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\n\
         x-github-event: push\r\nx-github-delivery: {delivery}\r\n\
         x-hub-signature-256: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        signature(SECRET, body),
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .await
        .expect("the head is sent");
    stream.write_all(body).await.expect("the body is sent");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .await
        .expect("the response is read");
    let status_line = response.split(|&byte| byte == b'\n').next().unwrap_or(&[]);
    std::str::from_utf8(status_line)
        .ok()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .expect("an HTTP status line")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_drains_the_queue_before_serve_returns() {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let log = DeliveryLog::with_writer(
        PathBuf::from("deliveries.jsonl"),
        Gated {
            buffer: Arc::clone(&buffer),
            started: Some(started_tx),
            release: release_rx,
        },
    );
    let (receiver, writer) = Receiver::start(secret(), log, Limits::default());
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a local port");
    let addr = listener.local_addr().expect("the bound address");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(
        listener,
        receiver,
        writer,
        async {
            let _ = stopped.await;
        },
        std::future::pending(),
    ));

    assert_eq!(post_over_tcp(addr, "d-1", b"{}").await, 202);
    tokio::task::spawn_blocking(move || started.recv())
        .await
        .expect("the wait ends")
        .expect("the writer starts on the first delivery");
    assert_eq!(post_over_tcp(addr, "d-2", b"{}").await, 202);

    stop.send(()).expect("serve waits for the stop");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !server.is_finished(),
        "serve waits while a delivery is still queued"
    );
    release.send(()).expect("the writer waits for the release");
    let stopped = server
        .await
        .expect("serve does not panic")
        .expect("serve stops cleanly");
    assert_eq!(stopped, Stopped::Drained);
    assert_eq!(logged_deliveries(&buffer), [json!("d-1"), json!("d-2")]);
}

/// The `delivery` of each line in `buffer`.
fn logged_deliveries(buffer: &Mutex<Vec<u8>>) -> Vec<Value> {
    let text = String::from_utf8(buffer.lock().expect("the buffer lock").clone())
        .expect("the log is UTF-8");
    text.lines()
        .map(|line| {
            serde_json::from_str::<Value>(line).expect("each line is JSON")["delivery"].clone()
        })
        .collect()
}

/// Opens a connection that sends the start of a request head and then stalls, and gives the
/// receiver time to accept it.
async fn stalled_head(addr: SocketAddr) -> TcpStream {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("the receiver accepts");
    stream
        .write_all(format!("POST {PATH} HTTP/1.1\r\nhost: {addr}\r\n").as_bytes())
        .await
        .expect("the partial head is sent");
    tokio::time::sleep(Duration::from_millis(200)).await;
    stream
}

/// How long the stop tests wait for `serve` before they fail instead of hanging.
const BOUNDED_WAIT: Duration = Duration::from_secs(10);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stalled_head_holds_a_stop_only_until_its_deadline_and_the_queue_is_still_drained() {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let log = DeliveryLog::with_writer(
        PathBuf::from("deliveries.jsonl"),
        Gated {
            buffer: Arc::clone(&buffer),
            started: Some(started_tx),
            release: release_rx,
        },
    );
    let limits = Limits {
        read_timeout: Duration::from_millis(250),
        ..Limits::default()
    };
    let (receiver, writer) = Receiver::start(secret(), log, limits);
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a local port");
    let addr = listener.local_addr().expect("the bound address");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(
        listener,
        receiver,
        writer,
        async {
            let _ = stopped.await;
        },
        std::future::pending(),
    ));

    assert_eq!(post_over_tcp(addr, "d-1", b"{}").await, 202);
    tokio::task::spawn_blocking(move || started.recv())
        .await
        .expect("the wait ends")
        .expect("the writer starts on the first delivery");
    assert_eq!(post_over_tcp(addr, "d-2", b"{}").await, 202);
    let _stalled = stalled_head(addr).await;

    stop.send(()).expect("serve waits for the stop");
    tokio::time::sleep(limits.stop_deadline() * 2).await;
    assert!(
        !server.is_finished(),
        "past the deadline, serve still waits for the queued delivery"
    );
    release.send(()).expect("the writer waits for the release");
    let stopped = tokio::time::timeout(BOUNDED_WAIT, server)
        .await
        .expect("serve returns despite the stalled connection")
        .expect("serve does not panic")
        .expect("serve stops cleanly");
    assert_eq!(stopped, Stopped::DeadlinePassed);
    assert_eq!(logged_deliveries(&buffer), [json!("d-1"), json!("d-2")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn force_ends_the_wait_for_a_stalled_head_before_the_deadline() {
    let fixture = fixture();
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a local port");
    let addr = listener.local_addr().expect("the bound address");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (force, forced) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(
        listener,
        fixture.receiver,
        fixture.writer,
        async {
            let _ = stopped.await;
        },
        async {
            let _ = forced.await;
        },
    ));

    assert_eq!(post_over_tcp(addr, "d-1", b"{}").await, 202);
    let _stalled = stalled_head(addr).await;
    stop.send(()).expect("serve waits for the stop");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !server.is_finished(),
        "serve waits for the stalled connection"
    );
    force.send(()).expect("serve waits for the force");
    let stopped = tokio::time::timeout(BOUNDED_WAIT, server)
        .await
        .expect("serve returns once forced, well before the 20-second deadline")
        .expect("serve does not panic")
        .expect("serve stops cleanly");
    assert_eq!(stopped, Stopped::Forced);
    assert_eq!(lines(&fixture.path)[0]["delivery"], json!("d-1"));
    drop(fixture.dir);
}

#[test]
fn the_stop_deadline_is_twice_the_read_timeout() {
    let limits = Limits {
        read_timeout: Duration::from_secs(7),
        ..Limits::default()
    };
    assert_eq!(limits.stop_deadline(), Duration::from_secs(14));
    assert_eq!(Limits::default().stop_deadline(), DEFAULT_READ_TIMEOUT * 2);
}

/// A writer into a shared buffer that fails once, after taking `take` bytes of a write.
struct FailOnce {
    buffer: Arc<Mutex<Vec<u8>>>,
    fail_after: Option<usize>,
}

impl Write for FailOnce {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut buffer = self.buffer.lock().expect("the buffer lock");
        match self.fail_after.take() {
            Some(0) => Err(io::ErrorKind::StorageFull.into()),
            Some(take) => {
                let take = take.min(bytes.len());
                buffer.extend_from_slice(&bytes[..take]);
                self.fail_after = Some(0);
                Ok(take)
            }
            None => {
                buffer.extend_from_slice(bytes);
                Ok(bytes.len())
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn failing_log(fail_after: usize) -> (DeliveryLog, Arc<Mutex<Vec<u8>>>) {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let writer = FailOnce {
        buffer: Arc::clone(&buffer),
        fail_after: Some(fail_after),
    };
    (
        DeliveryLog::with_writer(PathBuf::from("deliveries.jsonl"), writer),
        buffer,
    )
}

#[test]
fn a_fragment_from_a_failed_write_is_ended_before_the_next_line() {
    let (log, buffer) = failing_log(5);
    assert!(log.append(b"{\"n\":1}\n").is_err(), "the first write fails");
    log.append(b"{\"n\":2}\n")
        .expect("the second write succeeds");
    log.append(b"{\"n\":3}\n")
        .expect("the third write succeeds");
    let text = String::from_utf8(buffer.lock().expect("the buffer lock").clone())
        .expect("the log is UTF-8");
    assert_eq!(text, "{\"n\":\n{\"n\":2}\n{\"n\":3}\n");
}

#[tokio::test]
async fn a_failed_write_is_answered_202_and_later_lines_stay_whole() {
    let (log, buffer) = failing_log(5);
    let (receiver, writer) = Receiver::start(secret(), log, Limits::default());
    for delivery in ["d-1", "d-2"] {
        assert_eq!(
            send(&receiver, signed("push", delivery, b"{}")).await,
            StatusCode::ACCEPTED,
            "{delivery} is answered before it is written"
        );
    }
    drop(receiver);
    writer
        .finished()
        .await
        .expect("the writer drains the queue");
    let text = String::from_utf8(buffer.lock().expect("the buffer lock").clone())
        .expect("the log is UTF-8");
    let mut lines = text.lines();
    assert!(
        lines
            .next()
            .is_some_and(|line| serde_json::from_str::<Value>(line).is_err()),
        "the fragment is a line of its own"
    );
    let second: Value =
        serde_json::from_str(lines.next().expect("a second line")).expect("it is JSON");
    assert_eq!(second["delivery"], "d-2");
    assert_eq!(lines.next(), None);
}

#[test]
fn a_write_that_fails_before_any_byte_adds_no_empty_line() {
    let (log, buffer) = failing_log(0);
    assert!(log.append(b"{\"n\":1}\n").is_err(), "the first write fails");
    log.append(b"{\"n\":2}\n")
        .expect("the second write succeeds");
    assert_eq!(*buffer.lock().expect("the buffer lock"), b"{\"n\":2}\n");
}

#[test]
fn line_has_the_seven_keys_in_order() {
    let mut headers = HeaderMap::new();
    headers.insert("x-github-delivery", "d-3".parse().expect("a header value"));
    headers.insert("x-github-event", "issues".parse().expect("a header value"));
    let payload = json!({
        "action": "opened",
        "installation": {"id": 42, "node_id": "n"},
        "repository": {"full_name": "owner/name", "id": 7},
        "issue": {"body": "two\nlines"},
    });
    let body = serde_json::to_vec_pretty(&payload).expect("serialises");
    let line = log_line("2024-02-29T12:34:56.789Z", &headers, &body);

    assert_eq!(line.last(), Some(&b'\n'));
    assert_eq!(line.iter().filter(|&&byte| byte == b'\n').count(), 1);
    let text = std::str::from_utf8(&line).expect("UTF-8");
    let value: Value = serde_json::from_str(text).expect("JSON");
    assert_eq!(
        value,
        json!({
            "received_at": "2024-02-29T12:34:56.789Z",
            "delivery": "d-3",
            "event": "issues",
            "action": "opened",
            "installation": 42,
            "repository": "owner/name",
            "payload": payload,
        })
    );
    let keys = [
        "received_at",
        "delivery",
        "event",
        "action",
        "installation",
        "repository",
        "payload",
    ];
    let positions: Vec<usize> = keys
        .iter()
        .map(|key| {
            text.find(&format!("\"{key}\":"))
                .expect("the key is present")
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{positions:?}"
    );
}

#[test]
fn delivery_line_from_header_strings_matches_log_line() {
    let mut headers = HeaderMap::new();
    headers.insert("x-github-delivery", "d-5".parse().expect("a header value"));
    headers.insert("x-github-event", "push".parse().expect("a header value"));
    let body = br#"{"action":"x","repository":{"full_name":"o/n"}}"#;
    let at = "2024-02-29T12:34:56.789Z";
    assert_eq!(
        delivery_line(at, Some("d-5"), Some("push"), body),
        log_line(at, &headers, body)
    );
    assert_eq!(
        delivery_line(at, None, None, body),
        log_line(at, &HeaderMap::new(), body)
    );
}

#[test]
fn line_has_nulls_for_what_is_absent() {
    let line = log_line(
        "1970-01-01T00:00:00.000Z",
        &HeaderMap::new(),
        b"{\"zen\":\"z\"}",
    );
    let value: Value = serde_json::from_slice(&line).expect("JSON");
    assert_eq!(
        value,
        json!({
            "received_at": "1970-01-01T00:00:00.000Z",
            "delivery": null,
            "event": null,
            "action": null,
            "installation": null,
            "repository": null,
            "payload": {"zen": "z"},
        })
    );
}

#[test]
fn line_keeps_a_body_that_is_not_json_as_a_string() {
    let line = log_line(
        "1970-01-01T00:00:00.000Z",
        &HeaderMap::new(),
        b"payload=%7B%7D\n",
    );
    assert_eq!(line.iter().filter(|&&byte| byte == b'\n').count(), 1);
    let value: Value = serde_json::from_slice(&line).expect("JSON");
    assert_eq!(value["payload"], "payload=%7B%7D\n");
    assert_eq!(value["action"], Value::Null);
}

#[test]
fn received_at_is_rfc3339_utc_with_milliseconds() {
    let at = |secs: u64, millis: u64| {
        format_rfc3339_utc(UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis))
    };
    assert_eq!(at(0, 0), "1970-01-01T00:00:00.000Z");
    assert_eq!(at(1_709_210_096, 789), "2024-02-29T12:34:56.789Z");
    assert_eq!(at(4_107_542_399, 999), "2100-02-28T23:59:59.999Z");
    assert_eq!(at(4_107_542_400, 1), "2100-03-01T00:00:00.001Z");
    assert_eq!(at(13_574_563_200, 0), "2400-02-29T00:00:00.000Z");
    assert_eq!(
        format_rfc3339_utc(UNIX_EPOCH - Duration::from_secs(1)),
        "1970-01-01T00:00:00.000Z"
    );
}

fn env_source() -> SecretSource {
    SecretSource::Env {
        var: "MSW_TEST_SECRET".into(),
    }
}

#[tokio::test]
async fn load_secret_reads_the_variable_without_its_newline() {
    let lookup = |var: &str| (var == "MSW_TEST_SECRET").then(|| OsString::from("s3cret\n"));
    let loaded = load_secret(&env_source(), lookup).await.expect("loads");
    let header = signature(b"s3cret", b"body");
    assert_eq!(
        verify(&loaded, b"body", Some(header.as_bytes())),
        Verdict::Valid
    );
}

#[tokio::test]
async fn load_secret_refuses_an_unset_variable() {
    let result = load_secret(&env_source(), |_: &str| None).await;
    assert!(matches!(result, Err(SecretError::Unset { var }) if var == "MSW_TEST_SECRET"));
}

#[tokio::test]
async fn load_secret_refuses_an_empty_value() {
    for value in ["", "\n", "\r\n"] {
        let result = load_secret(&env_source(), |_: &str| Some(OsString::from(value))).await;
        assert!(
            matches!(result, Err(SecretError::Empty { .. })),
            "{value:?}"
        );
    }
}

#[tokio::test]
async fn debug_output_hides_the_secret() {
    let fx = fixture();
    let text = format!("{:?}", fx.receiver);
    let secret = std::str::from_utf8(SECRET).expect("UTF-8");
    assert!(!text.contains(secret));
    assert!(!text.contains("secret to everybody"));
}

/// A log writer that panics on its first write, as a bug in the writer would.
struct Panics;

impl Write for Panics {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        panic!("a test writer that panics");
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_writer_that_panics_fails_finished() {
    let log = DeliveryLog::with_writer(PathBuf::from("deliveries.jsonl"), Panics);
    let (receiver, writer) = Receiver::start(secret(), log, Limits::default());
    assert_eq!(
        send(&receiver, signed("push", "d-1", b"{}")).await,
        StatusCode::ACCEPTED,
        "the delivery is answered before it is written"
    );
    drop(receiver);
    let finished = writer.finished().await;
    assert!(
        matches!(finished, Err(ServeError::Writer { .. })),
        "a writer panic is reported: {finished:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writer_that_panics_fails_the_stop_and_later_deliveries_get_500() {
    let log = DeliveryLog::with_writer(PathBuf::from("deliveries.jsonl"), Panics);
    let (receiver, writer) = Receiver::start(secret(), log, Limits::default());
    let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("a local port");
    let addr = listener.local_addr().expect("the bound address");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(serve(
        listener,
        receiver,
        writer,
        async {
            let _ = stopped.await;
        },
        std::future::pending(),
    ));

    assert_eq!(post_over_tcp(addr, "d-1", b"{}").await, 202);
    // The writer panics on d-1 in its own thread; once it has, the queue is closed.
    let mut status = 0;
    for attempt in 0..100 {
        status = post_over_tcp(addr, &format!("d-{}", attempt + 2), b"{}").await;
        if status == 500 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status, 500, "a delivery after the writer died gets 500");

    stop.send(()).expect("serve waits for the stop");
    let served = tokio::time::timeout(BOUNDED_WAIT, server)
        .await
        .expect("serve returns once stopped")
        .expect("serve does not panic");
    assert!(
        matches!(served, Err(ServeError::Writer { .. })),
        "the stop is reported as failed: {served:?}"
    );
}

/// A signed delivery of `event` posted to `path`.
fn signed_to(path: &str, event: &str, delivery: &str) -> Request<Body> {
    let body = br#"{"zen":"Keep it simple."}"#;
    Request::post(path)
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", signature(SECRET, body))
        .body(Body::from(body.to_vec()))
        .expect("a valid request")
}

#[tokio::test]
async fn every_role_path_accepts_a_signed_delivery() {
    let fx = fixture();
    let mut paths = vec![PATH.to_owned()];
    paths.extend(App::ALL.map(|app| format!("{PATH}/{}", app.name())));
    for path in &paths {
        assert_eq!(
            send(&fx.receiver, signed_to(path, "ping", path)).await,
            StatusCode::ACCEPTED,
            "{path}"
        );
    }
    let deliveries: Vec<Value> = lines(&fx.finish().await.path)
        .into_iter()
        .map(|line| line["delivery"].clone())
        .collect();
    assert_eq!(
        deliveries,
        paths.iter().map(|path| json!(path)).collect::<Vec<_>>()
    );
}

#[test]
fn no_app_level_event_is_in_the_keepers_list() {
    for event in APP_LEVEL {
        assert!(!KEEPER_SUBSCRIBED.contains(&event), "{event}");
    }
}

#[test]
fn app_level_events_are_expected_from_every_role() {
    for app in App::ALL {
        for event in APP_LEVEL {
            assert_eq!(
                unexpected_line("t", app, Some("d"), Some(event)),
                None,
                "{app:?}"
            );
        }
    }
    assert_eq!(
        unexpected_line("t", App::Bee, Some("d"), Some("github_app_authorization")),
        None
    );
    assert_eq!(
        unexpected_line("t", App::Keeper, Some("d"), Some("issues")),
        None
    );
    assert_eq!(
        unexpected_line(
            "t",
            App::Keeper,
            Some("d"),
            Some("pull_request_review_thread")
        ),
        None
    );
}

#[test]
fn the_membership_events_are_expected_from_the_envoy_only() {
    assert_eq!(ENVOY_SUBSCRIBED, SIGN_IN_EVENTS);
    for event in ENVOY_SUBSCRIBED {
        assert_eq!(
            unexpected_line("t", App::Envoy, Some("d"), Some(event)),
            None,
            "{event}"
        );
        for (app, own) in [(App::Bee, &[][..]), (App::Keeper, &KEEPER_SUBSCRIBED[..])] {
            if own.contains(&event) {
                continue;
            }
            assert!(
                unexpected_line("t", app, Some("d"), Some(event)).is_some(),
                "{app:?} {event}"
            );
        }
    }
}

/// A delivery of `ping` to `app`'s path, signed with `key`.
fn signed_with(app: App, key: &[u8]) -> Request<Body> {
    let body = br#"{"zen":"Keep it simple."}"#;
    Request::post(format!("{PATH}/{}", app.name()))
        .header("x-github-event", "ping")
        .header("x-github-delivery", "d-1")
        .header("x-hub-signature-256", signature(key, body))
        .body(Body::from(body.to_vec()))
        .expect("a valid request")
}

const ENVOY_SECRET: &[u8] = b"the envoy's own secret";

fn envoy_secret() -> Secret {
    Secret::new(ENVOY_SECRET.to_vec()).expect("the test secret is not empty")
}

#[tokio::test]
async fn an_app_with_its_own_secret_is_verified_against_it() {
    let secrets = Secrets::from(secret()).with_app(App::Envoy, envoy_secret());
    let (receiver, _deliveries) = Receiver::channel(secrets, Limits::default());
    assert_eq!(
        send(&receiver, signed_with(App::Envoy, ENVOY_SECRET)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        send(&receiver, signed_with(App::Keeper, SECRET)).await,
        StatusCode::ACCEPTED,
        "the keeper falls back to the shared secret"
    );
    assert_eq!(
        send(&receiver, signed_with(App::Envoy, SECRET)).await,
        StatusCode::UNAUTHORIZED,
        "the envoy refuses the shared secret when it has its own"
    );
    assert_eq!(
        send(&receiver, signed_with(App::Keeper, ENVOY_SECRET)).await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn a_path_with_no_secret_refuses_every_delivery() {
    let secrets = Secrets::new(None).with_app(App::Envoy, envoy_secret());
    let (receiver, _deliveries) = Receiver::channel(secrets, Limits::default());
    for key in [SECRET, ENVOY_SECRET] {
        assert_eq!(
            send(&receiver, signed_with(App::Bee, key)).await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        send(&receiver, signed_with(App::Envoy, ENVOY_SECRET)).await,
        StatusCode::ACCEPTED
    );
    let secrets = Secrets::default();
    assert!(secrets.for_app(App::Keeper).is_none());
}

#[tokio::test]
async fn an_unexpected_event_is_accepted_with_a_warning_line() {
    let fx = fixture();
    let path = format!("{PATH}/bee");
    assert_eq!(
        send(&fx.receiver, signed_to(&path, "issues", "d-1")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        lines(&fx.finish().await.path).len(),
        1,
        "it is still logged"
    );
    let line = unexpected_line(
        "2026-11-29T00:00:00.000Z",
        App::Bee,
        Some("d-1"),
        Some("issues"),
    )
    .expect("the bee does not send issues");
    let line: Value = serde_json::from_str(&line).expect("the line is JSON");
    assert_eq!(
        line,
        json!({
            "received_at": "2026-11-29T00:00:00.000Z",
            "warning": "unexpected_event",
            "app": "bee",
            "delivery": "d-1",
            "event": "issues",
        })
    );
}

/// Every delivery id left on `deliveries`, after closing the queue.
async fn drained(deliveries: &mut Deliveries) -> Vec<String> {
    deliveries.close_queue();
    let mut ids = Vec::new();
    while let Some(delivery) = deliveries.recv().await {
        ids.push(delivery.delivery.unwrap_or_default());
    }
    ids
}

/// Closes the queue, stops the log writer and waits for it to drain.
async fn stop_logged(receiver: &Receiver, writer: Writer) {
    receiver.close_queue();
    tokio::time::timeout(BOUNDED_WAIT, async {
        receiver.stop_log().await;
        writer.finished().await
    })
    .await
    .expect("the writer stops in time")
    .expect("the writer drains its queue");
}

/// A gated log over a shared buffer, the buffer, and the channels that see the writer start
/// and release it.
type GatedLog = (
    DeliveryLog,
    Arc<Mutex<Vec<u8>>>,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
);

/// A [`GatedLog`].
fn gated_log() -> GatedLog {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    let log = DeliveryLog::with_writer(
        PathBuf::from("deliveries.jsonl"),
        Gated {
            buffer: Arc::clone(&buffer),
            started: Some(started_tx),
            release: release_rx,
        },
    );
    (log, buffer, started, release)
}

#[tokio::test]
async fn a_logged_receiver_writes_each_delivery_once_to_the_log_and_once_to_its_queue() {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("deliveries.jsonl");
    let log = DeliveryLog::open(&path).expect("the log opens");
    let (receiver, mut deliveries, writer) = Receiver::logged(secret(), Limits::default(), log);
    let bodies: [(&str, &[u8]); 2] = [
        (
            "d-1",
            br#"{"action":"opened","repository":{"full_name":"a/b"}}"#,
        ),
        ("d-2", b"not json"),
    ];
    for (delivery, body) in bodies {
        assert_eq!(
            send(&receiver, signed("issues", delivery, body)).await,
            StatusCode::ACCEPTED
        );
    }
    stop_logged(&receiver, writer).await;
    assert_eq!(drained(&mut deliveries).await, ["d-1", "d-2"]);
    let text = std::fs::read_to_string(&path).expect("the log is readable");
    let written: Vec<&str> = text.split_inclusive('\n').collect();
    assert_eq!(written.len(), 2, "{text}");
    for ((delivery, body), line) in bodies.iter().zip(written) {
        let value: Value = serde_json::from_str(line).expect("each line is JSON");
        let received_at = value["received_at"].as_str().expect("a received_at string");
        let expected = delivery_line(received_at, Some(delivery), Some("issues"), body);
        assert_eq!(
            line.as_bytes(),
            expected,
            "the line is in delivery_line's form"
        );
    }
}

#[tokio::test]
async fn a_full_log_queue_refuses_a_delivery_that_neither_queue_gains() {
    let (log, buffer, started, release) = gated_log();
    let limits = Limits {
        queued: 1,
        ..Limits::default()
    };
    let (receiver, mut deliveries, writer) = Receiver::logged(secret(), limits, log);
    assert_eq!(
        send(&receiver, signed("push", "d-1", b"{}")).await,
        StatusCode::ACCEPTED
    );
    tokio::task::spawn_blocking(move || started.recv())
        .await
        .expect("the wait ends")
        .expect("the writer starts on the first delivery");
    let first = deliveries.recv().await.expect("d-1 is queued for ingest");
    assert_eq!(first.delivery.as_deref(), Some("d-1"));
    assert_eq!(
        send(&receiver, signed("push", "d-2", b"{}")).await,
        StatusCode::ACCEPTED,
        "d-2 fills the log queue while the writer holds d-1"
    );
    let second = deliveries.recv().await.expect("d-2 is queued for ingest");
    assert_eq!(second.delivery.as_deref(), Some("d-2"));
    assert_eq!(
        send(&receiver, signed("push", "d-3", b"{}")).await,
        StatusCode::TOO_MANY_REQUESTS,
        "a full log queue refuses the delivery"
    );
    release.send(()).expect("the writer waits for the release");
    stop_logged(&receiver, writer).await;
    assert!(
        drained(&mut deliveries).await.is_empty(),
        "ingest did not gain d-3"
    );
    assert_eq!(logged_deliveries(&buffer), [json!("d-1"), json!("d-2")]);
}

#[tokio::test]
async fn a_full_ingest_queue_refuses_a_delivery_the_log_does_not_gain() {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("deliveries.jsonl");
    let log = DeliveryLog::open(&path).expect("the log opens");
    let limits = Limits {
        queued: 1,
        ..Limits::default()
    };
    let (receiver, mut deliveries, writer) = Receiver::logged(secret(), limits, log);
    assert_eq!(
        send(&receiver, signed("push", "d-1", b"{}")).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        send(&receiver, signed("push", "d-2", b"{}")).await,
        StatusCode::TOO_MANY_REQUESTS,
        "the undrained ingest queue refuses the delivery"
    );
    stop_logged(&receiver, writer).await;
    assert_eq!(drained(&mut deliveries).await, ["d-1"]);
    let logged: Vec<Value> = lines(&path)
        .into_iter()
        .map(|line| line["delivery"].clone())
        .collect();
    assert_eq!(logged, [json!("d-1")]);
}

#[tokio::test]
async fn stop_log_lets_the_writer_finish_with_every_accepted_delivery_written() {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("deliveries.jsonl");
    let log = DeliveryLog::open(&path).expect("the log opens");
    let (receiver, _deliveries, writer) = Receiver::logged(secret(), Limits::default(), log);
    // A clone held as a server's connections hold one: the stop item ends the writer anyway.
    let _held = receiver.clone();
    let ids: Vec<String> = (1..=5).map(|n| format!("d-{n}")).collect();
    for id in &ids {
        assert_eq!(
            send(&receiver, signed("push", id, b"{}")).await,
            StatusCode::ACCEPTED
        );
    }
    stop_logged(&receiver, writer).await;
    assert_eq!(
        send(&receiver, signed("push", "d-late", b"{}")).await,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a closed queue refuses later deliveries"
    );
    let logged: Vec<Value> = lines(&path)
        .into_iter()
        .map(|line| line["delivery"].clone())
        .collect();
    let expected: Vec<Value> = ids.iter().map(|id| json!(id)).collect();
    assert_eq!(logged, expected);
}

#[tokio::test]
async fn ended_resolves_with_the_reason_and_a_stopped_log_queue_refuses_with_500() {
    let log = DeliveryLog::with_writer(PathBuf::from("deliveries.jsonl"), Panics);
    let (receiver, mut deliveries, mut writer) = Receiver::logged(secret(), Limits::default(), log);
    assert_eq!(
        send(&receiver, signed("push", "d-1", b"{}")).await,
        StatusCode::ACCEPTED
    );
    let ended = tokio::time::timeout(BOUNDED_WAIT, writer.ended())
        .await
        .expect("the writer's end is seen");
    assert!(
        matches!(
            ended,
            ServeError::Writer {
                reason: "it panicked"
            }
        ),
        "{ended:?}"
    );
    assert_eq!(
        send(&receiver, signed("push", "d-2", b"{}")).await,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a stopped log queue refuses the delivery while ingest is open"
    );
    assert_eq!(
        drained(&mut deliveries).await,
        ["d-1"],
        "ingest did not gain the refused delivery"
    );
}
