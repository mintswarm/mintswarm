//! The transport's policy, checked against a scripted sender that records every call and a
//! clock that records every wait, and the live client's headers and proxy handling, checked on
//! the request it builds and in a child process whose environment names proxies and tokens.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{
    CRATES_PAUSE, Clock, Host, HttpsTransport, LiveSender, Method, QUERYBATCH, Refusal, Reply,
    Sender, Transport, TransportError, client_builder, inspect,
};

/// The user agent the tests' transports send.
const AGENT: &str = "mintswarm-test";

/// A reply the scripted sender gives.
#[derive(Clone)]
struct Scripted {
    status: u16,
    length: Option<u64>,
    chunks: Vec<Vec<u8>>,
}

impl Scripted {
    fn ok(body: &[u8]) -> Self {
        Self {
            status: 200,
            length: Some(body.len() as u64),
            chunks: vec![body.to_vec()],
        }
    }
}

impl Reply for Scripted {
    fn status(&self) -> u16 {
        self.status
    }

    fn content_length(&self) -> Option<u64> {
        self.length
    }

    fn chunk(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        if self.chunks.is_empty() {
            Ok(None)
        } else {
            Ok(Some(self.chunks.remove(0)))
        }
    }
}

/// One call the scripted sender received.
type Call = (Method, String, Option<Vec<u8>>);

/// A sender that records each call and gives the scripted replies in turn, then empty successes.
#[derive(Clone, Default)]
struct Recording {
    calls: Arc<Mutex<Vec<Call>>>,
    replies: Arc<Mutex<VecDeque<Scripted>>>,
}

impl Recording {
    fn replying(replies: &[Scripted]) -> Self {
        let recording = Self::default();
        recording
            .replies
            .lock()
            .unwrap()
            .extend(replies.iter().cloned());
        recording
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl Sender for Recording {
    fn send<'a>(
        &'a self,
        method: Method,
        url: reqwest::Url,
        body: Option<&[u8]>,
    ) -> Result<Box<dyn Reply + 'a>, TransportError> {
        self.calls
            .lock()
            .unwrap()
            .push((method, url.to_string(), body.map(<[u8]>::to_vec)));
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Scripted::ok(b""));
        Ok(Box::new(reply))
    }
}

/// A clock that moves only when told, and records each wait without moving.
#[derive(Clone)]
struct TestClock {
    now: Arc<Mutex<Instant>>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl TestClock {
    fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(Instant::now())),
            sleeps: Arc::default(),
        }
    }

    fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl Clock for TestClock {
    fn now(&self) -> Instant {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
    }
}

/// A transport over `hosts`, a recording sender with `replies` and a test clock.
fn scripted(hosts: &[Host], replies: &[Scripted]) -> (HttpsTransport, Recording, TestClock) {
    let sender = Recording::replying(replies);
    let clock = TestClock::new();
    let transport =
        HttpsTransport::with_parts(hosts, Box::new(sender.clone()), Box::new(clock.clone()));
    (transport, sender, clock)
}

/// The refusal class of `result`, when it is one.
fn refusal(result: &Result<Vec<u8>, TransportError>) -> Option<Refusal> {
    match result {
        Err(TransportError::Refused(refusal)) => Some(*refusal),
        _ => None,
    }
}

/// Assert that a `GET` of each of `urls` is refused as `expected` before anything is sent, by
/// a scripted transport and by a live one.
fn assert_refused_before_sending(urls: &[&str], expected: Refusal) {
    let live = HttpsTransport::new(&Host::ALL, AGENT).unwrap();
    for url in urls {
        let (transport, sender, _) = scripted(&Host::ALL, &[]);
        let result = transport.request(Method::Get, url, 1024, None);
        assert_eq!(refusal(&result), Some(expected), "{url}");
        assert!(sender.calls().is_empty(), "{url}");
        let result = live.request(Method::Get, url, 1024, None);
        assert_eq!(refusal(&result), Some(expected), "live {url}");
    }
}

#[test]
fn hosts_outside_the_set_are_refused_before_sending() {
    assert_refused_before_sending(
        &[
            "https://crates.io.example.com/",
            "https://evilcrates.io/",
            "https://crates.io./",
            "https://CRATES.IO/",
            "https://127.0.0.1/",
            "https://[::1]/",
            "https://0x7f.1/",
            "https://github.com/",
            "https://crates.io\\evil.com/",
            "https://",
        ],
        Refusal::Host,
    );
}

#[test]
fn explicit_ports_are_refused_before_sending() {
    assert_refused_before_sending(
        &[
            "https://crates.io:443/",
            "https://registry.npmjs.org:8443/x",
            "https://crates.io:/",
        ],
        Refusal::Port,
    );
}

#[test]
fn other_schemes_are_refused_before_sending() {
    assert_refused_before_sending(
        &[
            "http://crates.io/",
            "ftp://crates.io/",
            "HTTPS://crates.io/",
            "//crates.io/",
        ],
        Refusal::Scheme,
    );
}

#[test]
fn userinfo_is_refused_before_sending() {
    assert_refused_before_sending(
        &[
            "https://user@crates.io/",
            "https://user:pw@crates.io/",
            "https://@crates.io/",
        ],
        Refusal::Userinfo,
    );
}

#[test]
fn every_allowed_host_is_sent() {
    for host in Host::ALL {
        let url = format!("https://{}/x?y=1", host.name());
        let (transport, sender, _) = scripted(&Host::ALL, &[Scripted::ok(b"body")]);
        let body = transport.request(Method::Get, &url, 4, None).unwrap();
        assert_eq!(body, b"body");
        assert_eq!(sender.calls(), vec![(Method::Get, url, None)]);
    }
}

#[test]
fn redirects_are_refused() {
    for status in [301, 302, 307, 308] {
        let reply = Scripted {
            status,
            length: Some(0),
            chunks: Vec::new(),
        };
        let (transport, sender, _) = scripted(&Host::ALL, &[reply]);
        let result = transport.request(Method::Get, "https://crates.io/", 1024, None);
        assert_eq!(refusal(&result), Some(Refusal::Redirect), "{status}");
        assert_eq!(sender.calls().len(), 1);
    }
}

#[test]
fn other_failure_statuses_are_status_errors() {
    let reply = Scripted {
        status: 404,
        length: Some(0),
        chunks: Vec::new(),
    };
    let (transport, _, _) = scripted(&Host::ALL, &[reply]);
    let result = transport.request(Method::Get, "https://crates.io/", 1024, None);
    assert!(matches!(result, Err(TransportError::Status(404))));
}

#[test]
fn bodies_over_the_cap_are_refused() {
    let declared = Scripted {
        status: 200,
        length: Some(11),
        chunks: vec![vec![b'x'; 11]],
    };
    let chunked = Scripted {
        status: 200,
        length: None,
        chunks: vec![vec![b'x'; 6], vec![b'x'; 5]],
    };
    for reply in [declared, chunked] {
        let (transport, _, _) = scripted(&Host::ALL, &[reply]);
        let result = transport.request(Method::Get, "https://crates.io/", 10, None);
        assert_eq!(refusal(&result), Some(Refusal::OverCap));
    }
    let exact = Scripted {
        status: 200,
        length: None,
        chunks: vec![vec![b'x'; 6], vec![b'x'; 4]],
    };
    let (transport, _, _) = scripted(&Host::ALL, &[exact]);
    let body = transport.request(Method::Get, "https://crates.io/", 10, None);
    assert_eq!(body.unwrap(), vec![b'x'; 10]);
}

#[test]
fn post_goes_only_to_the_batch_query() {
    for url in [
        "https://api.osv.dev/v1/vulns/X",
        "https://api.osv.dev/v1/querybatch?x=1",
        "https://crates.io/api/v1/crates",
    ] {
        let (transport, sender, _) = scripted(&Host::ALL, &[]);
        let result = transport.request(Method::Post, url, 1024, Some(b"{}"));
        assert_eq!(refusal(&result), Some(Refusal::Method), "{url}");
        assert!(sender.calls().is_empty(), "{url}");
    }
    let (transport, sender, _) = scripted(&Host::ALL, &[]);
    transport
        .request(Method::Post, QUERYBATCH, 1024, Some(b"{}"))
        .unwrap();
    assert_eq!(
        sender.calls(),
        vec![(Method::Post, QUERYBATCH.to_owned(), Some(b"{}".to_vec()))]
    );
}

#[test]
fn bodies_go_only_with_a_post() {
    let (transport, sender, _) = scripted(&Host::ALL, &[]);
    let get = transport.request(Method::Get, "https://crates.io/", 1024, Some(b"{}"));
    assert_eq!(refusal(&get), Some(Refusal::Method));
    let post = transport.request(Method::Post, QUERYBATCH, 1024, None);
    assert_eq!(refusal(&post), Some(Refusal::Method));
    assert!(sender.calls().is_empty());
}

#[test]
fn consecutive_crates_requests_wait_for_the_pause() {
    let (transport, _, clock) = scripted(&Host::ALL, &[]);
    transport
        .request(Method::Get, "https://crates.io/a", 1024, None)
        .unwrap();
    transport
        .request(Method::Get, "https://crates.io/b", 1024, None)
        .unwrap();
    assert_eq!(clock.sleeps(), vec![CRATES_PAUSE]);
}

#[test]
fn every_crates_host_shares_the_pause() {
    let (transport, _, clock) = scripted(&Host::ALL, &[]);
    transport
        .request(Method::Get, "https://crates.io/a", 1024, None)
        .unwrap();
    transport
        .request(Method::Get, "https://static.crates.io/b", 1024, None)
        .unwrap();
    transport
        .request(Method::Get, "https://index.crates.io/c", 1024, None)
        .unwrap();
    assert_eq!(clock.sleeps(), vec![CRATES_PAUSE, CRATES_PAUSE * 2]);
}

#[test]
fn back_to_back_reservations_get_distinct_slots() {
    let (transport, _, clock) = scripted(&Host::ALL, &[]);
    for _ in 0..3 {
        transport.pause();
    }
    assert_eq!(clock.sleeps(), vec![CRATES_PAUSE, CRATES_PAUSE * 2]);
}

#[test]
fn no_wait_once_the_pause_has_passed() {
    let (transport, _, clock) = scripted(&Host::ALL, &[]);
    transport
        .request(Method::Get, "https://crates.io/a", 1024, None)
        .unwrap();
    clock.advance(CRATES_PAUSE);
    transport
        .request(Method::Get, "https://crates.io/b", 1024, None)
        .unwrap();
    assert!(clock.sleeps().is_empty(), "{:?}", clock.sleeps());
}

#[test]
fn other_hosts_never_wait() {
    let (transport, _, clock) = scripted(&Host::ALL, &[]);
    transport
        .request(Method::Get, "https://crates.io/a", 1024, None)
        .unwrap();
    for _ in 0..2 {
        transport
            .request(Method::Get, "https://registry.npmjs.org/x", 1024, None)
            .unwrap();
        transport
            .request(Method::Post, QUERYBATCH, 1024, Some(b"{}"))
            .unwrap();
    }
    assert!(clock.sleeps().is_empty(), "{:?}", clock.sleeps());
}

#[test]
fn a_registry_transport_refuses_osv() {
    let (transport, sender, _) = scripted(&Host::REGISTRY, &[]);
    let post = transport.request(Method::Post, QUERYBATCH, 1024, Some(b"{}"));
    assert_eq!(refusal(&post), Some(Refusal::Host));
    let get = transport.request(Method::Get, "https://api.osv.dev/v1/vulns/X", 1024, None);
    assert_eq!(refusal(&get), Some(Refusal::Host));
    assert!(sender.calls().is_empty());
    let narrowed = HttpsTransport::new(&Host::REGISTRY, AGENT).unwrap();
    let live = narrowed.request(Method::Post, QUERYBATCH, 1024, Some(b"{}"));
    assert_eq!(refusal(&live), Some(Refusal::Host));
}

/// The chunks a download through `transport` of `url` under `cap` handed to its sink, and its
/// result.
fn download(
    transport: &dyn Transport,
    url: &str,
    cap: u64,
) -> (Vec<Vec<u8>>, Result<(), TransportError>) {
    let mut chunks = Vec::new();
    let result = transport.download(url, cap, &mut |chunk: &[u8]| {
        chunks.push(chunk.to_vec());
        Ok(())
    });
    (chunks, result)
}

#[test]
fn a_download_hands_over_each_chunk_as_it_arrives() {
    let reply = Scripted {
        status: 200,
        length: None,
        chunks: vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()],
    };
    let (transport, sender, _) = scripted(&Host::ALL, &[reply]);
    let url = "https://registry.npmjs.org/x/-/x-1.0.0.tgz";
    let (chunks, result) = download(&transport, url, 11);
    result.unwrap();
    assert_eq!(chunks, [&b"one"[..], b"two", b"three"]);
    assert_eq!(sender.calls(), vec![(Method::Get, url.to_owned(), None)]);
}

#[test]
fn a_download_over_the_cap_is_refused() {
    let declared = Scripted {
        status: 200,
        length: Some(11),
        chunks: vec![vec![b'x'; 11]],
    };
    let chunked = Scripted {
        status: 200,
        length: None,
        chunks: vec![vec![b'x'; 6], vec![b'x'; 5]],
    };
    let (transport, _, _) = scripted(&Host::ALL, &[declared]);
    let (chunks, result) = download(&transport, "https://crates.io/", 10);
    assert!(matches!(
        result,
        Err(TransportError::Refused(Refusal::OverCap))
    ));
    assert!(chunks.is_empty());
    // The chunks within the cap are handed over before the one that passes it is refused.
    let (transport, _, _) = scripted(&Host::ALL, &[chunked]);
    let (chunks, result) = download(&transport, "https://crates.io/", 10);
    assert!(matches!(
        result,
        Err(TransportError::Refused(Refusal::OverCap))
    ));
    assert_eq!(chunks, [vec![b'x'; 6]]);
    let exact = Scripted {
        status: 200,
        length: None,
        chunks: vec![vec![b'x'; 6], vec![b'x'; 4]],
    };
    let (transport, _, _) = scripted(&Host::ALL, &[exact]);
    let (chunks, result) = download(&transport, "https://crates.io/", 10);
    result.unwrap();
    assert_eq!(chunks.concat(), vec![b'x'; 10]);
}

#[test]
fn a_download_follows_the_request_policy() {
    // Refused before anything is sent.
    for (url, expected) in [
        ("http://crates.io/", Refusal::Scheme),
        ("https://example.com/", Refusal::Host),
        ("https://crates.io:443/", Refusal::Port),
        ("https://user@crates.io/", Refusal::Userinfo),
        ("https://api.osv.dev/v1/vulns/X", Refusal::Host),
    ] {
        let (transport, sender, _) = scripted(&Host::REGISTRY, &[]);
        let (chunks, result) = download(&transport, url, 1024);
        assert!(
            matches!(result, Err(TransportError::Refused(refusal)) if refusal == expected),
            "{url}: {result:?}"
        );
        assert!(chunks.is_empty(), "{url}");
        assert!(sender.calls().is_empty(), "{url}");
    }
    // A redirect and a failure status.
    for (status, redirect) in [(302, true), (404, false)] {
        let reply = Scripted {
            status,
            length: Some(4),
            chunks: vec![b"body".to_vec()],
        };
        let (transport, _, _) = scripted(&Host::ALL, &[reply]);
        let (chunks, result) = download(&transport, "https://crates.io/", 1024);
        if redirect {
            assert!(matches!(
                result,
                Err(TransportError::Refused(Refusal::Redirect))
            ));
        } else {
            assert!(matches!(result, Err(TransportError::Status(404))));
        }
        assert!(chunks.is_empty(), "{status}");
    }
    // The crates.io pause, shared with requests.
    let (transport, _, clock) = scripted(&Host::ALL, &[]);
    transport
        .request(Method::Get, "https://crates.io/a", 1024, None)
        .unwrap();
    download(&transport, "https://static.crates.io/b", 1024)
        .1
        .unwrap();
    download(&transport, "https://registry.npmjs.org/c", 1024)
        .1
        .unwrap();
    assert_eq!(clock.sleeps(), vec![CRATES_PAUSE]);
}

#[test]
fn a_failed_sink_fails_the_download() {
    let reply = Scripted {
        status: 200,
        length: None,
        chunks: vec![b"one".to_vec(), b"two".to_vec()],
    };
    let (transport, _, _) = scripted(&Host::ALL, &[reply]);
    let mut seen = 0;
    let result = transport.download("https://crates.io/", 1024, &mut |_: &[u8]| {
        seen += 1;
        Err("no space left".to_owned())
    });
    assert!(
        matches!(&result, Err(TransportError::Sink(reason)) if reason == "no space left"),
        "{result:?}"
    );
    assert_eq!(seen, 1);
}

/// A transport that implements only [`Transport::request`], giving `body` to every request.
struct RequestOnly(Vec<u8>);

impl Transport for RequestOnly {
    fn request(
        &self,
        _method: Method,
        _url: &str,
        cap: usize,
        _body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        if self.0.len() > cap {
            return Err(TransportError::Refused(Refusal::OverCap));
        }
        Ok(self.0.clone())
    }
}

#[test]
fn the_provided_download_hands_over_the_whole_body() {
    let transport = RequestOnly(b"body".to_vec());
    let (chunks, result) = download(&transport, "https://crates.io/", 4);
    result.unwrap();
    assert_eq!(chunks, [b"body".to_vec()]);
    let (chunks, result) = download(&transport, "https://crates.io/", 3);
    assert!(matches!(
        result,
        Err(TransportError::Refused(Refusal::OverCap))
    ));
    assert!(chunks.is_empty());
    let result = transport.download("https://crates.io/", 4, &mut |_: &[u8]| {
        Err("full".to_owned())
    });
    assert!(matches!(result, Err(TransportError::Sink(_))));
}

/// The header names and values of the request the live client builds for `method`.
fn built_headers(method: Method) -> BTreeMap<String, String> {
    let (url, body): (&str, Option<&[u8]>) = match method {
        Method::Get => ("https://crates.io/", None),
        Method::Post => (QUERYBATCH, Some(b"{}")),
    };
    let request = inspect(AGENT, method, url, body).unwrap();
    request
        .headers()
        .iter()
        .map(|(name, value)| (name.as_str().to_owned(), value.to_str().unwrap().to_owned()))
        .collect()
}

/// Assert that the built requests carry exactly the expected headers.
fn assert_exact_headers() {
    let get = built_headers(Method::Get);
    let expected: BTreeMap<String, String> = [("accept", "*/*"), ("user-agent", AGENT)]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    assert_eq!(get, expected);
    let mut expected_post = expected;
    expected_post.insert("content-type".to_owned(), "application/json".to_owned());
    assert_eq!(built_headers(Method::Post), expected_post);
    for headers in [get, built_headers(Method::Post)] {
        for name in headers.keys() {
            assert!(
                !["authorization", "cookie"].contains(&name.as_str())
                    && !name.starts_with("proxy-"),
                "{name}"
            );
        }
    }
}

#[test]
fn requests_carry_exactly_the_policy_headers() {
    assert_exact_headers();
}

/// Set in the child that the proxy test runs in, to the file its done marker goes to.
const CHILD: &str = "MSW_TEST_TRANSPORT_CHILD";

/// The proxy variables the child's environment points at the parent's proxy listener.
const PROXIES: [&str; 6] = [
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
];

/// The token variables the child's environment sets.
const TOKENS: [&str; 5] = [
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "MSW_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "NPM_TOKEN",
];

/// Run the test `test` again in a child process with `envs` set in its real environment;
/// `std::env::set_var` would need unsafe code. The child writes `done` to the file `CHILD`
/// names, so a filter that matched nothing cannot pass.
fn run_in_child(test: &str, dir: &Path, envs: &[(&str, OsString)]) {
    let done = dir.join("child-done");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([test, "--exact", "--nocapture", "--test-threads=1"]);
    command.env(CHILD, &done);
    for (name, value) in envs {
        command.env(name, value);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "the child failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_to_string(&done).unwrap(), "done");
}

#[test]
fn environment_proxies_and_tokens_are_ignored() {
    const TEST: &str =
        "tool::dependencies::transport::tests::environment_proxies_and_tokens_are_ignored";
    if let Some(done) = std::env::var_os(CHILD) {
        proxied_child(Path::new(&done));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let mut envs: Vec<(&str, OsString)> = PROXIES
        .iter()
        .map(|name| (*name, OsString::from(&proxy_url)))
        .collect();
    envs.extend(
        TOKENS
            .iter()
            .map(|name| (*name, OsString::from("ghs_fixtureTokenNeverSent0123"))),
    );
    run_in_child(TEST, dir.path(), &envs);
    proxy.set_nonblocking(true).unwrap();
    match proxy.accept() {
        Err(error) if error.kind() == ErrorKind::WouldBlock => {}
        other => panic!("the proxy listener was reached: {other:?}"),
    }
}

/// The child of [`environment_proxies_and_tokens_are_ignored`]: a `GET` of `https://crates.io/`
/// through the live client, its name resolved to a local target listener, reaches that
/// listener, and the built requests still carry exactly the policy headers.
fn proxied_child(done: &Path) {
    for name in PROXIES.iter().chain(&TOKENS) {
        assert!(std::env::var_os(name).is_some(), "{name}");
    }
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = target.local_addr().unwrap();
    let (reached, accepted) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((stream, _)) = target.accept() {
            drop(stream);
            let _ = reached.send(());
        }
    });
    let transport = HttpsTransport::resolving(&Host::ALL, AGENT, "crates.io", addr).unwrap();
    let result = transport.request(Method::Get, "https://crates.io/", 1024, None);
    assert!(matches!(result, Err(TransportError::Send(_))), "{result:?}");
    accepted
        .recv_timeout(Duration::from_secs(10))
        .expect("the target listener was reached");
    assert_exact_headers();
    std::fs::write(done, "done").unwrap();
}

/// The read timeout of the timing tests' clients.
const SHORT_READ: Duration = Duration::from_millis(500);

/// A local plain-HTTP server for one request: it reads the request head, sends the headers of a
/// response of `length` bytes, then each of `chunks` after `gap`. Returns its URL.
fn serve_slowly(length: usize, chunks: Vec<Vec<u8>>, gap: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        let headers = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\n");
        if stream.write_all(headers.as_bytes()).is_err() {
            return;
        }
        for chunk in chunks {
            std::thread::sleep(gap);
            if stream.write_all(&chunk).is_err() || stream.flush().is_err() {
                return;
            }
        }
    });
    url
}

/// The whole body of a `GET` of `url` through a live client with the read timeout `read`.
fn read_through(read: Duration, url: &str) -> Result<Vec<u8>, TransportError> {
    let sender = LiveSender::new(AGENT, client_builder(read))?;
    let mut reply = sender.send(Method::Get, reqwest::Url::parse(url).unwrap(), None)?;
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk()? {
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[test]
fn a_slow_body_within_the_read_timeout_arrives() {
    // Eight chunks 100 ms apart take longer than the read timeout as a whole, but no single
    // read waits longer than it.
    let chunks: Vec<Vec<u8>> = (0..8u8).map(|n| vec![b'a' + n; 64]).collect();
    let expected = chunks.concat();
    let url = serve_slowly(expected.len(), chunks, Duration::from_millis(100));
    let body = read_through(SHORT_READ, &url).unwrap();
    assert_eq!(body, expected);
}

#[test]
fn a_stall_over_the_read_timeout_fails() {
    let url = serve_slowly(64, vec![vec![b'a'; 64]], Duration::from_secs(2));
    let result = read_through(SHORT_READ, &url);
    assert!(matches!(result, Err(TransportError::Body(_))), "{result:?}");
}
