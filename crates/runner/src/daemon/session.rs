//! The daemon's session with the plane: a supervisor task that drives the runner's [`Link`],
//! which owns the one `Connect` stream of the process.
//!
//! [`Session::spawn`] makes the link over a lazy channel to the plane's address, with HTTP/2
//! keep-alive pings so that a dead connection ends its stream, and a second lazy channel from
//! the same endpoint, with the same keep-alive, for the link's blob calls, so that their chunks
//! never share a connection with `Connect`; it then starts the supervisor, which:
//!
//! 1. without [`SessionConfig::credentials`], sends the relaxed `Register`, once per process,
//!    with only `runner_version` and the code stores of [`SessionConfig::runner_dir`] set, as
//!    [`held_code_stores`] lists them, retrying with backoff until the call succeeds; its
//!    repositories, memory store and definitions and settings locations become the facts when
//!    the answer passes its receive check.
//!    A joined runner, with credentials, registered when it joined and skips it: its facts come
//!    with its first `HelloAccepted`;
//! 2. opens a stream through the link with its own `Hello`, in the [`SessionConfig::mode`],
//!    observer by default, carrying the latest probe results and harnesses that
//!    [`SessionConfig::capabilities`] holds and the code stores of the runner directory, as
//!    `Register` lists them, but none after a `repository_mismatch` rejection until a `Hello` is
//!    accepted; the link takes the `Hello`'s outbox position from
//!    [`SessionConfig::store`], and with credentials opens `Connect` with a bearer from the
//!    access-token client ([`TokenSource`]) and sends `Reauthenticate` on the open stream when
//!    the client's token changes, checked every heartbeat period; without them it connects
//!    without a bearer, as a development plane allows;
//! 3. watches the link's stream generations and adopts any generation at or above the one it
//!    serves, a caller's included: on `Open` it replaces the facts with the ones the
//!    `HelloAccepted` carries, its locations included, counts the connection and serves the
//!    stream, resetting the backoff at its first timer heartbeat, once it has stayed open for a
//!    heartbeat period;
//!    on any `Ended` it pauses for the `GoAway`'s `reconnect_after`, as is, when it names one,
//!    or else for the backoff's next delay, then reopens with its own `Hello` only when that
//!    generation is still the newest, so it never replaces a caller's stream; on
//!    `upgrade_required`, from any generation, it ends in [`SessionState::UpgradeRequired`] and
//!    reconnects no more;
//! 4. while serving a stream, sends a `Heartbeat` every `heartbeat_seconds` the `HelloAccepted`
//!    names, with the latest usage limits that [`SessionConfig::limits`] hold and the
//!    [`probe::digest`] of the latest probe results, leaving the link's directive queue alone;
//! 5. sends one `CapabilitiesUpdate` with every result and harness each time the capabilities
//!    change while a stream is open; a closed sender means they change no more.
//!
//! The backoff runs from [`DEFAULT_BACKOFF_BASE`], 1 s, doubling to [`DEFAULT_BACKOFF_CAP`],
//! 60 s, and each delay is drawn with full jitter, uniformly between zero and that bound. The
//! channel's HTTP/2 keep-alive, a ping every 20 s answered within 10 s by default, drops a
//! half-open connection, which ends its stream, and the next open connects afresh.
//!
//! [`Session::credential`] and [`Session::report_head`] go through the link, which numbers each
//! by a fresh `request_id` and hands each answer to the request with that id. `Register` is
//! bounded by [`SessionConfig::call_timeout`], and so are the access-token client's
//! `Authenticate` and the link's `Connect` and `HelloAck`; a call that runs out is retried after
//! the backoff. While no stream is open,
//! every credential request and every head report fails at once as disconnected.
//! [`Session::link`] hands out the link for the other calls, the `PlaneLink` calls among them:
//! `hello`, `claim`, `heartbeat`, `report`, `put_record`, `acked` and `directive_notify`. With
//! [`SessionConfig::store`], the link sends the store's link outbox on every accepted stream and
//! receipts each directive `heartbeat` hands over; see the [`link`] module.
//!
//! The log names only states, the plane's URL, counts, request ids, error classes and token
//! expiries: never a token or another secret value.

pub mod link;

use std::fmt;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mintswarm_proto::check::Receive;
use mintswarm_proto::link::FromWireError;
use mintswarm_proto::runner::v1 as wire;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::usage::Limit;
use ring::rand::{SecureRandom as _, SystemRandom};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tonic::transport::{Channel, Endpoint};
use uuid::Uuid;

use link::{Generation, LinkSettings, Phase, StreamEnd};
pub use link::{Link, LinkError};

use crate::daemon::SharedLog;
use crate::exec::git::{HeldCodeStore, held_code_stores, unknown_git_probe};
use crate::exec::store::Store;
use crate::plane_auth::{Clock, RunnerIdentity, SystemClock, TokenSource};
use crate::probe::{self, Capabilities};

/// The backoff's first delay unless the config says otherwise.
pub const DEFAULT_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// The backoff's longest delay unless the config says otherwise.
pub const DEFAULT_BACKOFF_CAP: Duration = Duration::from_secs(60);

/// The heartbeat interval when a `HelloAccepted` names none.
const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(10);

/// How long opening a connection to the plane may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `Register`, `Authenticate` or opening `Connect` may take unless the config says
/// otherwise.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// How often an HTTP/2 keep-alive ping goes to the plane unless the config says otherwise.
pub const DEFAULT_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(20);

/// How long a keep-alive ping may go unanswered before the connection is dropped unless the
/// config says otherwise.
pub const DEFAULT_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long after the last `HeartbeatAck` a push credential request fenced by an attempt is
/// still sent unless the config says otherwise: 40 s.
pub const DEFAULT_PUSH_GUARD: Duration = Duration::from_secs(40);

/// What the session needs to know.
#[derive(Debug, Clone)]
pub struct SessionConfig {
    /// The plane's URL, `runner.yaml`'s `plane_address`.
    pub plane_address: String,
    /// The runner's release version, sent in `Register` and `Hello`.
    pub runner_version: String,
    /// How many jobs the runner runs at once, `runner.yaml`'s `workers`.
    pub workers_total: u32,
    /// The reconnect backoff.
    pub backoff: Backoff,
    /// How long `Register`, `Authenticate`, opening `Connect` or the `HelloAck` may take.
    pub call_timeout: Duration,
    /// How often an HTTP/2 keep-alive ping goes to the plane, idle or not.
    pub keep_alive_interval: Duration,
    /// How long a keep-alive ping may go unanswered before the connection is dropped.
    pub keep_alive_timeout: Duration,
    /// The latest usage limits of each polled harness, which every heartbeat carries; none by
    /// default.
    pub limits: Vec<watch::Receiver<Vec<Limit>>>,
    /// The latest probe results and harnesses, which `Hello` carries and whose changes go to
    /// the plane as `CapabilitiesUpdate`s; none, never changing, by default.
    pub capabilities: watch::Receiver<Capabilities>,
    /// The mode of the session's own `Hello`; observer by default.
    pub mode: wire::RunnerMode,
    /// How long after the last `HeartbeatAck` a push credential request fenced by an attempt is
    /// still sent; [`DEFAULT_PUSH_GUARD`] by default.
    pub push_guard: Duration,
    /// The runner store, whose outbox position every `Hello` carries and whose link outbox the
    /// link sends; none by default, when `Hello` carries a per-process epoch and an empty outbox,
    /// and the link has no outbox.
    pub store: Option<Arc<Mutex<Store>>>,
    /// The joined runner's identity, with which the link takes its access tokens and the
    /// session skips `Register`; none by default, when the runner connects without a token.
    pub credentials: Option<Credentials>,
    /// The runner directory, whose code stores `Register` and every `Hello` list; none by
    /// default, when they list none.
    pub runner_dir: Option<PathBuf>,
}

/// A joined runner's identity and the clock that measures what remains of its access tokens.
/// Its `Debug` shows only the identity's, which never shows the key.
#[derive(Clone)]
pub struct Credentials {
    identity: Arc<RunnerIdentity>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    /// `identity`'s credentials, on the machine's own clocks.
    pub fn new(identity: impl Into<Arc<RunnerIdentity>>) -> Self {
        Credentials {
            identity: identity.into(),
            clock: Arc::new(SystemClock),
        }
    }

    /// The same credentials, measuring tokens on `clock`.
    #[must_use]
    pub fn with_clock(mut self, clock: impl Clock) -> Self {
        self.clock = Arc::new(clock);
        self
    }
}

impl SessionConfig {
    /// A config for the plane at `plane_address`, with this build's version, one worker, and the
    /// default backoff, call timeout, keep-alive and push guard, observer mode, no usage limits,
    /// no capabilities, no store, no credentials and no runner directory.
    pub fn new(plane_address: impl Into<String>) -> Self {
        SessionConfig {
            plane_address: plane_address.into(),
            runner_version: env!("CARGO_PKG_VERSION").to_owned(),
            workers_total: 1,
            backoff: Backoff::new(DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP),
            call_timeout: DEFAULT_CALL_TIMEOUT,
            keep_alive_interval: DEFAULT_KEEP_ALIVE_INTERVAL,
            keep_alive_timeout: DEFAULT_KEEP_ALIVE_TIMEOUT,
            limits: Vec::new(),
            capabilities: watch::channel(Capabilities::default()).1,
            mode: wire::RunnerMode::Observer,
            push_guard: DEFAULT_PUSH_GUARD,
            store: None,
            credentials: None,
            runner_dir: None,
        }
    }
}

/// An exponential backoff with full jitter: each delay is drawn uniformly between zero and a
/// bound that is `base` at first, then twice the last bound, never above `cap`, until reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    /// The bound of the last delay; `None` before the first or after a reset.
    bound: Option<Duration>,
}

impl Backoff {
    /// A backoff starting at `base` and capped at `cap`; a cap below `base` is raised to it.
    pub fn new(base: Duration, cap: Duration) -> Self {
        Backoff {
            base,
            cap: cap.max(base),
            bound: None,
        }
    }

    /// The next delay, drawn between zero and the next bound; the bound itself when the system
    /// gives no random bytes.
    pub fn next_delay(&mut self) -> Duration {
        let bound = self.next_bound();
        let mut bytes = [0; 8];
        match SystemRandom::new().fill(&mut bytes) {
            Ok(()) => full_jitter(bound, u64::from_le_bytes(bytes)),
            Err(_) => bound,
        }
    }

    /// Takes the next bound: `base`, then twice the last, never above `cap`.
    fn next_bound(&mut self) -> Duration {
        let bound = match self.bound {
            None => self.base,
            Some(last) => last.saturating_mul(2).min(self.cap),
        };
        self.bound = Some(bound);
        bound
    }

    /// Starts again from `base`.
    pub fn reset(&mut self) {
        self.bound = None;
    }
}

/// `bound` scaled by `random / 2^64`: a delay between zero and `bound`, spread evenly when
/// `random` is.
fn full_jitter(bound: Duration, random: u64) -> Duration {
    const NANOS: u128 = 1_000_000_000;
    let Some(product) = bound.as_nanos().checked_mul(u128::from(random)) else {
        return bound;
    };
    let scaled = product >> 64;
    let seconds = u64::try_from(scaled / NANOS).unwrap_or(u64::MAX);
    let nanos = u32::try_from(scaled % NANOS).unwrap_or(0);
    Duration::new(seconds, nanos).min(bound)
}

/// The delay a stream's end names for the next reconnect: a `GoAway`'s `reconnect_after`, as
/// is; `None` leaves it to the backoff.
fn reconnect_delay(end: StreamEnd) -> Option<Duration> {
    match end {
        StreamEnd::GoAway(delay) => delay,
        _ => None,
    }
}

/// Where the session stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Registering, authenticating, opening a stream or waiting to retry.
    Connecting,
    /// A stream is open and its `Hello` accepted.
    Connected,
    /// The plane rejected the `Hello` with `upgrade_required`; the session no longer reconnects.
    UpgradeRequired,
    /// The session ended for good: its plane address is not a URL, or its handle is gone.
    Stopped,
}

/// What the plane told the runner about its project, from the latest `HelloAccepted`, or from
/// the `RegisterResponse` before the first one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The `HelloAccepted`'s session id; `None` while the facts come from `Register`.
    pub session_id: Option<String>,
    /// The project's repositories.
    pub repositories: Vec<wire::ProjectRepository>,
    /// The project's memory store, when it has one.
    pub memory_store: Option<wire::MemoryStoreLocation>,
    /// The project's definitions location, when the answer names one.
    pub definitions: Option<wire::ProjectLocation>,
    /// The project's settings location, when the answer names one.
    pub settings: Option<wire::ProjectLocation>,
}

/// The session's state, its facts and how many streams the plane has accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Where the session stands.
    pub state: SessionState,
    /// The latest facts, `None` before any arrive.
    pub facts: Option<Facts>,
    /// How many accepted streams the session has served.
    pub connections: u64,
}

/// Why a credential request has no credential.
#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    /// No stream was open, or it ended before the answer came.
    #[error("the session with the plane is not connected")]
    Disconnected,
    /// The plane refused the request.
    #[error("the plane refused the credential: {reason}: {detail}")]
    Denied {
        /// The refusal's reason, as the proto names it.
        reason: String,
        /// The plane's explanation.
        detail: String,
    },
    /// The plane's answer fails its receive check, or the granted credential has no domain
    /// value; the error names the field and the rule, never a value.
    #[error("the plane's credential answer is malformed: {0}")]
    Malformed(FromWireError),
    /// A push fenced by an attempt was refused locally: no `HeartbeatAck` confirmed the lease
    /// within the push guard's limit.
    #[error("the lease is unconfirmed: no heartbeat was acknowledged within the push guard")]
    LeaseUnconfirmed,
}

impl From<LinkError> for CredentialError {
    fn from(error: LinkError) -> Self {
        match error {
            LinkError::Denied { reason, detail } => CredentialError::Denied { reason, detail },
            LinkError::Malformed(error) => CredentialError::Malformed(error),
            LinkError::LeaseUnconfirmed => CredentialError::LeaseUnconfirmed,
            // A credential call gives none of the others.
            LinkError::Disconnected
            | LinkError::Rejected(_)
            | LinkError::Failed(_)
            | LinkError::TimedOut
            | LinkError::Unauthenticated(_)
            | LinkError::Position(_)
            | LinkError::Outbox(_) => CredentialError::Disconnected,
        }
    }
}

/// Why a head report was not recorded.
#[derive(Debug, thiserror::Error)]
pub enum ReportError {
    /// No stream was open, or it ended before the answer came.
    #[error("the session with the plane is not connected")]
    Disconnected,
    /// The plane answered that it did not record the report.
    #[error("the plane did not record the pushed head: {0}")]
    NotRecorded(String),
}

/// A pushed head of a job branch to report: [`Session::report_head`]'s input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushedHead {
    /// The repository's repo key.
    pub repo_key: String,
    /// The job branch pushed.
    pub branch: String,
    /// The full commit id the branch was at before the push.
    pub previous_head: String,
    /// The full commit id the branch was pushed to.
    pub head: String,
    /// Whether `head` kept the shape of `previous_head`.
    pub shape_kept: bool,
}

/// A handle on the running session; dropping it ends the task and closes the link.
#[derive(Debug)]
pub struct Session {
    link: Arc<Link>,
    status: watch::Receiver<Status>,
    task: JoinHandle<()>,
}

impl Session {
    /// Starts the supervisor task on the current tokio runtime, logging to `log`.
    pub fn spawn(config: SessionConfig, log: impl Write + Send + 'static) -> Session {
        let log = SharedLog::new(log);
        let endpoint = Endpoint::from_shared(config.plane_address.clone())
            .ok()
            .map(|endpoint| {
                endpoint
                    .connect_timeout(CONNECT_TIMEOUT)
                    .http2_keep_alive_interval(config.keep_alive_interval)
                    .keep_alive_timeout(config.keep_alive_timeout)
                    .keep_alive_while_idle(true)
            });
        let channel = endpoint.as_ref().map(Endpoint::connect_lazy);
        // The blob calls' own connection, so their chunks never share a flow-control window
        // with `Connect`.
        let blobs = endpoint.as_ref().map(Endpoint::connect_lazy);
        let client = channel.clone().map(RunnerServiceClient::new);
        let tokens =
            config
                .credentials
                .as_ref()
                .zip(channel.clone())
                .map(|(credentials, channel)| {
                    Arc::new(
                        TokenSource::new(
                            Arc::clone(&credentials.identity),
                            channel,
                            Arc::clone(&credentials.clock),
                        )
                        .with_timeout(config.call_timeout),
                    )
                });
        let link = Arc::new(Link::new(
            LinkSettings {
                plane_address: config.plane_address.clone(),
                call_timeout: config.call_timeout,
                push_guard: config.push_guard,
                store: config.store.clone(),
                tokens,
                blobs,
            },
            channel,
            log.clone(),
        ));
        let (status, watched) = watch::channel(Status {
            state: SessionState::Connecting,
            facts: None,
            connections: 0,
        });
        let supervisor = Supervisor {
            backoff: config.backoff.clone(),
            config,
            log,
            link: Arc::clone(&link),
            client,
            status,
            unlisted: false,
        };
        let task = tokio::spawn(supervisor.run());
        Session {
            link,
            status: watched,
            task,
        }
    }

    /// The session's link with the plane.
    pub fn link(&self) -> Arc<Link> {
        Arc::clone(&self.link)
    }

    /// The latest facts, `None` before any arrive.
    pub fn facts(&self) -> Option<Facts> {
        self.status.borrow().facts.clone()
    }

    /// How many accepted streams the session has served.
    pub fn connections(&self) -> u64 {
        self.status.borrow().connections
    }

    /// Where the session stands.
    pub fn state(&self) -> SessionState {
        self.status.borrow().state
    }

    /// A receiver of every change of the status.
    pub fn watch(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    /// Waits until a stream is open and accepted; returns at once when one is.
    ///
    /// # Errors
    ///
    /// Returns the state the session ended in when it stops without connecting.
    pub async fn wait_connected(&self) -> Result<(), SessionState> {
        let mut status = self.status.clone();
        let ended = status
            .wait_for(|status| {
                matches!(
                    status.state,
                    SessionState::Connected | SessionState::UpgradeRequired | SessionState::Stopped
                )
            })
            .await
            .map(|status| status.state)
            .unwrap_or(SessionState::Stopped);
        match ended {
            SessionState::Connected => Ok(()),
            other => Err(other),
        }
    }

    /// Asks the plane for a credential for `request`, under a fresh `request_id` in place of its
    /// own, at once; the returned future waits for the answer with that id.
    ///
    /// # Errors
    ///
    /// [`CredentialError::Disconnected`] at once when no stream is open, while the session
    /// registers, authenticates, opens `Connect` or waits to retry, or when the stream ends
    /// before the answer; the caller may answer it by asking again.
    /// [`CredentialError::LeaseUnconfirmed`] at once for a push fenced by an attempt when more
    /// than [`SessionConfig::push_guard`] has passed since the last `HeartbeatAck`.
    /// [`CredentialError::Denied`] with the plane's refusal. [`CredentialError::Malformed`] for
    /// an answer that fails its receive check, such as a credential without its token or
    /// expiry.
    pub fn credential(
        &self,
        request: &wire::CredentialRequest,
    ) -> impl Future<Output = Result<wire::Credential, CredentialError>> + Send + 'static {
        let answer = self.link.credential(request.clone());
        async move { answer.await.map_err(CredentialError::from) }
    }

    /// Reports `pushed` to the plane as a `HeadPushed` numbered by a fresh `request_id`, at
    /// once; the returned future waits for the `HeadRecorded` with that id.
    ///
    /// # Errors
    ///
    /// [`ReportError::Disconnected`] at once when no stream is open, or when the stream ends
    /// before the answer. [`ReportError::NotRecorded`] with the plane's detail when it answers
    /// `recorded: false`.
    pub fn report_head(
        &self,
        pushed: PushedHead,
    ) -> impl Future<Output = Result<(), ReportError>> + Send + 'static {
        self.link.report_head(wire::HeadPushed {
            request_id: Uuid::now_v7().to_string(),
            repo_key: pushed.repo_key,
            branch: pushed.branch,
            previous_head: pushed.previous_head,
            head: pushed.head,
            shape_kept: pushed.shape_kept,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
        self.link.close();
    }
}

/// Why `Register` failed.
enum CallFailure {
    /// It failed with this code.
    Failed(tonic::Code),
    /// It ran past the call timeout.
    TimedOut,
}

/// The supervisor task's state.
struct Supervisor {
    config: SessionConfig,
    backoff: Backoff,
    log: SharedLog,
    link: Arc<Link>,
    /// The plane's client; `None` when its address is not a URL.
    client: Option<RunnerServiceClient<Channel>>,
    status: watch::Sender<Status>,
    /// Whether the next `Hello`s list no stores: set by a `repository_mismatch` rejection and
    /// cleared when a `Hello` is accepted.
    unlisted: bool,
}

impl Supervisor {
    /// Writes one log line.
    fn log(&self, line: std::fmt::Arguments<'_>) {
        let mut log = self.log.clone();
        // A log that cannot be written leaves the session running.
        let _ = writeln!(log, "mintswarm-runner: {line}");
        let _ = log.flush();
    }

    fn set_state(&self, state: SessionState) {
        self.status.send_if_modified(|status| {
            let changed = status.state != state;
            status.state = state;
            changed
        });
    }

    async fn run(mut self) {
        let url = self.config.plane_address.clone();
        let Some(mut client) = self.client.clone() else {
            self.log(format_args!("the plane address {url} is not a valid URL"));
            self.set_state(SessionState::Stopped);
            return;
        };
        self.log(format_args!("connecting to {url}"));
        while self.config.credentials.is_none()
            && let Err(failure) = self.register(&mut client).await
        {
            let text = match failure {
                CallFailure::Failed(code) => format!("failed: {code:?}"),
                CallFailure::TimedOut => "timed out".to_owned(),
            };
            self.log(format_args!("Register {text}"));
            self.pause(None).await;
        }
        let mut generations = self.link.generation();
        let mut own = generations.borrow().number;
        let hello = self.hello().await;
        self.link.reopen(hello, own).await;
        // The generation whose `Open` was counted, and its heartbeat timer.
        let mut served: Option<u64> = None;
        let mut heartbeat: Option<tokio::time::Interval> = None;
        // Whether the capabilities' sender is alive, so that they may still change.
        let mut capabilities_open = true;
        loop {
            let current: Generation = generations.borrow_and_update().clone();
            if self.link.upgrade_required() {
                self.log(format_args!(
                    "the plane requires a newer runner; not reconnecting"
                ));
                self.set_state(SessionState::UpgradeRequired);
                return;
            }
            if current.number < own {
                // Phases only move forward, so this never happens; wait for the next one.
                if generations.changed().await.is_err() {
                    return;
                }
                continue;
            }
            own = current.number;
            match current.phase {
                Phase::Opening => {
                    heartbeat = None;
                    self.set_state(SessionState::Connecting);
                    if generations.changed().await.is_err() {
                        return;
                    }
                }
                Phase::Open(accepted) => {
                    if served != Some(own) {
                        served = Some(own);
                        heartbeat = Some(heartbeat_timer(&accepted));
                        self.adopt(&accepted);
                    }
                    let Some(timer) = heartbeat.as_mut() else {
                        continue;
                    };
                    if !self
                        .serve(&mut generations, timer, &mut capabilities_open)
                        .await
                    {
                        return;
                    }
                }
                Phase::Ended(end) => {
                    heartbeat = None;
                    self.set_state(SessionState::Connecting);
                    let delay = self.ended(end);
                    self.pause(delay).await;
                    let hello = self.hello().await;
                    self.link.reopen(hello, own).await;
                }
            }
        }
    }

    /// Takes the end of the stream the session served: after a `repository_mismatch`
    /// rejection, the `Hello`s list no stores until one is accepted. Gives the pause the end
    /// names, `None` leaving it to the backoff.
    fn ended(&mut self, end: StreamEnd) -> Option<Duration> {
        if end == StreamEnd::Rejected(wire::HelloRejectionStatus::RepositoryMismatch) {
            self.unlisted = true;
            self.log(format_args!(
                "the plane does not accept the listed stores; the next Hello lists none"
            ));
        }
        reconnect_delay(end)
    }

    /// Takes an accepted stream's facts and counts the connection; the next `Hello`s list the
    /// stores again. The backoff is left alone: a stream that ends before its first heartbeat,
    /// as when its sender cannot read the store, does not reset it.
    fn adopt(&mut self, accepted: &wire::HelloAccepted) {
        self.unlisted = false;
        self.status.send_modify(|status| {
            status.state = SessionState::Connected;
            status.connections += 1;
            status.facts = Some(Facts {
                session_id: Some(accepted.session_id.clone()),
                repositories: accepted.repositories.clone(),
                memory_store: accepted.memory_store.clone(),
                definitions: accepted.definitions.clone(),
                settings: accepted.settings.clone(),
            });
        });
    }

    /// Serves the open stream until the generation channel changes: the timer heartbeat and
    /// the capabilities updates. `false` when the link is gone.
    async fn serve(
        &mut self,
        generations: &mut watch::Receiver<Generation>,
        heartbeat: &mut tokio::time::Interval,
        capabilities_open: &mut bool,
    ) -> bool {
        loop {
            tokio::select! {
                changed = generations.changed() => return changed.is_ok(),
                _ = heartbeat.tick() => self.timer_heartbeat(),
                changed = self.config.capabilities.changed(), if *capabilities_open => {
                    if changed.is_err() {
                        *capabilities_open = false;
                        continue;
                    }
                    let capabilities = self.config.capabilities.borrow_and_update().clone();
                    self.link.send_capabilities(wire::CapabilitiesUpdate {
                        capabilities: capabilities.results,
                        harnesses: capabilities.harnesses,
                    });
                    self.log(format_args!("the capabilities changed; sent them to the plane"));
                }
            }
        }
    }

    /// Sends the timer heartbeat on the open stream, which has then stayed open for a heartbeat
    /// period, so the backoff starts again from its base.
    fn timer_heartbeat(&mut self) {
        self.backoff.reset();
        self.link.send_timer_heartbeat(self.heartbeat());
    }

    /// The code stores of the runner directory, as [`held_code_stores`] lists them on a
    /// blocking thread with the latest `tool.git` result; none without a runner directory.
    async fn listed(&self) -> Vec<HeldCodeStore> {
        let Some(dir) = self.config.runner_dir.clone() else {
            return Vec::new();
        };
        let git = self
            .config
            .capabilities
            .borrow()
            .result("tool.git")
            .cloned()
            .unwrap_or_else(unknown_git_probe);
        let mut log = self.log.clone();
        tokio::task::spawn_blocking(move || held_code_stores(&dir, &git, &mut log))
            .await
            .unwrap_or_default()
    }

    /// The relaxed `Register`: only `runner_version` and the code stores of the runner
    /// directory.
    async fn register_request(&self) -> wire::RegisterRequest {
        wire::RegisterRequest {
            runner_version: self.config.runner_version.clone(),
            repositories: self
                .listed()
                .await
                .iter()
                .map(HeldCodeStore::register_repository)
                .collect(),
            ..wire::RegisterRequest::default()
        }
    }

    /// Sends the relaxed `Register`; keeps its facts when the answer passes its receive check
    /// and no `HelloAccepted` has set any yet.
    async fn register(
        &mut self,
        client: &mut RunnerServiceClient<Channel>,
    ) -> Result<(), CallFailure> {
        let request = self.register_request().await;
        let response =
            match tokio::time::timeout(self.config.call_timeout, client.register(request)).await {
                Ok(Ok(response)) => response.into_inner(),
                Ok(Err(status)) => return Err(CallFailure::Failed(status.code())),
                Err(_) => return Err(CallFailure::TimedOut),
            };
        match response.receive() {
            Ok(response) => {
                self.status.send_modify(|status| {
                    if status.facts.is_none() {
                        status.facts = Some(Facts {
                            session_id: None,
                            repositories: response.repositories,
                            memory_store: response.memory_store,
                            definitions: response.definitions,
                            settings: response.settings,
                        });
                    }
                });
                self.log(format_args!("registered"));
            }
            Err(error) => self.log(format_args!(
                "registered; the answer fails its receive check ({error}), so its facts are not kept"
            )),
        }
        Ok(())
    }

    /// The session's own `Hello`, in the configured mode, with the latest capabilities, which
    /// are then seen, and the code stores of the runner directory, none while a
    /// `repository_mismatch` is unanswered; the link sets its outbox position.
    async fn hello(&mut self) -> wire::Hello {
        let repositories = if self.unlisted {
            Vec::new()
        } else {
            self.listed()
                .await
                .iter()
                .map(HeldCodeStore::hello_repository)
                .collect()
        };
        let capabilities = self.config.capabilities.borrow_and_update().clone();
        wire::Hello {
            runner_version: self.config.runner_version.clone(),
            protocol_minor: 0,
            mode: self.config.mode.into(),
            workers_total: self.config.workers_total,
            host: rustix::system::uname()
                .nodename()
                .to_string_lossy()
                .into_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            harnesses: capabilities.harnesses,
            capabilities: capabilities.results,
            repositories,
            ..wire::Hello::default()
        }
    }

    /// The periodic `Heartbeat`: online, every worker free, no load, no held attempts, the usage
    /// limits as they were last read, each with its own time, and the digest of the latest probe
    /// results.
    fn heartbeat(&self) -> wire::Heartbeat {
        wire::Heartbeat {
            state: wire::RunnerState::Online.into(),
            workers_free: self.config.workers_total,
            workers_total: self.config.workers_total,
            load: Some(wire::LoadSummary::default()),
            capabilities_digest: probe::digest(&self.config.capabilities.borrow().results),
            budget: self
                .config
                .limits
                .iter()
                .flat_map(|limits| limits.borrow().clone())
                .collect(),
            ..wire::Heartbeat::default()
        }
    }

    /// Waits `delay`, or the next backoff delay when `None`.
    async fn pause(&mut self, delay: Option<Duration>) {
        let delay = delay.unwrap_or_else(|| self.backoff.next_delay());
        self.log(format_args!("reconnecting in {} ms", delay.as_millis()));
        tokio::time::sleep(delay).await;
    }
}

/// The heartbeat timer of an accepted stream: every `heartbeat_seconds` its timings name, the
/// first one period from now.
fn heartbeat_timer(accepted: &wire::HelloAccepted) -> tokio::time::Interval {
    let seconds = accepted
        .timings
        .as_ref()
        .map_or(0, |timings| timings.heartbeat_seconds);
    let period = heartbeat_period(seconds);
    let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

/// The heartbeat interval for a `HelloAccepted`'s `heartbeat_seconds`, the default for 0.
fn heartbeat_period(seconds: u32) -> Duration {
    if seconds == 0 {
        DEFAULT_HEARTBEAT
    } else {
        Duration::from_secs(seconds.into())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use mintswarm_proto::runner::v1::connect_request;
    use tempfile::TempDir;

    use super::*;
    use crate::exec::git::tests::git_probe;
    use crate::exec::git::{GitHostSettings, RepoStores};

    const MS: Duration = Duration::from_millis(1);

    /// A supervisor for `config` whose link has opened nothing.
    fn supervisor(config: SessionConfig, backoff: Backoff) -> Supervisor {
        let log = SharedLog::new(std::io::sink());
        let link = Arc::new(Link::new(
            LinkSettings {
                plane_address: config.plane_address.clone(),
                call_timeout: config.call_timeout,
                push_guard: config.push_guard,
                store: None,
                tokens: None,
                blobs: None,
            },
            None,
            log.clone(),
        ));
        let (status, _watched) = watch::channel(Status {
            state: SessionState::Connecting,
            facts: None,
            connections: 0,
        });
        Supervisor {
            config,
            backoff,
            log,
            link,
            client: None,
            status,
            unlisted: false,
        }
    }

    /// Takes the next delay and checks that it lies within its bound, which it returns.
    #[track_caller]
    fn next_within(backoff: &mut Backoff) -> Duration {
        let delay = backoff.next_delay();
        let bound = backoff.bound.expect("a delay sets the bound");
        assert!(delay <= bound, "{delay:?} above {bound:?}");
        bound
    }

    #[test]
    fn the_default_backoff_bound_runs_from_one_to_sixty_seconds() {
        let mut backoff = SessionConfig::new("http://127.0.0.1:9").backoff;
        let bounds: Vec<_> = (0..8)
            .map(|_| next_within(&mut backoff).as_secs())
            .collect();
        assert_eq!(bounds, [1, 2, 4, 8, 16, 32, 60, 60]);
    }

    #[test]
    fn a_reset_starts_the_backoff_again() {
        let mut backoff = SessionConfig::new("http://127.0.0.1:9").backoff;
        for _ in 0..4 {
            next_within(&mut backoff);
        }
        backoff.reset();
        assert_eq!(backoff.bound, None);
        assert_eq!(next_within(&mut backoff), Duration::from_secs(1));
    }

    #[test]
    fn a_cap_below_the_base_is_the_base() {
        let mut backoff = Backoff::new(10 * MS, MS);
        assert_eq!(next_within(&mut backoff), 10 * MS);
        assert_eq!(next_within(&mut backoff), 10 * MS);
    }

    #[test]
    fn full_jitter_spans_zero_to_the_bound() {
        let bound = Duration::from_secs(60);
        assert_eq!(full_jitter(bound, 0), Duration::ZERO);
        let top = full_jitter(bound, u64::MAX);
        assert!(top <= bound, "{top:?}");
        assert!(bound - top < MS, "{top:?}");
        assert_eq!(full_jitter(bound, 1 << 63), Duration::from_secs(30));
        assert_eq!(full_jitter(Duration::MAX, u64::MAX), Duration::MAX);
    }

    #[test]
    fn every_default_delay_lies_within_its_bound() {
        let mut backoff = SessionConfig::new("http://127.0.0.1:9").backoff;
        let mut below_half = 0;
        for round in 0..1000 {
            if round % 10 == 0 {
                backoff.reset();
            }
            let delay = backoff.next_delay();
            let bound = backoff.bound.unwrap();
            assert!(delay <= bound, "{delay:?} above {bound:?}");
            if delay < bound / 2 {
                below_half += 1;
            }
        }
        // Drawn evenly, about half of the delays lie below half their bound.
        assert!((300..=700).contains(&below_half), "{below_half}");
    }

    #[test]
    fn a_go_aways_delay_is_taken_as_is() {
        assert_eq!(
            reconnect_delay(StreamEnd::GoAway(Some(Duration::from_secs(90)))),
            Some(Duration::from_secs(90))
        );
        assert_eq!(reconnect_delay(StreamEnd::GoAway(None)), None);
        assert_eq!(reconnect_delay(StreamEnd::Lost), None);
        assert_eq!(reconnect_delay(StreamEnd::Failed), None);
    }

    #[test]
    fn the_default_config_is_an_observer_with_a_40_s_push_guard_and_no_store() {
        let config = SessionConfig::new("http://127.0.0.1:9");
        assert_eq!(config.mode, wire::RunnerMode::Observer);
        assert_eq!(config.push_guard, Duration::from_secs(40));
        assert!(config.store.is_none());
        assert!(config.credentials.is_none());
    }

    #[tokio::test]
    async fn a_pause_takes_the_given_delay_over_the_backoff() {
        let mut supervisor = supervisor(
            SessionConfig::new("http://127.0.0.1:9"),
            Backoff::new(Duration::from_secs(3600), Duration::from_secs(3600)),
        );
        // The pause takes the given delay, not the hour of the backoff.
        tokio::time::timeout(Duration::from_secs(5), supervisor.pause(Some(5 * MS)))
            .await
            .expect("the pause ends after the given delay");
        assert_eq!(supervisor.backoff.bound, None, "no backoff step was taken");
    }

    #[tokio::test]
    async fn a_stream_ending_before_its_first_heartbeat_keeps_the_backoff_growing() {
        let mut supervisor = supervisor(
            SessionConfig::new("http://127.0.0.1:9"),
            Backoff::new(MS, 50 * MS),
        );
        let accepted = wire::HelloAccepted::default();
        // Two cycles of an accepted stream that its sender ends at once on a store error.
        for bound in [MS, 2 * MS] {
            supervisor.adopt(&accepted);
            tokio::time::timeout(Duration::from_secs(5), supervisor.pause(None))
                .await
                .expect("the pause ends within its bound");
            assert_eq!(supervisor.backoff.bound, Some(bound));
        }
        assert_eq!(supervisor.status.borrow().connections, 2);

        // A stream that stays open for a heartbeat period starts the backoff again.
        supervisor.adopt(&accepted);
        supervisor.timer_heartbeat();
        assert_eq!(supervisor.backoff.bound, None);
    }

    #[test]
    fn the_heartbeat_period_follows_the_timings() {
        assert_eq!(heartbeat_period(0), DEFAULT_HEARTBEAT);
        assert_eq!(heartbeat_period(3), Duration::from_secs(3));
    }

    #[tokio::test]
    async fn the_heartbeat_and_the_hello_pass_the_receive_check() {
        let limit = |name: &str| Limit {
            name: name.to_owned(),
            used_percent: 1.0,
            ..Limit::default()
        };
        let budget = |supervisor: &Supervisor| {
            let Some(connect_request::Body::Heartbeat(heartbeat)) = wire::ConnectRequest {
                body: Some(connect_request::Body::Heartbeat(supervisor.heartbeat())),
            }
            .receive()
            .unwrap()
            .body
            else {
                panic!("a heartbeat");
            };
            heartbeat.budget
        };
        let mut supervisor = supervisor(
            SessionConfig::new("http://127.0.0.1:9"),
            Backoff::new(MS, MS),
        );
        assert!(budget(&supervisor).is_empty(), "no limits by default");
        let (first, watched) = watch::channel(vec![limit("a")]);
        let (_second, also_watched) = watch::channel(vec![limit("b")]);
        supervisor.config.limits = vec![watched, also_watched];
        assert_eq!(budget(&supervisor), [limit("a"), limit("b")]);
        first.send_replace(Vec::new());
        assert_eq!(budget(&supervisor), [limit("b")]);
        // The link sets the outbox epoch before the Hello is sent.
        let hello = wire::Hello {
            outbox_epoch: Uuid::now_v7().to_string(),
            ..supervisor.hello().await
        };
        wire::ConnectRequest {
            body: Some(connect_request::Body::Hello(hello)),
        }
        .receive()
        .unwrap();
    }

    /// The code repository `key` at `git@github.com:o/<key>.git`, on `main`.
    fn code(key: &str) -> wire::ProjectRepository {
        wire::ProjectRepository {
            repo_key: key.to_owned(),
            remote: format!("git@github.com:o/{key}.git"),
            work_branch: "main".to_owned(),
        }
    }

    /// A runner directory holding the code stores `app` and `docs` and the location store of
    /// a definitions location in `o/defs`.
    fn two_code_stores() -> TempDir {
        let dir = TempDir::new().unwrap();
        RepoStores::ensure(
            dir.path(),
            &git_probe(Some("2.45.0")),
            &GitHostSettings::default(),
            &[code("app"), code("docs")],
            Some(&wire::ProjectLocation {
                remote: "git@github.com:o/defs.git".to_owned(),
                git_ref: "main".to_owned(),
                path: ".mintswarm".to_owned(),
            }),
            None,
            &mut Vec::new(),
        );
        let mut names: Vec<String> = std::fs::read_dir(dir.path().join("repos"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["app.git", "docs.git", "o--defs.git"]);
        dir
    }

    /// A supervisor listing the code stores of `dir`.
    fn listing(dir: &Path) -> Supervisor {
        let mut config = SessionConfig::new("http://127.0.0.1:9");
        config.runner_dir = Some(dir.to_path_buf());
        supervisor(config, Backoff::new(MS, MS))
    }

    /// The repo keys and remotes a `Hello` lists.
    async fn hello_pairs(supervisor: &mut Supervisor) -> Vec<(String, String)> {
        supervisor
            .hello()
            .await
            .repositories
            .into_iter()
            .map(|listed| (listed.repo_key, listed.remote))
            .collect()
    }

    #[tokio::test]
    async fn register_and_hello_list_the_same_stores_of_one_directory() {
        let dir = two_code_stores();
        let mut supervisor = listing(dir.path());
        let register: Vec<(String, String)> = supervisor
            .register_request()
            .await
            .repositories
            .into_iter()
            .map(|listed| (listed.repo_key, listed.remote))
            .collect();
        let expected = [
            ("app".to_owned(), "git@github.com:o/app.git".to_owned()),
            ("docs".to_owned(), "git@github.com:o/docs.git".to_owned()),
        ];
        assert_eq!(register, expected);
        assert_eq!(hello_pairs(&mut supervisor).await, register);
    }

    #[tokio::test]
    async fn a_directory_without_stores_lists_none_in_register_or_hello() {
        let dir = TempDir::new().unwrap();
        let mut empty = listing(dir.path());
        assert!(empty.register_request().await.repositories.is_empty());
        assert!(empty.hello().await.repositories.is_empty());

        // Without a runner directory, nothing is listed either.
        let mut unset = supervisor(
            SessionConfig::new("http://127.0.0.1:9"),
            Backoff::new(MS, MS),
        );
        assert!(unset.register_request().await.repositories.is_empty());
        assert!(unset.hello().await.repositories.is_empty());
    }

    #[tokio::test]
    async fn ended_with_a_repository_mismatch_makes_hello_list_none_until_one_is_accepted() {
        let dir = two_code_stores();
        let mut supervisor = listing(dir.path());
        let both = hello_pairs(&mut supervisor).await;
        assert_eq!(both.len(), 2, "{both:?}");

        assert_eq!(
            supervisor.ended(StreamEnd::Rejected(
                wire::HelloRejectionStatus::RepositoryMismatch
            )),
            None
        );
        assert!(hello_pairs(&mut supervisor).await.is_empty());
        // A lost stream before one is accepted keeps listing none.
        assert_eq!(supervisor.ended(StreamEnd::Lost), None);
        assert!(hello_pairs(&mut supervisor).await.is_empty());

        supervisor.adopt(&wire::HelloAccepted::default());
        assert_eq!(hello_pairs(&mut supervisor).await, both);
        // A lost stream leaves the listing as it was.
        assert_eq!(supervisor.ended(StreamEnd::Lost), None);
        assert_eq!(hello_pairs(&mut supervisor).await, both);
        assert_eq!(
            supervisor.ended(StreamEnd::GoAway(Some(5 * MS))),
            Some(5 * MS)
        );
    }
}
