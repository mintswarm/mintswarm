//! What the conformance run and the runner-side driver share: fake planes, a joined runner, a
//! test clock, a log the tests read back, the channels and the store-backed link, a TCP relay
//! whose connections can be held, released and frozen, and bounded waits.
//!
//! No wait is unbounded and none sleeps a fixed time in place of evidence: [`eventually`] polls
//! a probe until it holds, [`bounded`] runs one call, both within [`BOUND`], and both return an
//! error naming what they waited for. [`wait_for`] is the same wait for plain tests, panicking
//! with that name.

use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::{Instant as StdInstant, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_proto::fakes::plane::{FakePlane, RunningFakePlane, StoredEvent};
use mintswarm_proto::runner::v1::ProjectRepository;
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tonic::transport::Endpoint;

use super::*;
use crate::exec::store::{OutboxMode, SystemClock};
use crate::join::{self, ConnectionString};
use crate::plane_auth::{Clock, RunnerIdentity};

/// The longest any wait lasts before it fails as hung.
pub(super) const BOUND: Duration = Duration::from_secs(30);

/// How long a check waits for something that must not happen.
pub(super) const QUIET: Duration = Duration::from_millis(200);

/// How often a wait looks again.
const POLL: Duration = Duration::from_millis(5);

/// How long one call of the link, its token source or its channels may take.
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(2);

/// The registration token every checking fake is seeded with.
const REGISTRATION: &str = "registration-token";

/// The project's one repository.
pub(super) fn repositories() -> Vec<ProjectRepository> {
    vec![ProjectRepository {
        repo_key: "app".to_owned(),
        remote: "git@github.com:o/app.git".to_owned(),
        work_branch: "main".to_owned(),
    }]
}

/// A fake that checks bearer tokens, takes the registration token and moves its clock only
/// when told, with the default 10 s heartbeat and 60 s lease.
pub(super) fn checking() -> FakePlane {
    FakePlane::new("acme", repositories())
        .registration_token(
            REGISTRATION,
            SystemTime::now() + Duration::from_secs(24 * 3600),
        )
        .frozen_clock()
}

/// A development fake that speaks protocol minor 1 and rejects a `Hello` below it.
pub(super) fn development_outdated() -> FakePlane {
    FakePlane::new("acme", repositories())
        .development()
        .protocol_minor(1)
        .min_protocol_minor(1)
        .frozen_clock()
}

/// The address a fake serves on.
pub(super) fn address(plane: &RunningFakePlane) -> Result<SocketAddr, String> {
    plane
        .url()
        .trim_start_matches("http://")
        .parse()
        .map_err(|error| format!("the fake's URL is not an address: {error}"))
}

/// A runner directory joined to a plane, with the runner id the plane answered.
pub(super) struct Joined {
    /// Holds the runner directory and every store opened under it.
    pub(super) tmp: TempDir,
    pub(super) runner_id: String,
    pub(super) identity: Arc<RunnerIdentity>,
}

/// Joins a fresh runner directory to `plane` with the registration token.
pub(super) async fn joined(plane: &RunningFakePlane) -> Result<Joined, String> {
    let tmp = TempDir::new().map_err(|error| format!("no temporary directory: {error}"))?;
    let dir = tmp
        .path()
        .canonicalize()
        .map_err(|error| format!("cannot resolve the temporary directory: {error}"))?
        .join("runner");
    std::fs::create_dir(&dir).map_err(|error| format!("cannot create {dir:?}: {error}"))?;
    let payload = serde_json::json!({"url": plane.url(), "token": REGISTRATION}).to_string();
    let connection = format!("{}{}", join::PREFIX, URL_SAFE_NO_PAD.encode(payload));
    let connection = ConnectionString::decode(&connection)
        .map_err(|error| format!("the connection string does not decode: {error}"))?;
    let runner_id = join::join(&dir, &connection)
        .await
        .map_err(|error| format!("the runner does not join: {error}"))?;
    let identity = RunnerIdentity::read(&dir)
        .map_err(|error| format!("the joined identity does not read: {error}"))?;
    Ok(Joined {
        tmp,
        runner_id,
        identity: Arc::new(identity),
    })
}

/// A clock the tests move in step with the fake's frozen clock. Clones share the readings.
#[derive(Clone)]
pub(super) struct TestClock(Arc<Mutex<(StdInstant, SystemTime)>>);

impl TestClock {
    pub(super) fn new(wall: SystemTime) -> TestClock {
        TestClock(Arc::new(Mutex::new((StdInstant::now(), wall))))
    }

    /// Time passes: both readings move forward.
    pub(super) fn advance(&self, by: Duration) {
        let mut readings = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        readings.0 += by;
        readings.1 += by;
    }
}

impl Clock for TestClock {
    fn wall(&self) -> SystemTime {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).1
    }

    fn monotonic(&self) -> StdInstant {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).0
    }
}

/// A log the tests read back. Clones share the text.
#[derive(Clone, Default)]
pub(super) struct Log(Arc<Mutex<Vec<u8>>>);

impl Log {
    /// Everything written so far.
    pub(super) fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }

    /// The link's log over this one.
    pub(super) fn shared(&self) -> SharedLog {
        SharedLog::new(self.clone())
    }
}

impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The channels a link uses: a direct one to the plane, for the blob calls and the token
/// source, and one for `Connect`, direct or through a relay.
#[derive(Clone)]
pub(super) struct Channels {
    pub(super) direct: Channel,
    pub(super) connect: Channel,
}

impl Channels {
    /// Channels to the plane at `plane_url`, with `Connect` going to `connect_url`, and HTTP/2
    /// keep-alive at `keep_alive` on the `Connect` channel when it is given.
    pub(super) fn new(
        plane_url: &str,
        connect_url: &str,
        keep_alive: Option<Duration>,
    ) -> Result<Channels, String> {
        let endpoint = |url: &str| {
            Endpoint::from_shared(url.to_owned())
                .map(|endpoint| endpoint.connect_timeout(CALL_TIMEOUT))
                .map_err(|error| format!("{url} is not an endpoint: {error}"))
        };
        let mut connect = endpoint(connect_url)?;
        if let Some(keep_alive) = keep_alive {
            connect = connect
                .http2_keep_alive_interval(keep_alive)
                .keep_alive_timeout(keep_alive)
                .keep_alive_while_idle(true);
        }
        Ok(Channels {
            direct: endpoint(plane_url)?.connect_lazy(),
            connect: connect.connect_lazy(),
        })
    }
}

/// A runner store in a fresh directory `dir`.
pub(super) fn open_store(dir: &Path) -> Result<Arc<Mutex<Store>>, String> {
    Store::open(dir, SystemClock, OutboxMode::Suppressed)
        .map(|store| Arc::new(Mutex::new(store)))
        .map_err(|error| format!("the store at {dir:?} does not open: {error}"))
}

/// The token source of `identity`, on the direct channel and `clock`.
pub(super) fn token_source(
    identity: &Arc<RunnerIdentity>,
    channels: &Channels,
    clock: &TestClock,
) -> Arc<TokenSource> {
    Arc::new(
        TokenSource::new(Arc::clone(identity), channels.direct.clone(), clock.clone())
            .with_timeout(CALL_TIMEOUT),
    )
}

/// A link over `store`, connecting on `channels.connect` with `tokens` and putting its blobs
/// on `channels.direct`, logging to `log`.
pub(super) fn stored_link(
    store: &Arc<Mutex<Store>>,
    tokens: Option<Arc<TokenSource>>,
    channels: &Channels,
    log: &Log,
) -> Link {
    Link::new(
        LinkSettings {
            plane_address: "the fake plane".to_owned(),
            call_timeout: CALL_TIMEOUT,
            push_guard: Duration::from_secs(40),
            store: Some(Arc::clone(store)),
            tokens,
            blobs: Some(channels.direct.clone()),
        },
        Some(channels.connect.clone()),
        log.shared(),
    )
}

/// What a relay connection's pumps do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Move bytes both ways.
    Forward,
    /// Stop reading the runner-to-plane direction; the bytes wait in the socket buffers.
    Hold,
    /// Move nothing and close nothing, for good.
    Freeze,
}

/// A TCP relay between a link and the plane, one switch per accepted connection.
pub(super) struct Relay {
    pub(super) url: String,
    /// The switch of each connection not frozen, in accept order.
    switches: Arc<Mutex<Vec<watch::Sender<Mode>>>>,
    accept: JoinHandle<()>,
    pumps: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

impl Relay {
    /// A relay on a fresh loopback port to the plane at `plane`.
    pub(super) async fn start(plane: SocketAddr) -> Result<Relay, String> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|error| format!("the relay does not bind: {error}"))?;
        let local = listener
            .local_addr()
            .map_err(|error| format!("the relay has no address: {error}"))?;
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
                    let (switch, mode) = watch::channel(Mode::Forward);
                    lock(&switches).push(switch);
                    let (runner_read, runner_write) = runner.into_split();
                    let (plane_read, plane_write) = upstream.into_split();
                    let up = tokio::spawn(pump(runner_read, plane_write, mode.clone(), true));
                    let down = tokio::spawn(pump(plane_read, runner_write, mode, false));
                    lock(&pumps).extend([up, down]);
                }
            }
        });
        Ok(Relay {
            url: format!("http://{local}"),
            switches,
            accept,
            pumps,
        })
    }

    /// Holds the runner-to-plane direction of every connection open and not frozen.
    pub(super) fn hold(&self) {
        for switch in lock(&self.switches).iter() {
            switch.send_replace(Mode::Hold);
        }
    }

    /// Forwards every connection open and not frozen again; what was held arrives in order.
    pub(super) fn release(&self) {
        for switch in lock(&self.switches).iter() {
            switch.send_replace(Mode::Forward);
        }
    }

    /// Makes every connection open half-open: it neither moves bytes nor closes, until the relay
    /// is dropped. Connections accepted later are forwarded.
    pub(super) fn freeze(&self) {
        for switch in lock(&self.switches).drain(..) {
            switch.send_replace(Mode::Freeze);
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.accept.abort();
        for pump in lock(&self.pumps).drain(..) {
            pump.abort();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Forwards `from` to `to` until either ends, as `mode` says; `holds` when a hold stops it.
async fn pump(
    mut from: tokio::net::tcp::OwnedReadHalf,
    mut to: tokio::net::tcp::OwnedWriteHalf,
    mut mode: watch::Receiver<Mode>,
    holds: bool,
) {
    let mut buffer = vec![0; 16 * 1024];
    // Once the switch is gone, the last mode stands.
    let mut watching = true;
    loop {
        let current = *mode.borrow_and_update();
        if current == Mode::Freeze || (current == Mode::Hold && holds && !watching) {
            // Held until the relay aborts this task.
            std::future::pending::<()>().await;
        }
        if current == Mode::Hold && holds {
            if mode.changed().await.is_err() {
                watching = false;
            }
            continue;
        }
        tokio::select! {
            biased;
            changed = mode.changed(), if watching => {
                if changed.is_err() {
                    watching = false;
                }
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

/// Polls `probe` every few milliseconds until it gives a value, within [`BOUND`]; the error
/// names `what` and the time waited.
pub(super) async fn eventually<T>(
    what: &str,
    probe: impl FnMut() -> Option<T>,
) -> Result<T, String> {
    eventually_within(BOUND, what, probe).await
}

/// [`eventually`] within `bound`.
pub(super) async fn eventually_within<T>(
    bound: Duration,
    what: &str,
    mut probe: impl FnMut() -> Option<T>,
) -> Result<T, String> {
    let start = StdInstant::now();
    loop {
        if let Some(value) = probe() {
            return Ok(value);
        }
        let waited = start.elapsed();
        if waited >= bound {
            return Err(format!("{what}: not within {waited:?}"));
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Runs `future` within [`BOUND`]; the error names `what`.
pub(super) async fn bounded<T>(what: &str, future: impl Future<Output = T>) -> Result<T, String> {
    tokio::time::timeout(BOUND, future)
        .await
        .map_err(|_| format!("{what}: no answer within {BOUND:?}"))
}

/// [`eventually`] for plain tests: it panics with the error.
pub(super) async fn wait_for<T>(what: &str, probe: impl FnMut() -> Option<T>) -> T {
    match eventually(what, probe).await {
        Ok(value) => value,
        Err(error) => panic!("{error}"),
    }
}

/// The plane's stored events of `runner` under the store epoch `epoch`, in arrival order.
pub(super) fn stored(plane: &RunningFakePlane, runner: &str, epoch: &str) -> Vec<StoredEvent> {
    plane
        .events(runner)
        .into_iter()
        .filter(|event| event.outbox_epoch == epoch)
        .collect()
}

/// The `HeartbeatAck`s generation `number`'s stream has read; `None` once it is not current.
pub(super) fn heartbeat_acks(link: &Link, number: u64) -> Option<u64> {
    link.shared
        .lock()
        .stream_of(number)
        .map(|stream| stream.heartbeat_acks)
}

/// The current generation of `link`.
pub(super) fn generation(link: &Link) -> Generation {
    link.shared.generation.borrow().clone()
}

/// The store's outbox position.
pub(super) fn position(store: &Arc<Mutex<Store>>) -> Result<LinkPosition, String> {
    lock(store)
        .link_position()
        .map_err(|error| format!("the store's position does not read: {error}"))
}

/// The store's outbox position, read off the async workers.
pub(super) async fn position_blocking(store: &Arc<Mutex<Store>>) -> Result<LinkPosition, String> {
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || position(&store))
        .await
        .map_err(|error| format!("the position read did not finish: {error}"))?
}

/// A worker-mode `Hello` at `protocol_minor`, which the fakes accept at or above their minimum.
pub(super) fn hello_template(protocol_minor: u32) -> wire::Hello {
    wire::Hello {
        runner_version: "0.1.0".to_owned(),
        protocol_minor,
        mode: wire::RunnerMode::Worker.into(),
        workers_total: 1,
        host: "conformance".to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        ..wire::Hello::default()
    }
}

/// A heartbeat holding `held`, with `last_seq`.
pub(super) fn heartbeat_of(held: Vec<wire::HeldAttempt>, last_seq: u64) -> wire::Heartbeat {
    wire::Heartbeat {
        state: wire::RunnerState::Online.into(),
        workers_free: 0,
        workers_total: 1,
        load: Some(wire::LoadSummary::default()),
        throttled_until: None,
        held,
        last_seq,
        capabilities_digest: sha256_hex(b""),
        suspended_kept: Vec::new(),
        budget: Vec::new(),
    }
}

/// `bytes`' sha256 in lowercase hex.
pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A runner-level warning saying `message`, stamped `at`.
pub(super) fn warning(message: &str, at: SystemTime) -> wire::RunnerEvent {
    wire::RunnerEvent {
        at: Some(prost_types::Timestamp::from(at)),
        body: Some(wire::runner_event::Body::Warning(wire::Warning {
            message: message.to_owned(),
        })),
        ..wire::RunnerEvent::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_relay_delivers_nothing_until_released() {
    let plane = checking().start().await.unwrap();
    let joined = joined(&plane).await.unwrap();
    let runner = joined.runner_id.as_str();
    let relay = Relay::start(address(&plane).unwrap()).await.unwrap();
    let clock = TestClock::new(plane.now());
    let log = Log::default();
    let channels = Channels::new(plane.url(), &relay.url, None).unwrap();
    let store = open_store(&joined.tmp.path().join("first")).unwrap();
    let tokens = token_source(&joined.identity, &channels, &clock);
    let link = stored_link(&store, Some(tokens), &channels, &log);
    let hello = link.hello(hello_template(0));
    bounded("the first hello", hello).await.unwrap().unwrap();
    let number = generation(&link).number;
    let beats =
        |plane: &RunningFakePlane| plane.last_heartbeat(runner).map_or(0, |(count, _)| count);
    let seen = beats(&plane);
    let acks = heartbeat_acks(&link, number).unwrap();

    relay.hold();
    link.send_timer_heartbeat(heartbeat_of(Vec::new(), 0));
    tokio::time::sleep(QUIET).await;
    assert_eq!(
        beats(&plane),
        seen,
        "a held heartbeat does not reach the plane"
    );
    relay.release();
    wait_for("the released heartbeat at the plane", || {
        (beats(&plane) == seen + 1).then_some(())
    })
    .await;
    wait_for("its HeartbeatAck on the stream", || {
        (heartbeat_acks(&link, number) == Some(acks + 1)).then_some(())
    })
    .await;

    // a connection opened after a freeze is forwarded
    relay.freeze();
    let channels = Channels::new(plane.url(), &relay.url, None).unwrap();
    let store = open_store(&joined.tmp.path().join("second")).unwrap();
    let tokens = token_source(&joined.identity, &channels, &clock);
    let second = stored_link(&store, Some(tokens), &channels, &log);
    let hello = second.hello(hello_template(0));
    bounded("the second hello", hello).await.unwrap().unwrap();
    let seen = beats(&plane);
    second.send_timer_heartbeat(heartbeat_of(Vec::new(), 0));
    wait_for("the second link's heartbeat at the plane", || {
        (beats(&plane) > seen).then_some(())
    })
    .await;
    link.close();
    second.close();
}

#[tokio::test]
async fn eventually_names_what_it_waited_for() {
    let failed = eventually_within(
        Duration::from_millis(20),
        "a probe that never holds",
        || None::<()>,
    )
    .await;
    let error = failed.unwrap_err();
    assert!(error.contains("a probe that never holds"), "{error}");
}
