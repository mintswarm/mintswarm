//! The fake plane: an in-process, in-memory `RunnerService` on a loopback port,
//! without TLS, against which runner-side code is tested without the real
//! plane (design §13, D14).
//!
//! [`FakePlane`] seeds the registration tokens, the project, its repositories
//! and its memory store, and starts the server; [`RunningFakePlane`] gives its
//! URL and audience, offers the fault hooks and read accessors, and stops it on
//! drop. All state lives in memory: the registry (registration tokens, runner
//! keys and the `jti`s seen), the access tokens, a content-addressed blob store
//! bounded by `max_blob_bytes`, and the `Connect` side's lease table, outbox
//! cursors, event log, directive store, assignment queues with the stored
//! assignments and step-kinds bypasses, and held push requests with armed push
//! grants.
//!
//! All plane time comes from one clock: a base, wall time or, with
//! [`FakePlane::frozen_clock`], the time of `start`, plus an offset that
//! [`RunningFakePlane::advance`] raises. Token expiries, leases, the claim
//! wait, the `Ack` delay and `plane_time` read it; the client-assertion checks
//! stay on wall time.
//!
//! Every request is handled in this order:
//!
//! 1. the bearer token, for every method other than `Register` and
//!    `Authenticate`: `authorization: Bearer <token>` must name an access token
//!    whose expiry has not passed, or the call fails with `UNAUTHENTICATED`;
//! 2. the receive checks ([`Receive::receive`]) on each received message, a
//!    refused message failing with `FAILED_PRECONDITION` (design §11.3);
//! 3. the method's own rules.
//!
//! A token, registration or access, is valid only while the current time is
//! before its expiry, so an expiry equal to now has already passed.
//!
//! Outside development mode, `Register` checks, in this order: the
//! `public_key`'s length; the registration token, which must be seeded and
//! unexpired, or the call fails with `UNAUTHENTICATED`; the request's
//! `protocol_minor`, which must be at least the minimum protocol minor; and
//! each remote the request lists, which must be one of the project's. Either
//! of the last two fails with `FAILED_PRECONDITION` and a
//! `google.rpc.ErrorInfo` detail whose reason is
//! [`UPGRADE_REQUIRED`](crate::runner::v1::UPGRADE_REQUIRED) or
//! [`REPOSITORY_MISMATCH`](crate::runner::v1::REPOSITORY_MISMATCH) (design
//! §9.1).
//!
//! `Authenticate` checks the client assertion as design §9.2 states: an EdDSA
//! JWT signed by the key registered for its `sub`, with `iss` equal to `sub`,
//! `aud` equal to the plane's audience, an `exp` no more than [`CLOCK_SKEW`] in
//! the past and at most [`MAX_ASSERTION_LIFETIME`] after `iat`, an `iat` within
//! [`CLOCK_SKEW`] of now, and a non-empty `jti` the plane has not seen. Any failure is
//! `UNAUTHENTICATED`, and the `jti` is recorded only when every check passes.
//!
//! `Connect` checks the bearer token and runs one session task per stream.
//! The first message must be a `Hello`; anything else, a body-less envelope
//! included, is counted as refused and ends the stream with
//! `FAILED_PRECONDITION`. After it, a body-less envelope is counted as ignored
//! and any other failed receive check is refused the same way. A `Hello` below
//! the minimum protocol minor or naming a remote outside the project is
//! rejected; an accepted one supersedes the runner's older stream, which gets
//! `GoAway{superseded}`, and [`RunningFakePlane::superseded`] counts each such
//! replacement. A new `outbox_epoch` marks every attempt the runner
//! held `Lost` before the `HelloAck`.
//!
//! When the fake holds no cursor for a `Hello`'s epoch, it seeds one at
//! `first_unacked_seq - 1`, or at `last_seq` when `first_unacked_seq` is 0,
//! so a runner's next `seq` after a stateless restart is not a gap. Events are
//! deduplicated by `(runner_id, outbox_epoch, seq)` and acknowledged
//! cumulatively once per batch; a gap gets `Resend`, an event naming a blob
//! the fake lacks is held (with `NeedBlobs` when negotiated), and an event
//! with a stale fence is acknowledged and stored as fenced.
//!
//! [`RunningFakePlane::advance`] returns once every live session has queued
//! what falls due by the new plane time for the messages it had already
//! handled. It covers nothing still on the wire, so a test first sends a
//! `Heartbeat` and awaits its `HeartbeatAck`.
//!
//! # Claims and dispatch
//!
//! [`RunningFakePlane::assign`] and [`RunningFakePlane::assign_work`] queue
//! exactly what they are given for the runner, a default `StageJob` or a
//! typed `StepJob`, each checked as the runner will receive it. Queuing first
//! writes the attempt's lease row: with no row, or one below the epoch, the
//! row becomes `Assigned` at the epoch (a re-grant, for an existing row); a
//! row at the epoch keeps its state; a row above it, or one at the epoch for
//! another runner or job, is a bug in the test, which panics. A row's epoch
//! never decreases. The attempt number is one more than the job's other
//! attempts assigned so far.
//!
//! A claim takes up to its `slots` of the runner's queue, in order, at once;
//! with nothing to take it stays open, and queuing work, or setting
//! [`RunningFakePlane::ignore_step_kinds`], answers it without waiting for
//! the plane clock. A claim still open after `claim_wait_seconds` gets
//! `no_work`. A `StepJob` whose kind is missing from the stream's
//! `Hello.step_kinds` stays queued unless the runner's bypass is set, and the
//! items behind it can still go out. A taken assignment's lease is renewed
//! to `lease_seconds` from now.
//!
//! One lease test governs dispatch, re-delivery and credential answers: the
//! fence `(job_id, attempt_id, lease_epoch)` matches the attempt's row, which
//! is `Assigned` or `Started` and runs past plane now. A queued assignment
//! that fails it when a claim would take it is dropped.
//!
//! An accepted `Hello` under an unchanged outbox epoch queues again each
//! assignment of the runner that is still `Assigned`, with no
//! `attempt_started`, and within its lease (design §7.2). A started attempt
//! is not re-delivered; a lease seeded with [`RunningFakePlane::seed_lease`]
//! has no assignment to re-deliver.
//!
//! # Credentials
//!
//! A `CredentialRequest` whose target is the memory store, on a fake seeded
//! without one, is `Denied{unknown_target}`. A request without a fence is
//! minted at once, living as long as an access token: a fetch gets
//! `contents: read`, a push `contents: write` and an open pull request
//! `pull_requests: write`. A fenced request that fails the lease test is
//! `Denied{stale_fence}`. A fenced fetch or open pull request at the current
//! lease is minted at once in the same way. A push at the current lease
//! takes a grant armed for that very lease, a `contents: write` credential
//! expiring its `expires_in` after plane now; otherwise it is held, and a
//! grant armed for another lease is discarded.
//! [`RunningFakePlane::grant_push_credential`] answers the attempt's oldest
//! held request that still passes the lease test, denies the stale ones
//! before it and drops those whose stream ended; with none answered, it arms
//! the grant for the attempt's current lease, if it has one. Revoking or
//! re-granting a lease denies its held requests and discards its armed grant
//! at once. The target's repo key and the `PushBinding` are not checked.
//! [`RunningFakePlane::fault_credentials`] makes every minted credential
//! carry a [`CredentialFault`], for tests of a runner's answer to it.
//! [`RunningFakePlane::deny_intention`] makes every later unfenced request of
//! one [`Intention`] `Denied{intention_not_allowed}`, until it is reset.
//!
//! Every credential request received, fenced or not, is logged under the
//! plane's mutex with its answer once given: the minted token's value and
//! permissions, or the denial's reason and detail; a held push has none until
//! it is answered. [`RunningFakePlane::credential_requests`] returns a copy of
//! the log in arrival order. A restart without state keeps it.
//!
//! A stream ends with OK after a rejected `HelloAck`, `GoAway{superseded}`,
//! `GoAway{token_expired}` or the runner's `Goodbye`; with `GoAway{shutdown}`
//! and then `UNAVAILABLE` on a restart or when the [`RunningFakePlane`] is
//! dropped; with `UNAUTHENTICATED` for a refused `Reauthenticate`.
//!
//! # The fake's own status codes
//!
//! Where neither the protos nor design §11.3 name a code, the fake picks its
//! own. These bind neither core's service nor the contract:
//!
//! - `NOT_FOUND` for a `GetBlob` of a blob the plane does not hold;
//! - `FAILED_PRECONDITION` for a `PutBlob` stream that is empty, starts with a
//!   chunk or carries a second header;
//! - `DATA_LOSS` for a `PutBlob` whose byte count differs from its header's
//!   `size`, as for a sha256 mismatch;
//! - `FAILED_PRECONDITION` for a `Register` whose `public_key` is not 32 bytes;
//! - `UNAVAILABLE` without a `GoAway` when [`RunningFakePlane::drop_stream`]
//!   ends a stream, as a dropped connection would;
//! - `FAILED_PRECONDITION` for a second `Hello` on a stream.
//!
//! The fence and purpose of a blob call are receive-checked only: the blob
//! calls do not consult the lease table.
//!
//! # Development mode
//!
//! [`FakePlane::development`] mirrors the plane's development flag,
//! under which authentication is relaxed and its messages are sent but
//! ignored:
//!
//! - `Register` skips its receive check and the registration token, and
//!   answers [`DEV_RUNNER_ID`] with the seeded repositories and memory store;
//! - `Authenticate` skips its checks and answers a default
//!   `AuthenticateResponse`, with no access token;
//! - `Connect` without an `authorization` header runs as [`DEV_RUNNER_ID`],
//!   its token expiry [`DEV_TOKEN_LIFETIME`] after now; a stream that sends a
//!   bearer is checked as usual.
//!
//! [`RunningFakePlane::dev_calls`] counts the `Register` and `Authenticate`
//! calls. [`FakePlane::start_at`] binds a given address, so a plane stopped
//! with [`RunningFakePlane::stop`] can start again under the same URL. In a
//! process that spawns children, start both planes with
//! [`FakePlane::start_at`]: a child being spawned may still hold a copy of the
//! stopped plane's listening socket.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Deref;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::net::{TcpListener, TcpSocket};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tonic::codegen::tokio_stream;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status, Streaming};
use tonic_types::{ErrorDetails, StatusExt as _};

use crate::check::{Receive, ReceiveError};
use crate::common::v1::Secret;
use crate::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use crate::runner::v1::{
    ASSERTION_TYPE, AuthenticateRequest, AuthenticateResponse, CapabilitiesUpdate, ConnectRequest,
    Directive, GetBlobHeader, GetBlobRequest, GetBlobResponse, Heartbeat, Hello,
    MemoryStoreLocation, PlaneAttemptState, ProjectLocation, ProjectRepository, PutBlobRequest,
    PutBlobResponse, REPOSITORY_MISMATCH, RegisterRequest, RegisterResponse, StatBlobsRequest,
    StatBlobsResponse, StepJob, UPGRADE_REQUIRED, assignment, directive, get_blob_response,
    put_blob_request,
};

mod assign;
mod credentials;
mod ledger;
mod stream;

pub use credentials::{CredentialAnswer, CredentialFault, CredentialLogEntry, Intention};
pub use ledger::{AttemptRecord, AttemptState, Counters, StoredEvent};
use ledger::{EndReason, Ledger};
use stream::Command;

/// The largest blob the fake stores unless the builder says otherwise: 64 MiB
/// (design §8.2).
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// The largest chunk `GetBlob` sends: 1 MiB (design §8.2).
pub const CHUNK_BYTES: usize = 1024 * 1024;

/// The longest a client assertion may live, from its `iat` to its `exp`.
pub const MAX_ASSERTION_LIFETIME: Duration = Duration::from_secs(300);

/// The clock difference tolerated between the runner and the plane.
pub const CLOCK_SKEW: Duration = Duration::from_secs(60);

/// How long an access token lives unless the builder says otherwise: 60 minutes.
pub const DEFAULT_ACCESS_TOKEN_LIFETIME: Duration = Duration::from_secs(60 * 60);

/// How long a plane holds a claim before it answers `no_work` unless the
/// builder says otherwise: 30 seconds (design §7.1).
pub const DEFAULT_CLAIM_WAIT_SECONDS: u32 = 30;

/// How long a lease runs after each renewal unless the builder says
/// otherwise: 60 seconds (design §7.5).
pub const DEFAULT_LEASE_SECONDS: u32 = 60;

/// How often a runner heartbeats unless the builder says otherwise: 10
/// seconds (design §7.5).
pub const DEFAULT_HEARTBEAT_SECONDS: u32 = 10;

/// How often a runner sends `Telemetry` unless the builder says otherwise: 30
/// seconds (design §7.5).
pub const DEFAULT_METRICS_SECONDS: u32 = 30;

/// The optional features the fake supports unless the builder says otherwise:
/// the five of design §10.
pub const DEFAULT_FEATURES: [&str; 5] = [
    "step_jobs",
    "progress_events",
    "host_metrics",
    "deliver_in_session",
    "need_blobs",
];

/// The feature under which the fake asks for missing blobs with `NeedBlobs`.
pub const NEED_BLOBS: &str = "need_blobs";

/// How long a restart with state extends each live lease, at least: 120
/// seconds from the restart.
pub const RESTART_GRACE: Duration = Duration::from_secs(120);

/// The runner id a development plane answers `Register` with and runs a
/// `Connect` without a bearer as.
pub const DEV_RUNNER_ID: &str = "runner-dev";

/// How far after now a development plane sets the expiry of a `Connect`
/// without a bearer: ten years, so it never falls due in a test.
pub const DEV_TOKEN_LIFETIME: Duration = Duration::from_secs(10 * 365 * 24 * 3600);

/// The `Register` and `Authenticate` calls a development plane has answered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DevCalls {
    /// `Register` calls.
    pub register: u64,
    /// `Authenticate` calls.
    pub authenticate: u64,
}

/// The fake plane's settings, before it starts.
#[derive(Debug, Clone)]
pub struct FakePlane {
    project: String,
    repositories: Vec<ProjectRepository>,
    memory_store: Option<MemoryStoreLocation>,
    definitions: Option<ProjectLocation>,
    settings: Option<ProjectLocation>,
    registration_tokens: HashMap<String, SystemTime>,
    audience: Option<String>,
    max_blob_bytes: u64,
    access_token_lifetime: Duration,
    frozen_clock: bool,
    claim_wait_seconds: u32,
    lease_seconds: u32,
    heartbeat_seconds: u32,
    metrics_seconds: u32,
    protocol_minor: u32,
    min_protocol_minor: u32,
    features: Vec<String>,
    development: bool,
}

impl FakePlane {
    /// A fake plane for `project`, whose `Register` answers `repositories`.
    ///
    /// The runner's receive check refuses a `RegisterResponse` without
    /// repositories, so pass at least one for a fake that registers runners.
    pub fn new(
        project: impl Into<String>,
        repositories: impl IntoIterator<Item = ProjectRepository>,
    ) -> Self {
        Self {
            project: project.into(),
            repositories: repositories.into_iter().collect(),
            memory_store: None,
            definitions: None,
            settings: None,
            registration_tokens: HashMap::new(),
            audience: None,
            max_blob_bytes: DEFAULT_MAX_BLOB_BYTES,
            access_token_lifetime: DEFAULT_ACCESS_TOKEN_LIFETIME,
            frozen_clock: false,
            claim_wait_seconds: DEFAULT_CLAIM_WAIT_SECONDS,
            lease_seconds: DEFAULT_LEASE_SECONDS,
            heartbeat_seconds: DEFAULT_HEARTBEAT_SECONDS,
            metrics_seconds: DEFAULT_METRICS_SECONDS,
            protocol_minor: 0,
            min_protocol_minor: 0,
            features: DEFAULT_FEATURES.iter().map(|&f| f.to_owned()).collect(),
            development: false,
        }
    }

    /// Seeds the registration token `value`, valid until `expires_at`. A
    /// token registers any number of runners while it is valid.
    #[must_use]
    pub fn registration_token(mut self, value: impl Into<String>, expires_at: SystemTime) -> Self {
        self.registration_tokens.insert(value.into(), expires_at);
        self
    }

    /// Sets the audience `Register` answers and `Authenticate` checks `aud`
    /// against; by default it is the fake's URL.
    #[must_use]
    pub fn audience(mut self, audience: impl Into<String>) -> Self {
        self.audience = Some(audience.into());
        self
    }

    /// Sets the largest blob `PutBlob` stores, in bytes.
    #[must_use]
    pub fn max_blob_bytes(mut self, bytes: u64) -> Self {
        self.max_blob_bytes = bytes;
        self
    }

    /// Sets how long the access tokens `Authenticate` mints live; with
    /// [`Duration::ZERO`] they have expired at once.
    #[must_use]
    pub fn access_token_lifetime(mut self, lifetime: Duration) -> Self {
        self.access_token_lifetime = lifetime;
        self
    }

    /// Seeds the project's memory store at `location`, which `Register` and
    /// `HelloAccepted` send. Without it they send none, and a credential
    /// request for the memory store is denied `UNKNOWN_TARGET`.
    #[must_use]
    pub fn memory_store(mut self, location: MemoryStoreLocation) -> Self {
        self.memory_store = Some(location);
        self
    }

    /// Seeds the project's factory definitions location at `location`, which
    /// `Register` and `HelloAccepted` send. Without it they send none.
    #[must_use]
    pub fn definitions(mut self, location: ProjectLocation) -> Self {
        self.definitions = Some(location);
        self
    }

    /// Seeds the project's factory settings location at `location`, which
    /// `Register` and `HelloAccepted` send. Without it they send none.
    #[must_use]
    pub fn settings(mut self, location: ProjectLocation) -> Self {
        self.settings = Some(location);
        self
    }

    /// Freezes the plane clock at [`start`](Self::start), so plane time moves
    /// only through [`RunningFakePlane::advance`].
    #[must_use]
    pub fn frozen_clock(mut self) -> Self {
        self.frozen_clock = true;
        self
    }

    /// Sets how long a claim waits before it is answered `no_work`.
    #[must_use]
    pub fn claim_wait_seconds(mut self, seconds: u32) -> Self {
        self.claim_wait_seconds = seconds;
        self
    }

    /// Sets how long a lease runs after each renewal.
    #[must_use]
    pub fn lease_seconds(mut self, seconds: u32) -> Self {
        self.lease_seconds = seconds;
        self
    }

    /// Sets the heartbeat interval `HelloAccepted.timings` tells the runner.
    #[must_use]
    pub fn heartbeat_seconds(mut self, seconds: u32) -> Self {
        self.heartbeat_seconds = seconds;
        self
    }

    /// Sets the metrics interval `HelloAccepted.timings` tells the runner.
    #[must_use]
    pub fn metrics_seconds(mut self, seconds: u32) -> Self {
        self.metrics_seconds = seconds;
        self
    }

    /// Sets the protocol minor version the fake speaks.
    #[must_use]
    pub fn protocol_minor(mut self, minor: u32) -> Self {
        self.protocol_minor = minor;
        self
    }

    /// Sets the lowest protocol minor version the fake accepts; a `Register`
    /// or a `Hello` below it is rejected with `upgrade_required`.
    #[must_use]
    pub fn min_protocol_minor(mut self, minor: u32) -> Self {
        self.min_protocol_minor = minor;
        self
    }

    /// Sets the optional features the fake supports.
    #[must_use]
    pub fn features<S: Into<String>>(mut self, features: impl IntoIterator<Item = S>) -> Self {
        self.features = features.into_iter().map(Into::into).collect();
        self
    }

    /// Relaxes authentication as the plane's development flag does; see the
    /// module's "Development mode".
    #[must_use]
    pub fn development(mut self) -> Self {
        self.development = true;
        self
    }

    /// Binds an ephemeral port on `127.0.0.1` and serves `RunnerService` there
    /// on the current tokio runtime until the returned handle is dropped.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the listener or reading its address.
    pub async fn start(self) -> std::io::Result<RunningFakePlane> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        self.serve(listener)
    }

    /// Binds `addr`, with `SO_REUSEADDR` and `SO_REUSEPORT` so that a plane
    /// stopped on it a moment ago does not block it, and serves
    /// `RunnerService` there as [`start`](Self::start) does.
    ///
    /// A child process being spawned may hold a copy of the stopped plane's
    /// listening socket until it starts its program. `SO_REUSEPORT` lets the
    /// address be bound all the same, but only if the stopped plane was
    /// started with `start_at` too; port 0 picks a free port for such a first
    /// plane. An address that another running plane from `start_at` serves is
    /// therefore not refused, so stop that plane first.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the listener or reading its address.
    pub async fn start_at(self, addr: SocketAddr) -> std::io::Result<RunningFakePlane> {
        self.serve(listen_at(addr)?)
    }

    /// Serves `RunnerService` on `listener` on the current tokio runtime.
    fn serve(self, listener: TcpListener) -> std::io::Result<RunningFakePlane> {
        let url = format!("http://{}", listener.local_addr()?);
        let audience = self.audience.clone().unwrap_or_else(|| url.clone());
        let plane = Arc::new(self.into_plane(audience.clone()));
        let (shutdown, stopped) = oneshot::channel::<()>();
        let incoming = TcpIncoming::from(listener);
        let service = Service(Arc::clone(&plane));
        let server = tokio::spawn(async move {
            // The server ends only on shutdown or a listener failure, and a
            // fake has no one to report the latter to: its callers see their
            // calls fail.
            let _ = Server::builder()
                .add_service(RunnerServiceServer::new(service))
                .serve_with_incoming_shutdown(incoming, async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(RunningFakePlane {
            url,
            audience,
            plane,
            shutdown: Some(shutdown),
            server: Some(server),
        })
    }

    /// The served plane these settings describe, answering `audience`.
    fn into_plane(self, audience: String) -> Plane {
        Plane {
            project: self.project,
            repositories: self.repositories,
            memory_store: self.memory_store,
            definitions: self.definitions,
            settings: self.settings,
            audience,
            max_blob_bytes: self.max_blob_bytes,
            access_token_lifetime: self.access_token_lifetime,
            frozen_clock: self.frozen_clock,
            claim_wait_seconds: self.claim_wait_seconds,
            lease_seconds: self.lease_seconds,
            heartbeat_seconds: self.heartbeat_seconds,
            metrics_seconds: self.metrics_seconds,
            protocol_minor: self.protocol_minor,
            min_protocol_minor: self.min_protocol_minor,
            features: self.features,
            development: self.development,
            state: Mutex::new(State {
                registration_tokens: self.registration_tokens,
                clock: Clock {
                    frozen: self.frozen_clock.then(SystemTime::now),
                    offset: Duration::ZERO,
                },
                ..State::default()
            }),
        }
    }
}

/// A listener on `addr` with `SO_REUSEADDR` and `SO_REUSEPORT`; see
/// [`FakePlane::start_at`].
fn listen_at(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    socket.bind(addr)?;
    socket.listen(1024)
}

/// How a fault hook restarts the plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restart {
    /// Keeps every lease, extending each live one to at least
    /// [`RESTART_GRACE`] from now, and the outboxes, events, directives and
    /// blobs.
    WithState,
    /// Clears the leases, outboxes, events, directives, blobs, assignment
    /// queues, held push requests and armed grants; keeps the registered
    /// runners, the `jti`s seen and the access tokens.
    WithoutState,
}

/// A lease a test seeds with [`RunningFakePlane::seed_lease`], as if the
/// plane had granted the attempt.
#[derive(Debug, Clone)]
pub struct SeededLease {
    /// The runner holding the attempt.
    pub runner_id: String,
    /// The attempt's job.
    pub job_id: String,
    /// The attempt's id.
    pub attempt_id: String,
    /// The lease epoch, the fence the attempt's writes carry.
    pub lease_epoch: u64,
    /// `Assigned` or `Started`; any other value is read as `Assigned`.
    pub state: PlaneAttemptState,
    /// When the lease runs out; `None` is plane now plus the lease length.
    pub expires_at: Option<SystemTime>,
    /// The runner's outbox epoch the attempt was granted under; `Some`
    /// records it as the runner's epoch.
    pub outbox_epoch: Option<String>,
}

/// A started fake plane; dropping it shuts the server down, after sending
/// every live stream `GoAway{shutdown}` and `UNAVAILABLE`.
#[derive(Debug)]
pub struct RunningFakePlane {
    url: String,
    audience: String,
    plane: Arc<Plane>,
    shutdown: Option<oneshot::Sender<()>>,
    server: Option<JoinHandle<()>>,
}

impl RunningFakePlane {
    /// The URL to connect to: `http://127.0.0.1:<port>`.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The audience `Register` answers and `Authenticate` checks `aud` against.
    pub fn audience(&self) -> &str {
        &self.audience
    }

    /// The plane clock's current time.
    pub fn now(&self) -> SystemTime {
        self.plane.lock().clock.now()
    }

    /// Moves the plane clock forward by `by`, and returns once every live
    /// session has queued each claim result, `Ack` and `GoAway{token_expired}`
    /// that falls due by then for a message it had already handled.
    ///
    /// Messages still on the wire are not covered: send a `Heartbeat` and
    /// await its `HeartbeatAck` first.
    pub async fn advance(&self, by: Duration) {
        let sessions: Vec<_> = {
            let mut state = self.plane.lock();
            state.clock.offset = state.clock.offset.saturating_add(by);
            state.ledger.live.values().cloned().collect()
        };
        let mut replies = Vec::with_capacity(sessions.len());
        for session in sessions {
            let (reply, done) = oneshot::channel();
            if session.send(Command::Tick(reply)).is_ok() {
                replies.push(done);
            }
        }
        for done in replies {
            // A session that ended has nothing left to queue.
            let _ = done.await;
        }
    }

    /// Ends the runner's accepted stream with a bare `UNAVAILABLE`, as a
    /// dropped connection would.
    pub fn drop_stream(&self, runner_id: &str) {
        self.plane.lock().unregister(runner_id, EndReason::Dropped);
    }

    /// The runner's last heartbeat, with how many it has sent on accepted
    /// sessions so far; `None` before the first.
    pub fn last_heartbeat(&self, runner_id: &str) -> Option<(u64, Heartbeat)> {
        let mut state = self.plane.lock();
        state.ledger.runner(runner_id).last_heartbeat.clone()
    }

    /// The runner's last accepted `Hello`; `None` before the first.
    pub fn last_hello(&self, runner_id: &str) -> Option<Hello> {
        let mut state = self.plane.lock();
        state.ledger.runner(runner_id).last_hello.clone()
    }

    /// How many of the runner's registered streams an accepted `Hello` has
    /// superseded so far.
    pub fn superseded(&self, runner_id: &str) -> u64 {
        let mut state = self.plane.lock();
        state.ledger.runner(runner_id).superseded
    }

    /// Every `CapabilitiesUpdate` the runner sent on an accepted session, in order.
    pub fn capabilities_updates(&self, runner_id: &str) -> Vec<CapabilitiesUpdate> {
        let mut state = self.plane.lock();
        state.ledger.runner(runner_id).capabilities_updates.clone()
    }

    /// Stores the runner's events without acknowledging them, until its next
    /// accepted `Hello` or `delay_acks(runner_id, Duration::ZERO)`.
    pub fn withhold_acks(&self, runner_id: &str) {
        self.plane.lock().ledger.runner(runner_id).acks_withheld = true;
    }

    /// Sends each of the runner's `Ack`s `delay` after its batch, by the plane
    /// clock, until set again; [`Duration::ZERO`] also ends
    /// [`withhold_acks`](Self::withhold_acks) and sends a held `Ack` at once.
    pub fn delay_acks(&self, runner_id: &str, delay: Duration) {
        let mut state = self.plane.lock();
        let runner = state.ledger.runner(runner_id);
        runner.ack_delay = delay;
        if delay.is_zero() {
            runner.acks_withheld = false;
            state.ledger.command(runner_id, Command::AcksReleased);
        }
    }

    /// Queues a default `StageJob` of `attempt_id` of `job_id` under lease
    /// `epoch` for the runner's next claim, answering an open one at once.
    ///
    /// # Panics
    ///
    /// When the attempt's lease is already at a higher epoch, or at `epoch`
    /// for another runner or job.
    pub fn assign(&self, runner_id: &str, job_id: &str, attempt_id: &str, epoch: u64) {
        let work = assignment::Work::Stage(assign::default_stage_job(job_id, attempt_id));
        let mut state = self.plane.lock();
        self.plane
            .queue_assignment(&mut state, runner_id, job_id, attempt_id, epoch, work);
    }

    /// Queues `work` as a `StepJob` of `attempt_id` of `job_id` under lease
    /// `epoch`, as [`assign`](Self::assign) does; the ids are set from the
    /// arguments, and an empty `base` becomes the fake's commit.
    ///
    /// # Panics
    ///
    /// When the attempt's lease is already at a higher epoch, or at `epoch`
    /// for another runner or job, or `work` fails the `Assignment` receive
    /// check.
    pub fn assign_work(
        &self,
        runner_id: &str,
        job_id: &str,
        attempt_id: &str,
        epoch: u64,
        work: StepJob,
    ) {
        let work = assignment::Work::Step(assign::step_work(job_id, attempt_id, work));
        let mut state = self.plane.lock();
        self.plane
            .queue_assignment(&mut state, runner_id, job_id, attempt_id, epoch, work);
    }

    /// Makes dispatch to the runner ignore its `Hello.step_kinds`, or heed
    /// them again, until set otherwise; open claims are served at once.
    pub fn ignore_step_kinds(&self, runner_id: &str, ignore: bool) {
        Plane::set_ignore_step_kinds(&mut self.plane.lock(), runner_id, ignore);
    }

    /// Answers the attempt's held push credential request with a credential
    /// expiring `expires_in` after plane now, or arms the grant for its next
    /// push request at the current lease.
    pub fn grant_push_credential(&self, attempt_id: &str, expires_in: Duration) {
        Plane::grant_push(&mut self.plane.lock(), attempt_id, expires_in);
    }

    /// Puts `fault` in every credential minted from now on, or none again with `None`; the
    /// faulty answers are sent without the fake's own receive check.
    pub fn fault_credentials(&self, fault: Option<CredentialFault>) {
        self.plane.lock().ledger.credentials.fault = fault;
    }

    /// Denies every later unfenced credential request of `intention` with
    /// `Denied{intention_not_allowed}`, or none again with `None`.
    pub fn deny_intention(&self, intention: Option<Intention>) {
        self.plane.lock().ledger.credentials.denied = intention;
    }

    /// Every credential request received so far, in arrival order, each with
    /// its answer once given.
    pub fn credential_requests(&self) -> Vec<CredentialLogEntry> {
        self.plane.lock().ledger.credentials.log.clone()
    }

    /// Revokes the attempt's lease: its heartbeats are answered `revoked`,
    /// its events are fenced and its held push requests denied. Returns
    /// whether the attempt was known.
    pub fn revoke_lease(&self, attempt_id: &str) -> bool {
        let mut state = self.plane.lock();
        let Some(attempt) = state.ledger.attempts.get_mut(attempt_id) else {
            return false;
        };
        attempt.state = AttemptState::Revoked;
        Plane::recheck_held(&mut state, attempt_id);
        true
    }

    /// Seeds a lease, replacing any the attempt had: seeding at a higher
    /// epoch re-grants it, denying the held push requests of the old lease.
    pub fn seed_lease(&self, lease: SeededLease) {
        let mut state = self.plane.lock();
        let now = state.clock.now();
        let expires_at = lease
            .expires_at
            .unwrap_or_else(|| now + Duration::from_secs(self.plane.lease_seconds.into()));
        let attempt_state = match lease.state {
            PlaneAttemptState::Started => AttemptState::Started,
            _ => AttemptState::Assigned,
        };
        if let Some(epoch) = lease.outbox_epoch {
            state.ledger.runner(&lease.runner_id).outbox_epoch = Some(epoch);
        }
        state.ledger.attempts.insert(
            lease.attempt_id.clone(),
            AttemptRecord {
                runner_id: lease.runner_id,
                job_id: lease.job_id,
                lease_epoch: lease.lease_epoch,
                expires_at,
                state: attempt_state,
            },
        );
        Plane::recheck_held(&mut state, &lease.attempt_id);
    }

    /// Issues a directive to the runner and returns its `directive_id`. A live
    /// accepted stream gets it at once; every later `HelloAccepted` lists it
    /// until the runner's receipt arrives.
    pub fn issue_directive(&self, runner_id: &str, kind: directive::Kind) -> String {
        self.plane.lock().issue_directive(runner_id, kind)
    }

    /// Restarts the plane: every live stream gets `GoAway{shutdown}` and
    /// `UNAVAILABLE`, and the state is kept or cleared as `restart` says.
    pub fn restart(&self, restart: Restart) {
        self.plane.lock().restart(restart);
    }

    /// Drops every stored blob that no stored record, artefact or checkpoint
    /// names and no held event waits for, and returns how many it dropped.
    pub fn lose_uncommitted_blobs(&self) -> usize {
        self.plane.lock().lose_uncommitted_blobs()
    }

    /// The runner's stored events, fenced ones included, in arrival order.
    pub fn events(&self, runner_id: &str) -> Vec<StoredEvent> {
        self.plane
            .lock()
            .ledger
            .events
            .iter()
            .filter(|(runner, _)| runner == runner_id)
            .map(|(_, event)| event.clone())
            .collect()
    }

    /// The attempt's row in the lease table.
    pub fn attempt(&self, attempt_id: &str) -> Option<AttemptRecord> {
        self.plane.lock().ledger.attempts.get(attempt_id).cloned()
    }

    /// The runner's directives that no receipt has cleared, in issue order.
    pub fn pending_directives(&self, runner_id: &str) -> Vec<Directive> {
        self.plane.lock().ledger.pending_directives(runner_id)
    }

    /// The fake's counters of refused, ignored and duplicate messages.
    pub fn counters(&self) -> Counters {
        self.plane.lock().ledger.counters
    }

    /// The `Register` and `Authenticate` calls a development plane has
    /// answered; a plane without the mode counts none.
    pub fn dev_calls(&self) -> DevCalls {
        self.plane.lock().dev_calls
    }

    /// Stops the plane as dropping it does, and returns once the server has
    /// ended and its own listening socket is closed. The port is then free,
    /// unless a child process being spawned still holds a copy of the socket;
    /// see [`FakePlane::start_at`].
    pub async fn stop(mut self) {
        self.shut_down();
        if let Some(server) = self.server.take() {
            // A server task that panicked has stopped serving all the same.
            let _ = server.await;
        }
    }

    /// Sends every live stream `GoAway{shutdown}` and `UNAVAILABLE`, then
    /// signals the server's shutdown, once.
    fn shut_down(&mut self) {
        let Some(shutdown) = self.shutdown.take() else {
            return;
        };
        for session in self.plane.lock().ledger.live.values() {
            // A session that ended has nothing to close.
            let _ = session.send(Command::End(EndReason::Restarted));
        }
        // The server may have stopped already, which leaves nothing to do.
        let _ = shutdown.send(());
    }
}

impl Drop for RunningFakePlane {
    fn drop(&mut self) {
        self.shut_down();
    }
}

/// The plane clock: a base, wall time or frozen at start, plus an offset that
/// [`RunningFakePlane::advance`] raises.
#[derive(Debug, Default)]
struct Clock {
    frozen: Option<SystemTime>,
    offset: Duration,
}

impl Clock {
    fn now(&self) -> SystemTime {
        self.frozen.unwrap_or_else(SystemTime::now) + self.offset
    }
}

/// The served fake: its fixed settings and its state.
#[derive(Debug)]
struct Plane {
    project: String,
    repositories: Vec<ProjectRepository>,
    /// The project's memory store, when the fake is seeded with one.
    memory_store: Option<MemoryStoreLocation>,
    /// The project's factory definitions location, when the fake is seeded
    /// with one.
    definitions: Option<ProjectLocation>,
    /// The project's factory settings location, when the fake is seeded with
    /// one.
    settings: Option<ProjectLocation>,
    audience: String,
    max_blob_bytes: u64,
    access_token_lifetime: Duration,
    frozen_clock: bool,
    claim_wait_seconds: u32,
    lease_seconds: u32,
    heartbeat_seconds: u32,
    metrics_seconds: u32,
    protocol_minor: u32,
    min_protocol_minor: u32,
    features: Vec<String>,
    /// Whether authentication is relaxed; see the module's "Development mode".
    development: bool,
    state: Mutex<State>,
}

/// The `RunnerService` tonic serves: a shared handle on the plane, which the
/// [`RunningFakePlane`] and every session task also hold.
struct Service(Arc<Plane>);

impl Deref for Service {
    type Target = Plane;

    fn deref(&self) -> &Plane {
        &self.0
    }
}

/// Everything the fake remembers between calls.
#[derive(Debug, Default)]
struct State {
    /// The plane clock.
    clock: Clock,
    /// Registration tokens by value, with their expiry.
    registration_tokens: HashMap<String, SystemTime>,
    /// Registered runners' Ed25519 public keys, by runner id.
    runners: HashMap<String, [u8; 32]>,
    /// The `jti`s of every accepted client assertion.
    jtis: HashSet<String>,
    /// Access tokens by value.
    access_tokens: HashMap<String, AccessToken>,
    /// Stored blobs by sha256.
    blobs: HashMap<String, Blob>,
    /// The number of runners registered, which numbers the next runner id.
    runner_count: u64,
    /// The number of access tokens minted, which numbers the next token.
    access_token_count: u64,
    /// The `Connect` side: sessions, leases, outboxes, events and directives.
    ledger: Ledger,
    /// The `Register` and `Authenticate` calls a development plane answered.
    dev_calls: DevCalls,
}

/// A minted access token.
#[derive(Debug)]
struct AccessToken {
    runner_id: String,
    expires_at: SystemTime,
}

/// A stored blob.
#[derive(Debug)]
struct Blob {
    media_type: String,
    bytes: Vec<u8>,
}

/// The claims `Authenticate` reads itself; `jsonwebtoken` checks `iss`, `sub`,
/// `aud` and `exp`. Every field is required, so a missing one fails the decode.
#[derive(Deserialize)]
struct Claims {
    iat: u64,
    exp: u64,
    jti: String,
}

/// The one claim read before the key is known.
#[derive(Deserialize)]
struct Subject {
    sub: String,
}

impl Plane {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runner id of the request's bearer access token, with the token's
    /// expiry.
    fn bearer<T>(&self, request: &Request<T>) -> Result<(String, SystemTime), Status> {
        let token = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or_else(|| Status::unauthenticated("no bearer access token"))?;
        let state = self.lock();
        match state.access_tokens.get(token) {
            Some(access) if state.clock.now() < access.expires_at => {
                Ok((access.runner_id.clone(), access.expires_at))
            }
            _ => Err(Status::unauthenticated("unknown or expired access token")),
        }
    }

    /// Checks a client assertion as design §9.2 states and returns its runner
    /// id, recording its `jti`.
    fn verify_assertion(&self, assertion: &str) -> Result<String, Status> {
        let refused = || Status::unauthenticated("the client assertion is refused");

        let mut peek = Validation::new(Algorithm::EdDSA);
        peek.insecure_disable_signature_validation();
        peek.validate_aud = false;
        peek.validate_exp = false;
        peek.set_required_spec_claims::<&str>(&[]);
        let sub = jsonwebtoken::decode::<Subject>(assertion, &DecodingKey::from_secret(&[]), &peek)
            .map_err(|_| refused())?
            .claims
            .sub;
        let key = self.lock().runners.get(&sub).copied().ok_or_else(refused)?;

        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.leeway = CLOCK_SKEW.as_secs();
        validation.set_audience(&[&self.audience]);
        validation.set_issuer(&[&sub]);
        validation.sub = Some(sub.clone());
        validation.set_required_spec_claims(&["exp", "aud", "iss", "sub"]);
        let claims =
            jsonwebtoken::decode::<Claims>(assertion, &DecodingKey::from_ed_der(&key), &validation)
                .map_err(|_| refused())?
                .claims;

        let lifetime_ok = claims
            .exp
            .checked_sub(claims.iat)
            .is_some_and(|lifetime| lifetime <= MAX_ASSERTION_LIFETIME.as_secs());
        let iat_ok = unix_now().abs_diff(claims.iat) <= CLOCK_SKEW.as_secs();
        if !lifetime_ok || !iat_ok || claims.jti.is_empty() {
            return Err(refused());
        }
        if !self.lock().jtis.insert(claims.jti) {
            return Err(refused());
        }
        Ok(sub)
    }
}

#[tonic::async_trait]
impl RunnerService for Service {
    async fn register(
        &self,
        request: Request<RegisterRequest>,
    ) -> Result<Response<RegisterResponse>, Status> {
        if self.development {
            self.lock().dev_calls.register += 1;
            return Ok(Response::new(RegisterResponse {
                runner_id: DEV_RUNNER_ID.to_owned(),
                project: self.project.clone(),
                default_tags: Vec::new(),
                audience: self.audience.clone(),
                repositories: self.repositories.clone(),
                memory_store: self.memory_store.clone(),
                definitions: self.definitions.clone(),
                settings: self.settings.clone(),
            }));
        }
        let request = received(request.into_inner())?;
        let key: [u8; 32] = request.public_key.as_slice().try_into().map_err(|_| {
            Status::failed_precondition("public_key is not a 32-byte Ed25519 public key")
        })?;
        let token = secret(&request.registration_token);
        let mut state = self.lock();
        let valid = state
            .registration_tokens
            .get(token)
            .is_some_and(|&expires_at| state.clock.now() < expires_at);
        if !valid {
            return Err(Status::unauthenticated(
                "unknown or expired registration token",
            ));
        }
        if request.protocol_minor < self.min_protocol_minor {
            return Err(precondition(
                UPGRADE_REQUIRED,
                format!(
                    "protocol minor {} is below the lowest accepted, {}",
                    request.protocol_minor, self.min_protocol_minor
                ),
            ));
        }
        if let Some(unknown) = request.repositories.iter().find(|held| {
            !self
                .repositories
                .iter()
                .any(|repository| repository.remote == held.remote)
        }) {
            return Err(precondition(
                REPOSITORY_MISMATCH,
                format!("{} is not among the project's repositories", unknown.remote),
            ));
        }
        state.runner_count += 1;
        let runner_id = format!("runner-{}", state.runner_count);
        state.runners.insert(runner_id.clone(), key);
        Ok(Response::new(RegisterResponse {
            runner_id,
            project: self.project.clone(),
            default_tags: Vec::new(),
            audience: self.audience.clone(),
            repositories: self.repositories.clone(),
            memory_store: self.memory_store.clone(),
            definitions: self.definitions.clone(),
            settings: self.settings.clone(),
        }))
    }

    async fn authenticate(
        &self,
        request: Request<AuthenticateRequest>,
    ) -> Result<Response<AuthenticateResponse>, Status> {
        if self.development {
            self.lock().dev_calls.authenticate += 1;
            return Ok(Response::new(AuthenticateResponse::default()));
        }
        let request = received(request.into_inner())?;
        if request.client_assertion_type != ASSERTION_TYPE {
            return Err(Status::unauthenticated(format!(
                "client_assertion_type is not {ASSERTION_TYPE}"
            )));
        }
        let runner_id = self.verify_assertion(secret(&request.client_assertion))?;
        let mut state = self.lock();
        let expires_at = state.clock.now() + self.access_token_lifetime;
        state.access_token_count += 1;
        let token = format!("fake-access-{}", state.access_token_count);
        state.access_tokens.insert(
            token.clone(),
            AccessToken {
                runner_id,
                expires_at,
            },
        );
        Ok(Response::new(AuthenticateResponse {
            access_token: Some(Secret { value: token }),
            expires_at: Some(expires_at.into()),
        }))
    }

    type ConnectStream = stream::Responses;

    async fn connect(
        &self,
        request: Request<Streaming<ConnectRequest>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        let unauthorised = !request.metadata().contains_key("authorization");
        let (runner_id, token_expiry) = if self.development && unauthorised {
            let expiry = self.lock().clock.now() + DEV_TOKEN_LIFETIME;
            (DEV_RUNNER_ID.to_owned(), expiry)
        } else {
            self.bearer(&request)?
        };
        let responses = stream::spawn(
            Arc::clone(&self.0),
            runner_id,
            token_expiry,
            request.into_inner(),
        );
        Ok(Response::new(responses))
    }

    async fn stat_blobs(
        &self,
        request: Request<StatBlobsRequest>,
    ) -> Result<Response<StatBlobsResponse>, Status> {
        self.bearer(&request)?;
        let request = received(request.into_inner())?;
        let state = self.lock();
        let missing = request
            .sha256
            .into_iter()
            .filter(|sha256| !state.blobs.contains_key(sha256))
            .collect();
        Ok(Response::new(StatBlobsResponse { missing }))
    }

    async fn put_blob(
        &self,
        request: Request<Streaming<PutBlobRequest>>,
    ) -> Result<Response<PutBlobResponse>, Status> {
        use put_blob_request::Part;

        self.bearer(&request)?;
        let mut parts = request.into_inner();
        let header = match next_part(&mut parts).await? {
            Some(Part::Header(header)) => header,
            Some(Part::Chunk(_)) => {
                return Err(Status::failed_precondition(
                    "PutBlob starts with a chunk, not a header",
                ));
            }
            None => return Err(Status::failed_precondition("PutBlob sent no header")),
        };
        if header.size > self.max_blob_bytes {
            return Err(too_large(self.max_blob_bytes));
        }
        let mut hasher = Sha256::new();
        let mut bytes = Vec::new();
        while let Some(part) = next_part(&mut parts).await? {
            let chunk = match part {
                Part::Chunk(chunk) => chunk,
                Part::Header(_) => {
                    return Err(Status::failed_precondition("PutBlob sent a second header"));
                }
            };
            if (bytes.len() + chunk.len()) as u64 > self.max_blob_bytes {
                return Err(too_large(self.max_blob_bytes));
            }
            hasher.update(&chunk);
            bytes.extend_from_slice(&chunk);
        }
        let size = bytes.len() as u64;
        if size != header.size {
            return Err(Status::data_loss(format!(
                "PutBlob sent {size} bytes, not the {} its header declares",
                header.size
            )));
        }
        if lower_hex(&hasher.finalize()) != header.sha256 {
            return Err(Status::data_loss(
                "the blob's bytes do not hash to its header's sha256",
            ));
        }
        let mut state = self.lock();
        state.blobs.entry(header.sha256.clone()).or_insert(Blob {
            media_type: header.media_type,
            bytes,
        });
        for (runner_id, released) in state.release_holds() {
            state.ledger.command(
                &runner_id,
                Command::Released {
                    outbox_epoch: released.outbox_epoch,
                    resend: released.resend,
                },
            );
        }
        drop(state);
        Ok(Response::new(PutBlobResponse {
            sha256: header.sha256,
            size,
        }))
    }

    type GetBlobStream = tokio_stream::Iter<std::vec::IntoIter<Result<GetBlobResponse, Status>>>;

    async fn get_blob(
        &self,
        request: Request<GetBlobRequest>,
    ) -> Result<Response<Self::GetBlobStream>, Status> {
        use get_blob_response::Part;

        self.bearer(&request)?;
        let request = received(request.into_inner())?;
        let state = self.lock();
        let blob = state
            .blobs
            .get(&request.sha256)
            .ok_or_else(|| Status::not_found("the plane holds no blob with that sha256"))?;
        let header = GetBlobHeader {
            sha256: request.sha256.clone(),
            size: blob.bytes.len() as u64,
            media_type: blob.media_type.clone(),
        };
        let parts: Vec<_> = std::iter::once(Part::Header(header))
            .chain(
                blob.bytes
                    .chunks(CHUNK_BYTES)
                    .map(|chunk| Part::Chunk(chunk.to_vec())),
            )
            .map(|part| Ok(GetBlobResponse { part: Some(part) }))
            .collect();
        Ok(Response::new(tokio_stream::iter(parts)))
    }
}

/// `message`, accepted by its receive check, or `FAILED_PRECONDITION`
/// (design §11.3).
fn received<M: Receive<Error = ReceiveError>>(message: M) -> Result<M, Status> {
    message
        .receive()
        .map_err(|error| Status::failed_precondition(error.to_string()))
}

/// The `ErrorInfo` domain of the fake's refusals: the same literal as core's
/// `observe::ERROR_DOMAIN`, which this crate does not depend on.
const ERROR_DOMAIN: &str = "mintswarm.dev";

/// A `FAILED_PRECONDITION` carrying `message` and a `google.rpc.ErrorInfo`
/// detail with `reason`.
fn precondition(reason: &str, message: String) -> Status {
    Status::with_error_details(
        tonic::Code::FailedPrecondition,
        message,
        ErrorDetails::with_error_info(reason, ERROR_DOMAIN, HashMap::new()),
    )
}

/// The value of a received `Secret`, which the receive checks have found
/// present.
fn secret(secret: &Option<Secret>) -> &str {
    secret.as_ref().map_or("", |secret| secret.value.as_str())
}

/// The next part of a `PutBlob` stream, receive-checked, or `None` at its end.
async fn next_part(
    parts: &mut Streaming<PutBlobRequest>,
) -> Result<Option<put_blob_request::Part>, Status> {
    match parts.message().await? {
        // The receive check refuses a message without a part, so `part` is set.
        Some(message) => Ok(received(message)?.part),
        None => Ok(None),
    }
}

fn too_large(max_blob_bytes: u64) -> Status {
    Status::resource_exhausted(format!("the blob is larger than {max_blob_bytes} bytes"))
}

/// `bytes` as lowercase hex, the form of every sha256 in the protocol.
fn lower_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The current Unix time in whole seconds.
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

#[cfg(test)]
mod tests {
    use tonic::transport::Endpoint;

    use super::*;
    use crate::runner::v1::runner_service_client::RunnerServiceClient;

    fn development_plane() -> FakePlane {
        FakePlane::new("acme", []).development()
    }

    #[tokio::test]
    async fn a_plane_starts_again_while_a_copy_of_its_old_socket_is_open() {
        let listener = listen_at((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
        let addr = listener.local_addr().unwrap();
        let listener = listener.into_std().unwrap();
        // Stands for the copy a child holds between fork and exec: a further
        // reference to the same open socket.
        let copy = listener.try_clone().unwrap();
        let plane = development_plane()
            .serve(TcpListener::from_std(listener).unwrap())
            .unwrap();
        let url = plane.url().to_owned();
        plane.stop().await;

        let refused = std::net::TcpListener::bind(addr).unwrap_err();
        assert_eq!(
            refused.kind(),
            std::io::ErrorKind::AddrInUse,
            "the copy holds the port"
        );

        let restarted = development_plane().start_at(addr).await.unwrap();
        assert_eq!(restarted.url(), url);

        // Dropped before the call, which Linux could otherwise queue on it.
        drop(copy);
        let channel = Endpoint::from_shared(url).unwrap().connect().await.unwrap();
        let mut client = RunnerServiceClient::new(channel);
        client
            .authenticate(AuthenticateRequest::default())
            .await
            .unwrap();
        assert_eq!(restarted.dev_calls().authenticate, 1);
    }
}
