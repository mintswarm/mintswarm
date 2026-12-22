//! The session's access tokens and reconnects against a seeded `FakePlane`: a joined runner
//! connects with a bearer from its token source, an unjoined one connects to a development plane
//! without one, and a joined one logs that a development plane gives no token; a token refreshed
//! before its expiry is presented on the open stream with `Reauthenticate`; a half-open
//! connection is replaced by a new stream that supersedes the old one; and `upgrade_required`
//! stops reconnecting.
//!
//! Every wait is bounded by [`BOUND`], which only stops a hung test. The fake and the relay each
//! bind port 0 once and never restart. The token clock is a test clock moved in step with the
//! fake's frozen clock.

#![cfg(test)]

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_proto::fakes::plane::{DEV_RUNNER_ID, FakePlane, RunningFakePlane};
use mintswarm_proto::runner::v1::ProjectRepository;
use mintswarm_runner::daemon::session::link::Phase;
use mintswarm_runner::daemon::session::{
    Backoff, Credentials, Session, SessionConfig, SessionState,
};
use mintswarm_runner::join::{self, ConnectionString};
use mintswarm_runner::plane_auth::{Clock, RunnerIdentity};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The longest any wait lasts before the test fails as hung.
const BOUND: Duration = Duration::from_secs(20);

/// The registration token the fake is seeded with.
const REGISTRATION: &str = "registration-token";

const fn minutes(count: u64) -> Duration {
    Duration::from_secs(60 * count)
}

fn repositories() -> Vec<ProjectRepository> {
    vec![ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }]
}

/// A fake that checks bearer tokens and takes the registration token, with a heartbeat every
/// second.
fn checking() -> FakePlane {
    FakePlane::new("acme", repositories())
        .registration_token(REGISTRATION, SystemTime::now() + minutes(24 * 60))
        .heartbeat_seconds(1)
}

/// A fake in development mode.
fn development() -> FakePlane {
    FakePlane::new("acme", repositories()).development()
}

/// A log the test reads back.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A clock a test moves. Clones share the readings.
#[derive(Clone)]
struct TestClock(Arc<Mutex<(Instant, SystemTime)>>);

impl TestClock {
    fn new(wall: SystemTime) -> TestClock {
        TestClock(Arc::new(Mutex::new((Instant::now(), wall))))
    }

    /// Time passes: both readings move forward.
    fn advance(&self, by: Duration) {
        let mut readings = self.0.lock().unwrap();
        readings.0 += by;
        readings.1 += by;
    }
}

impl Clock for TestClock {
    fn wall(&self) -> SystemTime {
        self.0.lock().unwrap().1
    }

    fn monotonic(&self) -> Instant {
        self.0.lock().unwrap().0
    }
}

/// A runner directory joined to `plane`, and the runner id the plane answered.
async fn joined(plane: &RunningFakePlane) -> (TempDir, PathBuf, String) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("runner");
    std::fs::create_dir(&dir).unwrap();
    let payload = json!({"url": plane.url(), "token": REGISTRATION}).to_string();
    let connection = format!("{}{}", join::PREFIX, URL_SAFE_NO_PAD.encode(payload));
    let connection = ConnectionString::decode(&connection).unwrap();
    let runner_id = join::join(&dir, &connection).await.unwrap();
    (tmp, dir, runner_id)
}

/// A config for `url` with a backoff of milliseconds and a call timeout of two seconds.
fn config(url: &str) -> SessionConfig {
    let mut config = SessionConfig::new(url);
    config.backoff = Backoff::new(Duration::from_millis(10), Duration::from_millis(50));
    config.call_timeout = Duration::from_secs(2);
    config
}

/// Starts a session with `config` and waits until it connects.
async fn connected(config: SessionConfig) -> (Session, Log) {
    let log = Log::default();
    let session = Session::spawn(config, log.clone());
    tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session connects within the bound")
        .expect("the session connects");
    (session, log)
}

/// Waits, at most [`BOUND`], until `done` holds.
async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} within the bound"));
}

/// The current generation's number, checking that it is open.
fn open_generation(session: &Session) -> u64 {
    let generation = session.link().generation().borrow().clone();
    assert!(matches!(generation.phase, Phase::Open(_)), "{generation:?}");
    generation.number
}

#[tokio::test]
async fn a_joined_runner_connects_with_a_token_from_its_token_source() {
    let plane = checking().start().await.unwrap();
    let (_tmp, dir, runner_id) = joined(&plane).await;
    let mut config = config(plane.url());
    config.credentials = Some(Credentials::new(RunnerIdentity::read(&dir).unwrap()));

    // The fake refuses a Connect without a valid bearer.
    let (session, log) = connected(config).await;
    assert!(plane.last_hello(&runner_id).is_some());
    assert!(!log.text().contains("registered"), "{}", log.text());

    let token = session
        .link()
        .access_token()
        .await
        .unwrap()
        .expect("a joined runner has a token");
    assert!(token.bearer().is_sensitive());
    assert!(
        !log.text().contains(&token.secret().value),
        "{}",
        log.text()
    );
}

#[tokio::test]
async fn an_unjoined_runner_connects_to_the_development_plane_without_a_token() {
    let plane = development().start().await.unwrap();
    let (session, _log) = connected(config(plane.url())).await;
    assert!(plane.last_hello(DEV_RUNNER_ID).is_some());
    let calls = plane.dev_calls();
    assert_eq!(calls.register, 1, "{calls:?}");
    assert_eq!(calls.authenticate, 0, "{calls:?}");
    assert!(session.link().access_token().await.unwrap().is_none());
}

#[tokio::test]
async fn a_joined_runner_names_the_missing_token_of_a_development_plane() {
    let plane = development().start().await.unwrap();
    let (_tmp, dir, _runner_id) = joined(&plane).await;
    let mut config = config(plane.url());
    config.credentials = Some(Credentials::new(RunnerIdentity::read(&dir).unwrap()));
    let log = Log::default();
    let session = Session::spawn(config, log.clone());

    wait_until("the cause in the log", || {
        log.text().contains("holds no access token")
    })
    .await;
    assert!(
        log.text().contains("the plane gave no access token"),
        "{}",
        log.text()
    );
    assert_eq!(session.connections(), 0);
    assert_eq!(session.state(), SessionState::Connecting);
    assert!(plane.last_hello(DEV_RUNNER_ID).is_none());
}

#[tokio::test]
async fn the_link_reauthenticates_before_expiry_on_the_same_stream() {
    let plane = checking()
        .frozen_clock()
        .access_token_lifetime(minutes(30))
        .start()
        .await
        .unwrap();
    let (_tmp, dir, runner_id) = joined(&plane).await;
    let clock = TestClock::new(plane.now());
    let mut config = config(plane.url());
    config.credentials =
        Some(Credentials::new(RunnerIdentity::read(&dir).unwrap()).with_clock(clock.clone()));
    let (session, log) = connected(config).await;
    let number = open_generation(&session);
    let first = session.link().access_token().await.unwrap().unwrap();

    // 19 minutes left, below the refresh margin: the refresher presents a new token.
    clock.advance(minutes(11));
    plane.advance(minutes(11)).await;
    wait_until("the reauthentication", || {
        log.text().contains("reauthenticated")
    })
    .await;

    // Past the first token's expiry: a stream still on it would get GoAway{token_expired},
    // queued by the time advance returns.
    clock.advance(minutes(20));
    plane.advance(minutes(20)).await;
    let seen = plane
        .last_heartbeat(&runner_id)
        .map_or(0, |(count, _)| count);
    wait_until("a heartbeat on the same stream", || {
        plane
            .last_heartbeat(&runner_id)
            .is_some_and(|(count, _)| count > seen)
    })
    .await;

    assert_eq!(open_generation(&session), number);
    assert_eq!(session.connections(), 1);
    assert_eq!(session.state(), SessionState::Connected);
    assert_eq!(plane.superseded(&runner_id), 0);
    let latest = session.link().access_token().await.unwrap().unwrap();
    assert_ne!(latest.secret().value, first.secret().value);
    let text = log.text();
    assert!(!text.contains(&first.secret().value), "{text}");
    assert!(!text.contains(&latest.secret().value), "{text}");
}

/// A TCP relay between the session and the plane, which can make the connections it holds
/// half-open.
struct Relay {
    url: String,
    /// Each connection's freeze switch.
    switches: Arc<Mutex<Vec<watch::Sender<bool>>>>,
    accept: JoinHandle<()>,
    pumps: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Relay {
    /// A relay on a fresh loopback port to the plane at `plane`.
    async fn start(plane: SocketAddr) -> Relay {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let switches = Arc::new(Mutex::new(Vec::new()));
        let pumps = Arc::new(Mutex::new(Vec::new()));
        let accept = tokio::spawn({
            let switches = Arc::clone(&switches);
            let pumps = Arc::clone(&pumps);
            async move {
                while let Ok((runner, _)) = listener.accept().await {
                    let Ok(upstream) = TcpStream::connect(plane).await else {
                        continue;
                    };
                    let (switch, frozen) = watch::channel(false);
                    switches.lock().unwrap().push(switch);
                    let (runner_read, runner_write) = runner.into_split();
                    let (plane_read, plane_write) = upstream.into_split();
                    let up = tokio::spawn(pump(runner_read, plane_write, frozen.clone()));
                    let down = tokio::spawn(pump(plane_read, runner_write, frozen));
                    pumps.lock().unwrap().extend([up, down]);
                }
            }
        });
        Relay {
            url,
            switches,
            accept,
            pumps,
        }
    }

    /// Makes every connection the relay holds half-open: from now on it neither reads from nor
    /// closes either of its sockets, until the relay is dropped. New connections are forwarded.
    fn freeze(&self) {
        for switch in self.switches.lock().unwrap().drain(..) {
            switch.send_replace(true);
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort();
        for pump in self.pumps.lock().unwrap().drain(..) {
            pump.abort();
        }
    }
}

/// Forwards `from` to `to` until either ends; once `frozen`, holds both open and moves nothing.
async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    mut frozen: watch::Receiver<bool>,
) {
    let mut buffer = vec![0; 16 * 1024];
    loop {
        tokio::select! {
            biased;
            () = async {
                // A relay dropped first ends the task all the same.
                let _ = frozen.wait_for(|frozen| *frozen).await;
            } => {
                // Held until the relay aborts this task.
                std::future::pending::<()>().await;
            }
            read = from.read(&mut buffer) => match read {
                Ok(0) | Err(_) => {
                    // The other side sees the end as the plane or the runner would.
                    let _ = to.shutdown().await;
                    return;
                }
                Ok(count) => {
                    if to.write_all(&buffer[..count]).await.is_err() {
                        return;
                    }
                }
            },
        }
    }
}

#[tokio::test]
async fn a_half_open_connection_is_replaced_and_the_old_stream_superseded() {
    let plane = development().start().await.unwrap();
    let address: SocketAddr = plane.url().trim_start_matches("http://").parse().unwrap();
    let relay = Relay::start(address).await;
    let mut config = config(&relay.url);
    config.keep_alive_interval = Duration::from_millis(300);
    config.keep_alive_timeout = Duration::from_millis(300);
    let (session, log) = connected(config).await;
    assert_eq!(plane.superseded(DEV_RUNNER_ID), 0);

    relay.freeze();
    let mut status = session.watch();
    tokio::time::timeout(
        BOUND,
        status.wait_for(|status| status.connections > 1 && status.state == SessionState::Connected),
    )
    .await
    .unwrap_or_else(|_| panic!("a new stream within the bound: {}", log.text()))
    .unwrap();
    assert_eq!(plane.superseded(DEV_RUNNER_ID), 1, "{}", log.text());
    drop(relay);
}

#[tokio::test]
async fn upgrade_required_stops_reconnecting() {
    let plane = development().min_protocol_minor(1).start().await.unwrap();
    let log = Log::default();
    let session = Session::spawn(config(plane.url()), log.clone());
    let ended = tokio::time::timeout(BOUND, session.wait_connected())
        .await
        .expect("the session ends within the bound");
    assert_eq!(ended, Err(SessionState::UpgradeRequired));
    let generation = session.link().generation().borrow().number;

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(session.state(), SessionState::UpgradeRequired);
    assert_eq!(session.connections(), 0);
    assert_eq!(session.link().generation().borrow().number, generation);
    assert_eq!(log.text().matches("rejected the Hello").count(), 1);
}
