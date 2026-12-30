//! A receiver for the GitHub Apps' webhooks. Each App role posts to its own path,
//! `/github/webhook/bee`, `/github/webhook/keeper` or `/github/webhook/envoy`, and [`PATH`] is
//! kept as the keeper's; one handler serves them all. Each role path is verified against its
//! App's own secret, falls back to the shared secret when the App has none, and answers `401`
//! when it has neither ([`Secrets`]). It checks each delivery's `X-Hub-Signature-256` against
//! that secret in constant time. A verified
//! delivery is put on a bounded queue as it came and answered `202` at once; one its App is not
//! expected to send is still accepted, with a stderr line naming the App and the event, as a
//! likely App misconfiguration. A missing secret, or a missing or bad signature, gets `401` and
//! one JSON line on
//! stderr without the body; a body over [`BODY_LIMIT`] gets `413`, and a request not answered
//! within [`Limits::read_timeout`] gets `408`. When the queue is full, or [`Limits::in_flight`]
//! requests are already being read, the request gets `429`.
//!
//! The queue has two sinks. [`Receiver::start`] drains it to the log file on a task of its own,
//! for the `webhooks` subcommand; `serve` takes the [`Deliveries`] of [`Receiver::channel`] and
//! drains them into the watch log. `serve --log` uses [`Receiver::logged`], which adds a second
//! queue drained to the log file as [`Receiver::start`] drains its one: a delivery is answered
//! `202` only once both queues have taken it, and when either is full neither gains it.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::future::{Future, IntoFuture};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use mintswarm_domain::project::AppRole;
use mintswarm_domain::time::format_rfc3339_utc;
use mintswarm_github::{KeyStore, KeyStoreEnv, KeyStoreError, Tools, read_key};
use serde::Serialize;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::sync::{Semaphore, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub use mintswarm_github::{Verdict, WebhookSecret as Secret, parse_signature, verify};

/// The keeper's path before the role paths, still served as the keeper's. Each role's own path
/// is this followed by `/` and [`App::name`]. Both come from `mintswarm_config`, which derives
/// each role's webhook URL from them.
pub const PATH: &str = mintswarm_config::WEBHOOK_PATH;

/// The App-level events GitHub sends to every App without a subscription.
pub const APP_LEVEL: [&str; 4] = [
    "installation",
    "installation_repositories",
    "github_app_authorization",
    "ping",
];

/// The events the keeper App subscribes to: the `default_events` of its manifest.
pub const KEEPER_SUBSCRIBED: [&str; 12] = [
    "check_run",
    "check_suite",
    "issue_comment",
    "issue_dependencies",
    "issues",
    "pull_request",
    "pull_request_review",
    "pull_request_review_comment",
    "pull_request_review_thread",
    "push",
    "status",
    "sub_issues",
];

/// The events the envoy App subscribes to: the `default_events` of its manifest,
/// [`mintswarm_config::SIGN_IN_EVENTS`] (#634 decision 18).
pub const ENVOY_SUBSCRIBED: [&str; 8] = mintswarm_config::SIGN_IN_EVENTS;

/// The App role a delivery's path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum App {
    /// The runner's App.
    Bee,
    /// The control plane's App.
    Keeper,
    /// The console's App.
    Envoy,
}

impl App {
    /// Every role.
    pub const ALL: [App; 3] = [App::Bee, App::Keeper, App::Envoy];

    /// The App role the path names: the envoy is the sign-in App.
    pub fn role(self) -> AppRole {
        match self {
            Self::Bee => AppRole::Bee,
            Self::Keeper => AppRole::Keeper,
            Self::Envoy => AppRole::SignIn,
        }
    }

    /// The role's name, the last segment of its path: its segment in
    /// [`mintswarm_config::WEBHOOK_ROLES`].
    pub fn name(self) -> &'static str {
        let role = self.role();
        mintswarm_config::WEBHOOK_ROLES
            .iter()
            .find(|(known, _)| *known == role)
            .map_or("", |(_, segment)| segment)
    }

    /// The events the App is expected to send: [`APP_LEVEL`], and for the keeper
    /// [`KEEPER_SUBSCRIBED`], for the envoy [`ENVOY_SUBSCRIBED`].
    pub fn expected(self) -> impl Iterator<Item = &'static str> {
        let subscribed: &[&str] = match self {
            Self::Keeper => &KEEPER_SUBSCRIBED,
            Self::Envoy => &ENVOY_SUBSCRIBED,
            Self::Bee => &[],
        };
        APP_LEVEL.iter().chain(subscribed).copied()
    }
}

/// The secrets the receiver verifies deliveries against: an optional shared secret, and each
/// App's own. A role path is verified against its App's own secret, or else the shared one, and
/// a path with neither answers `401` to every delivery.
#[derive(Clone, Debug, Default)]
pub struct Secrets {
    shared: Option<Secret>,
    apps: HashMap<App, Secret>,
}

impl Secrets {
    /// The secrets with `shared`, when given, and no App's own.
    pub fn new(shared: Option<Secret>) -> Self {
        Self {
            shared,
            apps: HashMap::new(),
        }
    }

    /// The secrets with `secret` as `app`'s own, in place of any it had.
    #[must_use]
    pub fn with_app(mut self, app: App, secret: Secret) -> Self {
        self.apps.insert(app, secret);
        self
    }

    /// The secret `app`'s path is verified against: its own, or else the shared one.
    pub fn for_app(&self, app: App) -> Option<&Secret> {
        self.apps.get(&app).or(self.shared.as_ref())
    }
}

impl From<Secret> for Secrets {
    /// The shared secret alone.
    fn from(shared: Secret) -> Self {
        Self::new(Some(shared))
    }
}

/// The largest body accepted, in bytes: GitHub's cap of 25 MB, read as 25 MiB.
pub const BODY_LIMIT: usize = 25 * 1024 * 1024;

/// The default for [`Limits::in_flight`]. A request holds its body, up to [`BODY_LIMIT`], until
/// its signature is checked, so callers without the secret can make the receiver hold at most
/// this many bodies: 16 x 25 MiB = 400 MiB. GitHub sends each delivery as one request and the
/// receiver answers as soon as the signature is checked, so GitHub's own requests rarely overlap.
pub const DEFAULT_IN_FLIGHT: usize = 16;

/// The default for [`Limits::queued`]. Only verified deliveries are queued. The queue fills only
/// while its sink waits: for `webhooks`, the log writer on a stalled disk; for `serve`, the watch
/// log store while it opens or while an append is retried. At GitHub's typical few-KiB payloads
/// 256 deliveries is under a few MiB, and it covers a burst such as a push to many pull requests
/// at once.
pub const DEFAULT_QUEUED: usize = 256;

/// The default for [`Limits::read_timeout`]: GitHub's own delivery timeout. GitHub ends a delivery
/// it has not had an answer to within 10 seconds and shows it as failed, so a request still being
/// read after that is either not from GitHub or one GitHub has already given up on. Without the
/// deadline, [`Limits::in_flight`] callers that send headers and then stall the body would hold
/// every permit, and GitHub's deliveries would get `429` for as long as they kept them open.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The header that carries the HMAC-SHA256 of the body.
pub const SIGNATURE_HEADER: &str = "x-hub-signature-256";

/// The header that carries the delivery's GUID.
pub const DELIVERY_HEADER: &str = "x-github-delivery";

/// The header that carries the event name.
pub const EVENT_HEADER: &str = "x-github-event";

/// The variable the secret is read from by default.
pub const DEFAULT_SECRET_ENV: &str = "MSW_WEBHOOK_SECRET";

/// Where the webhook secret is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretSource {
    /// An environment variable.
    Env {
        /// The variable's name.
        var: String,
    },
    /// A key store that `key-store.sh` writes to.
    KeyStore {
        /// The store.
        store: KeyStore,
        /// The service name.
        service: String,
        /// The account name.
        account: String,
    },
}

/// Why the webhook secret could not be loaded. No variant carries the secret.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The variable is not set.
    #[error("the webhook secret variable {var} is not set")]
    Unset {
        /// The variable's name.
        var: String,
    },
    /// The source holds an empty value, or only a newline.
    #[error("the webhook secret from {from} is empty")]
    Empty {
        /// The variable's name, or `<store> key store <service>/<account>`.
        from: String,
    },
    /// The key store could not be read.
    #[error(
        "cannot read the webhook secret from the {store} key store {service}/{account}: {source}"
    )]
    KeyStore {
        /// The store's name.
        store: &'static str,
        /// The service name.
        service: String,
        /// The account name.
        account: String,
        /// Why.
        source: Box<KeyStoreError>,
    },
}

/// Loads the secret from `source`. `lookup` reads an environment variable, so that callers
/// choose the environment: the binary passes [`std::env::var_os`].
pub async fn load_secret(
    source: &SecretSource,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<Secret, SecretError> {
    match source {
        SecretSource::Env { var } => {
            let value = lookup(var).ok_or_else(|| SecretError::Unset { var: var.clone() })?;
            Secret::new(value.into_vec()).ok_or_else(|| SecretError::Empty { from: var.clone() })
        }
        SecretSource::KeyStore {
            store,
            service,
            account,
        } => {
            let failed = |source| SecretError::KeyStore {
                store: store.name(),
                service: service.clone(),
                account: account.clone(),
                source: Box::new(source),
            };
            let env = KeyStoreEnv::from_process().map_err(failed)?;
            let bytes = read_key(*store, service, account, &Tools::default(), &env)
                .await
                .map_err(failed)?;
            Secret::new(bytes.expose().to_vec()).ok_or_else(|| SecretError::Empty {
                from: format!("{} key store {service}/{account}", store.name()),
            })
        }
    }
}

/// One line of the delivery log, in this key order.
#[derive(Serialize)]
struct Line<'a> {
    received_at: &'a str,
    delivery: Option<&'a str>,
    event: Option<&'a str>,
    action: &'a Value,
    installation: &'a Value,
    repository: &'a Value,
    payload: &'a Value,
}

/// The log line for a verified delivery: one compact JSON object ending in `\n`, with the keys
/// `received_at`, `delivery` (`X-GitHub-Delivery`), `event` (`X-GitHub-Event`), `action`
/// (`payload.action`), `installation` (`payload.installation.id`), `repository`
/// (`payload.repository.full_name`) and `payload`. A missing header or payload key is `null`.
/// A body that is not JSON is kept in `payload` as a string.
pub fn log_line(received_at: &str, headers: &HeaderMap, body: &[u8]) -> Vec<u8> {
    delivery_line(
        received_at,
        header_text(headers, DELIVERY_HEADER).as_deref(),
        header_text(headers, EVENT_HEADER).as_deref(),
        body,
    )
}

/// [`log_line`] from the header strings already taken from the request: `delivery` and `event`
/// are the `X-GitHub-Delivery` and `X-GitHub-Event` values, if any. The writer task calls it, so
/// the body is parsed after the delivery has been answered.
pub fn delivery_line(
    received_at: &str,
    delivery: Option<&str>,
    event: Option<&str>,
    body: &[u8],
) -> Vec<u8> {
    let payload = serde_json::from_slice::<Value>(body)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(body).into_owned()));
    let line = Line {
        received_at,
        delivery,
        event,
        action: payload.pointer("/action").unwrap_or(&Value::Null),
        installation: payload.pointer("/installation/id").unwrap_or(&Value::Null),
        repository: payload
            .pointer("/repository/full_name")
            .unwrap_or(&Value::Null),
        payload: &payload,
    };
    let mut out =
        serde_json::to_vec(&line).expect("a struct of strings and JSON values always serialises");
    out.push(b'\n');
    out
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
}

/// Why the delivery log could not be opened or written.
#[derive(Debug, thiserror::Error)]
pub enum LogError {
    /// The file could not be opened for appending.
    #[error("cannot open the delivery log {}: {reason}", .path.display())]
    Open {
        /// The log's path.
        path: PathBuf,
        /// Why, in our words.
        reason: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// A line could not be written whole.
    #[error("cannot append to the delivery log {}: {reason}", .path.display())]
    Write {
        /// The log's path.
        path: PathBuf,
        /// Why, in our words.
        reason: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// A previous write panicked while holding the log.
    #[error("the delivery log {} is unusable after an earlier failure", .path.display())]
    Poisoned {
        /// The log's path.
        path: PathBuf,
    },
}

/// Our own words for an I/O failure.
fn io_reason(error: &io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::NotFound => "a directory on its path does not exist",
        io::ErrorKind::PermissionDenied => "permission denied",
        io::ErrorKind::IsADirectory => "it is a directory",
        io::ErrorKind::StorageFull => "the disk is full",
        _ => "an I/O error",
    }
}

/// The delivery log: a file opened in append mode, created if absent. Each line is written
/// under a mutex, so lines never interleave. When a write fails after part of a line was
/// written, the next append first ends that fragment with `\n`, so the fragment stays a line of
/// its own and the next delivery's line is whole. The same holds for a fragment an earlier
/// process left when it was killed part-way through a line: [`DeliveryLog::open`] finds it.
pub struct DeliveryLog {
    path: PathBuf,
    sink: Mutex<Sink>,
}

impl fmt::Debug for DeliveryLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeliveryLog")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// The writer and whether it ends in a fragment of a line.
struct Sink {
    writer: Box<dyn Write + Send>,
    fragment: bool,
}

impl Sink {
    /// Writes all of `bytes`, setting `fragment` when it stops after writing only part of them.
    fn write_whole(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut written = 0;
        while written < bytes.len() {
            match self.writer.write(&bytes[written..]) {
                Ok(0) => {
                    self.fragment |= written > 0;
                    return Err(io::ErrorKind::WriteZero.into());
                }
                Ok(count) => written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    self.fragment |= written > 0;
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Ends a fragment left by a failed write, then writes `line`.
    fn append(&mut self, line: &[u8]) -> io::Result<()> {
        if self.fragment {
            self.write_whole(b"\n")?;
            self.fragment = false;
        }
        self.write_whole(line)?;
        self.writer.flush()
    }
}

impl DeliveryLog {
    /// Opens `path` for appending, creating it if needed. When the file is not empty and does
    /// not end in `\n`, an earlier process stopped part-way through a line, and the first append
    /// ends that fragment first.
    pub fn open(path: &Path) -> Result<Self, LogError> {
        let failed = |source: io::Error| LogError::Open {
            path: path.to_owned(),
            reason: io_reason(&source),
            source,
        };
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(path)
            .map_err(failed)?;
        let fragment = ends_in_fragment(&file).map_err(failed)?;
        Ok(Self::with_sink(path.to_owned(), Box::new(file), fragment))
    }

    /// A log that appends to `writer`, reported under `path`. [`DeliveryLog::open`] passes the
    /// file it opened; tests pass a writer that fails.
    pub fn with_writer(path: PathBuf, writer: impl Write + Send + 'static) -> Self {
        Self::with_sink(path, Box::new(writer), false)
    }

    fn with_sink(path: PathBuf, writer: Box<dyn Write + Send>, fragment: bool) -> Self {
        Self {
            path,
            sink: Mutex::new(Sink { writer, fragment }),
        }
    }

    /// The log's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends `line`, which ends in `\n`, first ending any fragment a failed write left.
    pub fn append(&self, line: &[u8]) -> Result<(), LogError> {
        let mut sink = self.sink.lock().map_err(|_| LogError::Poisoned {
            path: self.path.clone(),
        })?;
        sink.append(line).map_err(|source| LogError::Write {
            path: self.path.clone(),
            reason: io_reason(&source),
            source,
        })
    }
}

/// Whether `file` is not empty and its last byte is not `\n`.
fn ends_in_fragment(file: &File) -> io::Result<bool> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(false);
    }
    let mut last = [0u8; 1];
    file.read_exact_at(&mut last, len - 1)?;
    Ok(last[0] != b'\n')
}

/// The receiver's bounds. The counts are at least 1; a 0 is read as 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most requests whose bodies are read and checked at once.
    pub in_flight: usize,
    /// The most verified deliveries waiting to be written.
    pub queued: usize,
    /// How long a request may take from taking its permit to its answer, which is mostly
    /// reading the body; past it the request gets `408`.
    pub read_timeout: Duration,
}

impl Limits {
    /// How long a stop waits for the requests in progress: twice [`Limits::read_timeout`], one
    /// for a request head still arriving when the stop came and one for the body read after it,
    /// which the read timeout bounds. Past it the stop ends without them; see [`serve`].
    pub fn stop_deadline(&self) -> Duration {
        self.read_timeout.saturating_mul(2)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            in_flight: DEFAULT_IN_FLIGHT,
            queued: DEFAULT_QUEUED,
            read_timeout: DEFAULT_READ_TIMEOUT,
        }
    }
}

/// A verified delivery, as it came: its sink parses the body.
#[derive(Clone)]
pub struct Delivery {
    /// When the receiver got it.
    pub received_at: SystemTime,
    /// The `X-GitHub-Delivery` header.
    pub delivery: Option<String>,
    /// The `X-GitHub-Event` header.
    pub event: Option<String>,
    /// The App role of the path it came to.
    pub app: App,
    /// The verified body.
    pub body: Bytes,
}

impl fmt::Debug for Delivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Delivery")
            .field("delivery", &self.delivery)
            .field("event", &self.event)
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

/// What goes on the queue: a delivery, or the stop of the log writer, after which it takes no
/// more deliveries but still writes the ones already queued.
#[derive(Debug)]
enum Item {
    Delivery(Delivery),
    Stop,
}

/// The closing mark the receiver and its [`Deliveries`] share: `None` while the queue is open,
/// then the drain deadline. A watch keeps its value, so a wait never misses the close.
#[derive(Debug)]
struct Closing {
    mark: watch::Sender<Option<Instant>>,
    stop_deadline: Duration,
}

impl Closing {
    /// Sets the mark to now plus the stop deadline, once.
    fn close(&self) {
        let deadline = Instant::now() + self.stop_deadline;
        self.mark.send_if_modified(|mark| {
            let first = mark.is_none();
            if first {
                *mark = Some(deadline);
            }
            first
        });
    }
}

/// What the receiver's handler shares: the secrets, the queue, its closing mark and the gate on
/// requests in flight. Clones share them all.
#[derive(Clone, Debug)]
pub struct Receiver {
    secrets: Arc<Secrets>,
    queue: mpsc::Sender<Item>,
    /// The queue to the log writer of [`Receiver::logged`], beside `queue`.
    log: Option<mpsc::Sender<Item>>,
    closing: Arc<Closing>,
    gate: Gate,
    limits: Limits,
}

/// The receiving end of the queue of [`Receiver::channel`].
#[derive(Debug)]
pub struct Deliveries {
    queue: mpsc::Receiver<Item>,
    mark: watch::Receiver<Option<Instant>>,
    closing: Arc<Closing>,
}

impl Deliveries {
    /// The next delivery. Once the queue is closed it gives what is still queued, then `None`;
    /// it also gives `None` once every [`Receiver`] is dropped.
    pub async fn recv(&mut self) -> Option<Delivery> {
        loop {
            let item = tokio::select! {
                biased;
                item = self.queue.recv() => item,
                _ = self.mark.wait_for(Option::is_some) => {
                    self.queue.close();
                    continue;
                }
            };
            match item? {
                Item::Delivery(delivery) => return Some(delivery),
                Item::Stop => self.queue.close(),
            }
        }
    }

    /// [`Deliveries::recv`] for a blocking task, which cannot wait on the mark: the log writer,
    /// which [`serve`] stops with its stop item.
    fn blocking_recv(&mut self) -> Option<Delivery> {
        loop {
            match self.queue.blocking_recv()? {
                Item::Delivery(delivery) => return Some(delivery),
                Item::Stop => self.queue.close(),
            }
        }
    }

    /// Resolves once the queue is closed, with its drain deadline.
    pub async fn closing(&mut self) -> Instant {
        let _ = self.mark.wait_for(Option::is_some).await;
        self.deadline().unwrap_or_else(Instant::now)
    }

    /// The drain deadline, `None` while the queue is open.
    pub fn deadline(&self) -> Option<Instant> {
        *self.mark.borrow()
    }

    /// The mark a stop sets with the drain deadline, for [`Ingest::with_stop`] to end the
    /// permission lookups in flight at it.
    ///
    /// [`Ingest::with_stop`]: mintswarm_core::watch::Ingest::with_stop
    pub fn stop_mark(&self) -> watch::Receiver<Option<Instant>> {
        self.mark.clone()
    }

    /// Closes the queue as [`Receiver::close_queue`] does.
    pub fn close_queue(&self) {
        self.closing.close();
    }
}

/// The permits for requests in flight, and how long each may hold one.
#[derive(Clone, Debug)]
struct Gate {
    permits: Arc<Semaphore>,
    read_timeout: Duration,
}

/// The task that drains the queue to the log. It ends once the queue is empty and either every
/// [`Receiver`] clone is dropped or its stop item has come, from [`serve`] or
/// [`Receiver::stop_log`]. If it panics, the queue closes with it: what it still held is lost,
/// and later verified deliveries get `500` and a stderr line; [`Writer::finished`] then fails.
#[derive(Debug)]
pub struct Writer(JoinHandle<()>);

impl Writer {
    /// Waits until the queue is drained and the writer has ended. Fails with
    /// [`ServeError::Writer`] when the writer ended without draining it, as when it panicked:
    /// the deliveries it still held were answered `202` but may not be in the log.
    pub async fn finished(self) -> Result<(), ServeError> {
        self.0.await.map_err(writer_failed)
    }

    /// Resolves once the writer has ended, for whatever reason, with the [`ServeError::Writer`]
    /// that says why: before a stop, its end is always a failure. Cancelling it is safe, but once
    /// it has resolved neither it nor [`Writer::finished`] may be called again.
    pub async fn ended(&mut self) -> ServeError {
        match (&mut self.0).await {
            Ok(()) => ServeError::Writer {
                reason: "it ended without being stopped",
            },
            Err(error) => writer_failed(error),
        }
    }
}

/// The [`ServeError::Writer`] of a writer task that failed.
fn writer_failed(error: tokio::task::JoinError) -> ServeError {
    ServeError::Writer {
        reason: if error.is_panic() {
            "it panicked"
        } else {
            "it was cancelled"
        },
    }
}

/// Starts the blocking task that drains `deliveries` to `log`, reporting each line it cannot
/// append on stderr.
fn spawn_writer(mut deliveries: Deliveries, log: DeliveryLog) -> Writer {
    Writer(tokio::task::spawn_blocking(move || {
        while let Some(delivery) = deliveries.blocking_recv() {
            let line = delivery_line(
                &format_rfc3339_utc(delivery.received_at),
                delivery.delivery.as_deref(),
                delivery.event.as_deref(),
                &delivery.body,
            );
            if let Err(error) = log.append(&line) {
                report_queued(&delivery, Outcome::Error(&error.to_string()));
            }
        }
    }))
}

impl Receiver {
    /// A receiver that checks signatures with `secrets` within `limits`, and the queue of the
    /// deliveries it verifies.
    pub fn channel(secrets: impl Into<Secrets>, limits: Limits) -> (Self, Deliveries) {
        let (queue, drain) = mpsc::channel::<Item>(limits.queued.max(1));
        let (mark, watched) = watch::channel(None);
        let closing = Arc::new(Closing {
            mark,
            stop_deadline: limits.stop_deadline(),
        });
        let receiver = Self {
            secrets: Arc::new(secrets.into()),
            queue,
            log: None,
            closing: Arc::clone(&closing),
            gate: Gate {
                permits: Arc::new(Semaphore::new(limits.in_flight.max(1))),
                read_timeout: limits.read_timeout,
            },
            limits,
        };
        let deliveries = Deliveries {
            queue: drain,
            mark: watched,
            closing,
        };
        (receiver, deliveries)
    }

    /// Starts the writer that drains the queue to `log`, and returns a receiver that checks
    /// signatures with `secrets` within `limits`. Call it inside a Tokio runtime.
    pub fn start(secrets: impl Into<Secrets>, log: DeliveryLog, limits: Limits) -> (Self, Writer) {
        let (receiver, deliveries) = Self::channel(secrets, limits);
        (receiver, spawn_writer(deliveries, log))
    }

    /// [`Receiver::channel`] with a second queue, of the same bound, that a writer started here
    /// drains to `log` as [`Receiver::start`]'s does. Each verified delivery goes to both queues,
    /// or to neither. [`Receiver::stop_log`] stops the writer. Call it inside a Tokio runtime.
    pub fn logged(
        secrets: impl Into<Secrets>,
        limits: Limits,
        log: DeliveryLog,
    ) -> (Self, Deliveries, Writer) {
        let (mut receiver, deliveries) = Self::channel(secrets, limits);
        let (queue, drain) = mpsc::channel::<Item>(limits.queued.max(1));
        let logged = Deliveries {
            queue: drain,
            mark: deliveries.mark.clone(),
            closing: Arc::clone(&deliveries.closing),
        };
        receiver.log = Some(queue);
        (receiver, deliveries, spawn_writer(logged, log))
    }

    /// Tells the writer of [`Receiver::logged`] to stop taking deliveries once it has written
    /// those already queued, waiting for room on its queue as [`serve`] does. Call it after
    /// [`Receiver::close_queue`]. Without a log, or once the writer has ended, it does nothing.
    pub async fn stop_log(&self) {
        if let Some(log) = &self.log {
            let _ = log.send(Item::Stop).await;
        }
    }

    /// Closes the queue without blocking: the mark is set, once, to the drain deadline, now
    /// plus [`Limits::stop_deadline`]. From then on a verified delivery gets `500`, and
    /// [`Deliveries::recv`] gives what is queued, then `None`.
    pub fn close_queue(&self) {
        self.closing.close();
    }

    /// The receiver's bounds.
    pub fn limits(&self) -> Limits {
        self.limits
    }
}

/// The router: `POST` on each role's path and on [`PATH`], the keeper's, with bodies capped at
/// [`BODY_LIMIT`], requests in flight capped by the receiver's [`Limits::in_flight`], and each
/// request limited to its [`Limits::read_timeout`].
pub fn router(receiver: Receiver) -> Router {
    let gate = receiver.gate.clone();
    let route = |router: Router<Receiver>, path: &str, app: App| {
        router.route(
            path,
            post(move |state, headers, body| receive(state, app, headers, body)),
        )
    };
    let mut router = route(Router::new(), PATH, App::Keeper);
    for app in App::ALL {
        router = route(router, &format!("{PATH}/{}", app.name()), app);
    }
    router
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(gate, limit_in_flight))
        .with_state(receiver)
}

/// Answers `429` without reading the body when every permit is taken. Otherwise holds a permit
/// until the response is ready, and answers `408`, with a stderr line, when that takes longer
/// than the read timeout. Once the body is read the handler runs to its answer without waiting
/// on anything, so a delivery that was queued is never answered `408`.
async fn limit_in_flight(State(gate): State<Gate>, request: Request, next: Next) -> Response {
    let Ok(_permit) = gate.permits.try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let received_at = format_rfc3339_utc(SystemTime::now());
    let delivery = header_text(request.headers(), DELIVERY_HEADER);
    let event = header_text(request.headers(), EVENT_HEADER);
    match tokio::time::timeout(gate.read_timeout, next.run(request)).await {
        Ok(response) => response,
        Err(_) => {
            write_report(&Report {
                received_at: &received_at,
                outcome: Outcome::Rejected("read_timeout"),
                delivery,
                event,
            });
            StatusCode::REQUEST_TIMEOUT.into_response()
        }
    }
}

/// Checks the signature against `app`'s secret, queues a verified delivery from `app`, and
/// answers at once: `202` when queued, `401` when `app` has no secret or for a missing or bad
/// signature, `429` when the queue is full and `500`
/// once it is closed. With the log queue of [`Receiver::logged`], a place is reserved on both
/// queues before either gains the delivery, so a full or closed log queue refuses it too. An event `app` is not expected to send gets a stderr line too. Only the
/// HMAC runs here; the sink parses the body.
async fn receive(
    State(receiver): State<Receiver>,
    app: App,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    let now = SystemTime::now();
    let received_at = format_rfc3339_utc(now);
    let signature = headers.get(SIGNATURE_HEADER).map(|value| value.as_bytes());
    let Some(secret) = receiver.secrets.for_app(app) else {
        report(&received_at, &headers, Outcome::Rejected("no_secret"));
        return StatusCode::UNAUTHORIZED;
    };
    let verdict = verify(secret, &body, signature);
    if let Some(rejected) = verdict.rejection() {
        report(&received_at, &headers, Outcome::Rejected(rejected));
        return StatusCode::UNAUTHORIZED;
    }
    let queued = Delivery {
        received_at: now,
        delivery: header_text(&headers, DELIVERY_HEADER),
        event: header_text(&headers, EVENT_HEADER),
        app,
        body,
    };
    if let Some(line) = unexpected_line(
        &received_at,
        app,
        queued.delivery.as_deref(),
        queued.event.as_deref(),
    ) {
        eprintln!("{line}");
    }
    if receiver.closing.mark.borrow().is_some() {
        report_queued(&queued, Outcome::Error("the receiver is stopping"));
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    let reserved = receiver.queue.try_reserve().and_then(|ingest| {
        let log = match &receiver.log {
            Some(log) => Some(log.try_reserve()?),
            None => None,
        };
        Ok((ingest, log))
    });
    let (outcome, status) = match reserved {
        Ok((ingest, log)) => {
            if let Some(log) = log {
                log.send(Item::Delivery(queued.clone()));
            }
            ingest.send(Item::Delivery(queued));
            return StatusCode::ACCEPTED;
        }
        Err(TrySendError::Full(())) => (
            Outcome::Rejected("queue_full"),
            StatusCode::TOO_MANY_REQUESTS,
        ),
        Err(TrySendError::Closed(())) => (
            Outcome::Error("the log writer has stopped"),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    };
    report_queued(&queued, outcome);
    status
}

/// Writes one JSON line to stderr about a queued delivery that was not logged, without its line.
fn report_queued(queued: &Delivery, outcome: Outcome<'_>) {
    write_report(&Report {
        received_at: &format_rfc3339_utc(queued.received_at),
        outcome,
        delivery: queued.delivery.clone(),
        event: queued.event.clone(),
    });
}

/// Writes one JSON line to stderr about a delivery that was not logged, without its body.
fn report(received_at: &str, headers: &HeaderMap, outcome: Outcome<'_>) {
    write_report(&Report {
        received_at,
        outcome,
        delivery: header_text(headers, DELIVERY_HEADER),
        event: header_text(headers, EVENT_HEADER),
    });
}

fn write_report(report: &Report<'_>) {
    let line = serde_json::to_string(report).expect("a struct of strings always serialises");
    eprintln!("{line}");
}

/// The stderr line for a verified delivery of `event` from `app`, when `app` is not expected to
/// send it: `{"received_at":…,"warning":"unexpected_event","app":…,"delivery":…,"event":…}`.
/// `None` for an expected event.
pub fn unexpected_line(
    received_at: &str,
    app: App,
    delivery: Option<&str>,
    event: Option<&str>,
) -> Option<String> {
    let name = event.unwrap_or_default();
    if app.expected().any(|expected| expected == name) {
        return None;
    }
    let line = Unexpected {
        received_at,
        warning: "unexpected_event",
        app,
        delivery,
        event,
    };
    Some(serde_json::to_string(&line).expect("a struct of strings always serialises"))
}

/// The stderr line about a verified event its App is not expected to send, in this key order.
#[derive(Serialize)]
struct Unexpected<'a> {
    received_at: &'a str,
    warning: &'static str,
    app: App,
    delivery: Option<&'a str>,
    event: Option<&'a str>,
}

/// A stderr line about a delivery that was not logged, in this key order.
#[derive(Serialize)]
struct Report<'a> {
    received_at: &'a str,
    #[serde(flatten)]
    outcome: Outcome<'a>,
    delivery: Option<String>,
    event: Option<String>,
}

/// Why a delivery was not logged: `{"rejected": …}` or `{"error": …}`.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome<'a> {
    Rejected(&'static str),
    Error(&'a str),
}

/// Why the receiver could not listen or stopped.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The address could not be bound.
    #[error("cannot listen on {addr}: {reason}")]
    Bind {
        /// The address.
        addr: SocketAddr,
        /// Why, in our words.
        reason: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// The server stopped with an error.
    #[error("the webhook receiver stopped: {reason}")]
    Serve {
        /// Why, in our words.
        reason: &'static str,
        /// The underlying error.
        source: io::Error,
    },
    /// The writer ended without draining the queue. Deliveries it still held were answered
    /// `202` but may not be in the log, and requests after it ended got `500`.
    #[error(
        "the log writer failed ({reason}); deliveries answered 202 may be missing from the log"
    )]
    Writer {
        /// Why, in our words. The panic's own message is not carried.
        reason: &'static str,
    },
}

/// Binds `addr`.
pub async fn bind(addr: SocketAddr) -> Result<TcpListener, ServeError> {
    TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind {
            addr,
            reason: match source.kind() {
                io::ErrorKind::AddrInUse => "the address is in use",
                io::ErrorKind::AddrNotAvailable => "the address is not available here",
                io::ErrorKind::PermissionDenied => "permission denied",
                _ => "an I/O error",
            },
            source,
        })
}

/// How a stop ended. In each case the deliveries already queued were drained to the log, or
/// reported on stderr, before [`serve`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    /// Every request in progress was answered.
    Drained,
    /// [`Limits::stop_deadline`] passed with requests still open, such as a connection that
    /// stalled before its request head was complete; they were left unanswered.
    DeadlinePassed,
    /// `force` resolved with requests still open; they were left unanswered.
    Forced,
}

/// Serves [`router`] on `listener` until `shutdown` resolves. It then stops accepting and lets
/// the requests in progress finish, until they all have, [`Limits::stop_deadline`] has passed,
/// or `force` resolves, whichever comes first; `force` is only awaited after `shutdown`. It
/// then closes the queue, so a request still open that later passes its signature check gets
/// `500` and a stderr line, and waits for `writer` to drain what was queued, so every delivery
/// answered `202` is written, or reported on stderr, before it returns. When the writer failed
/// instead, it returns [`ServeError::Writer`], even if the server also stopped with an error:
/// deliveries answered `202` may have been lost, which matters most.
pub async fn serve(
    listener: TcpListener,
    receiver: Receiver,
    writer: Writer,
    shutdown: impl Future<Output = ()> + Send + 'static,
    force: impl Future<Output = ()> + Send,
) -> Result<Stopped, ServeError> {
    let deadline = receiver.limits.stop_deadline();
    let queue = receiver.queue.clone();
    let (stopping, stop_started) = oneshot::channel::<()>();
    let server = axum::serve(listener, router(receiver))
        .with_graceful_shutdown(async move {
            shutdown.await;
            let _ = stopping.send(());
        })
        .into_future();
    let bound = async move {
        if stop_started.await.is_err() {
            // The server ended without a stop; its own result decides.
            return std::future::pending().await;
        }
        tokio::select! {
            () = tokio::time::sleep(deadline) => Stopped::DeadlinePassed,
            () = force => Stopped::Forced,
        }
    };
    let (served, stopped) = tokio::select! {
        served = server => (served, Stopped::Drained),
        stopped = bound => (Ok(()), stopped),
    };
    // Connections left open still hold receivers, so the writer is told to stop taking
    // deliveries; it ends once what is queued is written. If the writer has already ended
    // there is nothing to stop. It is awaited after an error too, to write what was answered.
    let _ = queue.send(Item::Stop).await;
    drop(queue);
    writer.finished().await?;
    served
        .map(|()| stopped)
        .map_err(|source| ServeError::Serve {
            reason: io_reason(&source),
            source,
        })
}

#[cfg(test)]
mod tests {
    use super::App;

    #[test]
    fn the_role_names_are_the_config_segments_in_order() {
        let names: Vec<&str> = App::ALL.iter().map(|app| app.name()).collect();
        let segments: Vec<&str> = mintswarm_config::WEBHOOK_ROLES
            .iter()
            .map(|(_, segment)| *segment)
            .collect();
        assert_eq!(names, segments);
        assert_eq!(names, ["bee", "keeper", "envoy"]);
        let roles: Vec<_> = App::ALL.iter().map(|app| app.role()).collect();
        let config_roles: Vec<_> = mintswarm_config::WEBHOOK_ROLES
            .iter()
            .map(|(role, _)| *role)
            .collect();
        assert_eq!(roles, config_roles);
    }
}
