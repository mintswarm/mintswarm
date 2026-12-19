//! The daemon's session with the plane: one supervisor task that owns the `Connect` stream.
//!
//! [`Session::spawn`] starts the task, which opens a lazy channel to the plane's address, with
//! HTTP/2 keep-alive pings so that a dead connection ends its stream, and then:
//!
//! 1. sends `Register`, once per process, with only `runner_version` set, retrying with backoff
//!    until the call succeeds; its repositories and memory store become the facts when the
//!    answer passes its receive check;
//! 2. on every cycle, sends `Authenticate` at its defaults; the access token becomes the bearer
//!    only when it is present and the answer passes its receive check, and otherwise `Connect`
//!    carries no `authorization` header;
//! 3. opens `Connect` with an observer `Hello` carrying the latest probe results and harnesses
//!    that [`SessionConfig::capabilities`] holds, and on a `HelloAccepted` that passes its check
//!    replaces the facts with the ones it carries and counts the connection;
//! 4. sends a `Heartbeat` every `heartbeat_seconds` the `HelloAccepted` names, with the latest
//!    usage limits that [`SessionConfig::limits`] hold and the [`probe::digest`] of the latest
//!    probe results;
//! 5. sends one `CapabilitiesUpdate` with every result and harness each time the capabilities
//!    change while a stream is open; a closed sender means they change no more;
//! 6. sends each [`Session::credential`] request numbered by a fresh `request_id`, and hands each
//!    `CredentialResponse` to the request with that id, an answer that fails its receive check
//!    as [`CredentialError::Malformed`];
//! 7. sends each [`Session::report_head`] as a `HeadPushed` numbered by a fresh `request_id`,
//!    and hands each `HeadRecorded` to the report with that id;
//! 8. when the stream ends, fails every request still waiting with
//!    [`CredentialError::Disconnected`] or [`ReportError::Disconnected`], and reconnects after the backoff, or after the
//!    `GoAway`'s `reconnect_after` when it names one; a `HelloRejected{upgrade_required}` ends
//!    the task in [`SessionState::UpgradeRequired`].
//!
//! `Register`, `Authenticate` and opening `Connect` are each bounded by
//! [`SessionConfig::call_timeout`]; a call that runs out is retried after the backoff. While no
//! stream is open, during those calls and the backoff alike, every credential request and every
//! head report fails at once as disconnected.
//!
//! While authentication is relaxed the plane ignores `Register` and `Authenticate` and returns
//! defaults, and nothing here changes when they become real. The log names only states, the
//! plane's URL, counts, request ids and error classes: never a token or another secret value.

use std::collections::HashMap;
use std::future::Future;
use std::io::Write;
use std::time::Duration;

use mintswarm_domain::plane::{Credential, CredentialRequest};
use mintswarm_proto::check::Receive;
use mintswarm_proto::link::{self, FromWireError};
use mintswarm_proto::runner::v1 as wire;
use mintswarm_proto::runner::v1::runner_service_client::RunnerServiceClient;
use mintswarm_proto::runner::v1::usage::Limit;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tonic::transport::{Channel, Endpoint};
use tonic::{Request, Streaming};
use uuid::Uuid;
use wire::{connect_request, connect_response, credential_response, hello_ack};

use crate::probe::{self, Capabilities};

/// The backoff's first delay unless the config says otherwise.
pub const DEFAULT_BACKOFF_BASE: Duration = Duration::from_secs(1);

/// The backoff's longest delay unless the config says otherwise.
pub const DEFAULT_BACKOFF_CAP: Duration = Duration::from_secs(30);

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
    /// How long `Register`, `Authenticate` or opening `Connect` may take.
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
}

impl SessionConfig {
    /// A config for the plane at `plane_address`, with this build's version, one worker, and the
    /// default backoff, call timeout and keep-alive, no usage limits and no capabilities.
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
        }
    }
}

/// An exponential backoff: `base`, then twice the last delay, never above `cap`, until reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    last: Option<Duration>,
}

impl Backoff {
    /// A backoff starting at `base` and capped at `cap`; a cap below `base` is raised to it.
    pub fn new(base: Duration, cap: Duration) -> Self {
        Backoff {
            base,
            cap: cap.max(base),
            last: None,
        }
    }

    /// The next delay.
    pub fn next_delay(&mut self) -> Duration {
        let delay = match self.last {
            None => self.base,
            Some(last) => last.saturating_mul(2).min(self.cap),
        };
        self.last = Some(delay);
        delay
    }

    /// Starts again from `base`.
    pub fn reset(&mut self) {
        self.last = None;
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
}

/// The session's state, its facts and how many streams the plane has accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Where the session stands.
    pub state: SessionState,
    /// The latest facts, `None` before any arrive.
    pub facts: Option<Facts>,
    /// How many `HelloAccepted`s the session has received.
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

/// The reply of a waiting credential request.
type CredentialReply = oneshot::Sender<Result<Credential, CredentialError>>;

/// The reply of a waiting head report.
type ReportReply = oneshot::Sender<Result<(), ReportError>>;

/// What the handle asks the supervisor task.
enum Command {
    Credential {
        request: wire::CredentialRequest,
        reply: CredentialReply,
    },
    HeadPushed {
        report: wire::HeadPushed,
        reply: ReportReply,
    },
}

impl Command {
    /// Answers the command as disconnected.
    fn disconnected(self) {
        // The waiting caller may be gone, which leaves nothing to tell.
        match self {
            Command::Credential { reply, .. } => {
                let _ = reply.send(Err(CredentialError::Disconnected));
            }
            Command::HeadPushed { reply, .. } => {
                let _ = reply.send(Err(ReportError::Disconnected));
            }
        }
    }
}

/// The requests waiting for the plane's answer on one stream, by `request_id`.
#[derive(Default)]
struct Pending {
    credentials: HashMap<String, CredentialReply>,
    reports: HashMap<String, ReportReply>,
}

/// A handle on the running session; dropping it ends the task.
#[derive(Debug)]
pub struct Session {
    commands: mpsc::UnboundedSender<Command>,
    status: watch::Receiver<Status>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Command::Credential { request, .. } => f
                .debug_struct("Credential")
                .field("request_id", &request.request_id)
                .finish_non_exhaustive(),
            Command::HeadPushed { report, .. } => f
                .debug_struct("HeadPushed")
                .field("request_id", &report.request_id)
                .finish_non_exhaustive(),
        }
    }
}

impl Session {
    /// Starts the supervisor task on the current tokio runtime, logging to `log`.
    pub fn spawn(config: SessionConfig, log: impl Write + Send + 'static) -> Session {
        let (commands, received) = mpsc::unbounded_channel();
        let (status, watched) = watch::channel(Status {
            state: SessionState::Connecting,
            facts: None,
            connections: 0,
        });
        let supervisor = Supervisor {
            backoff: config.backoff.clone(),
            config,
            log: Box::new(log),
            commands: received,
            status,
            outbox_epoch: Uuid::now_v7().to_string(),
        };
        let task = tokio::spawn(supervisor.run());
        Session {
            commands,
            status: watched,
            task,
        }
    }

    /// The latest facts, `None` before any arrive.
    pub fn facts(&self) -> Option<Facts> {
        self.status.borrow().facts.clone()
    }

    /// How many streams the plane has accepted.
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

    /// Asks the plane for a credential for `request`, numbered by a fresh `request_id`, at
    /// once; the returned future waits for the answer with that id.
    ///
    /// # Errors
    ///
    /// [`CredentialError::Disconnected`] at once when no stream is open, while the session
    /// registers, authenticates, opens `Connect` or waits to retry, or when the stream ends
    /// before the answer; the caller may answer it by asking again.
    /// [`CredentialError::Denied`] with the plane's refusal. [`CredentialError::Malformed`] for
    /// an answer that fails its receive check, such as a credential without its token or
    /// expiry.
    pub fn credential(
        &self,
        request: &CredentialRequest,
    ) -> impl Future<Output = Result<Credential, CredentialError>> + Send + 'static {
        let request_id = Uuid::now_v7().to_string();
        let (reply, answer) = oneshot::channel();
        let command = Command::Credential {
            request: link::credential_request(&request_id, request),
            reply,
        };
        let sent = self.commands.send(command).is_ok();
        async move {
            if !sent {
                return Err(CredentialError::Disconnected);
            }
            answer.await.unwrap_or(Err(CredentialError::Disconnected))
        }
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
        let (reply, answer) = oneshot::channel();
        let command = Command::HeadPushed {
            report: wire::HeadPushed {
                request_id: Uuid::now_v7().to_string(),
                repo_key: pushed.repo_key,
                branch: pushed.branch,
                previous_head: pushed.previous_head,
                head: pushed.head,
                shape_kept: pushed.shape_kept,
            },
            reply,
        };
        let sent = self.commands.send(command).is_ok();
        async move {
            if !sent {
                return Err(ReportError::Disconnected);
            }
            answer.await.unwrap_or(Err(ReportError::Disconnected))
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How a call bounded by [`Supervisor::guarded`] ended.
enum Guarded<T> {
    /// The call finished.
    Done(T),
    /// It ran past the call timeout.
    TimedOut,
    /// The handle is gone.
    Closed,
}

/// Why a cycle opened no stream.
enum NoStream {
    /// A call failed with this code.
    Failed(tonic::Code),
    /// A call ran past the call timeout.
    TimedOut,
    /// The handle is gone.
    Closed,
}

/// How a stream ended.
enum Ended {
    /// It closed or broke; reconnect after the backoff.
    Lost,
    /// The plane sent `GoAway`; reconnect after its delay, or the backoff without one.
    GoAway(Option<Duration>),
    /// The plane rejected the `Hello` with `upgrade_required`.
    UpgradeRequired,
    /// The handle is gone.
    Closed,
}

/// The supervisor task's state.
struct Supervisor {
    config: SessionConfig,
    backoff: Backoff,
    log: Box<dyn Write + Send>,
    commands: mpsc::UnboundedReceiver<Command>,
    status: watch::Sender<Status>,
    outbox_epoch: String,
}

impl Supervisor {
    /// Writes one log line.
    fn log(&mut self, line: std::fmt::Arguments<'_>) {
        // A log that cannot be written leaves the session running.
        let _ = writeln!(self.log, "mintswarm-runner: {line}");
        let _ = self.log.flush();
    }

    fn set_state(&self, state: SessionState) {
        self.status.send_modify(|status| status.state = state);
    }

    async fn run(mut self) {
        let url = self.config.plane_address.clone();
        let endpoint = match Endpoint::from_shared(url.clone()) {
            Ok(endpoint) => endpoint
                .connect_timeout(CONNECT_TIMEOUT)
                .http2_keep_alive_interval(self.config.keep_alive_interval)
                .keep_alive_timeout(self.config.keep_alive_timeout)
                .keep_alive_while_idle(true),
            Err(_) => {
                self.log(format_args!("the plane address {url} is not a valid URL"));
                self.set_state(SessionState::Stopped);
                return;
            }
        };
        let mut client = RunnerServiceClient::new(endpoint.connect_lazy());
        self.log(format_args!("connecting to {url}"));
        let mut registered = false;
        loop {
            if !registered {
                match self.register(&mut client).await {
                    Ok(()) => registered = true,
                    Err(NoStream::Closed) => return,
                    Err(failure) => {
                        self.log(format_args!("Register {}", failure_text(&failure)));
                        if self.pause(None).await.is_err() {
                            return;
                        }
                        continue;
                    }
                }
            }
            let ended = match self.cycle(&mut client).await {
                Ok(ended) => ended,
                Err(NoStream::Closed) => Ended::Closed,
                Err(failure) => {
                    self.set_state(SessionState::Connecting);
                    self.log(format_args!(
                        "cannot open a session: {}",
                        failure_text(&failure)
                    ));
                    Ended::Lost
                }
            };
            self.set_state(SessionState::Connecting);
            let delay = match ended {
                Ended::Closed => return,
                Ended::UpgradeRequired => {
                    self.log(format_args!(
                        "the plane requires a newer runner; not reconnecting"
                    ));
                    self.set_state(SessionState::UpgradeRequired);
                    self.drain_disconnected().await;
                    return;
                }
                Ended::GoAway(delay) => delay,
                Ended::Lost => None,
            };
            if self.pause(delay).await.is_err() {
                return;
            }
        }
    }

    /// Sends `Register` with only `runner_version`; keeps its facts when the answer passes its
    /// receive check and no `HelloAccepted` has set any yet.
    async fn register(
        &mut self,
        client: &mut RunnerServiceClient<Channel>,
    ) -> Result<(), NoStream> {
        let request = wire::RegisterRequest {
            runner_version: self.config.runner_version.clone(),
            ..wire::RegisterRequest::default()
        };
        let response = self.guarded(client.register(request)).await?.into_inner();
        match response.receive() {
            Ok(response) => {
                self.status.send_modify(|status| {
                    if status.facts.is_none() {
                        status.facts = Some(Facts {
                            session_id: None,
                            repositories: response.repositories,
                            memory_store: response.memory_store,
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

    /// One connection cycle: `Authenticate`, `Connect` with a `Hello`, and the stream until it
    /// ends.
    async fn cycle(
        &mut self,
        client: &mut RunnerServiceClient<Channel>,
    ) -> Result<Ended, NoStream> {
        let bearer = self
            .guarded(client.authenticate(wire::AuthenticateRequest::default()))
            .await?
            .into_inner()
            .receive()
            .ok()
            .and_then(|response| response.access_token)
            .map(|token| token.value);
        let (outbound, queued) = mpsc::unbounded_channel();
        // The receiver is alive: it is moved into the request below.
        let _ = outbound.send(wire::ConnectRequest {
            body: Some(connect_request::Body::Hello(self.hello())),
        });
        let mut request = Request::new(UnboundedReceiverStream::new(queued));
        if let Some(token) = bearer {
            match format!("Bearer {token}").parse() {
                Ok(value) => {
                    request.metadata_mut().insert("authorization", value);
                }
                Err(_) => self.log(format_args!(
                    "the access token is not a valid header value; connecting without it"
                )),
            }
        }
        let inbound = self.guarded(client.connect(request)).await?.into_inner();
        Ok(self.stream(inbound, outbound).await)
    }

    /// Awaits `call` for at most the call timeout, failing every credential request and head
    /// report meanwhile as disconnected, as no stream is open.
    async fn guarded<T>(
        &mut self,
        call: impl Future<Output = Result<T, tonic::Status>>,
    ) -> Result<T, NoStream> {
        let outcome = {
            let bounded = tokio::time::timeout(self.config.call_timeout, call);
            tokio::pin!(bounded);
            loop {
                tokio::select! {
                    result = &mut bounded => break match result {
                        Ok(result) => Guarded::Done(result),
                        Err(_) => Guarded::TimedOut,
                    },
                    command = self.commands.recv() => match command {
                        Some(command) => command.disconnected(),
                        None => break Guarded::Closed,
                    },
                }
            }
        };
        match outcome {
            Guarded::Done(Ok(response)) => Ok(response),
            Guarded::Done(Err(status)) => Err(NoStream::Failed(status.code())),
            Guarded::TimedOut => Err(NoStream::TimedOut),
            Guarded::Closed => Err(NoStream::Closed),
        }
    }

    /// The observer `Hello` this runner opens every stream with, with the latest capabilities,
    /// which are then seen.
    fn hello(&mut self) -> wire::Hello {
        let capabilities = self.config.capabilities.borrow_and_update().clone();
        wire::Hello {
            runner_version: self.config.runner_version.clone(),
            protocol_minor: 0,
            outbox_epoch: self.outbox_epoch.clone(),
            mode: wire::RunnerMode::Observer.into(),
            workers_total: self.config.workers_total,
            host: rustix::system::uname()
                .nodename()
                .to_string_lossy()
                .into_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            harnesses: capabilities.harnesses,
            capabilities: capabilities.results,
            ..wire::Hello::default()
        }
    }

    /// The periodic `Heartbeat`: online, every worker free, no load, no held attempts, the usage
    /// limits as they were last read, each with its own time, and the digest of the latest probe
    /// results.
    fn heartbeat(&self) -> wire::ConnectRequest {
        wire::ConnectRequest {
            body: Some(connect_request::Body::Heartbeat(wire::Heartbeat {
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
            })),
        }
    }

    /// Serves one open stream until it ends.
    async fn stream(
        &mut self,
        mut inbound: Streaming<wire::ConnectResponse>,
        outbound: mpsc::UnboundedSender<wire::ConnectRequest>,
    ) -> Ended {
        let mut pending = Pending::default();
        let mut heartbeat: Option<tokio::time::Interval> = None;
        // Whether the capabilities' sender is alive, so that they may still change.
        let mut capabilities_open = true;
        let ended = loop {
            let tick = async {
                match heartbeat.as_mut() {
                    Some(interval) => interval.tick().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                message = inbound.message() => match message {
                    Ok(Some(response)) => {
                        if let Some(ended) = self.on_response(response, &mut pending, &mut heartbeat) {
                            break ended;
                        }
                    }
                    Ok(None) => {
                        self.log(format_args!("the stream closed"));
                        break Ended::Lost;
                    }
                    Err(status) => {
                        self.log(format_args!("the stream ended: {:?}", status.code()));
                        break Ended::Lost;
                    }
                },
                command = self.commands.recv() => match command {
                    Some(Command::Credential { request, reply }) => {
                        let request_id = request.request_id.clone();
                        let sent = outbound.send(wire::ConnectRequest {
                            body: Some(connect_request::Body::CredentialRequest(request)),
                        });
                        if sent.is_ok() {
                            self.log(format_args!("credential request {request_id} sent"));
                            pending.credentials.insert(request_id, reply);
                        } else {
                            // The waiting caller may be gone, which leaves nothing to tell.
                            let _ = reply.send(Err(CredentialError::Disconnected));
                        }
                    }
                    Some(Command::HeadPushed { report, reply }) => {
                        let request_id = report.request_id.clone();
                        let sent = outbound.send(wire::ConnectRequest {
                            body: Some(connect_request::Body::HeadPushed(report)),
                        });
                        if sent.is_ok() {
                            self.log(format_args!("head report {request_id} sent"));
                            pending.reports.insert(request_id, reply);
                        } else {
                            // The waiting caller may be gone, which leaves nothing to tell.
                            let _ = reply.send(Err(ReportError::Disconnected));
                        }
                    }
                    None => break Ended::Closed,
                },
                _ = tick => {
                    // A closed stream shows on the inbound side.
                    let _ = outbound.send(self.heartbeat());
                }
                changed = self.config.capabilities.changed(), if capabilities_open => {
                    if changed.is_err() {
                        capabilities_open = false;
                        continue;
                    }
                    let capabilities = self.config.capabilities.borrow_and_update().clone();
                    // A closed stream shows on the inbound side.
                    let _ = outbound.send(wire::ConnectRequest {
                        body: Some(connect_request::Body::Capabilities(wire::CapabilitiesUpdate {
                            capabilities: capabilities.results,
                            harnesses: capabilities.harnesses,
                        })),
                    });
                    self.log(format_args!("the capabilities changed; sent them to the plane"));
                }
            }
        };
        if !pending.credentials.is_empty() {
            self.log(format_args!(
                "{} credential requests failed: disconnected",
                pending.credentials.len()
            ));
        }
        for (_, reply) in pending.credentials.drain() {
            // The waiting caller may be gone, which leaves nothing to tell.
            let _ = reply.send(Err(CredentialError::Disconnected));
        }
        if !pending.reports.is_empty() {
            self.log(format_args!(
                "{} head reports failed: disconnected",
                pending.reports.len()
            ));
        }
        for (_, reply) in pending.reports.drain() {
            // The waiting caller may be gone, which leaves nothing to tell.
            let _ = reply.send(Err(ReportError::Disconnected));
        }
        ended
    }

    /// Handles one message from the plane; `Some` when the stream ends with it.
    fn on_response(
        &mut self,
        response: wire::ConnectResponse,
        pending: &mut Pending,
        heartbeat: &mut Option<tokio::time::Interval>,
    ) -> Option<Ended> {
        use connect_response::Body;
        // An answer to a waiting request that fails its receive check still answers it.
        if let Some(Body::CredentialResponse(answer)) = &response.body
            && pending.credentials.contains_key(&answer.request_id)
            && let Err(error) = response.clone().receive()
        {
            let request_id = answer.request_id.clone();
            self.log(format_args!(
                "credential request {request_id} answered: malformed ({error})"
            ));
            if let Some(reply) = pending.credentials.remove(&request_id) {
                // The waiting caller may be gone, which leaves nothing to tell.
                let _ = reply.send(Err(CredentialError::Malformed(FromWireError {
                    field: error.field,
                    rule: error.rule,
                })));
            }
            return None;
        }
        let response = match response.receive() {
            Ok(response) => response,
            Err(error) => {
                self.log(format_args!("ignored a message from the plane: {error}"));
                return None;
            }
        };
        match response.body? {
            Body::HelloAck(ack) => match ack.result? {
                hello_ack::Result::Accepted(accepted) => {
                    let seconds = accepted
                        .timings
                        .as_ref()
                        .map_or(0, |timings| timings.heartbeat_seconds);
                    let period = heartbeat_period(seconds);
                    let mut interval =
                        tokio::time::interval_at(tokio::time::Instant::now() + period, period);
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    *heartbeat = Some(interval);
                    self.backoff.reset();
                    self.status.send_modify(|status| {
                        status.state = SessionState::Connected;
                        status.connections += 1;
                        status.facts = Some(Facts {
                            session_id: Some(accepted.session_id),
                            repositories: accepted.repositories,
                            memory_store: accepted.memory_store,
                        });
                    });
                    let url = self.config.plane_address.clone();
                    self.log(format_args!("connected to {url}"));
                    None
                }
                hello_ack::Result::Rejected(rejected) => {
                    let status = wire::HelloRejectionStatus::try_from(rejected.status)
                        .unwrap_or(wire::HelloRejectionStatus::Unspecified);
                    self.log(format_args!(
                        "the plane rejected the Hello: {}",
                        status.as_str_name()
                    ));
                    Some(match status {
                        wire::HelloRejectionStatus::UpgradeRequired => Ended::UpgradeRequired,
                        _ => Ended::Lost,
                    })
                }
            },
            Body::CredentialResponse(answer) => {
                let Some(reply) = pending.credentials.remove(&answer.request_id) else {
                    self.log(format_args!(
                        "a credential answer for an unknown request {}",
                        answer.request_id
                    ));
                    return None;
                };
                let result = match answer.result? {
                    credential_response::Result::Credential(granted) => {
                        Credential::try_from(&granted).map_err(CredentialError::Malformed)
                    }
                    credential_response::Result::Denied(denied) => Err(CredentialError::Denied {
                        reason: wire::CredentialDenialReason::try_from(denied.reason)
                            .unwrap_or(wire::CredentialDenialReason::Unspecified)
                            .as_str_name()
                            .to_owned(),
                        detail: denied.detail,
                    }),
                };
                self.log(format_args!(
                    "credential request {} answered: {}",
                    answer.request_id,
                    if result.is_ok() { "granted" } else { "refused" }
                ));
                // The waiting caller may be gone, which leaves nothing to tell.
                let _ = reply.send(result);
                None
            }
            Body::HeadRecorded(answer) => {
                let Some(reply) = pending.reports.remove(&answer.request_id) else {
                    self.log(format_args!(
                        "a head report answer for an unknown request {}",
                        answer.request_id
                    ));
                    return None;
                };
                self.log(format_args!(
                    "head report {} answered: {}",
                    answer.request_id,
                    if answer.recorded {
                        "recorded"
                    } else {
                        "not recorded"
                    }
                ));
                let result = if answer.recorded {
                    Ok(())
                } else {
                    Err(ReportError::NotRecorded(answer.detail))
                };
                // The waiting caller may be gone, which leaves nothing to tell.
                let _ = reply.send(result);
                None
            }
            Body::GoAway(go_away) => {
                let reason = wire::GoAwayReason::try_from(go_away.reason)
                    .unwrap_or(wire::GoAwayReason::Unspecified);
                self.log(format_args!(
                    "the plane said GoAway: {}",
                    reason.as_str_name()
                ));
                Some(Ended::GoAway(
                    go_away
                        .reconnect_after
                        .and_then(|after| Duration::try_from(after).ok()),
                ))
            }
            _ => None,
        }
    }

    /// Waits `delay`, or the next backoff delay when `None`, answering credential requests and
    /// head reports as disconnected meanwhile. `Err` when the handle is gone.
    async fn pause(&mut self, delay: Option<Duration>) -> Result<(), ()> {
        let delay = delay.unwrap_or_else(|| self.backoff.next_delay());
        self.log(format_args!("reconnecting in {} ms", delay.as_millis()));
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            tokio::select! {
                () = &mut sleep => return Ok(()),
                command = self.commands.recv() => match command {
                    Some(command) => command.disconnected(),
                    None => return Err(()),
                },
            }
        }
    }

    /// Answers every request as disconnected until the handle is gone.
    async fn drain_disconnected(&mut self) {
        while let Some(command) = self.commands.recv().await {
            command.disconnected();
        }
    }
}

/// A failed call's error class, for the log.
fn failure_text(failure: &NoStream) -> String {
    match failure {
        NoStream::Failed(code) => format!("failed: {code:?}"),
        NoStream::TimedOut => "timed out".to_owned(),
        NoStream::Closed => "ended: the session closed".to_owned(),
    }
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
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_backoff_doubles_up_to_its_cap() {
        let mut backoff = Backoff::new(10 * MS, 50 * MS);
        let delays: Vec<_> = (0..5).map(|_| backoff.next_delay()).collect();
        assert_eq!(delays, [10 * MS, 20 * MS, 40 * MS, 50 * MS, 50 * MS]);
    }

    #[test]
    fn a_reset_starts_the_backoff_again() {
        let mut backoff = Backoff::new(10 * MS, 50 * MS);
        backoff.next_delay();
        backoff.next_delay();
        backoff.reset();
        assert_eq!(backoff.next_delay(), 10 * MS);
    }

    #[test]
    fn the_default_backoff_runs_from_one_to_thirty_seconds() {
        let mut backoff = SessionConfig::new("http://127.0.0.1:9").backoff;
        let delays: Vec<_> = (0..7).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn a_cap_below_the_base_is_the_base() {
        let mut backoff = Backoff::new(10 * MS, MS);
        assert_eq!(backoff.next_delay(), 10 * MS);
        assert_eq!(backoff.next_delay(), 10 * MS);
    }

    #[tokio::test]
    async fn reconnect_after_overrides_the_backoff() {
        let (_commands, received) = mpsc::unbounded_channel();
        let (status, _watched) = watch::channel(Status {
            state: SessionState::Connecting,
            facts: None,
            connections: 0,
        });
        let mut supervisor = Supervisor {
            config: SessionConfig::new("http://127.0.0.1:9"),
            backoff: Backoff::new(Duration::from_secs(3600), Duration::from_secs(3600)),
            log: Box::new(std::io::sink()),
            commands: received,
            status,
            outbox_epoch: "epoch".to_owned(),
        };
        let go_away = wire::ConnectResponse {
            body: Some(connect_response::Body::GoAway(wire::GoAway {
                reason: wire::GoAwayReason::Shutdown.into(),
                reconnect_after: Some(mintswarm_proto::prost_types::Duration {
                    seconds: 0,
                    nanos: 5_000_000,
                }),
            })),
        };
        let ended = supervisor.on_response(go_away, &mut Pending::default(), &mut None);
        let Some(Ended::GoAway(Some(delay))) = ended else {
            panic!("a GoAway with reconnect_after ends the stream with its delay");
        };
        assert_eq!(delay, 5 * MS);
        // The pause takes the GoAway's delay, not the hour of the backoff.
        tokio::time::timeout(Duration::from_secs(5), supervisor.pause(Some(delay)))
            .await
            .expect("the pause ends after the GoAway's delay")
            .expect("the handle is alive");
        assert_eq!(supervisor.backoff.last, None);
    }

    #[test]
    fn a_head_recorded_answers_its_report() {
        let (_commands, received) = mpsc::unbounded_channel();
        let (status, _watched) = watch::channel(Status {
            state: SessionState::Connecting,
            facts: None,
            connections: 0,
        });
        let mut supervisor = Supervisor {
            config: SessionConfig::new("http://127.0.0.1:9"),
            backoff: Backoff::new(Duration::from_secs(1), Duration::from_secs(1)),
            log: Box::new(std::io::sink()),
            commands: received,
            status,
            outbox_epoch: "epoch".to_owned(),
        };
        let mut pending = Pending::default();
        let (kept, mut kept_answer) = oneshot::channel();
        let (refused, mut refused_answer) = oneshot::channel();
        pending.reports.insert("h-1".to_owned(), kept);
        pending.reports.insert("h-2".to_owned(), refused);
        let recorded = |request_id: &str, recorded: bool, detail: &str| wire::ConnectResponse {
            body: Some(connect_response::Body::HeadRecorded(wire::HeadRecorded {
                request_id: request_id.to_owned(),
                recorded,
                detail: detail.to_owned(),
            })),
        };
        assert!(
            supervisor
                .on_response(recorded("h-1", true, ""), &mut pending, &mut None)
                .is_none()
        );
        assert!(
            supervisor
                .on_response(
                    recorded("h-2", false, "no such key"),
                    &mut pending,
                    &mut None
                )
                .is_none()
        );
        assert!(matches!(kept_answer.try_recv(), Ok(Ok(()))));
        assert!(matches!(
            refused_answer.try_recv(),
            Ok(Err(ReportError::NotRecorded(detail))) if detail == "no such key"
        ));
        assert!(pending.reports.is_empty());
    }

    #[test]
    fn the_heartbeat_period_follows_the_timings() {
        assert_eq!(heartbeat_period(0), DEFAULT_HEARTBEAT);
        assert_eq!(heartbeat_period(3), Duration::from_secs(3));
    }

    #[test]
    fn the_heartbeat_passes_the_receive_check() {
        let (_commands, received) = mpsc::unbounded_channel();
        let (status, _watched) = watch::channel(Status {
            state: SessionState::Connecting,
            facts: None,
            connections: 0,
        });
        let limit = |name: &str| Limit {
            name: name.to_owned(),
            used_percent: 1.0,
            ..Limit::default()
        };
        let budget = |supervisor: &Supervisor| {
            let Some(connect_request::Body::Heartbeat(heartbeat)) =
                supervisor.heartbeat().receive().unwrap().body
            else {
                panic!("a heartbeat");
            };
            heartbeat.budget
        };
        let mut supervisor = Supervisor {
            config: SessionConfig::new("http://127.0.0.1:9"),
            backoff: Backoff::new(MS, MS),
            log: Box::new(std::io::sink()),
            commands: received,
            status,
            outbox_epoch: Uuid::now_v7().to_string(),
        };
        assert!(budget(&supervisor).is_empty(), "no limits by default");
        let (first, watched) = watch::channel(vec![limit("a")]);
        let (_second, also_watched) = watch::channel(vec![limit("b")]);
        supervisor.config.limits = vec![watched, also_watched];
        assert_eq!(budget(&supervisor), [limit("a"), limit("b")]);
        first.send_replace(Vec::new());
        assert_eq!(budget(&supervisor), [limit("b")]);
        wire::ConnectRequest {
            body: Some(connect_request::Body::Hello(supervisor.hello())),
        }
        .receive()
        .unwrap();
    }
}
